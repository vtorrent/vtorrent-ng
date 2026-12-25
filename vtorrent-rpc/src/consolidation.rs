//! Explicit dust-UTXO consolidation: deterministic quote, minimum-output
//! validation, signing through the shared builder, and confirmed broadcast.

use axum::{extract::State, Json};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

use crate::error::{RpcError, RpcResult};
use crate::handlers::verify_wallet_auth;
use crate::state::AppState;

#[derive(Debug, Clone, Serialize, Deserialize)]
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
    pub passphrase: zeroize::Zeroizing<String>,
    #[serde(default)]
    pub otp_code: Option<String>,
    #[serde(default)]
    pub confirm: bool,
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
    })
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
    let tx =
        vtorrent_wallet_service::build_consolidation(&dust, destination, fee_rate, wifs, pq_keys)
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
    let pq_address = state.wallet_pq_address.read().await.clone();
    let pq_script = pq_address
        .as_deref()
        .and_then(|address| vtorrent_wallet::tx_builder::output_script_for_address(address).ok());
    let chain = state.chain.lock().await;
    let min_stake_amount = chain.params().min_stake_amount;
    let mempool = state.mempool.lock().await;
    let mut utxos: Vec<vtorrent_node::chain::Utxo> = chain
        .get_utxos_for_address(&destination)
        .into_iter()
        .filter(|utxo| !mempool.is_outpoint_spent(&utxo.txid, utxo.vout))
        .collect();
    if let Some(script) = pq_script {
        utxos.extend(
            chain
                .get_utxos_for_script(&script)
                .into_iter()
                .filter(|utxo| !mempool.is_outpoint_spent(&utxo.txid, utxo.vout))
                .cloned(),
        );
    }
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
    Ok(Json(quote_dust_consolidation(
        &context.utxos,
        &context.destination,
        context.fee_rate,
        context.min_stake_amount,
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
    if !state.is_wallet_unlocked().await {
        return Err(RpcError::WalletLocked);
    }
    let wif = verify_wallet_auth(&state, req.passphrase.as_str(), req.otp_code.as_deref()).await?;
    let pq_key = state.wallet_pq_key.read().await.clone();
    let context = rpc_dust_context(&state).await?;
    let (tx, quote) = build_dust_consolidation(
        &context.utxos,
        &context.destination,
        context.fee_rate,
        context.min_stake_amount,
        &[wif.as_str()],
        pq_key.into_iter().collect(),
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
}
