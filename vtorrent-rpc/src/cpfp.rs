use crate::error::{RpcError, RpcResult};
use crate::handlers::{
    now_secs_mock, verify_wallet_auth_key_for_address, wallet::wallet_spendable_v_addresses,
};
use crate::state::AppState;
use axum::{extract::State, Json};
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, sync::Arc};
use tokio::sync::Mutex;
use vtorrent_node::{
    block::{Transaction, TxInput, TxOutput, TxType},
    chain::{Chain, Utxo},
    mempool::{Mempool, MIN_RELAY_FEE},
};
use vtorrent_wallet::tx_builder::{output_script_for_address, sign_custom_transaction};
use zeroize::Zeroizing;

const TTL: u64 = 300;
pub const MAX_QUOTES: usize = 64;
const MAX_RATE: u128 = 10_000;
const MAX_SCRIPT_SIG: usize = 1 + 73 + 1 + 65;
pub(crate) type QuoteStore = Arc<Mutex<HashMap<String, Quote>>>;

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct Selection {
    pub txid: String,
    pub vout: u32,
    pub fee_sats: u64,
}

#[derive(Deserialize)]
pub struct Confirmation {
    #[serde(flatten)]
    pub selection: Selection,
    pub quote_id: String,
    #[serde(default)]
    pub confirm: bool,
    pub passphrase: Zeroizing<String>,
    pub otp_code: Option<Zeroizing<String>>,
}

#[derive(Clone, Serialize, PartialEq, Eq)]
struct Terms {
    #[serde(flatten)]
    selection: Selection,
    address: String,
    input_sats: u64,
    return_sats: u64,
    parent_fee_sats: u64,
    parent_bytes: usize,
    parent_signals_rbf: bool,
}

#[derive(Clone, Serialize)]
pub struct Quote {
    pub quote_id: String,
    pub expires_at: u64,
    #[serde(flatten)]
    terms: Terms,
    max_child_bytes: usize,
    estimated_package_sat_per_byte: f64,
    warning: &'static str,
}

#[derive(Serialize)]
pub struct Receipt {
    #[serde(flatten)]
    terms: Terms,
    child_txid: String,
    child_bytes: usize,
    package_sat_per_byte: f64,
    pub relay_queued: bool,
}

impl Quote {
    pub fn owner(&self, req: &Confirmation, now: u64) -> RpcResult<&str> {
        if !req.confirm
            || self.quote_id != req.quote_id
            || self.terms.selection != req.selection
            || self.expires_at <= now
        {
            return Err(bad("Expired or mismatched confirmation"));
        }
        Ok(&self.terms.address)
    }
}

fn bad(reason: &str) -> RpcError {
    RpcError::BadRequest(reason.into())
}

impl Terms {
    fn rate(&self, child_bytes: usize, floor: u64) -> RpcResult<f64> {
        let fee = u128::from(self.selection.fee_sats);
        let size = child_bytes as u128;
        if self.selection.fee_sats < MIN_RELAY_FEE || fee < u128::from(floor) * size {
            return Err(bad("Child fee below relay minimum"));
        }
        if fee > MAX_RATE * size {
            return Err(bad("Child fee exceeds 10000 sats per byte"));
        }
        let parent_fee = u128::from(self.parent_fee_sats);
        if fee * self.parent_bytes as u128 <= parent_fee * size {
            return Err(bad("Child must raise the combined fee rate"));
        }
        Ok((parent_fee + fee) as f64 / (self.parent_bytes + child_bytes) as f64)
    }
}

fn pending_parent<'a>(
    chain: &Chain,
    pool: &'a Mempool,
    id: &str,
) -> RpcResult<([u8; 32], &'a Transaction, u64)> {
    let mut txid = [0; 32];
    hex::decode_to_slice(id, &mut txid).map_err(|_| bad("Invalid parent txid"))?;
    let parent = pool
        .get_transaction(&txid)
        .ok_or_else(|| bad("Parent is no longer pending"))?;
    if parent.tx_type != TxType::Standard
        || parent
            .inputs
            .iter()
            .any(|i| pool.get_transaction(&i.prev_txid).is_some())
    {
        return Err(bad("Expected a standard parent with confirmed inputs"));
    }
    let parent_fee_sats = chain
        .compute_tx_fee(parent)
        .filter(|fee| *fee >= MIN_RELAY_FEE)
        .ok_or_else(|| bad("Parent is no longer eligible"))?;
    if (0..parent.outputs.len() as u32).any(|vout| pool.is_outpoint_spent(&txid, vout)) {
        return Err(bad("Parent already has a pending child"));
    }
    Ok((txid, parent, parent_fee_sats))
}

