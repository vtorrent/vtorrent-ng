//! Explicit dust-UTXO consolidation: deterministic quote, minimum-output
//! validation, signing through the shared builder, and confirmed broadcast.

use axum::{extract::State, Json};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::error::{RpcError, RpcResult};
use crate::handlers::verify_wallet_auth;
use crate::state::AppState;

pub const CONSOLIDATION_QUOTE_TTL_SECS: u64 = 300;
const MAX_PENDING_CONSOLIDATION_QUOTES: usize = 64;
static CONSOLIDATION_QUOTE_COUNTER: AtomicU64 = AtomicU64::new(0);

pub type ConsolidationQuoteStore = Arc<Mutex<HashMap<String, ConsolidationQuote>>>;

pub fn new_consolidation_quote_store() -> ConsolidationQuoteStore {
    Arc::new(Mutex::new(HashMap::new()))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConsolidationInput {
    pub txid: String,
    pub vout: u32,
    pub value_sats: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConsolidationQuote {
    pub destination: String,
    pub inputs: Vec<ConsolidationInput>,
    pub input_count: usize,
    pub input_sats: u64,
    pub fee_sats: u64,
    pub fee_rate: u64,
    pub output_sats: u64,
    pub min_stake_amount_sats: u64,
    pub meets_minimum: bool,
    pub warning: Option<String>,
    pub quote_id: String,
    pub expires_at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConsolidationResult {
    pub txid: String,
    pub destination: String,
    pub input_count: usize,
    pub input_sats: u64,
    pub fee_sats: u64,
    pub output_sats: u64,
}

#[derive(Debug, Deserialize)]
pub struct ConsolidateDustRequest {
    pub quote_id: String,
    pub passphrase: zeroize::Zeroizing<String>,
    #[serde(default)]
    pub otp_code: Option<String>,
    #[serde(default)]
    pub confirm: bool,
}

pub fn collect_consolidatable_utxos(
    chain: &vtorrent_node::chain::Chain,
    mempool: &vtorrent_node::mempool::Mempool,
    addresses: &[String],
    pq_scripts: &[Vec<u8>],
) -> Vec<vtorrent_node::chain::Utxo> {
    let height = chain.best_height();
    let mut seen = HashSet::new();
    let mut utxos = Vec::new();
    for address in addresses {
        for utxo in chain.get_utxos_for_address(address) {
            if !mempool.is_outpoint_spent(&utxo.txid, utxo.vout)
                && !chain.is_vote_locked(&utxo.txid, utxo.vout, height)
                && seen.insert((utxo.txid, utxo.vout))
            {
                utxos.push(utxo);
            }
        }
    }
    for script in pq_scripts {
        for utxo in chain.get_utxos_for_script(script) {
            if !mempool.is_outpoint_spent(&utxo.txid, utxo.vout)
                && !chain.is_vote_locked(&utxo.txid, utxo.vout, height)
                && seen.insert((utxo.txid, utxo.vout))
            {
                utxos.push(utxo.clone());
            }
        }
    }
    utxos
}

pub fn dust_utxos_for_consolidation(
    utxos: &[vtorrent_node::chain::Utxo],
    min_stake_amount: u64,
) -> Vec<vtorrent_node::chain::Utxo> {
    utxos
        .iter()
        .filter(|utxo| {
            utxo.value >= vtorrent_wallet::tx_builder::DUST_SATOSHIS
                && utxo.value < min_stake_amount
        })
        .cloned()
        .collect()
}

pub fn quote_dust_consolidation(
    utxos: &[vtorrent_node::chain::Utxo],
    destination: &str,
    fee_rate: u64,
    min_stake_amount: u64,
) -> RpcResult<ConsolidationQuote> {
    let dust = dust_utxos_for_consolidation(utxos, min_stake_amount);
    if dust.is_empty() {
        return Err(RpcError::BadRequest(format!(
            "no spendable dust UTXOs below the minimum stake amount ({min_stake_amount} sat)"
        )));
    }
    let plan = vtorrent_wallet::tx_builder::plan_consolidation(
        &dust,
        destination,
        fee_rate,
        vtorrent_wallet::tx_builder::MIN_ABSOLUTE_FEE_SATS,
        Some(min_stake_amount),
    )
    .map_err(|error| RpcError::BadRequest(format!("consolidation plan failed: {error}")))?;
    let meets_minimum = plan.output_sats >= min_stake_amount;
    let warning = (!meets_minimum).then(|| {
        format!(
            "consolidated output {} sat is below the minimum stake amount {} sat; add more dust before consolidating",
            plan.output_sats, min_stake_amount
        )
    });
    Ok(ConsolidationQuote {
        destination: destination.to_string(),
        inputs: plan
            .inputs
            .iter()
            .map(|utxo| ConsolidationInput {
                txid: hex::encode(utxo.txid),
                vout: utxo.vout,
                value_sats: utxo.value,
            })
            .collect(),
        input_count: plan.inputs.len(),
        input_sats: plan.input_sats,
        fee_sats: plan.fee_sats,
        fee_rate,
        output_sats: plan.output_sats,
        min_stake_amount_sats: min_stake_amount,
        meets_minimum,
        warning,
        quote_id: String::new(),
        expires_at: 0,
    })
}

pub fn record_consolidation_quote(
    store: &ConsolidationQuoteStore,
    mut quote: ConsolidationQuote,
    now: u64,
) -> RpcResult<ConsolidationQuote> {
    let mut quotes = store
        .lock()
        .map_err(|_| RpcError::Internal("consolidation quote store is poisoned".into()))?;
    quotes.retain(|_, stored| stored.expires_at > now);
    if quotes.len() >= MAX_PENDING_CONSOLIDATION_QUOTES {
        if let Some(oldest) = quotes
            .iter()
            .min_by_key(|(_, stored)| stored.expires_at)
            .map(|(id, _)| id.clone())
        {
            quotes.remove(&oldest);
        }
    }
    let counter = CONSOLIDATION_QUOTE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let quote_id = format!("cons-{now:x}-{counter:x}");
    quote.quote_id = quote_id.clone();
    quote.expires_at = now.saturating_add(CONSOLIDATION_QUOTE_TTL_SECS);
    quotes.insert(quote_id, quote.clone());
    Ok(quote)
}

fn quotes_match(expected: &ConsolidationQuote, fresh: &ConsolidationQuote) -> bool {
    expected.destination == fresh.destination
        && expected.inputs == fresh.inputs
        && expected.input_count == fresh.input_count
        && expected.input_sats == fresh.input_sats
        && expected.fee_sats == fresh.fee_sats
        && expected.output_sats == fresh.output_sats
        && expected.min_stake_amount_sats == fresh.min_stake_amount_sats
        && expected.meets_minimum == fresh.meets_minimum
}

pub fn validate_consolidation_quote(
    store: &ConsolidationQuoteStore,
    quote_id: &str,
    fresh: &ConsolidationQuote,
    now: u64,
) -> RpcResult<()> {
    let mut quotes = store
        .lock()
        .map_err(|_| RpcError::Internal("consolidation quote store is poisoned".into()))?;
    let expected = quotes.remove(quote_id).ok_or_else(|| {
        RpcError::BadRequest("consolidation quote expired or not found; preview again".into())
    })?;
    if expected.expires_at <= now {
        return Err(RpcError::BadRequest(
            "consolidation quote expired; preview again".into(),
        ));
    }
    if !quotes_match(&expected, fresh) {
        return Err(RpcError::BadRequest(
            "dust UTXOs or fees changed since the quote; preview again".into(),
        ));
    }
    Ok(())
}

pub fn build_dust_consolidation(
    utxos: &[vtorrent_node::chain::Utxo],
    destination: &str,
    fee_rate: u64,
    min_stake_amount: u64,
    wifs: &[&str],
    pq_keys: Vec<vtorrent_pq::PqKeypair>,
) -> RpcResult<(vtorrent_node::block::Transaction, ConsolidationQuote)> {
    let quote = quote_dust_consolidation(utxos, destination, fee_rate, min_stake_amount)?;
    if !quote.meets_minimum {
        return Err(RpcError::BadRequest(quote.warning.clone().unwrap_or_else(
            || "consolidated output is below the minimum stake amount".into(),
        )));
    }
    let dust = dust_utxos_for_consolidation(utxos, min_stake_amount);
    let tx = vtorrent_wallet_service::build_consolidation(
        &dust,
        destination,
        fee_rate,
        min_stake_amount,
        wifs,
        pq_keys,
    )
    .map_err(|error| RpcError::BadRequest(format!("consolidation build failed: {error}")))?;
    let destination_script = vtorrent_wallet::tx_builder::output_script_for_address(destination)
        .map_err(|error| RpcError::BadRequest(format!("invalid destination address: {error}")))?;
    if tx.outputs.len() != 1
        || tx.outputs[0].value != quote.output_sats
        || tx.outputs[0].script_pubkey != destination_script
    {
        return Err(RpcError::Internal(
            "consolidation transaction does not match its quote".into(),
        ));
    }
    Ok((tx, quote))
}

struct RpcDustContext {
    destination: String,
    utxos: Vec<vtorrent_node::chain::Utxo>,
    fee_rate: u64,
    min_stake_amount: u64,
}

async fn rpc_dust_context(state: &AppState) -> RpcResult<RpcDustContext> {
    let destination = state
        .wallet_change_address
        .read()
        .await
        .clone()
        .ok_or(RpcError::WalletLocked)?;
    let v_addresses = crate::handlers::wallet::wallet_spendable_v_addresses(state).await;
    let pq_addresses = crate::handlers::wallet::wallet_spendable_pq_addresses(state).await;
    let pq_scripts: Vec<Vec<u8>> = pq_addresses
        .iter()
        .filter_map(|address| vtorrent_wallet::tx_builder::output_script_for_address(address).ok())
        .collect();
    let chain = state.chain.lock().await;
    let min_stake_amount = chain.params().min_stake_amount;
    let mempool = state.mempool.lock().await;
    let utxos = collect_consolidatable_utxos(&chain, &mempool, &v_addresses, &pq_scripts);
    let fee_rate = mempool.recommended_fee_rate().max(1);
    Ok(RpcDustContext {
        destination,
        utxos,
        fee_rate,
        min_stake_amount,
    })
}

/// POST /api/v1/wallet/consolidation/quote
pub async fn quote_consolidation(
    State(state): State<Arc<AppState>>,
) -> RpcResult<Json<ConsolidationQuote>> {
    if !state.is_wallet_unlocked().await {
        return Err(RpcError::WalletLocked);
    }
    let context = rpc_dust_context(&state).await?;
    let quote = quote_dust_consolidation(
        &context.utxos,
        &context.destination,
        context.fee_rate,
        context.min_stake_amount,
    )?;
    let now = vtorrent_core::time::now_secs();
    Ok(Json(record_consolidation_quote(
        &state.consolidation_quotes,
        quote,
        now,
    )?))
}

/// POST /api/v1/wallet/consolidation
pub async fn consolidate_dust(
    State(state): State<Arc<AppState>>,
    Json(req): Json<ConsolidateDustRequest>,
) -> RpcResult<Json<ConsolidationResult>> {
    if !req.confirm {
        return Err(RpcError::BadRequest(
            "confirm must be true to consolidate dust UTXOs".into(),
        ));
    }
    if req.quote_id.trim().is_empty() {
        return Err(RpcError::BadRequest(
            "quote_id is required; preview consolidation first".into(),
        ));
    }
    if !state.is_wallet_unlocked().await {
        return Err(RpcError::WalletLocked);
    }
    let wif = verify_wallet_auth(&state, req.passphrase.as_str(), req.otp_code.as_deref()).await?;
    let primary_pq_key = state.wallet_pq_key.read().await.clone();
    let extra_keys = state.wallet_extra_keys.read().await.clone();
    let context = rpc_dust_context(&state).await?;
    let fresh_quote = quote_dust_consolidation(
        &context.utxos,
        &context.destination,
        context.fee_rate,
        context.min_stake_amount,
    )?;
    validate_consolidation_quote(
        &state.consolidation_quotes,
        req.quote_id.trim(),
        &fresh_quote,
        vtorrent_core::time::now_secs(),
    )?;
    let mut wif_refs: Vec<&str> = vec![wif.as_str()];
    wif_refs.extend(extra_keys.iter().map(|key| key.wif.as_str()));
    let mut pq_keys: Vec<vtorrent_pq::PqKeypair> = primary_pq_key.into_iter().collect();
    pq_keys.extend(extra_keys.iter().map(|key| key.pq_key.clone()));
    let (tx, quote) = build_dust_consolidation(
        &context.utxos,
        &context.destination,
        context.fee_rate,
        context.min_stake_amount,
        &wif_refs,
        pq_keys,
    )?;
    let txid = hex::encode(tx.txid());
    {
        let chain = state.chain.lock().await;
        let mut mempool = state.mempool.lock().await;
        mempool
            .admit_with_chain_fee(&chain, tx.clone())
            .map_err(|error| {
                RpcError::BadRequest(format!("Mempool rejected consolidation {txid}: {error}"))
            })?;
    }
    if let Some(sender) = &state.tx_submit {
        let _ = sender.try_send(tx);
    }
    tracing::info!(
        txid = %txid,
        inputs = quote.input_count,
        input_sats = quote.input_sats,
        fee_sats = quote.fee_sats,
        output_sats = quote.output_sats,
        "Consolidated dust UTXOs"
    );
    Ok(Json(ConsolidationResult {
        txid,
        destination: quote.destination,
        input_count: quote.input_count,
        input_sats: quote.input_sats,
        fee_sats: quote.fee_sats,
        output_sats: quote.output_sats,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dust_utxo(value: u64, byte: u8) -> vtorrent_node::chain::Utxo {
        vtorrent_node::chain::Utxo {
            txid: [byte; 32],
            vout: 0,
            value,
            script_pubkey: vec![0x76, 0xa9, 0x14],
            height: 1,
            timestamp: 0,
        }
    }

    #[test]
    fn dust_quote_enforces_minimum_output() {
        let destination = "VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k";
        let min_stake = 100_000_000;
        let small =
            quote_dust_consolidation(&[dust_utxo(60_000_000, 1)], destination, 1, min_stake)
                .unwrap();
        assert!(!small.meets_minimum);
        assert!(small
            .warning
            .as_deref()
            .unwrap()
            .contains("below the minimum"));
        assert_eq!(small.input_count, 1);

        let enough = quote_dust_consolidation(
            &[
                dust_utxo(60_000_000, 1),
                dust_utxo(60_000_000, 2),
                dust_utxo(min_stake, 3),
            ],
            destination,
            1,
            min_stake,
        )
        .unwrap();
        assert!(enough.meets_minimum);
        assert_eq!(
            enough.input_count, 2,
            "stakeable UTXOs are excluded from dust sweep"
        );
        assert_eq!(enough.input_sats, 120_000_000);
        assert!(enough.output_sats >= min_stake);
        assert!(enough.output_sats < enough.input_sats);
    }

    #[test]
    fn quote_binding_is_single_use_and_expires() {
        let destination = "VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k";
        let utxos = [dust_utxo(60_000_000, 1), dust_utxo(60_000_000, 2)];
        let fresh = quote_dust_consolidation(&utxos, destination, 1, 100_000_000).unwrap();
        let store = new_consolidation_quote_store();
        let issued = record_consolidation_quote(&store, fresh.clone(), 100).unwrap();
        assert!(!issued.quote_id.is_empty());
        assert_eq!(issued.expires_at, 100 + CONSOLIDATION_QUOTE_TTL_SECS);

        assert!(validate_consolidation_quote(&store, "missing", &fresh, 101).is_err());
        let mut changed = fresh.clone();
        changed.output_sats = changed.output_sats.saturating_sub(1);
        let changed_issued = record_consolidation_quote(&store, fresh.clone(), 100).unwrap();
        assert!(
            validate_consolidation_quote(&store, &changed_issued.quote_id, &changed, 101).is_err()
        );
        let valid = record_consolidation_quote(&store, fresh.clone(), 100).unwrap();
        validate_consolidation_quote(&store, &valid.quote_id, &fresh, 101).unwrap();
        assert!(
            validate_consolidation_quote(&store, &valid.quote_id, &fresh, 102).is_err(),
            "quotes are single-use"
        );
        let expiring = record_consolidation_quote(&store, fresh.clone(), 200).unwrap();
        assert!(validate_consolidation_quote(
            &store,
            &expiring.quote_id,
            &fresh,
            200 + CONSOLIDATION_QUOTE_TTL_SECS
        )
        .is_err());
    }
}
