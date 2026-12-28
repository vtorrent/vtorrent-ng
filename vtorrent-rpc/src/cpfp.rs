use crate::error::{RpcError, RpcResult};
use crate::handlers::{
    now_secs_mock, verify_wallet_auth_key_for_address, wallet::wallet_spendable_v_addresses,
};
use crate::state::AppState;
use axum::{extract::State, Json};
use serde::{Deserialize, Serialize};
use std::ops::Bound::{Excluded, Unbounded};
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
    #[serde(default)]
    pub allow_confirmed_input: bool,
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
struct ConfirmedInput {
    txid: String,
    vout: u32,
    value_sats: u64,
}

#[derive(Clone, Serialize, PartialEq, Eq)]
struct Terms {
    #[serde(flatten)]
    selection: Selection,
    address: String,
    input_sats: u64,
    confirmed_input: Option<ConfirmedInput>,
    total_input_sats: u64,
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
    #[serde(flatten)]
    single: Option<FeeRange>,
    mixed: Option<FeeRange>,
}

#[derive(Serialize)]
struct FeeRange {
    pub minimum_fee_sats: u64,
    pub maximum_fee_sats: u64,
}

fn available(chain: &Chain, pool: &Mempool, coin: &Utxo) -> bool {
    !pool.is_outpoint_spent(&coin.txid, coin.vout)
        && Mempool::supplemental_coin_eligible(chain, coin)
}

fn fee_range(
    tx: &Transaction,
    parent_bytes: u128,
    fee: u64,
    floor: u64,
    total: u64,
    start: u64,
) -> Option<FeeRange> {
    let unsigned = tx.serialized_size();
    let count = tx.inputs.len();
    let size = (unsigned + count * MAX_SCRIPT_SIG) as u128;
    // Two pushes, shortest DER signature, sighash byte and compressed key per input.
    let shortest = unsigned + count * (1 + 8 + 1 + 1 + 33);
    let maximum = (MAX_RATE * shortest as u128).min(u128::from(total.checked_sub(546)?));
    let minimum = u128::from(MIN_RELAY_FEE.max(start))
        .max(u128::from(floor) * size)
        .max(u128::from(fee) * size / parent_bytes + 1);
    (minimum <= maximum).then_some(FeeRange {
        minimum_fee_sats: minimum as u64,
        maximum_fee_sats: maximum as u64,
    })
}

#[cfg(test)]
thread_local! {
    pub(crate) static ELIGIBILITY_VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn largest_confirmed_inputs<'a>(
    chain: &'a Chain,
    pool: &Mempool,
    scripts: &HashMap<Vec<u8>, &String>,
) -> HashMap<&'a [u8], u64> {
    let mut largest: HashMap<&[u8], u64> = HashMap::new();
    let utxos = chain.get_utxo_set();
    let mut entries = utxos.range(..);
    while let Some(((txid, _), coin)) = entries.next() {
        #[cfg(test)]
        ELIGIBILITY_VISITS.set(ELIGIBILITY_VISITS.get() + 1);
        if coin.height == 0 {
            // Genesis contains only a message and claim markers. Skip all vouts of this txid.
            entries = utxos.range((Excluded((*txid, u32::MAX)), Unbounded));
        } else if scripts.contains_key(&coin.script_pubkey) && available(chain, pool, coin) {
            let value = largest.entry(&coin.script_pubkey).or_default();
            *value = (*value).max(coin.value);
        }
    }
    largest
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
    let mut largest = None;
    parent
        .outputs
        .iter()
        .enumerate()
        .filter_map(|(index, output)| {
            let address = scripts.get(&output.script_pubkey)?;
            let vout = index as u32;
            let mut tx = unsigned_child(txid, vout, output.script_pubkey.clone(), 0);
            let single = fee_range(&tx, parent_bytes, fee, pool.min_fee_rate(), output.value, 0);
            tx.inputs.push(tx.inputs[0].clone());
            let mixed_range = |total| {
                fee_range(
                    &tx,
                    parent_bytes,
                    fee,
                    pool.min_fee_rate(),
                    total,
                    output.value.saturating_sub(545),
                )
            };
            // Check the signed-size limits before looking for funding.
            let mixed = mixed_range(u64::MAX).and_then(|_| {
                let coins =
                    largest.get_or_insert_with(|| largest_confirmed_inputs(chain, pool, &scripts));
                let extra = coins.get(output.script_pubkey.as_slice())?;
                mixed_range(output.value.checked_add(*extra)?)
            });
            if single.is_none() && mixed.is_none() {
                return None;
            }
            Some(EligibleOutput {
                vout,
                address: address.to_string(),
                value_sats: output.value,
                single,
                mixed,
            })
        })
        .collect()
}