#[derive(Serialize)]
pub struct EligibleOutput {
    pub vout: u32,
    pub address: String,
    pub value_sats: u64,
    pub minimum_fee_sats: u64,
    pub maximum_fee_sats: u64,
}

pub fn eligible_outputs(
    chain: &Chain,
    pool: &Mempool,
    addresses: &[String],
    id: &str,
) -> Vec<EligibleOutput> {
    let Ok((txid, parent, fee)) = pending_parent(chain, pool, id) else {
        return vec![];
    };
    let scripts: HashMap<_, _> = addresses
        .iter()
        .filter_map(|a| output_script_for_address(a).ok().map(|s| (s, a)))
        .collect();
    let parent_bytes = parent.serialized_size() as u128;
    parent
        .outputs
        .iter()
        .enumerate()
        .filter_map(|(index, output)| {
            let address = scripts.get(&output.script_pubkey)?;
            let vout = index as u32;
            let unsigned =
                unsigned_child(txid, vout, output.script_pubkey.clone(), 0).serialized_size();
            let size = (unsigned + MAX_SCRIPT_SIG) as u128;
            // A shorter signature raises the rate. Bound the ceiling with two
            // pushes, the shortest DER signature, sighash byte and compressed key.
            let shortest = unsigned + 1 + 8 + 1 + 1 + 33;
            let maximum =
                (MAX_RATE * shortest as u128).min(u128::from(output.value.saturating_sub(546)));
            let minimum = u128::from(MIN_RELAY_FEE)
                .max(u128::from(pool.min_fee_rate()) * size)
                .max(u128::from(fee) * size / parent_bytes + 1);
            if minimum > maximum {
                return None;
            }
            Some(EligibleOutput {
                vout,
                address: address.to_string(),
                value_sats: output.value,
                minimum_fee_sats: minimum as u64,
                maximum_fee_sats: maximum as u64,
            })
        })
        .collect()
}

fn prepare(
    chain: &Chain,
    pool: &Mempool,
    addresses: &[String],
    selection: &Selection,
) -> RpcResult<(Terms, Transaction, Utxo)> {
    let (txid, parent, parent_fee_sats) = pending_parent(chain, pool, &selection.txid)?;
    let output = parent
        .outputs
        .get(selection.vout as usize)
        .ok_or_else(|| bad("Invalid parent output"))?;
    let address = addresses
        .iter()
        .find(|a| output_script_for_address(a).is_ok_and(|script| script == output.script_pubkey))
        .ok_or_else(|| bad("Expected a spendable wallet V output"))?;
    let return_sats = output
        .value
        .checked_sub(selection.fee_sats)
        .filter(|value| *value >= 546)
        .ok_or_else(|| bad("Fee leaves less than 546 sats"))?;
    let terms = Terms {
        selection: selection.clone(),
        address: address.clone(),
        input_sats: output.value,
        return_sats,
        parent_fee_sats,
        parent_bytes: parent.serialized_size(),
        parent_signals_rbf: parent.signals_rbf(),
    };
    let tx = unsigned_child(
        txid,
        selection.vout,
        output.script_pubkey.clone(),
        return_sats,
    );
    let utxo = Utxo {
        txid,
        vout: selection.vout,
        value: output.value,
        script_pubkey: output.script_pubkey.clone(),
        height: chain.best_height(),
        timestamp: 0,
    };
    Ok((terms, tx, utxo))
}

fn unsigned_child(
    txid: [u8; 32],
    vout: u32,
    script_pubkey: Vec<u8>,
    return_sats: u64,
) -> Transaction {
    Transaction {
        version: 1,
        tx_type: TxType::Standard,
        inputs: vec![TxInput {
            prev_txid: txid,
            prev_vout: vout,
            script_sig: vec![],
            sequence: u32::MAX,
        }],
        outputs: vec![TxOutput {
            value: return_sats,
            script_pubkey,
        }],
        lock_time: 0,
        claim_address: None,
        claim_signature: None,
        auth: vec![],
    }
}

