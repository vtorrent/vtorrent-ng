//! Explicit dust-UTXO consolidation: deterministic quote, minimum-output
//! validation, signing through the shared builder, and confirmed broadcast.

use axum::{extract::State, Json};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::error::{RpcError, RpcResult};
use crate::handlers::verify_wallet_auth;
use crate::state::AppState;

pub const CONSOLIDATION_QUOTE_TTL_SECS: u64 = 300;
const MAX_PENDING_CONSOLIDATION_QUOTES: usize = 64;
static CONSOLIDATION_QUOTE_COUNTER: AtomicU64 = AtomicU64::new(0);
pub const MAX_CONSOLIDATION_DUST_UTXOS: u32 = 256;
pub const MAX_CONSOLIDATION_FEE_RATE: u64 = 10_000;

fn default_min_dust_utxos() -> u32 {
    2
}

fn default_max_fee_rate() -> u64 {
    10
}

fn default_fresh_address() -> bool {
    true
}

/// Local proposal policy for dust consolidation. It never signs, broadcasts,
/// or automatically spends funds; it only guides when a user-facing proposal
/// should be surfaced and whether quotes default to a fresh receive address.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConsolidationPolicy {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_min_dust_utxos")]
    pub min_dust_utxos: u32,
    #[serde(default = "default_max_fee_rate")]
    pub max_fee_rate: u64,
    #[serde(default = "default_fresh_address")]
    pub fresh_address: bool,
}

impl Default for ConsolidationPolicy {
    fn default() -> Self {
        Self {
            enabled: false,
            min_dust_utxos: default_min_dust_utxos(),
            max_fee_rate: default_max_fee_rate(),
            fresh_address: default_fresh_address(),
        }
    }
}

pub fn validate_consolidation_policy(policy: &ConsolidationPolicy) -> RpcResult<()> {
    if policy.min_dust_utxos == 0 || policy.min_dust_utxos > MAX_CONSOLIDATION_DUST_UTXOS {
        return Err(RpcError::BadRequest(format!(
            "min_dust_utxos must be between 1 and {MAX_CONSOLIDATION_DUST_UTXOS}"
        )));
    }
    if policy.max_fee_rate == 0 || policy.max_fee_rate > MAX_CONSOLIDATION_FEE_RATE {
        return Err(RpcError::BadRequest(format!(
            "max_fee_rate must be between 1 and {MAX_CONSOLIDATION_FEE_RATE}"
        )));
    }
    Ok(())
}

fn consolidation_policy_path(wallet_path: &Path) -> PathBuf {
    wallet_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("consolidation-policy.json")
}

/// Load the local consolidation policy sidecar. Missing, corrupt, or invalid
/// files fall back to the safe disabled default.
pub fn load_consolidation_policy(wallet_path: Option<&Path>) -> ConsolidationPolicy {
    let Some(wallet_path) = wallet_path else {
        return ConsolidationPolicy::default();
    };
    let path = consolidation_policy_path(wallet_path);
    let Ok(bytes) = std::fs::read(&path) else {
        return ConsolidationPolicy::default();
    };
    match serde_json::from_slice::<ConsolidationPolicy>(&bytes) {
        Ok(policy) if validate_consolidation_policy(&policy).is_ok() => policy,
        Ok(_) | Err(_) => {
            tracing::warn!(
                path = %path.display(),
                "Ignoring corrupt consolidation policy sidecar; using disabled defaults"
            );
            ConsolidationPolicy::default()
        }
    }
}

/// Persist the local consolidation policy sidecar (0600, atomic rename).
pub fn save_consolidation_policy(
    wallet_path: &Path,
    policy: &ConsolidationPolicy,
) -> RpcResult<()> {
    validate_consolidation_policy(policy)?;
    let path = consolidation_policy_path(wallet_path);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| {
            RpcError::Internal(format!("Could not create policy directory: {error}"))
        })?;
    }
    let bytes = serde_json::to_vec_pretty(policy)
        .map_err(|error| RpcError::Internal(format!("Could not serialize policy: {error}")))?;
    let tmp = vtorrent_wallet::atomic_file::temp_path(&path, "json.tmp");
    let write_result = (|| -> std::io::Result<()> {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&tmp)?;
        use std::io::Write as _;
        file.write_all(&bytes)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&tmp, &path)?;
        Ok(())
    })();
    if let Err(error) = write_result {
        let _ = std::fs::remove_file(&tmp);
        return Err(RpcError::Internal(format!(
            "Could not write consolidation policy: {error}"
        )));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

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

#[derive(Default, Deserialize)]
pub struct ConsolidateQuoteRequest {
    #[serde(default)]
    pub fresh_address: bool,
    #[serde(default)]
    pub passphrase: Option<zeroize::Zeroizing<String>>,
    #[serde(default)]
    pub otp_code: Option<String>,
}

impl std::fmt::Debug for ConsolidateQuoteRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConsolidateQuoteRequest")
            .field("fresh_address", &self.fresh_address)
            .field(
                "passphrase",
                &self.passphrase.as_ref().map(|_| "[REDACTED]"),
            )
            .field("otp_code", &self.otp_code.as_ref().map(|_| "[REDACTED]"))
            .finish()
    }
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