fn prepare(
    chain: &Chain,
    pool: &Mempool,
    addresses: &[String],
    selection: &Selection,
) -> RpcResult<(Terms, Transaction, Vec<Utxo>)> {
    let (txid, parent, parent_fee_sats) = pending_parent(chain, pool, &selection.txid)?;
    let output = parent
        .outputs
        .get(selection.vout as usize)
        .ok_or_else(|| bad("Invalid parent output"))?;
    let address = addresses
        .iter()
        .find(|a| output_script_for_address(a).is_ok_and(|script| script == output.script_pubkey))
        .ok_or_else(|| bad("Expected a spendable wallet V output"))?;
    let required = selection
        .fee_sats
        .checked_add(546)
        .ok_or_else(|| bad("Fee overflow"))?;
    let extra = if required > output.value && selection.allow_confirmed_input {
        Some(
            chain
                .get_utxo_set()
                .values()
                .filter(|coin| {
                    coin.script_pubkey == output.script_pubkey
                        && coin.value >= required - output.value
                        && available(chain, pool, coin)
                })
                .min_by_key(|coin| (coin.value, coin.txid, coin.vout))
                .ok_or_else(|| bad("No sufficient confirmed input at this address"))?,
        )
    } else {
        None
    };
    let total_input_sats = output
        .value
        .checked_add(extra.map_or(0, |c| c.value))
        .ok_or_else(|| bad("Input overflow"))?;
    let return_sats = total_input_sats
        .checked_sub(selection.fee_sats)
        .filter(|value| *value >= 546)
        .ok_or_else(|| bad("Fee leaves less than 546 sats"))?;
    let terms = Terms {
        selection: selection.clone(),
        address: address.clone(),
        input_sats: output.value,
        total_input_sats,
        confirmed_input: extra.map(|coin| ConfirmedInput {
            txid: hex::encode(coin.txid),
            vout: coin.vout,
            value_sats: coin.value,
        }),
        return_sats,
        parent_fee_sats,
        parent_bytes: parent.serialized_size(),
        parent_signals_rbf: parent.signals_rbf(),
    };
    let mut tx = unsigned_child(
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
    let mut coins = vec![utxo];
    if let Some(coin) = extra {
        tx.inputs.push(TxInput {
            prev_txid: coin.txid,
            prev_vout: coin.vout,
            script_sig: vec![],
            sequence: u32::MAX,
        });
        coins.push(coin.clone());
    }
    if !fee_range(
        &tx,
        terms.parent_bytes as u128,
        parent_fee_sats,
        pool.min_fee_rate(),
        total_input_sats,
        0,
    )
    .is_some_and(|range| {
        (range.minimum_fee_sats..=range.maximum_fee_sats).contains(&selection.fee_sats)
    }) {
        return Err(bad(
            "Fee outside the current safe range. Check the output again.",
        ));
    }
    Ok((terms, tx, coins))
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
    let max_child_bytes = tx.serialized_size() + MAX_SCRIPT_SIG * tx.inputs.len();
    let estimated_package_sat_per_byte = terms.rate(max_child_bytes, pool.min_fee_rate())?;
    Ok(Quote {
        quote_id: hex::encode(rand::random::<[u8; 16]>()),
        expires_at: now.saturating_add(TTL),
        warning: if terms.confirmed_input.is_some() {
            "Replacing the parent can invalidate this child. The extra coin remains reserved while the child is pending. Older peers may decline relay."
        } else {
            "A replacement can invalidate this child even if the parent does not signal RBF."
        },
        terms,
        max_child_bytes,
        estimated_package_sat_per_byte,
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
    let (terms, unsigned, coins) = prepare(chain, pool, addresses, &quote.terms.selection)?;
    if terms != quote.terms {
        return Err(bad("Quote changed"));
    }
    let tx =
        sign_custom_transaction(unsigned, &coins, wif).map_err(|_| bad("Could not sign child"))?;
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