pub(crate) async fn quote(
    State(state): State<Arc<AppState>>,
    Json(selection): Json<Selection>,
) -> RpcResult<Json<Quote>> {
    let _operation = state.wallet_operation_lock.lock().await;
    if !state.is_wallet_unlocked().await {
        return Err(RpcError::WalletLocked);
    }
    let addresses = wallet_spendable_v_addresses(&state).await;
    let quote = {
        let chain = state.chain.lock().await;
        let pool = state.mempool.lock().await;
        preview(
            &chain,
            &pool,
            &addresses,
            &selection,
            now_secs_mock(&state).await,
        )?
    };
    let _wallet = state.wallet_chat_lock.lock().await;
    if !state.wallet_unlocked_under_lock().await {
        return Err(RpcError::WalletLocked);
    }
    let now = now_secs_mock(&state).await;
    let mut quotes = state.cpfp_quotes.lock().await;
    quotes.retain(|_, q| q.expires_at > now);
    if quotes.len() >= MAX_QUOTES {
        return Err(bad("Too many pending quotes; retry after expiry"));
    }
    quotes.insert(quote.quote_id.clone(), quote.clone());
    Ok(Json(quote))
}

pub fn preview(
    chain: &Chain,
    pool: &Mempool,
    addresses: &[String],
    selection: &Selection,
    now: u64,
) -> RpcResult<Quote> {
    let (terms, tx, _) = prepare(chain, pool, addresses, selection)?;
    let max_child_bytes = tx.serialized_size() + MAX_SCRIPT_SIG;
    let estimated_package_sat_per_byte = terms.rate(max_child_bytes, pool.min_fee_rate())?;
    Ok(Quote {
        quote_id: hex::encode(rand::random::<[u8; 16]>()),
        expires_at: now.saturating_add(TTL),
        terms,
        max_child_bytes,
        estimated_package_sat_per_byte,
        warning: "A replacement can invalidate this child even if the parent does not signal RBF.",
    })
}

pub(crate) async fn confirm(
    State(state): State<Arc<AppState>>,
    Json(req): Json<Confirmation>,
) -> RpcResult<Json<Receipt>> {
    if !req.confirm {
        return Err(bad("Explicit confirmation required"));
    }
    let _operation = state.wallet_operation_lock.lock().await;
    let (quote, wif, addresses) = {
        let _wallet = state.wallet_chat_lock.lock().await;
        if !state.wallet_unlocked_under_lock().await {
            return Err(RpcError::WalletLocked);
        }
        let now = now_secs_mock(&state).await;
        let quote = state
            .cpfp_quotes
            .lock()
            .await
            .get(&req.quote_id)
            .cloned()
            .ok_or_else(|| bad("Missing, expired, or mismatched quote"))?;
        let wif = verify_wallet_auth_key_for_address(
            &state,
            &req.passphrase,
            req.otp_code.as_ref().map(|code| code.as_str()),
            Some(quote.owner(&req, now)?),
        )
        .await?;
        state
            .cpfp_quotes
            .lock()
            .await
            .remove(&req.quote_id)
            .ok_or_else(|| bad("Quote already consumed"))?;
        (quote, wif, wallet_spendable_v_addresses(&state).await)
    };
    let chain = state.chain.lock().await;
    let mut pool = state.mempool.lock().await;
    let _wallet = state
        .wallet_chat_lock
        .try_lock()
        .map_err(|_| bad("Wallet busy; request a new quote"))?;
    if !state.wallet_unlocked_under_lock().await {
        return Err(RpcError::WalletLocked);
    }
    admit(
        &chain,
        &mut pool,
        &addresses,
        quote,
        &wif,
        now_secs_mock(&state).await,
        state.tx_submit.as_ref(),
    )
    .map(Json)
}

pub fn admit(
    chain: &Chain,
    pool: &mut Mempool,
    addresses: &[String],
    quote: Quote,
    wif: &str,
    now: u64,
    sender: Option<&tokio::sync::mpsc::Sender<Transaction>>,
) -> RpcResult<Receipt> {
    if now >= quote.expires_at {
        return Err(bad("Quote expired"));
    }
    let (terms, unsigned, utxo) = prepare(chain, pool, addresses, &quote.terms.selection)?;
    if terms != quote.terms {
        return Err(bad("Quote changed"));
    }
    let tx =
        sign_custom_transaction(unsigned, &[utxo], wif).map_err(|_| bad("Could not sign child"))?;
    let child_bytes = tx.serialized_size();
    let package_sat_per_byte = terms.rate(child_bytes, pool.min_fee_rate())?;
    let child_txid = hex::encode(tx.txid());
    pool.admit_with_chain_fee(chain, tx.clone())
        .map_err(|e| bad(&format!("Mempool rejected child: {e}")))?;
    let relay_queued = sender.is_some_and(|sender| sender.try_send(tx).is_ok());
    Ok(Receipt {
        terms,
        child_txid,
        child_bytes,
        package_sat_per_byte,
        relay_queued,
    })
}