/// Read a still-valid quote without consuming it so confirm can recompute the
/// fresh quote against the originally quoted destination.
pub fn pending_consolidation_quote(
    store: &ConsolidationQuoteStore,
    quote_id: &str,
    now: u64,
) -> RpcResult<ConsolidationQuote> {
    let quotes = store
        .lock()
        .map_err(|_| RpcError::Internal("consolidation quote store is poisoned".into()))?;
    let quote = quotes.get(quote_id).cloned().ok_or_else(|| {
        RpcError::BadRequest("consolidation quote expired or not found; preview again".into())
    })?;
    if quote.expires_at <= now {
        return Err(RpcError::BadRequest(
            "consolidation quote expired; preview again".into(),
        ));
    }
    Ok(quote)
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

struct RpcDustData {
    utxos: Vec<vtorrent_node::chain::Utxo>,
    fee_rate: u64,
    min_stake_amount: u64,
}

async fn rpc_dust_data(state: &AppState) -> RpcResult<RpcDustData> {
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
    Ok(RpcDustData {
        utxos,
        fee_rate,
        min_stake_amount,
    })
}

/// POST /api/v1/wallet/consolidation/quote
pub async fn quote_consolidation(
    State(state): State<Arc<AppState>>,
    Json(req): Json<ConsolidateQuoteRequest>,
) -> RpcResult<Json<ConsolidationQuote>> {
    if !state.is_wallet_unlocked().await {
        return Err(RpcError::WalletLocked);
    }
    let fresh_passphrase = if req.fresh_address {
        Some(req.passphrase.as_ref().ok_or_else(|| {
            RpcError::BadRequest(
                "passphrase is required to generate a fresh consolidation address".into(),
            )
        })?)
    } else {
        None
    };
    let data = rpc_dust_data(&state).await?;
    let destination = if let Some(passphrase) = fresh_passphrase {
        crate::handlers::wallet::generate_fresh_consolidation_address(
            &state,
            passphrase.as_str(),
            req.otp_code.as_deref(),
            |wallet_data| {
                let destination =
                    crate::handlers::derive_hot_wallet_v_address(wallet_data.wif.as_str())?;
                quote_dust_consolidation(
                    &data.utxos,
                    &destination,
                    data.fee_rate,
                    data.min_stake_amount,
                )?;
                Ok(())
            },
        )
        .await?
    } else {
        state
            .wallet_change_address
            .read()
            .await
            .clone()
            .ok_or(RpcError::WalletLocked)?
    };
    let quote = quote_dust_consolidation(
        &data.utxos,
        &destination,
        data.fee_rate,
        data.min_stake_amount,
    )?;
    let now = vtorrent_core::time::now_secs();
    Ok(Json(record_consolidation_quote(
        &state.consolidation_quotes,
        quote,
        now,
    )?))
}

/// GET /api/v1/wallet/consolidation/policy
pub async fn get_consolidation_policy(
    State(state): State<Arc<AppState>>,
) -> RpcResult<Json<ConsolidationPolicy>> {
    Ok(Json(load_consolidation_policy(
        state.wallet_path.as_deref(),
    )))
}

/// POST /api/v1/wallet/consolidation/policy
pub async fn set_consolidation_policy(
    State(state): State<Arc<AppState>>,
    Json(policy): Json<ConsolidationPolicy>,
) -> RpcResult<Json<ConsolidationPolicy>> {
    let wallet_path = state
        .wallet_path
        .as_deref()
        .ok_or_else(|| RpcError::BadRequest("wallet persistence is not configured".into()))?;
    save_consolidation_policy(wallet_path, &policy)?;
    Ok(Json(policy))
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
    let now = vtorrent_core::time::now_secs();
    let pending =
        pending_consolidation_quote(&state.consolidation_quotes, req.quote_id.trim(), now)?;
    let destination = pending.destination;
    let data = rpc_dust_data(&state).await?;
    let fresh_quote = quote_dust_consolidation(
        &data.utxos,
        &destination,
        data.fee_rate,
        data.min_stake_amount,
    )?;
    validate_consolidation_quote(
        &state.consolidation_quotes,
        req.quote_id.trim(),
        &fresh_quote,
        now,
    )?;
    let mut wif_refs: Vec<&str> = vec![wif.as_str()];
    wif_refs.extend(extra_keys.iter().map(|key| key.wif.as_str()));
    let mut pq_keys: Vec<vtorrent_pq::PqKeypair> = primary_pq_key.into_iter().collect();
    pq_keys.extend(extra_keys.iter().map(|key| key.pq_key.clone()));
    let (tx, quote) = build_dust_consolidation(
        &data.utxos,
        &destination,
        data.fee_rate,
        data.min_stake_amount,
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

    #[test]
    fn consolidation_policy_sidecar_defaults_validates_and_recovers() {
        let dir = tempfile::tempdir().unwrap();
        let wallet_path = dir.path().join("wallet.json");
        let default = load_consolidation_policy(Some(&wallet_path));
        assert_eq!(default, ConsolidationPolicy::default());
        assert!(!default.enabled);
        assert_eq!(default.min_dust_utxos, 2);
        assert_eq!(default.max_fee_rate, 10);
        assert!(default.fresh_address);

        let policy = ConsolidationPolicy {
            enabled: true,
            min_dust_utxos: 3,
            max_fee_rate: 5,
            fresh_address: false,
        };
        save_consolidation_policy(&wallet_path, &policy).unwrap();
        assert_eq!(load_consolidation_policy(Some(&wallet_path)), policy);
        assert!(save_consolidation_policy(
            &wallet_path,
            &ConsolidationPolicy {
                min_dust_utxos: 0,
                ..policy.clone()
            }
        )
        .is_err());
        assert!(save_consolidation_policy(
            &wallet_path,
            &ConsolidationPolicy {
                max_fee_rate: 0,
                ..policy
            }
        )
        .is_err());

        let sidecar = consolidation_policy_path(&wallet_path);
        std::fs::write(&sidecar, b"{not json").unwrap();
        assert_eq!(
            load_consolidation_policy(Some(&wallet_path)),
            ConsolidationPolicy::default()
        );
    }

    #[tokio::test]
    async fn fresh_address_consolidation_quote_and_confirm_use_new_owned_key() {
        use crate::handlers::wallet::{import_wallet, unlock_with_passphrase};
        use crate::models::ImportWalletRequest;

        let dir = tempfile::tempdir().unwrap();
        let mut app_state = AppState::new();
        app_state.wallet_path = Some(dir.path().join("wallet.json"));
        let state = Arc::new(app_state);
        *state.chain.lock().await = vtorrent_node::chain::Chain::new_regtest().unwrap();
        let pass = "consolidation-passphrase";
        let wif = vtorrent_core::keys::PrivateKey::from_bytes([21u8; 32], true)
            .unwrap()
            .to_wif(198);
        let imported = import_wallet(
            State(state.clone()),
            Json(ImportWalletRequest {
                wif: zeroize::Zeroizing::new(wif),
                passphrase: zeroize::Zeroizing::new(pass.to_string()),
                otp_secret: None,
                overwrite: false,
                current_passphrase: zeroize::Zeroizing::new(String::new()),
                current_otp_code: None,
            }),
        )
        .await
        .unwrap()
        .0;
        unlock_with_passphrase(&state, pass, None, 60)
            .await
            .unwrap();
        {
            let mut chain = state.chain.lock().await;
            chain
                .mint_to_address(&imported.address, 60_000_000)
                .unwrap();
            chain
                .mint_to_address(&imported.address, 60_000_000)
                .unwrap();
        }
        let quote = quote_consolidation(
            State(state.clone()),
            Json(ConsolidateQuoteRequest {
                fresh_address: true,
                passphrase: Some(zeroize::Zeroizing::new(pass.to_string())),
                otp_code: None,
            }),
        )
        .await
        .unwrap()
        .0;
        assert_ne!(quote.destination, imported.address);
        assert!(quote.meets_minimum);
        assert_eq!(state.wallet_extra_keys.read().await.len(), 1);
        assert_eq!(
            state.wallet_extra_keys.read().await[0].address,
            quote.destination
        );

        let result = consolidate_dust(
            State(state.clone()),
            Json(ConsolidateDustRequest {
                quote_id: quote.quote_id.clone(),
                passphrase: zeroize::Zeroizing::new(pass.to_string()),
                otp_code: None,
                confirm: true,
            }),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(result.destination, quote.destination);
        let txid: [u8; 32] = hex::decode(&result.txid).unwrap().try_into().unwrap();
        let tx = state
            .mempool
            .lock()
            .await
            .get_transaction(&txid)
            .unwrap()
            .clone();
        assert_eq!(
            tx.outputs[0].script_pubkey,
            vtorrent_wallet::tx_builder::output_script_for_address(&quote.destination).unwrap()
        );
        let encrypted = state.wallet_encrypted.read().await.clone().unwrap();
        let plaintext = vtorrent_wallet::encryption::decrypt_wallet(&encrypted, pass).unwrap();
        let stored: crate::handlers::HotWalletData = serde_json::from_slice(&plaintext).unwrap();
        assert_eq!(stored.version, 5);
        assert_eq!(stored.extra_keys.len(), 1);
        assert_eq!(stored.extra_keys[0].label.as_deref(), Some("Consolidation"));

        let policy = ConsolidationPolicy {
            enabled: true,
            min_dust_utxos: 4,
            max_fee_rate: 3,
            fresh_address: true,
        };
        let saved = set_consolidation_policy(State(state.clone()), Json(policy.clone()))
            .await
            .unwrap()
            .0;
        assert_eq!(saved, policy);
        assert_eq!(
            get_consolidation_policy(State(state)).await.unwrap().0,
            policy
        );
    }

    async fn unlocked_wallet_state(
        seed: u8,
        pass: &str,
        dust_count: usize,
        otp_secret: Option<&str>,
    ) -> (Arc<AppState>, String, tempfile::TempDir) {
        use crate::handlers::wallet::{import_wallet, unlock_with_passphrase};
        use crate::models::ImportWalletRequest;

        let dir = tempfile::tempdir().unwrap();
        let mut app_state = AppState::new();
        app_state.wallet_path = Some(dir.path().join("wallet.json"));
        let state = Arc::new(app_state);
        *state.chain.lock().await = vtorrent_node::chain::Chain::new_regtest().unwrap();
        let wif = vtorrent_core::keys::PrivateKey::from_bytes([seed; 32], true)
            .unwrap()
            .to_wif(198);
        let imported = import_wallet(
            State(state.clone()),
            Json(ImportWalletRequest {
                wif: zeroize::Zeroizing::new(wif),
                passphrase: zeroize::Zeroizing::new(pass.to_string()),
                otp_secret: otp_secret.map(|secret| zeroize::Zeroizing::new(secret.to_string())),
                overwrite: false,
                current_passphrase: zeroize::Zeroizing::new(String::new()),
                current_otp_code: None,
            }),
        )
        .await
        .unwrap()
        .0;
        if let Some(secret_text) = otp_secret {
            let secret = vtorrent_wallet::otp::TotpSecret::from_base32(secret_text).unwrap();
            let code = secret.current_code().unwrap();
            unlock_with_passphrase(&state, pass, Some(&code), 60)
                .await
                .unwrap();
        } else {
            unlock_with_passphrase(&state, pass, None, 60)
                .await
                .unwrap();
        }
        if dust_count > 0 {
            let mut chain = state.chain.lock().await;
            for _ in 0..dust_count {
                chain
                    .mint_to_address(&imported.address, 60_000_000)
                    .unwrap();
            }
        }
        (state, imported.address, dir)
    }

    async fn assert_no_persisted_extra_key(state: &AppState, pass: &str) {
        assert!(state.wallet_extra_keys.read().await.is_empty());
        let encrypted = state.wallet_encrypted.read().await.clone().unwrap();
        let plaintext = vtorrent_wallet::encryption::decrypt_wallet(&encrypted, pass).unwrap();
        let stored: crate::handlers::HotWalletData = serde_json::from_slice(&plaintext).unwrap();
        assert!(stored.extra_keys.is_empty());
    }

    #[tokio::test]
    async fn failed_fresh_consolidation_quote_does_not_persist_extra_key() {
        let pass = "consolidation-passphrase";
        let (state, _address, _dir) = unlocked_wallet_state(22, pass, 0, None).await;
        let error = quote_consolidation(
            State(state.clone()),
            Json(ConsolidateQuoteRequest {
                fresh_address: true,
                passphrase: Some(zeroize::Zeroizing::new(pass.to_string())),
                otp_code: None,
            }),
        )
        .await
        .unwrap_err();
        assert!(matches!(error, RpcError::BadRequest(_)), "got: {error}");
        assert!(error.to_string().contains("no spendable dust UTXOs"));
        assert_no_persisted_extra_key(&state, pass).await;
    }

    #[tokio::test]
    async fn fresh_consolidation_quote_rejects_bad_auth_without_extra_key() {
        let pass = "consolidation-passphrase";
        let (state, _address, _dir) = unlocked_wallet_state(23, pass, 2, None).await;

        let missing = quote_consolidation(
            State(state.clone()),
            Json(ConsolidateQuoteRequest {
                fresh_address: true,
                passphrase: None,
                otp_code: None,
            }),
        )
        .await
        .unwrap_err();
        assert!(matches!(missing, RpcError::BadRequest(_)), "got: {missing}");
        assert_no_persisted_extra_key(&state, pass).await;

        let wrong = quote_consolidation(
            State(state.clone()),
            Json(ConsolidateQuoteRequest {
                fresh_address: true,
                passphrase: Some(zeroize::Zeroizing::new("wrong-passphrase".into())),
                otp_code: None,
            }),
        )
        .await
        .unwrap_err();
        assert!(matches!(wrong, RpcError::Unauthorized(_)), "got: {wrong}");
        assert_no_persisted_extra_key(&state, pass).await;
    }

    #[tokio::test]
    async fn fresh_consolidation_quote_requires_totp_without_extra_key() {
        let pass = "consolidation-passphrase";
        let secret = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";
        let (state, _address, _dir) = unlocked_wallet_state(24, pass, 2, Some(secret)).await;

        let missing = quote_consolidation(
            State(state.clone()),
            Json(ConsolidateQuoteRequest {
                fresh_address: true,
                passphrase: Some(zeroize::Zeroizing::new(pass.to_string())),
                otp_code: None,
            }),
        )
        .await
        .unwrap_err();
        assert!(
            matches!(missing, RpcError::Unauthorized(_)),
            "got: {missing}"
        );
        assert!(missing.to_string().contains("TOTP code required"));
        assert_no_persisted_extra_key(&state, pass).await;
    }

    #[test]
    fn consolidate_quote_request_debug_redacts_credentials() {
        let request = ConsolidateQuoteRequest {
            fresh_address: true,
            passphrase: Some(zeroize::Zeroizing::new(
                "super-secret-passphrase".to_string(),
            )),
            otp_code: Some("123456".to_string()),
        };
        let rendered = format!("{request:?}");
        assert!(!rendered.contains("super-secret-passphrase"));
        assert!(!rendered.contains("123456"));
        assert!(rendered.contains("REDACTED"));
    }

    #[test]
    fn consolidation_policy_sidecar_is_owner_only_and_cleans_temp_files() {
        let dir = tempfile::tempdir().unwrap();
        let wallet_path = dir.path().join("wallet.json");
        let policy = ConsolidationPolicy {
            enabled: true,
            min_dust_utxos: 3,
            max_fee_rate: 5,
            fresh_address: false,
        };
        save_consolidation_policy(&wallet_path, &policy).unwrap();
        let sidecar = consolidation_policy_path(&wallet_path);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&sidecar).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        let entries: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(entries.len(), 1, "no temp files remain: {entries:?}");

        save_consolidation_policy(&wallet_path, &policy).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&sidecar).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }

        std::fs::remove_file(&sidecar).unwrap();
        std::fs::create_dir(&sidecar).unwrap();
        let error = save_consolidation_policy(&wallet_path, &policy).unwrap_err();
        assert!(matches!(error, RpcError::Internal(_)), "got: {error}");
        let entries: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(
            entries,
            vec![std::ffi::OsString::from("consolidation-policy.json")]
        );
    }
}
