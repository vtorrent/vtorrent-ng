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
const MAX_QUOTES: usize = 64;
const MAX_RATE: u128 = 10_000;
const MAX_SCRIPT_SIG: usize = 1 + 73 + 1 + 65;
pub(crate) type QuoteStore = Arc<Mutex<HashMap<String, Quote>>>;

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct Selection {
    txid: String,
    vout: u32,
    fee_sats: u64,
}

#[derive(Deserialize)]
pub(crate) struct Confirmation {
    #[serde(flatten)]
    selection: Selection,
    quote_id: String,
    #[serde(default)]
    confirm: bool,
    passphrase: Zeroizing<String>,
    otp_code: Option<Zeroizing<String>>,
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
pub(crate) struct Quote {
    quote_id: String,
    expires_at: u64,
    #[serde(flatten)]
    terms: Terms,
    max_child_bytes: usize,
    estimated_package_sat_per_byte: f64,
    warning: &'static str,
}

#[derive(Serialize)]
pub(crate) struct Receipt {
    #[serde(flatten)]
    terms: Terms,
    child_txid: String,
    child_bytes: usize,
    package_sat_per_byte: f64,
    relay_queued: bool,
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

fn prepare(
    chain: &Chain,
    pool: &Mempool,
    addresses: &[String],
    selection: &Selection,
) -> RpcResult<(Terms, Transaction, Utxo)> {
    let mut txid = [0; 32];
    hex::decode_to_slice(&selection.txid, &mut txid).map_err(|_| bad("Invalid parent txid"))?;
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
    let tx = Transaction {
        version: 1,
        tx_type: TxType::Standard,
        inputs: vec![TxInput {
            prev_txid: txid,
            prev_vout: selection.vout,
            script_sig: vec![],
            sequence: u32::MAX,
        }],
        outputs: vec![TxOutput {
            value: return_sats,
            script_pubkey: output.script_pubkey.clone(),
        }],
        lock_time: 0,
        claim_address: None,
        claim_signature: None,
        auth: vec![],
    };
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

pub(crate) async fn quote(
    State(state): State<Arc<AppState>>,
    Json(selection): Json<Selection>,
) -> RpcResult<Json<Quote>> {
    let _operation = state.wallet_operation_lock.lock().await;
    if !state.is_wallet_unlocked().await {
        return Err(RpcError::WalletLocked);
    }
    let addresses = wallet_spendable_v_addresses(&state).await;
    let (terms, max_child_bytes, estimated_package_sat_per_byte) = {
        let chain = state.chain.lock().await;
        let pool = state.mempool.lock().await;
        let (terms, tx, _) = prepare(&chain, &pool, &addresses, &selection)?;
        let size = tx.serialized_size() + MAX_SCRIPT_SIG;
        let rate = terms.rate(size, pool.min_fee_rate())?;
        (terms, size, rate)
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
    let quote = Quote {
        quote_id: hex::encode(rand::random::<[u8; 16]>()),
        expires_at: now.saturating_add(TTL),
        terms,
        max_child_bytes,
        estimated_package_sat_per_byte,
        warning: "A replacement can invalidate this child even if the parent does not signal RBF.",
    };
    quotes.insert(quote.quote_id.clone(), quote.clone());
    Ok(Json(quote))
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
            .filter(|q| q.expires_at > now && q.terms.selection == req.selection)
            .cloned()
            .ok_or_else(|| bad("Missing, expired, or mismatched quote"))?;
        let wif = verify_wallet_auth_key_for_address(
            &state,
            &req.passphrase,
            req.otp_code.as_ref().map(|code| code.as_str()),
            Some(&quote.terms.address),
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
    if now_secs_mock(&state).await >= quote.expires_at {
        return Err(bad("Quote expired"));
    }
    let (terms, unsigned, utxo) = prepare(&chain, &pool, &addresses, &req.selection)?;
    if terms != quote.terms {
        return Err(bad("Quote changed"));
    }
    let tx = sign_custom_transaction(unsigned, &[utxo], &wif)
        .map_err(|_| bad("Could not sign child"))?;
    let child_bytes = tx.serialized_size();
    let package_sat_per_byte = terms.rate(child_bytes, pool.min_fee_rate())?;
    let child_txid = hex::encode(tx.txid());
    pool.admit_with_chain_fee(&chain, tx.clone())
        .map_err(|e| bad(&format!("Mempool rejected child: {e}")))?;
    let relay_queued = state
        .tx_submit
        .as_ref()
        .is_some_and(|sender| sender.try_send(tx).is_ok());
    Ok(Json(Receipt {
        terms,
        child_txid,
        child_bytes,
        package_sat_per_byte,
        relay_queued,
    }))
}
