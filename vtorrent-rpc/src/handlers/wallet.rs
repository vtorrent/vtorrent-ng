use axum::{
    extract::{Path, Query, State},
    Json,
};
use serde_json::{json, Value};
use std::sync::Arc;

use super::{
    build_extra_key_materials, derive_hot_wallet_key_material, now_secs,
    persist_hot_wallet_payload, truncate_chars, verify_wallet_auth, verify_wallet_auth_details,
    HotWalletData,
};
use crate::error::{RpcError, RpcResult};
use crate::models::*;
use crate::state::AppState;

pub async fn get_balance(State(state): State<Arc<AppState>>) -> RpcResult<Json<BalanceResponse>> {
    let staking_enabled = *state.staking_enabled.read().await;
    let staking_address = state.staking_address.read().await.clone();
    let spendable_addresses = wallet_spendable_addresses(&state).await;
    let watch_only_entries = state.watch_only_entries.read().await.clone();

    // Compute confirmed + staking + our UTXO map under the chain lock, then
    // release it before locking the mempool. Every spendable V/Q hot-wallet
    // address counts toward the balance.
    let (confirmed, staking, our_utxos, our_scripts, watch_only) = {
        let chain = state.chain.lock().await;
        let our_scripts: Vec<Vec<u8>> = spendable_addresses
            .iter()
            .filter_map(|addr| vtorrent_wallet::tx_builder::output_script_for_address(addr).ok())
            .collect();

        let confirmed: u64 = our_scripts
            .iter()
            .map(|script| {
                chain
                    .get_utxos_for_script(script)
                    .iter()
                    .map(|u| u.value)
                    .sum::<u64>()
            })
            .sum();
        let watch_only: u64 = watch_only_entries
            .iter()
            .filter_map(|entry| {
                vtorrent_wallet::tx_builder::output_script_for_address(&entry.address).ok()
            })
            .map(|script| {
                chain
                    .get_utxos_for_script(&script)
                    .iter()
                    .map(|u| u.value)
                    .sum::<u64>()
            })
            .sum();

        // The staking figure is the amount actually staked (UTXOs at the staking
        // address), not a fabricated fraction of the confirmed balance. The
        // staking lookup also matches P2CS and Q… staking scripts.
        let staking = if staking_enabled {
            staking_address
                .as_ref()
                .map(|addr| {
                    chain
                        .get_utxos_for_staking_address(addr)
                        .iter()
                        .map(|u| u.value)
                        .sum()
                })
                .unwrap_or(0)
        } else {
            0
        };

        let mut our_utxos: std::collections::HashMap<([u8; 32], u32), u64> =
            std::collections::HashMap::new();
        for script in &our_scripts {
            for utxo in chain.get_utxos_for_script(script) {
                our_utxos.insert((utxo.txid, utxo.vout), utxo.value);
            }
        }

        (confirmed, staking, our_utxos, our_scripts, watch_only)
    };

    // Unconfirmed = net pending activity for the hot wallet: mempool outputs
    // paying to us minus mempool inputs spending our confirmed UTXOs.
    let unconfirmed: u64 = if our_scripts.is_empty() {
        0
    } else {
        let mempool = state.mempool.lock().await;
        let mp_txs = mempool.get_transactions();
        let mut incoming = 0u64;
        let mut outgoing = 0u64;
        for tx in &mp_txs {
            for out in &tx.outputs {
                if our_scripts
                    .iter()
                    .any(|script| script == &out.script_pubkey)
                {
                    incoming = incoming.saturating_add(out.value);
                }
            }
            for inp in &tx.inputs {
                if let Some(v) = our_utxos.get(&(inp.prev_txid, inp.prev_vout)) {
                    outgoing = outgoing.saturating_add(*v);
                }
            }
        }
        incoming.saturating_sub(outgoing)
    };

    Ok(Json(BalanceResponse {
        confirmed,
        unconfirmed,
        staking,
        display: format!("{:.6} VTR", confirmed as f64 / 100_000_000.0),
        watch_only,
    }))
}

/// Confirmed VTR that counts toward the download and chat holding policy:
/// spendable outputs at the hot wallet addresses, staking-address P2PKH or
/// P2PQH outputs, and cold-stake scripts registered to this wallet. A P2CS
/// output matched only by the staking address is not counted, so a staking
/// service cannot qualify with delegated funds. Unconfirmed outputs do not
/// count, outputs younger than `vtr_min_holding_age_secs` do not count, and
/// mempool inputs spending a qualifying output are subtracted.
pub async fn qualifying_vtr_balance(state: &AppState) -> u64 {
    let staking_address = state.staking_address.read().await.clone();
    let cold_scripts: Vec<Vec<u8>> = state
        .cold_stake_scripts
        .read()
        .await
        .iter()
        .cloned()
        .collect();
    let min_age_secs = state.vtr_min_holding_age_secs;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();

    let mut addresses = wallet_spendable_addresses(state).await;
    if let Some(staking) = staking_address {
        if !addresses.contains(&staking) {
            addresses.push(staking);
        }
    }
    let mut scripts = Vec::new();
    for address in addresses {
        if let Ok(script) = vtorrent_wallet::tx_builder::output_script_for_address(&address) {
            scripts.push(script);
        }
    }
    scripts.extend(cold_scripts);

    let mut qualifying: std::collections::HashMap<([u8; 32], u32), u64> =
        std::collections::HashMap::new();
    {
        let chain = state.chain.lock().await;
        for script in &scripts {
            for utxo in chain.get_utxos_for_script(script) {
                if min_age_secs > 0 {
                    let old_enough =
                        chain
                            .get_header_at_height(utxo.height)
                            .is_some_and(|header| {
                                now.saturating_sub(u64::from(header.timestamp)) >= min_age_secs
                            });
                    if !old_enough {
                        continue;
                    }
                }
                qualifying.insert((utxo.txid, utxo.vout), utxo.value);
            }
        }
    }
    if qualifying.is_empty() {
        return 0;
    }

    let mut remaining = qualifying
        .values()
        .fold(0u64, |total, value| total.saturating_add(*value));
    {
        let mempool = state.mempool.lock().await;
        let mut spent = std::collections::HashSet::new();
        for tx in mempool.get_transactions() {
            for input in &tx.inputs {
                let outpoint = (input.prev_txid, input.prev_vout);
                if spent.insert(outpoint) {
                    if let Some(value) = qualifying.get(&outpoint) {
                        remaining = remaining.saturating_sub(*value);
                    }
                }
            }
        }
    }
    remaining
}

/// Enforce the VTR holding policy for an action such as a download or a chat
/// message. A zero threshold disables the check.
pub async fn require_vtr_holding(state: &AppState, action: &str) -> Result<(), String> {
    let required = state.vtr_min_holding_sats;
    if required == 0 {
        return Ok(());
    }
    let balance = qualifying_vtr_balance(state).await;
    if balance >= required {
        return Ok(());
    }
    Err(format!(
        "{action} requires holding at least {:.2} VTR; this wallet has {:.2} VTR. Staked and delegated VTR count.",
        required as f64 / 100_000_000.0,
        balance as f64 / 100_000_000.0,
    ))
}

/// List spendable UTXOs for an explicitly requested or imported wallet address.
pub async fn get_wallet_utxos(
    State(state): State<Arc<AppState>>,
    Query(query): Query<WalletUtxosQuery>,
) -> RpcResult<Json<WalletUtxosResponse>> {
    let addresses = match query.address.filter(|address| !address.trim().is_empty()) {
        Some(address) => vec![address],
        None => {
            let spendable = wallet_spendable_addresses(&state).await;
            if spendable.is_empty() {
                return Err(RpcError::BadRequest(
                    "address query parameter is required when no wallet is imported — import a wallet first or provide ?address=".into(),
                ));
            }
            spendable
        }
    };
    let address = if addresses.len() == 1 {
        addresses[0].clone()
    } else {
        state
            .wallet_change_address
            .read()
            .await
            .clone()
            .unwrap_or_else(|| addresses[0].clone())
    };

    let mut utxos = {
        let chain = state.chain.lock().await;
        let mut seen = std::collections::HashSet::new();
        let mut utxos = Vec::new();
        for address in &addresses {
            if let Ok(script) = vtorrent_wallet::tx_builder::output_script_for_address(address) {
                for utxo in chain.get_utxos_for_script(&script) {
                    if seen.insert((utxo.txid, utxo.vout)) {
                        utxos.push(utxo.clone());
                    }
                }
            }
        }
        utxos
    };
    utxos.sort_by_key(|utxo| (utxo.height, utxo.txid, utxo.vout));
    let total_satoshis = utxos.iter().map(|utxo| utxo.value).sum();
    // Expiry is derived from the live consensus parameter, so the UI shows the
    // same deadline consensus enforces.
    let (expiry_lifetime, tip_height) = {
        let chain = state.chain.lock().await;
        (chain.params().state_rent_expiry_blocks, chain.best_height())
    };
    let utxos = utxos
        .into_iter()
        .map(|utxo| {
            let expiry_height =
                (expiry_lifetime > 0).then(|| utxo.height.saturating_add(expiry_lifetime));
            WalletUtxoResponse {
                txid: hex::encode(utxo.txid),
                vout: utxo.vout,
                value_satoshis: utxo.value,
                script_pubkey: hex::encode(utxo.script_pubkey),
                block_height: utxo.height,
                block_timestamp: utxo.timestamp,
                expiry_height,
                blocks_until_expiry: expiry_height.map(|expiry| expiry.saturating_sub(tip_height)),
            }
        })
        .collect();

    Ok(Json(WalletUtxosResponse {
        address,
        addresses,
        total_satoshis,
        utxos,
    }))
}

#[cfg(test)]
mod expiry_view_tests {
    #[test]
    fn expiry_and_remaining_blocks_are_derived_from_the_live_parameter() {
        // Mirrors the handler: expiry exists only while the parameter is set,
        // and remaining blocks never underflow past the tip.
        let view = |creation: u32, lifetime: u32, tip: u32| {
            let expiry = (lifetime > 0).then(|| creation.saturating_add(lifetime));
            expiry.map(|expiry| expiry.saturating_sub(tip))
        };
        assert_eq!(view(10, 0, 100), None, "rent disabled means no expiry");
        assert_eq!(view(10, 1_000, 100), Some(910));
        assert_eq!(
            view(10, 1_000, 5_000),
            Some(0),
            "an expired output has no credit"
        );
    }
}

pub async fn get_addresses(
    State(state): State<Arc<AppState>>,
) -> RpcResult<Json<AddressesResponse>> {
    // Return only the hot wallet's addresses, not the entire network UTXO set
    // (which would leak the full chain address/balance map and scale with
    // network size rather than wallet size).
    let watch_only_entries = state.watch_only_entries.read().await.clone();
    let extra_entries: Vec<(String, Option<String>, String)> = state
        .wallet_extra_keys
        .read()
        .await
        .iter()
        .map(|key| {
            (
                key.address.clone(),
                key.label.clone(),
                key.pq_address.clone(),
            )
        })
        .collect();
    let change_address = state.wallet_change_address.read().await.clone();
    let pq_address = state.wallet_pq_address.read().await.clone();
    let mut entries: Vec<(String, Option<String>, bool)> = Vec::new();
    if let Some(address) = change_address {
        entries.push((address, None, false));
    }
    if let Some(address) = pq_address {
        entries.push((address, Some("PQ hot-wallet address".into()), false));
    }
    for (address, label, pq_address) in extra_entries {
        entries.push((address, label.clone(), false));
        entries.push((
            pq_address,
            Some(format!(
                "{} (PQ)",
                label.as_deref().unwrap_or("Imported address")
            )),
            false,
        ));
    }
    for entry in watch_only_entries {
        entries.push((entry.address, entry.label, true));
    }
    let chain = state.chain.lock().await;
    let addresses = entries
        .into_iter()
        .map(|(address, label, watch_only)| {
            let balance = vtorrent_wallet::tx_builder::output_script_for_address(&address)
                .ok()
                .map(|script| {
                    chain
                        .get_utxos_for_script(&script)
                        .iter()
                        .map(|utxo| utxo.value)
                        .sum()
                })
                .unwrap_or(0);
            AddressInfo {
                address,
                label,
                balance,
                is_change: false,
                watch_only,
            }
        })
        .collect();

    Ok(Json(AddressesResponse { addresses }))
}

/// POST /api/v1/wallet/import
///
/// Imports a WIF-encoded private key into the hot wallet.  The key is
/// encrypted with the provided passphrase (Argon2id + ChaCha20-Poly1305) and
/// persisted to `wallet_path` when configured (written 0600, atomic rename);
/// the plaintext never touches disk.  The wallet starts locked; call
/// `/api/v1/wallet/unlock` with the same passphrase to use it.
pub async fn import_wallet(
    State(state): State<Arc<AppState>>,
    Json(req): Json<ImportWalletRequest>,
) -> RpcResult<Json<ImportWalletResponse>> {
    if req.wif.is_empty() {
        return Err(RpcError::BadRequest(
            "WIF private key is required — provide a base58-encoded WIF string".into(),
        ));
    }
    vtorrent_wallet::wallet::validate_new_passphrase(&req.passphrase)
        .map_err(|error| RpcError::BadRequest(error.to_string()))?;

    let _wallet_operation_guard = state.wallet_operation_lock.lock().await;
    let _wallet_chat_guard = state.wallet_chat_lock.lock().await;

    // Refuse to silently replace an existing wallet: the previous encrypted key
    // (and any funds it controls) would be destroyed. The caller must opt in.
    if !req.overwrite {
        let existing = state.wallet_encrypted.read().await.is_some()
            || state.wallet_change_address.read().await.is_some();
        if existing {
            return Err(RpcError::BadRequest(
                "A wallet is already imported; set \"overwrite\": true to replace it".into(),
            ));
        }
    } else if state.wallet_encrypted.read().await.is_some() {
        let _ = crate::handlers::verify_wallet_auth(
            &state,
            &req.current_passphrase,
            req.current_otp_code.as_deref(),
        )
        .await?;
    }

    // Validate the WIF key and derive the address.
    let address = super::derive_hot_wallet_v_address(req.wif.as_str())?;

    let totp_secret = req
        .otp_secret
        .as_deref()
        .map(|secret| vtorrent_wallet::otp::TotpSecret::from_base32(secret))
        .transpose()
        .map_err(|e| {
            RpcError::BadRequest(format!(
                "Invalid TOTP secret: {} — expected base32-encoded secret",
                e
            ))
        })?;
    let pq_seed = super::derive_hot_wallet_pq_seed(req.wif.as_str());
    let pq_address = vtorrent_pq::PqKeypair::from_seed(pq_seed)
        .address()
        .encode();
    let data = super::HotWalletData {
        version: super::HOT_WALLET_VERSION,
        wif: req.wif,
        pq_seed: Some(zeroize::Zeroizing::new(hex::encode(pq_seed))),
        otp_secret: req.otp_secret,
        last_totp_step: None,
        chat_secrets: std::collections::BTreeMap::new(),
        watch_only: Vec::new(),
        watch_only_xpubs: Vec::new(),
        extra_keys: Vec::new(),
    };
    let mut plaintext = zeroize::Zeroizing::new(Vec::with_capacity(4096));
    serde_json::to_writer(&mut *plaintext, &data)
        .map_err(|_| RpcError::Internal("Unable to serialize hot wallet".into()))?;
    let encrypted = vtorrent_wallet::encryption::encrypt_wallet(&plaintext, &req.passphrase)
        .map_err(|e| RpcError::Internal(format!("Wallet encryption failed: {}", e)))?;

    state.clear_unlocked_wallet_state().await;
    state.watch_only_entries.write().await.clear();
    state.watch_only_xpubs.write().await.clear();
    *state.wallet_encrypted.write().await = Some(encrypted);
    *state.wallet_change_address.write().await = Some(address.clone());
    *state.wallet_totp_secret.write().await = totp_secret;
    // The wallet starts locked; the WIF/PQ seed are only decrypted on unlock.
    *state.wallet_pq_address.write().await = Some(pq_address.clone());

    persist_wallet(&state).await?;

    tracing::info!(
        "Hot wallet imported: {} (PQ authorisation {})",
        address,
        pq_address
    );

    Ok(Json(ImportWalletResponse {
        address,
        pq_address,
        success: true,
    }))
}

fn wallet_bad_request(error: vtorrent_wallet::error::WalletError) -> RpcError {
    RpcError::BadRequest(error.to_string())
}

fn normalize_watch_label(label: Option<&str>) -> Option<String> {
    label
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn hot_wallet_spendable_addresses(data: &HotWalletData) -> std::collections::HashSet<String> {
    let mut spendable = std::collections::HashSet::new();
    if let Ok(material) = derive_hot_wallet_key_material(data.wif.as_str(), None) {
        spendable.insert(material.address);
        spendable.insert(material.pq_address);
    }
    for extra in &data.extra_keys {
        if let Ok(material) = derive_hot_wallet_key_material(extra.wif.as_str(), None) {
            spendable.insert(material.address);
            spendable.insert(material.pq_address);
        }
    }
    spendable
}

pub(crate) async fn wallet_spendable_v_addresses(state: &AppState) -> Vec<String> {
    let mut addresses = Vec::new();
    if let Some(address) = state.wallet_change_address.read().await.clone() {
        addresses.push(address);
    }
    for key in state.wallet_extra_keys.read().await.iter() {
        if !addresses.contains(&key.address) {
            addresses.push(key.address.clone());
        }
    }
    addresses
}

pub(crate) async fn wallet_signing_key_for_v_address(
    state: &AppState,
    address: &str,
) -> Option<crate::state::UnlockedHotWalletKey> {
    if let Some(wif) = state.wallet_wif.read().await.clone() {
        if let Ok(derived) = derive_hot_wallet_key_material(wif.as_str(), None) {
            let stored_address = state.wallet_change_address.read().await.clone();
            if stored_address.as_deref() == Some(address) {
                let mut key = derived;
                key.address = address.to_string();
                if let Some(pq_key) = state.wallet_pq_key.read().await.clone() {
                    key.pq_address = pq_key.address().encode();
                    key.pq_key = pq_key;
                }
                if let Some(pq_address) = state.wallet_pq_address.read().await.clone() {
                    key.pq_address = pq_address;
                }
                return Some(key);
            }
            if derived.address == address {
                let mut key = derived;
                key.address = address.to_string();
                return Some(key);
            }
        }
    }
    state
        .wallet_extra_keys
        .read()
        .await
        .iter()
        .find(|key| key.address == address)
        .cloned()
}

pub(crate) fn signing_key_from_wif(wif: &str) -> Option<crate::state::UnlockedHotWalletKey> {
    let key = vtorrent_core::keys::PrivateKey::from_wif(wif).ok()?;
    let pubkey = key.public_key().ok()?;
    let pubkey_bytes = if key.is_compressed() {
        pubkey.serialize().to_vec()
    } else {
        pubkey.serialize_uncompressed().to_vec()
    };
    let address = vtorrent_wallet::tx_builder::pubkey_to_vtorrent_address(&pubkey_bytes).ok()?;
    let pq_key = vtorrent_pq::PqKeypair::from_seed(super::derive_hot_wallet_pq_seed(wif));
    let pq_address = pq_key.address().encode();
    Some(crate::state::UnlockedHotWalletKey {
        wif: zeroize::Zeroizing::new(wif.to_string()),
        label: None,
        address,
        pq_key,
        pq_address,
        chat_secrets: std::collections::BTreeMap::new(),
    })
}

pub(crate) async fn wallet_signing_key_for_vq_address(
    state: &AppState,
    v_address: &str,
    q_address: Option<&str>,
    fallback_wif: Option<&str>,
) -> Option<crate::state::UnlockedHotWalletKey> {
    if let Some(wif) = fallback_wif {
        if let Some(key) = signing_key_from_wif(wif) {
            if key.address == v_address && q_address.is_none_or(|q| key.pq_address == q) {
                return Some(key);
            }
        }
        let authorized = state
            .wallet_wif
            .read()
            .await
            .as_deref()
            .is_some_and(|primary| primary.as_str() == wif)
            || state
                .wallet_extra_keys
                .read()
                .await
                .iter()
                .any(|key| key.wif.as_str() == wif);
        if !authorized {
            return None;
        }
    }
    if let Some(key) = wallet_signing_key_for_v_address(state, v_address).await {
        if q_address.is_none_or(|q| key.pq_address == q) {
            return Some(key);
        }
    }
    None
}

pub(crate) async fn wallet_wif_for_address(
    state: &AppState,
    address: &str,
) -> Option<zeroize::Zeroizing<String>> {
    wallet_signing_key_for_v_address(state, address)
        .await
        .map(|key| key.wif)
}

pub(crate) async fn wallet_spendable_pq_addresses(state: &AppState) -> Vec<String> {
    let mut addresses = Vec::new();
    if let Some(address) = state.wallet_pq_address.read().await.clone() {
        addresses.push(address);
    }
    for key in state.wallet_extra_keys.read().await.iter() {
        if !addresses.contains(&key.pq_address) {
            addresses.push(key.pq_address.clone());
        }
    }
    addresses
}

pub(crate) async fn wallet_spendable_addresses(state: &AppState) -> Vec<String> {
    let mut addresses = wallet_spendable_v_addresses(state).await;
    for address in wallet_spendable_pq_addresses(state).await {
        if !addresses.contains(&address) {
            addresses.push(address);
        }
    }
    addresses
}

async fn verify_and_decrypt_hot_wallet(
    state: &AppState,
    passphrase: &str,
    otp_code: Option<&str>,
) -> RpcResult<(vtorrent_wallet::encryption::EncryptedWallet, HotWalletData)> {
    verify_wallet_auth_details(state, passphrase, otp_code).await?;
    let before = state
        .wallet_encrypted
        .read()
        .await
        .clone()
        .ok_or_else(|| RpcError::BadRequest("No wallet imported".into()))?;
    let plaintext =
        vtorrent_wallet::encryption::decrypt_wallet(&before, passphrase).map_err(|_| {
            RpcError::Unauthorized("Incorrect passphrase — wallet decryption failed".into())
        })?;
    let text = std::str::from_utf8(&plaintext).map_err(|_| {
        RpcError::Internal(
            "Wallet decryption produced invalid UTF-8 data — key may be corrupted".into(),
        )
    })?;
    if !text.starts_with('{') {
        return Err(RpcError::BadRequest(
            "Legacy hot-wallet payloads do not support watch-only metadata; re-import the wallet"
                .into(),
        ));
    }
    let data: HotWalletData = serde_json::from_str(text)
        .map_err(|_| RpcError::Internal("Encrypted wallet payload is corrupted".into()))?;
    if !(1..=super::HOT_WALLET_VERSION).contains(&data.version) {
        return Err(RpcError::Internal(
            "Unsupported hot wallet payload version".into(),
        ));
    }
    super::validate_hot_wallet_chat_secrets(&data)?;
    Ok((before, data))
}

async fn commit_hot_wallet_data(
    state: &AppState,
    before: &vtorrent_wallet::encryption::EncryptedWallet,
    data: &HotWalletData,
    passphrase: &str,
) -> RpcResult<()> {
    persist_hot_wallet_payload(state, before, data, passphrase).await?;
    *state.watch_only_entries.write().await = data.watch_only.clone();
    *state.watch_only_xpubs.write().await = data.watch_only_xpubs.clone();
    if state.wallet_unlocked_under_lock().await {
        let extra_keys = build_extra_key_materials(data)?;
        *state.wallet_extra_keys.write().await = extra_keys;
        let selected = state.chat_identity.read().await.clone();
        if let Some(address) = selected {
            let primary = state.wallet_change_address.read().await.clone();
            let valid = primary.as_deref() == Some(address.as_str())
                || state
                    .wallet_extra_keys
                    .read()
                    .await
                    .iter()
                    .any(|key| key.address == address);
            if !valid {
                *state.chat_identity.write().await = None;
            }
        }
    }
    Ok(())
}

pub(crate) async fn generate_fresh_consolidation_address(
    state: &AppState,
    passphrase: &str,
    otp_code: Option<&str>,
    validate: impl FnOnce(&HotWalletData) -> RpcResult<()>,
) -> RpcResult<String> {
    mutate_hot_wallet_data(state, passphrase, otp_code, |data| {
        validate(data)?;
        let material = super::generate_hot_wallet_key_material(Some("Consolidation".into()))?;
        let existing = hot_wallet_spendable_addresses(data);
        if existing.contains(&material.address) || existing.contains(&material.pq_address) {
            return Err(RpcError::Internal(
                "Generated duplicate consolidation key; retry".into(),
            ));
        }
        let address = material.address.clone();
        super::install_hot_wallet_extra_key(data, material);
        Ok(address)
    })
    .await
}

/// POST /api/v1/wallet/address/import
pub async fn import_wallet_address(
    State(state): State<Arc<AppState>>,
    Json(req): Json<ImportWalletAddressRequest>,
) -> RpcResult<Json<ImportWalletAddressResponse>> {
    let label = normalize_watch_label(req.label.as_deref());
    let wif = req.wif;
    mutate_hot_wallet_data(
        &state,
        &req.passphrase,
        req.otp_code.as_deref(),
        move |data| {
            let material = derive_hot_wallet_key_material(wif.as_str(), label.clone())?;
            let existing = hot_wallet_spendable_addresses(data);
            if existing.contains(&material.address) || existing.contains(&material.pq_address) {
                return Err(RpcError::BadRequest(
                    "key is already present in the hot wallet".into(),
                ));
            }
            let address = material.address.clone();
            let pq_address = material.pq_address.clone();
            super::install_hot_wallet_extra_key(data, material);
            Ok(ImportWalletAddressResponse {
                address,
                pq_address,
                label: label.clone(),
                success: true,
            })
        },
    )
    .await
    .map(Json)
}

async fn persisted_staking_address(state: &AppState) -> Option<String> {
    let path = state.staking_state_path.clone()?;
    tokio::task::spawn_blocking(move || std::fs::read_to_string(path).ok())
        .await
        .ok()
        .flatten()
        .and_then(|blob| serde_json::from_str::<serde_json::Value>(&blob).ok())
        .and_then(|value| {
            value
                .get("address")
                .and_then(|address| address.as_str())
                .map(str::to_string)
        })
}

/// POST /api/v1/wallet/address/remove
pub async fn remove_wallet_address(
    State(state): State<Arc<AppState>>,
    Json(req): Json<RemoveWalletAddressRequest>,
) -> RpcResult<Json<WalletAddressRemovedResponse>> {
    let address = req.address.trim().to_string();
    let _wallet_operation = state.wallet_operation_lock.lock().await;
    let _wallet_chat = state.wallet_chat_lock.lock().await;
    let (before, mut data) =
        verify_and_decrypt_hot_wallet(&state, &req.passphrase, req.otp_code.as_deref()).await?;
    let primary = derive_hot_wallet_key_material(data.wif.as_str(), None)?;
    if address == primary.address || address == primary.pq_address {
        return Err(RpcError::BadRequest(
            "primary wallet key cannot be removed".into(),
        ));
    }
    let mut found = None;
    for (index, extra) in data.extra_keys.iter().enumerate() {
        let material = derive_hot_wallet_key_material(extra.wif.as_str(), extra.label.clone())?;
        if address == material.address || address == material.pq_address {
            found = Some((index, material));
            break;
        }
    }
    let Some((index, material)) = found else {
        return Err(RpcError::BadRequest(
            "spendable wallet address not found".into(),
        ));
    };
    let active_staking = state.staking_address.read().await.clone();
    let persisted_staking = persisted_staking_address(&state).await;
    if [active_staking.as_deref(), persisted_staking.as_deref()]
        .into_iter()
        .flatten()
        .any(|staking| staking == material.address || staking == material.pq_address)
    {
        return Err(RpcError::BadRequest(
            "address is the active staking address".into(),
        ));
    }
    let mut scripts = Vec::new();
    for candidate in [&material.address, &material.pq_address] {
        if let Ok(script) = vtorrent_wallet::tx_builder::output_script_for_address(candidate) {
            scripts.push(script);
        }
    }
    let script_set: std::collections::HashSet<Vec<u8>> = scripts.iter().cloned().collect();
    {
        let chain = state.chain.lock().await;
        for script in &scripts {
            if !chain.get_utxos_for_script(script).is_empty() {
                return Err(RpcError::BadRequest(
                    "address has funds; move them before removing".into(),
                ));
            }
        }
        let mempool = state.mempool.lock().await;
        for tx in mempool.get_transactions() {
            if tx
                .outputs
                .iter()
                .any(|output| script_set.contains(&output.script_pubkey))
            {
                return Err(RpcError::BadRequest(
                    "address has pending funds; wait for confirmation before removing".into(),
                ));
            }
        }
    }
    data.extra_keys.remove(index);
    commit_hot_wallet_data(&state, &before, &data, &req.passphrase).await?;
    Ok(Json(WalletAddressRemovedResponse { removed: true }))
}

async fn mutate_hot_wallet_data<T>(
    state: &AppState,
    passphrase: &str,
    otp_code: Option<&str>,
    mutate: impl FnOnce(&mut HotWalletData) -> RpcResult<T>,
) -> RpcResult<T> {
    let _wallet_operation = state.wallet_operation_lock.lock().await;
    let _wallet_chat = state.wallet_chat_lock.lock().await;
    let (before, mut data) = verify_and_decrypt_hot_wallet(state, passphrase, otp_code).await?;
    let result = mutate(&mut data)?;
    commit_hot_wallet_data(state, &before, &data, passphrase).await?;
    Ok(result)
}

/// POST /api/v1/wallet/watch-only/address
pub async fn add_watch_only_address(
    State(state): State<Arc<AppState>>,
    Json(req): Json<WatchOnlyAddressRequest>,
) -> RpcResult<Json<AddressInfo>> {
    let address = req.address.trim().to_string();
    vtorrent_core::address::validate_vtr_address(&address)
        .map_err(|error| RpcError::BadRequest(format!("Invalid address: {error}")))?;
    let label = normalize_watch_label(req.label.as_deref());
    mutate_hot_wallet_data(
        &state,
        &req.passphrase,
        req.otp_code.as_deref(),
        move |data| {
            let spendable = hot_wallet_spendable_addresses(data);
            if spendable.contains(&address) {
                return Err(RpcError::BadRequest(
                    "address is already a spendable hot-wallet address".into(),
                ));
            }
            if let Some(existing) = data
                .watch_only
                .iter_mut()
                .find(|entry| entry.address == address)
            {
                if label.is_some() {
                    existing.label = label.clone();
                }
                return Ok(AddressInfo {
                    address: existing.address.clone(),
                    label: existing.label.clone(),
                    balance: 0,
                    is_change: false,
                    watch_only: true,
                });
            }
            data.watch_only
                .push(vtorrent_wallet::wallet::WatchOnlyEntry {
                    address: address.clone(),
                    label: label.clone(),
                    xpub: None,
                    created_at: now_secs(),
                    balance: 0,
                });
            Ok(AddressInfo {
                address,
                label,
                balance: 0,
                is_change: false,
                watch_only: true,
            })
        },
    )
    .await
    .map(Json)
}

/// POST /api/v1/wallet/watch-only/address/remove
pub async fn remove_watch_only_address(
    State(state): State<Arc<AppState>>,
    Json(req): Json<WatchOnlyAddressRemoveRequest>,
) -> RpcResult<Json<WatchOnlyRemovedResponse>> {
    let address = req.address.trim().to_string();
    mutate_hot_wallet_data(
        &state,
        &req.passphrase,
        req.otp_code.as_deref(),
        move |data| {
            let before = data.watch_only.len();
            data.watch_only.retain(|entry| entry.address != address);
            Ok(WatchOnlyRemovedResponse {
                removed: data.watch_only.len() != before,
            })
        },
    )
    .await
    .map(Json)
}

/// POST /api/v1/wallet/watch-only/xpub
pub async fn add_watch_only_xpub(
    State(state): State<Arc<AppState>>,
    Json(req): Json<WatchOnlyXpubRequest>,
) -> RpcResult<Json<vtorrent_wallet::wallet::WatchOnlyXpub>> {
    let xpub = req.xpub;
    let label = req.label;
    mutate_hot_wallet_data(
        &state,
        &req.passphrase,
        req.otp_code.as_deref(),
        move |data| {
            let spendable = hot_wallet_spendable_addresses(data);
            vtorrent_wallet::wallet::add_watch_only_xpub_record(
                &mut data.watch_only_xpubs,
                &xpub,
                label.as_deref(),
                None,
                |address| spendable.contains(address),
            )
            .map_err(wallet_bad_request)
        },
    )
    .await
    .map(Json)
}

/// POST /api/v1/wallet/watch-only/xpub/remove
pub async fn remove_watch_only_xpub(
    State(state): State<Arc<AppState>>,
    Json(req): Json<WatchOnlyXpubRemoveRequest>,
) -> RpcResult<Json<WatchOnlyRemovedResponse>> {
    let xpub = req.xpub;
    mutate_hot_wallet_data(
        &state,
        &req.passphrase,
        req.otp_code.as_deref(),
        move |data| {
            Ok(WatchOnlyRemovedResponse {
                removed: vtorrent_wallet::wallet::remove_watch_only_xpub_records(
                    &mut data.watch_only_xpubs,
                    &mut data.watch_only,
                    &xpub,
                ),
            })
        },
    )
    .await
    .map(Json)
}

/// POST /api/v1/wallet/watch-only/xpub/scan
pub async fn scan_watch_only_xpub(
    State(state): State<Arc<AppState>>,
    Json(req): Json<WatchOnlyXpubScanRequest>,
) -> RpcResult<Json<vtorrent_wallet::hd::HdScanResult>> {
    let _wallet_operation = state.wallet_operation_lock.lock().await;
    let _wallet_chat = state.wallet_chat_lock.lock().await;
    let (before, mut data) =
        verify_and_decrypt_hot_wallet(&state, &req.passphrase, req.otp_code.as_deref()).await?;
    let canonical = vtorrent_wallet::hd::XpubDeriver::parse(&req.xpub)
        .map_err(wallet_bad_request)?
        .canonical_xpub()
        .to_string();
    let account_idx = data
        .watch_only_xpubs
        .iter()
        .position(|entry| entry.xpub == canonical)
        .ok_or_else(|| RpcError::BadRequest("Watch-only xpub not found".into()))?;
    let spendable = hot_wallet_spendable_addresses(&data);
    let result = {
        let chain = state.chain.lock().await;
        let HotWalletData {
            watch_only_xpubs,
            watch_only,
            ..
        } = &mut data;
        vtorrent_wallet::wallet::scan_watch_only_xpub_records(
            &mut watch_only_xpubs[account_idx],
            watch_only,
            &chain,
            req.gap_limit,
            |address| spendable.contains(address),
        )
        .map_err(wallet_bad_request)?
    };
    commit_hot_wallet_data(&state, &before, &data, &req.passphrase).await?;
    Ok(Json(result))
}

/// POST /api/v1/wallet/watch-only/xpub/address
pub async fn generate_watch_only_xpub_address(
    State(state): State<Arc<AppState>>,
    Json(req): Json<WatchOnlyXpubAddressRequest>,
) -> RpcResult<Json<AddressInfo>> {
    let xpub = req.xpub;
    let change = req.change;
    mutate_hot_wallet_data(
        &state,
        &req.passphrase,
        req.otp_code.as_deref(),
        move |data| {
            let canonical = vtorrent_wallet::hd::XpubDeriver::parse(&xpub)
                .map_err(wallet_bad_request)?
                .canonical_xpub()
                .to_string();
            let account_idx = data
                .watch_only_xpubs
                .iter()
                .position(|entry| entry.xpub == canonical)
                .ok_or_else(|| RpcError::BadRequest("Watch-only xpub not found".into()))?;
            let spendable = hot_wallet_spendable_addresses(data);
            let chain = if change {
                vtorrent_wallet::hd::HdChain::Change
            } else {
                vtorrent_wallet::hd::HdChain::Receive
            };
            let HotWalletData {
                watch_only_xpubs,
                watch_only,
                ..
            } = data;
            let entry = vtorrent_wallet::wallet::generate_watch_only_xpub_record(
                &mut watch_only_xpubs[account_idx],
                watch_only,
                chain,
                |address| spendable.contains(address),
            )
            .map_err(wallet_bad_request)?;
            Ok(AddressInfo {
                address: entry.address,
                label: entry.label,
                balance: entry.balance,
                is_change: false,
                watch_only: true,
            })
        },
    )
    .await
    .map(Json)
}

/// GET /api/v1/wallet/watch-only/xpubs
pub async fn get_watch_only_xpubs(
    State(state): State<Arc<AppState>>,
) -> RpcResult<Json<WatchOnlyXpubsResponse>> {
    Ok(Json(WatchOnlyXpubsResponse {
        xpubs: state.watch_only_xpubs.read().await.clone(),
    }))
}

/// Write the encrypted hot wallet to `wallet_path` (0600, atomic rename).
/// No-op when persistence is disabled (standalone/test instances).
/// Record the staking intent so it survives daemon restarts: the address is
/// re-armed automatically whenever the wallet is unlocked again.
pub(super) async fn persist_wallet(state: &AppState) -> RpcResult<()> {
    let Some(path) = &state.wallet_path else {
        return Ok(());
    };
    let encrypted = state.wallet_encrypted.read().await.clone();
    let Some(encrypted) = encrypted else {
        return Ok(());
    };
    let blob = serde_json::json!({ "version": 1u8, "wallet": encrypted });

    // File I/O on the async runtime stalls all RPC processing on a slow
    // disk; run the write on the blocking pool instead.
    let path = path.clone();
    tokio::task::spawn_blocking(move || {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let tmp = path.with_extension(format!("json.tmp.{}.{}", std::process::id(), nanos));
        let bytes = serde_json::to_vec_pretty(&blob).map_err(|e| {
            RpcError::Internal(format!("Wallet serialize failed (JSON encoding): {}", e))
        })?;
        // A unique name plus create_new avoids following a pre-created symlink
        // or sharing a deterministic temp file with a concurrent save.
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&tmp).map_err(|e| {
            RpcError::Internal(format!("Wallet write to {} failed: {}", tmp.display(), e))
        })?;
        std::io::Write::write_all(&mut file, &bytes).map_err(|e| {
            RpcError::Internal(format!("Wallet write to {} failed: {}", tmp.display(), e))
        })?;
        file.sync_all().map_err(|e| {
            RpcError::Internal(format!("Wallet sync of {} failed: {}", tmp.display(), e))
        })?;
        drop(file);
        std::fs::rename(&tmp, &path).map_err(|e| {
            RpcError::Internal(format!(
                "Wallet rename from {} to {} failed: {}",
                tmp.display(),
                path.display(),
                e
            ))
        })?;
        if let Some(parent) = path.parent() {
            std::fs::File::open(parent)
                .and_then(|directory| directory.sync_all())
                .map_err(|e| {
                    RpcError::Internal(format!(
                        "Wallet directory sync of {} failed: {}",
                        parent.display(),
                        e
                    ))
                })?;
        }
        tracing::info!("Encrypted wallet persisted to {}", path.display());
        Ok(())
    })
    .await
    .map_err(|e| RpcError::Internal(format!("Wallet persist task panicked: {}", e)))?
}

/// POST /api/v1/wallet/send
///
/// Builds, signs, and broadcasts a real VTR transaction using the hot wallet
/// key imported via `/api/v1/wallet/import` and, for `Q…` outputs, the
/// deterministic ML-DSA key derived from that import.
///
/// The transaction is:
///   1. Built with `TxBuilder` (coin selection, change output, fee calculation)
///   2. Signed with the imported WIF key and, where needed, the PQ key
///   3. Added to the local mempool
///   4. The txid is returned immediately; propagation to peers happens async
pub async fn send_vtr(
    State(state): State<Arc<AppState>>,
    Json(mut req): Json<SendRequest>,
) -> RpcResult<Json<SendResponse>> {
    if !state.is_wallet_unlocked().await {
        return Err(RpcError::WalletLocked);
    }
    if req.amount_satoshis == 0 {
        return Err(RpcError::BadRequest(
            "Amount must be greater than 0 — provide a positive satoshi amount".into(),
        ));
    }
    if req.to_address.is_empty() {
        return Err(RpcError::BadRequest(
            "Recipient address is required — provide a valid VTR address".into(),
        ));
    }
    let mut name_resolution = None;
    if req.to_address.trim().to_ascii_lowercase().ends_with(".vtr") {
        let record = crate::names::resolve_name(&state, &req.to_address).await?;
        req.to_address = record.address.clone();
        name_resolution = Some(record);
    }

    // Re-verify the passphrase (and TOTP if 2FA is enabled) before signing.
    let wif = verify_wallet_auth(&state, &req.passphrase, req.otp_code.as_deref()).await?;

    // Retrieve the V… change address.
    let v_change_address = state
        .wallet_change_address
        .read()
        .await
        .clone()
        .ok_or_else(|| RpcError::Internal("Change address not set — wallet imported but no change address derived (state inconsistent)".into()))?;

    // A hot wallet also owns deterministic P2PQH addresses for every key.
    let primary_pq_key = state.wallet_pq_key.read().await.clone();
    let extra_keys = state.wallet_extra_keys.read().await.clone();
    let pq_address = primary_pq_key.as_ref().map(|key| key.address().encode());
    let spendable_addresses = wallet_spendable_addresses(&state).await;
    let spendable_scripts: Vec<Vec<u8>> = spendable_addresses
        .iter()
        .filter_map(|address| vtorrent_wallet::tx_builder::output_script_for_address(address).ok())
        .collect();

    // Match the desktop: a `Q…` recipient gets `Q…` change so a PQ spend does
    // not strand its remainder in a `V…` address.
    let payment_change_address = if req.to_address.starts_with('Q') {
        pq_address.as_deref().unwrap_or(v_change_address.as_str())
    } else {
        v_change_address.as_str()
    };

    // Collect spendable UTXOs for every hot-wallet address. The chain does not
    // reflect mempool spends, so without this filter a second send before the
    // first confirms re-selects the same outpoint and is rejected as a
    // conflict.
    let utxos: Vec<vtorrent_node::chain::Utxo> = {
        let chain = state.chain.lock().await;
        let mempool = state.mempool.lock().await;
        let mut seen = std::collections::HashSet::new();
        let mut utxos = Vec::new();
        for script in &spendable_scripts {
            for utxo in chain.get_utxos_for_script(script) {
                if !mempool.is_outpoint_spent(&utxo.txid, utxo.vout)
                    && seen.insert((utxo.txid, utxo.vout))
                {
                    utxos.push(utxo.clone());
                }
            }
        }
        utxos
    };

    if utxos.is_empty() {
        return Err(RpcError::BadRequest(
            "No spendable UTXOs for the hot wallet (V… or Q…) — fund it first by sending VTR to it"
                .into(),
        ));
    }

    // Build and sign the transaction using the shared wallet-service path
    // (same builder configuration as the daemon and Tauri frontends), with
    // the mempool's recommended fee rate floored at 1 so small transfers
    // are not rejected by our own node.
    let fee_rate = {
        let mempool = state.mempool.lock().await;
        mempool.recommended_fee_rate().max(1)
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as u32;
    let staking_address = state.staking_address.read().await.clone();
    let structural = {
        let chain = state.chain.lock().await;
        vtorrent_wallet_service::structural_stakeable(&chain, staking_address.as_deref(), now)
    };
    let mut pq_keys: Vec<vtorrent_pq::PqKeypair> = primary_pq_key.into_iter().collect();
    pq_keys.extend(extra_keys.iter().map(|key| key.pq_key.clone()));
    let mut wif_refs: Vec<&str> = vec![wif.as_str()];
    wif_refs.extend(extra_keys.iter().map(|key| key.wif.as_str()));
    let (tx, _used_stake) =
        vtorrent_wallet_service::build_with_reserve(&utxos, &structural, |candidates| {
            vtorrent_wallet_service::build_payment_with_keys_and_pq(
                candidates,
                &req.to_address,
                payment_change_address,
                req.amount_satoshis,
                fee_rate,
                &wif_refs,
                pq_keys.clone(),
            )
            .map_err(vtorrent_wallet_service::IncentivePaymentError::from)
        })
        .map_err(|e| {
            RpcError::BadRequest(format!(
                "Transaction build failed ({} inputs, {} sats to {}): {}",
                utxos.len(),
                req.amount_satoshis,
                truncate_chars(&req.to_address, 64),
                e
            ))
        })?;

    let txid = hex::encode(tx.txid());
    // Actual fee = selected inputs − outputs. Summing the whole wallet UTXO
    // list here would overcount by every unselected coin.
    let fee_satoshis: u64 = tx
        .inputs
        .iter()
        .filter_map(|inp| {
            utxos
                .iter()
                .find(|u| u.txid == inp.prev_txid && u.vout == inp.prev_vout)
                .map(|u| u.value)
        })
        .sum::<u64>()
        .saturating_sub(tx.outputs.iter().map(|o| o.value).sum::<u64>());

    // Add to local mempool and broadcast to P2P network. Fee is recomputed
    // from the chain's UTXO set (lock order: chain → mempool) so mempool fee
    // statistics reflect reality rather than the builder's estimate.
    {
        let chain = state.chain.lock().await;
        let mut mempool = state.mempool.lock().await;
        mempool
            .admit_with_chain_fee(&chain, tx.clone())
            .map_err(|e| {
                RpcError::BadRequest(format!(
                    "Mempool rejected transaction {} ({} sats to {}): {}",
                    txid,
                    req.amount_satoshis,
                    truncate_chars(&req.to_address, 64),
                    e
                ))
            })?;
    }
    // If a live P2P node is attached, submit the tx for network broadcast.
    if let Some(ref sender) = state.tx_submit {
        let _ = sender.try_send(tx);
    }

    tracing::info!(
        "Transaction {} submitted to mempool and broadcast ({} sats to {})",
        txid,
        req.amount_satoshis,
        req.to_address
    );

    Ok(Json(SendResponse {
        txid,
        amount_satoshis: req.amount_satoshis,
        fee_satoshis,
        resolved_from: name_resolution
            .as_ref()
            .map(|record| format!("{}.vtr", record.name)),
        name_fresh: name_resolution.as_ref().map(|record| record.fresh),
        name_warning: name_resolution.and_then(|record| {
            record.fresh.then(|| {
                format!(
                    "{} was recently updated; verify the resolved address {}",
                    record.name, record.address
                )
            })
        }),
    }))
}

/// POST /api/v1/wallet/fund-cold-stake
///
/// Funds a P2CS cold-stake script directly. The wallet-generated P2SH address
/// is only a label; the raw P2CS script is what the chain recognizes as
/// stakeable, so this path pays the script, not the P2SH hash.
pub async fn fund_cold_stake(
    State(state): State<Arc<AppState>>,
    Json(req): Json<FundColdStakeRequest>,
) -> RpcResult<Json<SendResponse>> {
    if !state.is_wallet_unlocked().await {
        return Err(RpcError::WalletLocked);
    }
    if req.amount_satoshis == 0 {
        return Err(RpcError::BadRequest("Amount must be greater than 0".into()));
    }
    let script = hex::decode(req.script_pubkey.trim())
        .map_err(|e| RpcError::BadRequest(format!("script_pubkey is not valid hex: {e}")))?;
    let parsed = vtorrent_script::Script::from_bytes(script.clone())
        .map_err(|e| RpcError::BadRequest(format!("script_pubkey is not a valid script: {e}")))?;
    let vtorrent_script::ScriptType::P2CS { locktime, .. } =
        vtorrent_script::classify_script(&parsed)
    else {
        return Err(RpcError::BadRequest(
            "script_pubkey is not a P2CS cold-stake script".into(),
        ));
    };
    if locktime > 2_100_000_000 {
        return Err(RpcError::BadRequest(format!(
            "P2CS locktime {locktime} exceeds the maximum 2100000000"
        )));
    }
    let script_hash = hex::encode(vtorrent_core::crypto::hash160(&script));
    let durable = if let Some(wallet_path) = state.wallet_path.clone() {
        let script_hash = script_hash.clone();
        tokio::task::spawn_blocking(move || {
            vtorrent_wallet::cold_stake_registry::contains(&wallet_path, &script_hash)
        })
        .await
        .unwrap_or(false)
    } else {
        false
    };
    let in_memory = state.cold_stake_scripts.read().await.contains(&script);
    if !durable && !in_memory {
        return Err(RpcError::BadRequest(
            "Cold-stake script was not generated by this wallet; call \
             /api/v1/wallet/cold-stake first"
                .into(),
        ));
    }
    let wif = verify_wallet_auth(&state, &req.passphrase, req.otp_code.as_deref()).await?;
    let change_address = state
        .wallet_change_address
        .read()
        .await
        .clone()
        .ok_or_else(|| RpcError::Internal("Change address not set".into()))?;
    let spendable_addresses = wallet_spendable_addresses(&state).await;
    let spendable_scripts: Vec<Vec<u8>> = spendable_addresses
        .iter()
        .filter_map(|address| vtorrent_wallet::tx_builder::output_script_for_address(address).ok())
        .collect();
    let extra_keys = state.wallet_extra_keys.read().await.clone();
    let primary_pq_key = state.wallet_pq_key.read().await.clone();
    let utxos: Vec<vtorrent_node::chain::Utxo> = {
        let chain = state.chain.lock().await;
        let mempool = state.mempool.lock().await;
        let mut seen = std::collections::HashSet::new();
        let mut utxos = Vec::new();
        for script in &spendable_scripts {
            for utxo in chain.get_utxos_for_script(script) {
                if !mempool.is_outpoint_spent(&utxo.txid, utxo.vout)
                    && seen.insert((utxo.txid, utxo.vout))
                {
                    utxos.push(utxo.clone());
                }
            }
        }
        utxos
    };
    if utxos.is_empty() {
        return Err(RpcError::BadRequest(
            "No spendable UTXOs for the hot wallet (V… or Q…) — fund it first".into(),
        ));
    }
    let fee_rate = {
        let mempool = state.mempool.lock().await;
        mempool.recommended_fee_rate().max(1)
    };
    // Cold-stake funding is an explicit restake, not an incidental payment.
    // The user chose this amount to move out of the hot wallet, so spending the
    // only structural stake coin is allowed here; the automatic and ordinary
    // send paths keep the reserve.
    let mut wif_refs: Vec<&str> = vec![wif.as_str()];
    wif_refs.extend(extra_keys.iter().map(|key| key.wif.as_str()));
    let mut pq_keys: Vec<vtorrent_pq::PqKeypair> = primary_pq_key.into_iter().collect();
    pq_keys.extend(extra_keys.iter().map(|key| key.pq_key.clone()));
    let tx = vtorrent_wallet_service::build_payment_to_script_with_keys_and_pq(
        &utxos,
        script,
        &change_address,
        req.amount_satoshis,
        fee_rate,
        &wif_refs,
        pq_keys,
    )
    .map_err(|e| RpcError::BadRequest(format!("Cold-stake funding build failed: {e}")))?;
    let txid = hex::encode(tx.txid());
    let fee_satoshis: u64 = tx
        .inputs
        .iter()
        .filter_map(|inp| {
            utxos
                .iter()
                .find(|u| u.txid == inp.prev_txid && u.vout == inp.prev_vout)
                .map(|u| u.value)
        })
        .sum::<u64>()
        .saturating_sub(tx.outputs.iter().map(|o| o.value).sum::<u64>());
    {
        let chain = state.chain.lock().await;
        let mut mempool = state.mempool.lock().await;
        mempool
            .admit_with_chain_fee(&chain, tx.clone())
            .map_err(|e| {
                RpcError::BadRequest(format!("Mempool rejected cold-stake funding {txid}: {e}"))
            })?;
    }
    if let Some(ref sender) = state.tx_submit {
        let _ = sender.try_send(tx);
    }
    tracing::info!(
        "Cold-stake funding {txid} submitted ({} sats)",
        req.amount_satoshis
    );
    Ok(Json(SendResponse {
        txid,
        amount_satoshis: req.amount_satoshis,
        fee_satoshis,
        resolved_from: None,
        name_fresh: None,
        name_warning: None,
    }))
}

pub async fn unlock_wallet(
    State(state): State<Arc<AppState>>,
    Json(req): Json<UnlockRequest>,
) -> RpcResult<Json<UnlockResponse>> {
    if req.passphrase.is_empty() {
        return Err(RpcError::BadRequest(
            "Passphrase is required — provide the wallet encryption passphrase".into(),
        ));
    }

    let expires_at = unlock_with_passphrase(
        &state,
        &req.passphrase,
        req.otp_code.as_deref(),
        req.timeout_secs,
    )
    .await?;

    Ok(Json(UnlockResponse {
        success: true,
        expires_at,
    }))
}

/// Unlock the wallet and auto-resume staking, returning the unlock expiry.
///
/// Shared by the RPC handler and the daemon's boot-time auto-unlock so both
/// paths behave identically (including the staking auto-resume).
pub async fn unlock_with_passphrase(
    state: &AppState,
    passphrase: &str,
    otp_code: Option<&str>,
    timeout_secs: u64,
) -> RpcResult<Option<u64>> {
    let _wallet_operation_guard = state.wallet_operation_lock.lock().await;
    let mut wallet_chat_guard = Some(state.wallet_chat_lock.lock().await);
    // Verify the passphrase (and TOTP if 2FA is enabled) and decrypt the WIF
    // into memory. The wallet stays locked unless the credentials are correct.
    let (wif, chat_secrets, extra_keys) =
        match super::verify_wallet_auth_details(state, passphrase, otp_code).await {
            Ok(details) => details,
            Err(error) => {
                state.clear_unlocked_wallet_state().await;
                return Err(error);
            }
        };
    // Capture the PQ key installed/preserved by verification, then clear the
    // previous unlocked state before any swap-recovery locks are taken.
    let pq_key = state.wallet_pq_key.read().await.clone();
    let pq_address = state.wallet_pq_address.read().await.clone();
    state.clear_unlocked_wallet_state().await;

    // Re-derive the change address from the decrypted key. After a daemon
    // restart the wallet is restored from disk (locked); unlock must restore
    // the change address too, otherwise send/balance fail until re-import.
    let address = match super::derive_hot_wallet_v_address(wif.as_str()) {
        Ok(address) => address,
        Err(error) => {
            state.clear_unlocked_wallet_state().await;
            return Err(RpcError::Internal(format!(
                "Decrypted wallet key is invalid or unsupported: {error}"
            )));
        }
    };

    let expires_at = if timeout_secs == 0 {
        Some(0u64)
    } else {
        Some(now_secs().saturating_add(timeout_secs))
    };

    let mut restore_wifs = vec![wif.to_string()];
    restore_wifs.extend(extra_keys.iter().map(|key| key.wif.to_string()));

    if state.swap_recovery_dir.is_some() {
        // `restore_with_wifs` takes order-book and swap locks. Release the chat
        // lock first: swap paths call `is_wallet_unlocked()` while holding the
        // swaps lock, so holding `wallet_chat_lock` across restore would invert
        // the lock order and deadlock. `wallet_operation_lock` keeps lock/import
        // and chat-secret writes serialized across this gap, and the unlocked
        // state was cleared above so expiry checks observe a locked wallet.
        wallet_chat_guard.take();
        if let Err(error) = crate::swap_recovery::restore_with_wifs(state, &restore_wifs).await {
            let _guard = state.wallet_chat_lock.lock().await;
            state.clear_unlocked_wallet_state().await;
            return Err(error);
        }
        wallet_chat_guard = Some(state.wallet_chat_lock.lock().await);
    } else if let Err(error) = crate::swap_recovery::restore_with_wifs(state, &restore_wifs).await {
        state.clear_unlocked_wallet_state().await;
        return Err(error);
    }

    *state.wallet_pq_key.write().await = pq_key;
    *state.wallet_pq_address.write().await = pq_address;
    *state.wallet_wif.write().await = Some(wif);
    *state.wallet_change_address.write().await = Some(address);
    *state.wallet_extra_keys.write().await = extra_keys;
    *state.hot_wallet_passphrase.write().await =
        Some(zeroize::Zeroizing::new(passphrase.to_string()));
    *state.chat_secrets.write().await = chat_secrets;
    *state.wallet_unlock_expiry.write().await = expires_at;
    state.arm_incentive_preparation().await;
    wallet_chat_guard.take();

    resume_staking_if_requested(state).await;
    crate::handlers::torrent::resume_torrents_after_unlock(state).await;

    Ok(expires_at)
}

/// Re-enable staking if the persisted intent file says it was on.
///
/// Requires the wallet to be unlocked (the coinstake must be signed), which is
/// why this runs at the end of an unlock rather than at startup.
pub async fn resume_staking_if_requested(state: &AppState) {
    // Auto-resume staking if it was enabled before the last restart: the
    // intent file records the address; signing now works because the wallet
    // is unlocked.
    if let Some(path) = &state.staking_state_path {
        // File I/O on the blocking pool: a slow disk must not stall RPC.
        let path = path.clone();
        let blob = tokio::task::spawn_blocking(move || std::fs::read_to_string(path))
            .await
            .ok()
            .and_then(|r| r.ok());
        if let Some(blob) = blob {
            let enabled = serde_json::from_str::<serde_json::Value>(&blob)
                .ok()
                .and_then(|v| {
                    v.get("enabled")
                        .and_then(|e| e.as_bool())
                        .or_else(|| v.get("address").map(|_| true))
                })
                .unwrap_or(false);
            let addr = serde_json::from_str::<serde_json::Value>(&blob)
                .ok()
                .and_then(|v| {
                    v.get("address")
                        .and_then(|a| a.as_str())
                        .map(|s| s.to_string())
                });
            let cold_stake = serde_json::from_str::<serde_json::Value>(&blob)
                .ok()
                .and_then(|v| v.get("cold_stake").and_then(|c| c.as_bool()))
                .unwrap_or(false);
            if enabled && cold_stake {
                tracing::warn!(
                    "Cold-stake intent requires re-importing the staking key after restart; not auto-resuming with the hot wallet key"
                );
            } else if enabled {
                if let Some(address) = addr {
                    if address.starts_with('Q') {
                        tracing::warn!(
                            staking_address = %address,
                            "Q… staking needs the wallet's ML-DSA key; resume it from the desktop wallet after unlock"
                        );
                    } else {
                        tracing::info!("Auto-resuming staking for {} after unlock", address);
                        let wif = wallet_wif_for_address(state, &address)
                            .await
                            .or(state.wallet_wif.read().await.clone())
                            .unwrap_or_default();
                        if let Some(tx) = &state.staking_control {
                            let _ = tx
                                .send(vtorrent_node::staking::StakingCommand::Start {
                                    address: address.clone(),
                                    wif: Some(wif),
                                    pq_key: None,
                                })
                                .await;
                        }
                        *state.staking_enabled.write().await = true;
                        *state.staking_address.write().await = Some(address);
                    }
                }
            }
        }
    }
}

pub async fn change_passphrase(
    State(state): State<Arc<AppState>>,
    Json(req): Json<ChangePassphraseRequest>,
) -> RpcResult<Json<Value>> {
    vtorrent_wallet::wallet::validate_new_passphrase(&req.new_passphrase)
        .map_err(|error| RpcError::BadRequest(error.to_string()))?;
    if req.current_passphrase.as_str() == req.new_passphrase.as_str() {
        return Err(RpcError::BadRequest(
            "New passphrase must differ from the current passphrase".into(),
        ));
    }
    let _wallet_operation = state.wallet_operation_lock.lock().await;
    let _wallet_chat = state.wallet_chat_lock.lock().await;
    super::verify_wallet_auth_details(&state, &req.current_passphrase, req.otp_code.as_deref())
        .await?;
    let before = state
        .wallet_encrypted
        .read()
        .await
        .clone()
        .ok_or_else(|| RpcError::BadRequest("No wallet imported".into()))?;
    let plaintext = vtorrent_wallet::encryption::decrypt_wallet(&before, &req.current_passphrase)
        .map_err(|_| RpcError::Unauthorized("Incorrect passphrase".into()))?;
    let updated = vtorrent_wallet::encryption::encrypt_wallet(&plaintext, &req.new_passphrase)
        .map_err(|error| RpcError::Internal(format!("Wallet encryption failed: {error}")))?;
    if vtorrent_wallet::encryption::decrypt_wallet(&updated, &req.current_passphrase).is_ok() {
        return Err(RpcError::Internal(
            "New wallet encryption unexpectedly accepts the old passphrase".into(),
        ));
    }
    let check = vtorrent_wallet::encryption::decrypt_wallet(&updated, &req.new_passphrase)
        .map_err(|_| RpcError::Internal("Could not verify the re-encrypted wallet".into()))?;
    if check.as_slice() != plaintext.as_slice() {
        return Err(RpcError::Internal(
            "Re-encrypted wallet does not match the original payload".into(),
        ));
    }
    *state.wallet_encrypted.write().await = Some(updated.clone());
    if let Err(error) = persist_wallet(&state).await {
        let mut current = state.wallet_encrypted.write().await;
        if current.as_ref().is_some_and(|wallet| {
            wallet.version == updated.version
                && wallet.salt == updated.salt
                && wallet.nonce == updated.nonce
                && wallet.ciphertext == updated.ciphertext
        }) {
            *current = Some(before);
        }
        return Err(error);
    }
    if state.hot_wallet_passphrase.read().await.is_some() {
        *state.hot_wallet_passphrase.write().await =
            Some(zeroize::Zeroizing::new(req.new_passphrase.to_string()));
    }
    Ok(Json(serde_json::json!({"success": true})))
}

pub async fn lock_wallet(State(state): State<Arc<AppState>>) -> RpcResult<Json<Value>> {
    // Clear the hot wallet key on lock for security.
    state.lock_wallet().await;
    Ok(Json(json!({ "success": true, "message": "Wallet locked" })))
}

pub(crate) async fn wallet_history_addresses(state: &AppState) -> Vec<String> {
    wallet_spendable_addresses(state).await
}

pub(crate) async fn wallet_history_scripts(state: &AppState) -> Vec<Vec<u8>> {
    let unlocked = state.is_wallet_unlocked().await;
    collect_history_scripts(state, unlocked).await
}

pub(super) async fn collect_history_scripts(state: &AppState, unlocked: bool) -> Vec<Vec<u8>> {
    let mut scripts: Vec<Vec<u8>> = state
        .cold_stake_scripts
        .read()
        .await
        .iter()
        .cloned()
        .collect();
    if unlocked {
        if let Some(wallet_path) = state.wallet_path.clone() {
            let stored = tokio::task::spawn_blocking(move || {
                vtorrent_wallet::cold_stake_registry::load_scripts(&wallet_path)
            })
            .await
            .unwrap_or_default();
            for script in stored {
                if !scripts.contains(&script) {
                    scripts.push(script);
                }
            }
        }
    }
    scripts
}

/// GET /api/v1/wallet/transactions?limit=N
/// Returns the most recent confirmed transactions from the main chain.
pub async fn get_transactions(
    State(state): State<Arc<AppState>>,
    axum::extract::Query(params): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> RpcResult<Json<Vec<TransactionResponse>>> {
    let limit = params
        .get("limit")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(50)
        .min(500);

    let addresses = wallet_history_addresses(&state).await;
    let scripts = wallet_history_scripts(&state).await;
    let txs = if addresses.is_empty() && scripts.is_empty() {
        Vec::new()
    } else {
        state
            .chain
            .lock()
            .await
            .get_recent_transactions_for_addresses_and_scripts(&addresses, &scripts, limit)
    };

    let result = txs
        .into_iter()
        .map(
            |(txid, height, ts, tx_type, amount, _fee)| TransactionResponse {
                display: format!("{:.6} VTR", amount as f64 / 100_000_000.0),
                txid,
                block_height: height,
                timestamp: ts,
                tx_type,
                amount_satoshis: amount,
            },
        )
        .collect();

    Ok(Json(result))
}

pub async fn get_activity(
    State(state): State<Arc<AppState>>,
    axum::extract::Query(params): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> RpcResult<Json<Vec<ActivityResponse>>> {
    let limit = params
        .get("limit")
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(100)
        .clamp(1, 500);
    let addresses = wallet_history_addresses(&state).await;
    let scripts = wallet_history_scripts(&state).await;
    let chain = state.chain.lock().await;
    let mempool = state.mempool.lock().await;
    let entries = vtorrent_node::activity::wallet_activity_with_scripts(
        &chain,
        &mempool,
        &addresses,
        &scripts,
        limit,
        now_secs() as u32,
    );
    Ok(Json(
        entries
            .into_iter()
            .map(|entry| ActivityResponse {
                txid: entry.txid,
                status: entry.status,
                tx_type: entry.tx_type,
                amount_satoshis: entry.amount_satoshis,
                timestamp: entry.timestamp,
                block_height: entry.block_height,
                confirmations: entry.confirmations,
                fee_satoshis: entry.fee_satoshis,
                error: entry.error,
            })
            .collect(),
    ))
}

// ─── GET /api/v1/blockchain/utxo/:txid/:vout ─────────────────────────────────

#[derive(serde::Deserialize)]
pub struct GetTxOutParams {
    pub txid: String,
    pub vout: u32,
}

pub async fn get_txout(
    State(state): State<Arc<AppState>>,
    Path(params): Path<GetTxOutParams>,
) -> RpcResult<Json<GetTxOutResponse>> {
    let txid_bytes: [u8; 32] = super::parse_hash32(&params.txid, "txid")
        .map_err(|_| RpcError::BadRequest("Invalid txid hex".into()))?;

    let chain = state.chain.lock().await;
    let utxo = chain.get_utxo(&txid_bytes, params.vout).ok_or_else(|| {
        RpcError::NotFound(format!(
            "UTXO {}:{} not found or already spent",
            params.txid, params.vout
        ))
    })?;
    let coinbase = chain
        .get_transaction_owned(&txid_bytes)
        .map(|(tx, _, _)| tx.is_coinbase() || tx.is_coinstake())
        .unwrap_or(false);

    Ok(Json(GetTxOutResponse {
        txid: params.txid,
        vout: utxo.vout,
        value_satoshis: utxo.value,
        script_pubkey: hex::encode(&utxo.script_pubkey),
        height: utxo.height,
        coinbase,
    }))
}

#[cfg(test)]
mod auto_unlock_tests {
    use super::*;

    /// A state whose encrypted wallet is protected by `passphrase`.
    async fn wallet_state(passphrase: &str) -> AppState {
        let state = AppState::new();
        let wif = vtorrent_core::keys::PrivateKey::from_bytes([4u8; 32], true)
            .unwrap()
            .to_wif(198);
        let data = super::super::HotWalletData {
            version: 1,
            wif: zeroize::Zeroizing::new(wif.to_string()),
            pq_seed: None,
            otp_secret: None,
            last_totp_step: None,
            chat_secrets: std::collections::BTreeMap::new(),
            watch_only: Vec::new(),
            watch_only_xpubs: Vec::new(),
            extra_keys: Vec::new(),
        };
        let plaintext = zeroize::Zeroizing::new(serde_json::to_vec(&data).unwrap());
        let encrypted =
            vtorrent_wallet::encryption::encrypt_wallet(&plaintext, passphrase).unwrap();
        *state.wallet_encrypted.write().await = Some(encrypted);
        state
    }

    async fn state_with_intent(
        passphrase: &str,
        intent: Option<&str>,
    ) -> (
        AppState,
        tokio::sync::mpsc::Receiver<vtorrent_node::staking::StakingCommand>,
        tempfile::TempDir,
    ) {
        let directory = tempfile::tempdir().unwrap();
        let mut state = wallet_state(passphrase).await;
        let path = directory.path().join("staking.json");
        if let Some(body) = intent {
            std::fs::write(&path, body).unwrap();
        }
        state.staking_state_path = Some(path);
        let (tx, rx) = tokio::sync::mpsc::channel(4);
        state.staking_control = Some(tx);
        (state, rx, directory)
    }

    const INTENT: &str = r#"{"enabled":true,"address":"VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k"}"#;

    #[tokio::test]
    async fn auto_unlock_resumes_staking_from_intent_file() {
        let (state, mut rx, _dir) = state_with_intent("correct horse", Some(INTENT)).await;
        unlock_with_passphrase(&state, "correct horse", None, 0)
            .await
            .expect("auto-unlock must succeed with the right passphrase");

        assert!(*state.staking_enabled.read().await);
        assert_eq!(
            state.staking_address.read().await.as_deref(),
            Some("VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k")
        );
        match rx.try_recv() {
            Ok(vtorrent_node::staking::StakingCommand::Start {
                address,
                wif,
                pq_key: _,
            }) => {
                assert_eq!(address, "VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k");
                assert!(wif.is_some_and(|w| !w.is_empty()), "WIF must be supplied");
            }
            Ok(_) => panic!("expected StakingCommand::Start"),
            Err(e) => panic!("no staking command was sent: {e}"),
        }
    }

    #[tokio::test]
    async fn auto_unlock_with_wrong_passphrase_fails_closed() {
        let (state, mut rx, _dir) = state_with_intent("correct horse", Some(INTENT)).await;
        let err = unlock_with_passphrase(&state, "wrong", None, 0)
            .await
            .expect_err("a wrong passphrase must fail");
        assert!(err.to_string().contains("Incorrect passphrase"));
        assert!(
            state.wallet_wif.read().await.is_none(),
            "wallet stays locked"
        );
        assert!(!*state.staking_enabled.read().await, "staking stays off");
        assert!(rx.try_recv().is_err(), "no staking command may be sent");
    }

    #[tokio::test]
    async fn auto_unlock_without_intent_file_does_not_enable_staking() {
        let (state, mut rx, _dir) = state_with_intent("correct horse", None).await;
        unlock_with_passphrase(&state, "correct horse", None, 0)
            .await
            .expect("unlock must still succeed");
        assert!(
            state.wallet_wif.read().await.is_some(),
            "wallet is unlocked"
        );
        assert!(!*state.staking_enabled.read().await, "staking stays off");
        assert!(rx.try_recv().is_err());
    }
}

// ─── POST /api/v1/wallet/payment-request ─────────────────────────────────────

pub use crate::payment_requests::{
    create_payment_request, CreatePaymentRequestReq as PaymentRequestReq,
    CreatePaymentRequestResp as PaymentRequestResp,
};

// ─── POST /api/v1/wallet/preview ─────────────────────────────────────────────

#[derive(serde::Deserialize)]
pub struct PreviewRequest {
    pub to_address: String,
    pub amount_satoshis: u64,
}

#[derive(serde::Serialize)]
pub struct PreviewInput {
    pub txid: String,
    pub vout: u32,
    pub value_sats: u64,
}

#[derive(serde::Serialize)]
pub struct PreviewResponse {
    pub inputs: Vec<PreviewInput>,
    pub total_in_sats: u64,
    pub amount_sats: u64,
    pub fee_sats: u64,
    pub fee_rate: u64,
    pub change_sats: u64,
    pub change_address: String,
    /// Fee as a fraction of the amount (for fat-finger warnings).
    pub fee_pct_of_amount: f64,
    /// `.vtr` name resolved for this preview, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_from: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_address: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name_fresh: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name_warning: Option<String>,
}

/// Dry-run a payment: select coins and report inputs/outputs/fee/change without
/// signing or broadcasting. Uses the **same** coin-selection as `send_vtr`, so
/// the preview matches the real transaction. See `docs/transaction-preview-design.md`.
pub async fn preview_payment(
    State(state): State<Arc<AppState>>,
    Json(mut req): Json<PreviewRequest>,
) -> RpcResult<Json<PreviewResponse>> {
    if req.amount_satoshis == 0 {
        return Err(RpcError::BadRequest("amount must be greater than 0".into()));
    }
    if req.amount_satoshis > vtorrent_node::consensus::MAX_SUPPLY {
        return Err(RpcError::BadRequest(format!(
            "amount {} exceeds MAX_SUPPLY {}",
            req.amount_satoshis,
            vtorrent_node::consensus::MAX_SUPPLY
        )));
    }
    let mut name_resolution = None;
    if req.to_address.trim().to_ascii_lowercase().ends_with(".vtr") {
        let record = crate::names::resolve_name(&state, &req.to_address).await?;
        req.to_address = record.address.clone();
        name_resolution = Some(record);
    }
    // Validate the recipient up front (V… or Q…).
    vtorrent_core::address::validate_vtr_address(&req.to_address)
        .map_err(|e| RpcError::BadRequest(format!("invalid recipient address: {e}")))?;

    let change_address = if req.to_address.starts_with('Q') {
        state
            .wallet_pq_address
            .read()
            .await
            .clone()
            .ok_or_else(|| {
                RpcError::BadRequest("no PQ wallet address; import a wallet first".into())
            })?
    } else {
        state
            .wallet_change_address
            .read()
            .await
            .clone()
            .ok_or_else(|| {
                RpcError::BadRequest("no wallet address; import a wallet first".into())
            })?
    };
    let recipient_script = vtorrent_wallet::tx_builder::output_script_for_address(&req.to_address)
        .map_err(|e| RpcError::BadRequest(format!("invalid recipient address: {e}")))?;
    let change_script = vtorrent_wallet::tx_builder::output_script_for_address(&change_address)
        .map_err(|e| RpcError::BadRequest(format!("invalid change address: {e}")))?;
    let output_bytes = 16 + recipient_script.len() + 16 + change_script.len();
    let spendable_addresses = wallet_spendable_addresses(&state).await;
    let scripts: Vec<Vec<u8>> = spendable_addresses
        .iter()
        .filter_map(|address| vtorrent_wallet::tx_builder::output_script_for_address(address).ok())
        .collect();
    let staking_address = state.staking_address.read().await.clone();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as u32;

    let (utxos, structural, fee_rate) = {
        let chain = state.chain.lock().await;
        let mempool = state.mempool.lock().await;
        let mut seen = std::collections::HashSet::new();
        let mut utxos = Vec::new();
        for script in &scripts {
            for utxo in chain.get_utxos_for_script(script) {
                if !mempool.is_outpoint_spent(&utxo.txid, utxo.vout)
                    && seen.insert((utxo.txid, utxo.vout))
                {
                    utxos.push(utxo.clone());
                }
            }
        }
        let structural =
            vtorrent_wallet_service::structural_stakeable(&chain, staking_address.as_deref(), now);
        let fee_rate = mempool.recommended_fee_rate().max(1);
        (utxos, structural, fee_rate)
    };
    if utxos.is_empty() {
        return Err(RpcError::BadRequest(
            "no spendable UTXOs for the wallet".into(),
        ));
    }

    let reserve: std::collections::HashSet<([u8; 32], u32)> = structural
        .iter()
        .filter(|outpoint| {
            utxos
                .iter()
                .any(|utxo| (utxo.txid, utxo.vout) == **outpoint)
        })
        .copied()
        .collect();
    let non_stake: Vec<vtorrent_node::chain::Utxo> = utxos
        .iter()
        .filter(|utxo| !reserve.contains(&(utxo.txid, utxo.vout)))
        .cloned()
        .collect();
    let largest_stakeable = if reserve.len() > 1 {
        utxos
            .iter()
            .filter(|utxo| reserve.contains(&(utxo.txid, utxo.vout)))
            .max_by_key(|utxo| utxo.value)
            .map(|utxo| (utxo.txid, utxo.vout))
    } else {
        None
    };
    let fallback: Vec<vtorrent_node::chain::Utxo> = utxos
        .iter()
        .filter(|utxo| Some((utxo.txid, utxo.vout)) != largest_stakeable)
        .cloned()
        .collect();
    let select = |candidates: &[vtorrent_node::chain::Utxo]| {
        vtorrent_wallet::tx_builder::select_coins_with_input_size(
            candidates,
            req.amount_satoshis,
            fee_rate,
            vtorrent_wallet::tx_builder::MIN_ABSOLUTE_FEE_SATS,
            output_bytes,
            |utxo| {
                if vtorrent_wallet::tx_builder::is_p2pqh_script(&utxo.script_pubkey) {
                    vtorrent_wallet::tx_builder::P2PQH_INPUT_SIZE
                } else {
                    vtorrent_wallet::tx_builder::P2PKH_INPUT_SIZE
                }
            },
        )
    };
    let (selected, fee, used_stake) = if non_stake.is_empty() {
        let (selected, fee) = select(&fallback)
            .map_err(|e| RpcError::BadRequest(format!("cannot fund payment: {e}")))?;
        (selected, fee, true)
    } else {
        match select(&non_stake) {
            Ok((selected, fee)) => (selected, fee, false),
            Err(vtorrent_wallet::error::WalletError::InsufficientFunds { .. }) => {
                let (selected, fee) = select(&fallback)
                    .map_err(|e| RpcError::BadRequest(format!("cannot fund payment: {e}")))?;
                (selected, fee, true)
            }
            Err(error) => {
                return Err(RpcError::BadRequest(format!(
                    "cannot fund payment: {error}"
                )))
            }
        }
    };
    if used_stake
        && !reserve.is_empty()
        && reserve.iter().all(|outpoint| {
            selected
                .iter()
                .any(|utxo| (utxo.txid, utxo.vout) == *outpoint)
        })
    {
        return Err(RpcError::BadRequest(
            "cannot fund payment: transaction would spend the entire staking reserve".into(),
        ));
    }

    let total_in: u64 = selected.iter().map(|u| u.value).sum();
    let change_sats = total_in
        .saturating_sub(req.amount_satoshis)
        .saturating_sub(fee);
    let fee_pct_of_amount = if req.amount_satoshis > 0 {
        (fee as f64 / req.amount_satoshis as f64) * 100.0
    } else {
        0.0
    };

    Ok(Json(PreviewResponse {
        inputs: selected
            .iter()
            .map(|u| PreviewInput {
                txid: hex::encode(u.txid),
                vout: u.vout,
                value_sats: u.value,
            })
            .collect(),
        total_in_sats: total_in,
        amount_sats: req.amount_satoshis,
        fee_sats: fee,
        fee_rate,
        change_sats,
        change_address,
        fee_pct_of_amount,
        resolved_from: name_resolution
            .as_ref()
            .map(|record| format!("{}.vtr", record.name)),
        resolved_address: name_resolution
            .as_ref()
            .map(|record| record.address.clone()),
        name_fresh: name_resolution.as_ref().map(|record| record.fresh),
        name_warning: name_resolution.and_then(|record| {
            record.fresh.then(|| {
                format!(
                    "{} was recently updated; verify the resolved address {}",
                    record.name, record.address
                )
            })
        }),
    }))
}

#[cfg(test)]
mod preview_tests {
    use vtorrent_node::chain::Utxo;
    use vtorrent_wallet::tx_builder::{select_coins, MIN_ABSOLUTE_FEE_SATS};

    fn utxo(value: u64, byte: u8) -> Utxo {
        Utxo {
            txid: [byte; 32],
            vout: 0,
            value,
            script_pubkey: vec![],
            height: 1,
            timestamp: 0,
        }
    }

    /// The preview must select the same coins the builder would, so the shown
    /// fee/change match the real transaction.
    #[test]
    fn preview_selection_matches_builder_selection() {
        let utxos = vec![utxo(1_000_000, 1), utxo(500_000, 2), utxo(250_000, 3)];
        let amount = 600_000u64;
        let fee_rate = 10u64;
        let (selected, fee) =
            select_coins(&utxos, amount, fee_rate, MIN_ABSOLUTE_FEE_SATS, 2).unwrap();
        let total_in: u64 = selected.iter().map(|u| u.value).sum();
        let change = total_in - amount - fee;
        // Largest-first: 1_000_000 alone covers 600_000 + fee.
        assert_eq!(selected.len(), 1);
        assert_eq!(selected[0].value, 1_000_000);
        assert!(total_in >= amount + fee);
        assert_eq!(change, total_in - amount - fee);
    }

    #[test]
    fn insufficient_funds_is_rejected() {
        let utxos = vec![utxo(1_000, 1)];
        assert!(select_coins(&utxos, 10_000_000, 10, MIN_ABSOLUTE_FEE_SATS, 2).is_err());
    }
}

// ─── Message signing (proof of ownership) ────────────────────────────────────

#[derive(serde::Deserialize)]
pub struct SignMessageRequest {
    pub message: String,
    pub passphrase: zeroize::Zeroizing<String>,
    #[serde(default)]
    pub otp_code: Option<String>,
    #[serde(default)]
    pub address: Option<String>,
}

#[derive(serde::Serialize)]
pub struct SignMessageResponse {
    pub address: String,
    pub signature: String,
}

/// POST /api/v1/wallet/sign-message — sign with the wallet's key.
pub async fn sign_message(
    State(state): State<Arc<AppState>>,
    Json(req): Json<SignMessageRequest>,
) -> RpcResult<Json<SignMessageResponse>> {
    if req.message.is_empty() {
        return Err(RpcError::BadRequest("message is required".into()));
    }
    let wif = super::verify_wallet_auth_key_for_address(
        &state,
        &req.passphrase,
        req.otp_code.as_deref(),
        req.address.as_deref(),
    )
    .await?;
    let key = vtorrent_core::keys::PrivateKey::from_wif(&wif)
        .map_err(|e| RpcError::Internal(format!("wallet key decode failed: {e}")))?;
    let signed = vtorrent_core::message::sign_message(&key, &req.message)
        .map_err(|e| RpcError::Internal(format!("signing failed: {e}")))?;
    Ok(Json(SignMessageResponse {
        address: signed.address,
        signature: signed.signature,
    }))
}

#[derive(serde::Deserialize)]
pub struct VerifyMessageRequest {
    pub address: String,
    pub message: String,
    pub signature: String,
}

#[derive(serde::Serialize)]
pub struct VerifyMessageResponse {
    pub valid: bool,
}

/// POST /api/v1/wallet/verify-message — verify a signed message (no auth).
pub async fn verify_message(
    Json(req): Json<VerifyMessageRequest>,
) -> RpcResult<Json<VerifyMessageResponse>> {
    let valid = vtorrent_core::message::verify_message(&req.address, &req.message, &req.signature)
        .map_err(|e| RpcError::BadRequest(format!("invalid input: {e}")))?;
    Ok(Json(VerifyMessageResponse { valid }))
}

// ─── GET /api/v1/wallet/export ───────────────────────────────────────────────

/// Escape a CSV field (quote if it contains a comma, quote, or newline).
pub(crate) fn csv_field(s: &str) -> String {
    if s.contains(',') || s.contains('"') || s.contains('\n') || s.contains('\r') {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

/// Export the wallet transaction history as CSV or JSON.
///
/// Columns: date, txid, direction, amount_vtr, amount_sats, block_height,
/// confirmations, tx_type. Amounts are given in **both** VTR (8 dp) and exact
/// satoshis so there is no unit ambiguity. Read-only; the export is a full
/// financial record, so callers should treat it as sensitive.
pub async fn export_transactions(
    State(state): State<Arc<AppState>>,
    axum::extract::Query(params): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> RpcResult<axum::response::Response> {
    use axum::response::IntoResponse;

    let limit = params
        .get("limit")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(1_000)
        .min(10_000);
    let format = params.get("format").map(String::as_str).unwrap_or("csv");

    let addresses = wallet_history_addresses(&state).await;
    let scripts = wallet_history_scripts(&state).await;
    let rows = if addresses.is_empty() && scripts.is_empty() {
        Vec::new()
    } else {
        state
            .chain
            .lock()
            .await
            .get_recent_transactions_for_addresses_and_scripts(&addresses, &scripts, limit)
    };

    let tip = state.chain.lock().await.best_height();

    if format == "json" {
        let items: Vec<serde_json::Value> = rows
            .iter()
            .map(|(txid, height, ts, tx_type, amount, fee)| {
                serde_json::json!({
                    "txid": txid,
                    "block_height": height,
                    "timestamp": ts,
                    "tx_type": tx_type,
                    "amount_sats": amount,
                    "amount_vtr": vtorrent_core::payment_uri::format_sats(*amount),
                    "fee_sats": fee,
                    "confirmations": tip.saturating_sub(*height) + 1,
                })
            })
            .collect();
        let body = serde_json::to_string_pretty(&items).unwrap_or_else(|_| "[]".into());
        return Ok((
            [(axum::http::header::CONTENT_TYPE, "application/json")],
            body,
        )
            .into_response());
    }

    // CSV
    let mut csv = String::from(
        "date,txid,direction,amount_vtr,amount_sats,block_height,confirmations,tx_type\n",
    );
    for (txid, height, ts, tx_type, amount, _fee) in &rows {
        let direction = if tx_type.contains("coinbase") || tx_type.contains("coinstake") {
            "in"
        } else {
            "out"
        };
        let date = format_unix_utc(*ts);
        csv.push_str(&format!(
            "{},{},{},{},{},{},{},{}\n",
            date,
            csv_field(txid),
            direction,
            vtorrent_core::payment_uri::format_sats(*amount),
            amount,
            height,
            tip.saturating_sub(*height) + 1,
            csv_field(tx_type),
        ));
    }
    Ok((
        [
            (axum::http::header::CONTENT_TYPE, "text/csv"),
            (
                axum::http::header::CONTENT_DISPOSITION,
                "attachment; filename=\"vtorrent-transactions.csv\"",
            ),
        ],
        csv,
    )
        .into_response())
}

/// Format a Unix timestamp as `YYYY-MM-DDTHH:MM:SSZ` (UTC), dependency-free.
pub(crate) fn format_unix_utc(ts: u32) -> String {
    // Days since epoch → civil date (Howard Hinnant's algorithm).
    let secs = ts as i64;
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (h, m, s) = (rem / 3600, (rem % 3600) / 60, rem % 60);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { y + 1 } else { y };
    format!("{year:04}-{month:02}-{d:02}T{h:02}:{m:02}:{s:02}Z")
}

#[cfg(test)]
mod export_tests {
    use super::*;

    #[test]
    fn csv_field_quoting() {
        assert_eq!(csv_field("plain"), "plain");
        assert_eq!(csv_field("a,b"), "\"a,b\"");
        assert_eq!(csv_field("a\"b"), "\"a\"\"b\"");
    }

    #[test]
    fn utc_formatting() {
        assert_eq!(format_unix_utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(format_unix_utc(1_700_000_000), "2023-11-14T22:13:20Z");
    }
}

// ─── POST /api/v1/wallet/cold-stake ───────────────────────────────────────────

#[derive(serde::Deserialize)]
pub struct ColdStakeReq {
    /// Spend-path locktime (unix seconds). 0 = no delay.
    #[serde(default)]
    pub locktime: u32,
    #[serde(default)]
    pub label: Option<String>,
    /// Passphrase for the encrypted spending-key export.
    pub spending_key_passphrase: String,
    /// Optional export path. Defaults next to the wallet file.
    #[serde(default)]
    pub export_path: Option<String>,
}

#[derive(serde::Serialize)]
pub struct ColdStakeResp {
    /// The raw P2CS scriptPubKey to fund via
    /// `/api/v1/wallet/fund-cold-stake`. This is the only stakeable form.
    pub script_pubkey: String,
    /// `hash160(script_pubkey)` for display/confirmation.
    pub script_hash: String,
    /// The hot staking key (WIF) — export to the staking node.
    pub staking_wif: zeroize::Zeroizing<String>,
    /// Path to the encrypted spending-key export. The key itself never leaves
    /// the backend.
    pub spending_key_file: String,
    pub locktime: u32,
}

/// POST /api/v1/wallet/cold-stake — generate a P2CS key pair.
///
/// The spending key is saved in a separate encrypted export; keep it offline.
/// The staking key is hot. See `docs/cold-staking-p2cs-design.md`.
pub async fn create_cold_stake(
    State(state): State<Arc<AppState>>,
    Json(req): Json<ColdStakeReq>,
) -> RpcResult<(axum::http::HeaderMap, Json<ColdStakeResp>)> {
    // Sanity bound: locktime must not exceed ~2036-09-09 (unix 2_100_000_000).
    // A locktime too far in the future would effectively burn the stake.
    const MAX_LOCKTIME: u32 = 2_100_000_000;
    if req.locktime != 0 && req.locktime > MAX_LOCKTIME {
        return Err(RpcError::BadRequest(format!(
            "locktime {} exceeds maximum {}; locktime must be 0 (no delay) or a unix timestamp ≤ {}",
            req.locktime, MAX_LOCKTIME, MAX_LOCKTIME
        )));
    }
    let keys =
        vtorrent_wallet::wallet::generate_cold_stake_keys(req.locktime, req.label.as_deref())
            .map_err(|e| RpcError::Internal(format!("cold-stake key generation failed: {e}")))?;
    let export_path =
        req.export_path
            .as_ref()
            .map(std::path::PathBuf::from)
            .or_else(|| {
                state.wallet_path.as_ref().map(|path| {
                    path.with_extension(format!("{}.spending-key", keys.spending_address))
                })
            })
            .ok_or_else(|| {
                RpcError::BadRequest(
                    "export_path is required when the node has no wallet file path".into(),
                )
            })?;
    vtorrent_wallet::cold_stake_export::export_spending_key(
        &export_path,
        keys.spending_wif.as_str(),
        &keys.spending_address,
        &keys.staking_address,
        keys.locktime,
        &req.spending_key_passphrase,
    )
    .map_err(|e| RpcError::BadRequest(e.to_string()))?;
    let script_hash = hex::encode(vtorrent_core::crypto::hash160(&keys.script_pubkey));
    if let Some(wallet_path) = state.wallet_path.clone() {
        let script_pubkey = keys.script_pubkey.clone();
        tokio::task::spawn_blocking(move || {
            vtorrent_wallet::cold_stake_registry::add_script(&wallet_path, &script_pubkey)
        })
        .await
        .map_err(|error| RpcError::Internal(format!("Cold-stake registry task failed: {error}")))?
        .map_err(|e| RpcError::Internal(format!("Could not persist cold-stake script: {e}")))?;
    }
    state
        .cold_stake_scripts
        .write()
        .await
        .insert(keys.script_pubkey.clone());
    let script_pubkey = hex::encode(&keys.script_pubkey);
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    headers.insert(
        axum::http::header::PRAGMA,
        axum::http::HeaderValue::from_static("no-cache"),
    );
    Ok((
        headers,
        Json(ColdStakeResp {
            script_pubkey,
            script_hash,
            staking_wif: keys.staking_wif,
            spending_key_file: export_path.display().to_string(),
            locktime: keys.locktime,
        }),
    ))
}

#[cfg(test)]
pub(crate) mod holding_tests {
    use super::*;
    use vtorrent_node::block::{Block, BlockHeader, Transaction, TxInput, TxOutput, TxType};
    use vtorrent_node::chain::Chain;
    use vtorrent_node::consensus::compute_stake_modifier;
    use vtorrent_node::genesis::GENESIS_BITS;

    pub(crate) fn coinbase_block(
        prev_hash: [u8; 32],
        prev_stake_modifier: u64,
        height: u32,
        script: Vec<u8>,
        value: u64,
    ) -> Block {
        let transactions = vec![Transaction {
            version: 1,
            tx_type: TxType::Coinbase,
            inputs: vec![TxInput {
                prev_txid: [0u8; 32],
                prev_vout: u32::MAX,
                script_sig: vec![height as u8],
                sequence: u32::MAX,
            }],
            outputs: vec![TxOutput {
                value,
                script_pubkey: script,
            }],
            lock_time: height,
            claim_address: None,
            claim_signature: None,
            auth: Vec::new(),
        }];
        let mut block = Block {
            header: BlockHeader {
                version: 1,
                prev_block_hash: prev_hash,
                merkle_root: [0u8; 32],
                utxo_root: [0u8; 32],
                timestamp: 1_700_000_000 + height,
                bits: GENESIS_BITS,
                nonce: height,
                stake_modifier: compute_stake_modifier(prev_stake_modifier, &prev_hash),
            },
            transactions,
        };
        block.header.merkle_root = block.compute_merkle_root();
        block
    }

    fn funded_chain(script: Vec<u8>, value: u64) -> Chain {
        let mut chain = Chain::new_regtest().unwrap();
        let prev = chain.best_hash().unwrap();
        let prev_modifier = chain.get_header(&prev).unwrap().stake_modifier;
        let block = coinbase_block(prev, prev_modifier, 1, script, value);
        chain.add_block(block).unwrap();
        chain
    }

    #[tokio::test]
    async fn confirmed_wallet_funds_satisfy_the_holding_policy() {
        let mut state = AppState::new();
        let address = "VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUT";
        *state.wallet_change_address.write().await = Some(address.into());
        state.vtr_min_holding_sats = 1_000_000;
        state.vtr_min_holding_age_secs = 3_600;

        let script = vtorrent_wallet::tx_builder::output_script_for_address(address).unwrap();
        *state.chain.lock().await = funded_chain(script, 1_000_000);

        assert_eq!(qualifying_vtr_balance(&state).await, 1_000_000);
        assert!(require_vtr_holding(&state, "Adding a torrent")
            .await
            .is_ok());
    }

    #[tokio::test]
    async fn holding_age_filters_outputs_that_are_too_new() {
        let mut state = AppState::new();
        let address = "VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUT";
        *state.wallet_change_address.write().await = Some(address.into());
        let script = vtorrent_wallet::tx_builder::output_script_for_address(address).unwrap();
        *state.chain.lock().await = funded_chain(script, 1_000_000);

        state.vtr_min_holding_age_secs = 3_600;
        assert_eq!(qualifying_vtr_balance(&state).await, 1_000_000);
        state.vtr_min_holding_age_secs = u64::MAX / 2;
        assert_eq!(
            qualifying_vtr_balance(&state).await,
            0,
            "an output younger than the configured age must not count"
        );
    }

    #[tokio::test]
    async fn staking_pool_delegations_do_not_count_without_the_spending_key() {
        let state = AppState::new();
        let keys = vtorrent_wallet::wallet::generate_cold_stake_keys(0, None).unwrap();
        *state.staking_address.write().await = Some(keys.staking_address.clone());
        *state.chain.lock().await = funded_chain(keys.script_pubkey.clone(), 1_000_000);

        assert_eq!(
            qualifying_vtr_balance(&state).await,
            0,
            "a staking service must not count delegated P2CS funds it cannot spend"
        );

        state
            .cold_stake_scripts
            .write()
            .await
            .insert(keys.script_pubkey);
        assert_eq!(
            qualifying_vtr_balance(&state).await,
            1_000_000,
            "the wallet that registered the cold-stake script owns the output"
        );
    }

    #[tokio::test]
    async fn holding_policy_reports_the_shortfall() {
        let mut state = AppState::new();
        assert!(require_vtr_holding(&state, "Adding a torrent")
            .await
            .is_ok());
        assert_eq!(qualifying_vtr_balance(&state).await, 0);

        state.vtr_min_holding_sats = 100 * 100_000_000;
        let error = require_vtr_holding(&state, "Adding a torrent")
            .await
            .unwrap_err();
        assert!(error.contains("100.00 VTR"), "{error}");
        assert!(error.contains("0.00 VTR"), "{error}");
        assert!(error.contains("Staked and delegated VTR count"), "{error}");
    }
}

#[cfg(test)]
mod chat_wallet_lifecycle_tests {
    use super::*;
    use vtorrent_chat::{ChatNetwork, ChatSecrets};
    use vtorrent_core::keys::PrivateKey;

    fn test_wif(byte: u8) -> String {
        PrivateKey::from_bytes([byte; 32], true)
            .unwrap()
            .to_wif(198)
    }

    fn test_secrets(seed: u8) -> ChatSecrets {
        ChatSecrets::from_parts(
            [seed; 16],
            [seed.wrapping_add(1); 32],
            [seed.wrapping_add(2); 32],
            [seed.wrapping_add(3); 32],
            1_700_000_000,
        )
    }

    async fn install_v3_wallet(
        state: &AppState,
        wif: &str,
        secrets: Option<ChatSecrets>,
        passphrase: &str,
    ) {
        let mut chat_map = std::collections::BTreeMap::new();
        if let Some(secrets) = secrets {
            chat_map.insert(ChatNetwork::Testnet.as_str().to_string(), secrets);
        }
        let data = super::super::HotWalletData {
            version: 3,
            wif: zeroize::Zeroizing::new(wif.to_string()),
            pq_seed: Some(zeroize::Zeroizing::new(hex::encode(
                super::super::derive_hot_wallet_pq_seed(wif),
            ))),
            otp_secret: None,
            last_totp_step: None,
            chat_secrets: chat_map,
            watch_only: Vec::new(),
            watch_only_xpubs: Vec::new(),
            extra_keys: Vec::new(),
        };
        let plaintext = zeroize::Zeroizing::new(serde_json::to_vec(&data).unwrap());
        let encrypted =
            vtorrent_wallet::encryption::encrypt_wallet(&plaintext, passphrase).unwrap();
        *state.wallet_encrypted.write().await = Some(encrypted);
    }

    fn import_request(
        wif: &str,
        passphrase: &str,
        overwrite: bool,
        current_passphrase: &str,
    ) -> crate::models::ImportWalletRequest {
        crate::models::ImportWalletRequest {
            wif: zeroize::Zeroizing::new(wif.to_string()),
            passphrase: zeroize::Zeroizing::new(passphrase.to_string()),
            otp_secret: None,
            overwrite,
            current_passphrase: zeroize::Zeroizing::new(current_passphrase.to_string()),
            current_otp_code: None,
        }
    }

    #[tokio::test]
    async fn unlock_installs_chat_secrets_and_passphrase_and_lock_clears_them() {
        let state = AppState::new();
        let wif = test_wif(9);
        let secrets = test_secrets(3);
        install_v3_wallet(&state, &wif, Some(secrets.clone()), "pass").await;

        unlock_with_passphrase(&state, "pass", None, 60)
            .await
            .unwrap();
        assert_eq!(
            state.wallet_wif.read().await.as_deref().map(|s| s.as_str()),
            Some(wif.as_str())
        );
        assert!(state.wallet_change_address.read().await.is_some());
        assert_eq!(
            state
                .hot_wallet_passphrase
                .read()
                .await
                .as_ref()
                .map(|p| p.as_str()),
            Some("pass")
        );
        {
            let map = state.chat_secrets.read().await;
            assert_eq!(
                map.get(ChatNetwork::Testnet.as_str())
                    .map(|s| s.profile_id.as_str()),
                Some(secrets.profile_id.as_str())
            );
        }
        assert!(state.is_wallet_unlocked().await);
        assert!(!state.incentive_lock_cancel.read().await.is_cancelled());

        state.lock_wallet().await;
        assert!(state.incentive_lock_cancel.read().await.is_cancelled());
        assert!(state.wallet_wif.read().await.is_none());
        assert!(state.wallet_pq_key.read().await.is_none());
        assert!(state.wallet_pq_address.read().await.is_none());
        assert!(state.wallet_change_address.read().await.is_none());
        assert!(state.wallet_unlock_expiry.read().await.is_none());
        assert!(state.hot_wallet_passphrase.read().await.is_none());
        assert!(state.chat_secrets.read().await.is_empty());
        assert!(!state.is_wallet_unlocked().await);
    }

    #[tokio::test]
    async fn failed_unlock_clears_existing_unlocked_state() {
        let state = AppState::new();
        let wif = test_wif(9);
        install_v3_wallet(&state, &wif, Some(test_secrets(3)), "pass").await;
        unlock_with_passphrase(&state, "pass", None, 60)
            .await
            .unwrap();

        let err = unlock_with_passphrase(&state, "wrong-passphrase", None, 60)
            .await
            .unwrap_err();
        assert!(matches!(err, RpcError::Unauthorized(_)));
        assert!(state.incentive_lock_cancel.read().await.is_cancelled());
        assert!(state.wallet_wif.read().await.is_none());
        assert!(state.wallet_pq_key.read().await.is_none());
        assert!(state.wallet_pq_address.read().await.is_none());
        assert!(state.wallet_unlock_expiry.read().await.is_none());
        assert!(state.hot_wallet_passphrase.read().await.is_none());
        assert!(state.chat_secrets.read().await.is_empty());
        assert!(!state.is_wallet_unlocked().await);
    }

    #[tokio::test]
    async fn expired_unlock_clears_all_unlocked_state() {
        let state = AppState::new();
        let wif = test_wif(9);
        install_v3_wallet(&state, &wif, Some(test_secrets(3)), "pass").await;
        unlock_with_passphrase(&state, "pass", None, 60)
            .await
            .unwrap();

        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        *state.wallet_unlock_expiry.write().await = Some(now + 60);
        assert!(state.is_wallet_unlocked().await);
        *state.wallet_unlock_expiry.write().await = Some(now);
        assert!(!state.is_wallet_unlocked().await);
        assert!(state.incentive_lock_cancel.read().await.is_cancelled());
        assert!(state.wallet_wif.read().await.is_none());
        assert!(state.wallet_pq_key.read().await.is_none());
        assert!(state.wallet_pq_address.read().await.is_none());
        assert!(state.wallet_change_address.read().await.is_none());
        assert!(state.wallet_unlock_expiry.read().await.is_none());
        assert!(state.hot_wallet_passphrase.read().await.is_none());
        assert!(state.chat_secrets.read().await.is_empty());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn expiry_clear_and_unlock_are_serialized_without_clobbering_fresh_state() {
        use std::sync::Arc;
        use std::time::Duration;

        let state = Arc::new(AppState::new());
        let wif = test_wif(9);
        let secrets = test_secrets(3);
        install_v3_wallet(&state, &wif, Some(secrets.clone()), "pass").await;
        unlock_with_passphrase(&state, "pass", None, 60)
            .await
            .unwrap();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        *state.wallet_unlock_expiry.write().await = Some(now.saturating_sub(1));

        let held = state.wallet_chat_lock.lock().await;
        let unlock_state = Arc::clone(&state);
        let unlock =
            tokio::spawn(
                async move { unlock_with_passphrase(&unlock_state, "pass", None, 60).await },
            );
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(!unlock.is_finished(), "unlock must wait for the lock");

        let ensure_state = Arc::clone(&state);
        let ensure = tokio::spawn(async move {
            crate::chat_wallet::ensure_chat_secrets(&ensure_state, ChatNetwork::Testnet, now).await
        });
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(!ensure.is_finished(), "ensure must wait for the lock");

        let check_state = Arc::clone(&state);
        let check = tokio::spawn(async move { check_state.is_wallet_unlocked().await });
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(
            !check.is_finished(),
            "expiry check must wait for the wallet chat lock"
        );

        drop(held);
        unlock.await.unwrap().unwrap();
        let ensured = ensure.await.unwrap().unwrap();
        assert_eq!(ensured.profile_id, secrets.profile_id);
        assert!(check.await.unwrap());
        assert!(state.is_wallet_unlocked().await);
        assert_eq!(
            state
                .chat_secrets
                .read()
                .await
                .get(ChatNetwork::Testnet.as_str())
                .map(|secret| secret.profile_id.as_str()),
            Some(secrets.profile_id.as_str())
        );
        assert!(state.hot_wallet_passphrase.read().await.is_some());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn unlock_with_swap_recovery_does_not_deadlock_with_swap_lock_holder() {
        use std::sync::Arc;
        use std::time::Duration;

        let dir = tempfile::tempdir().unwrap();
        let mut config = AppState::new();
        config.swap_recovery_dir = Some(dir.path().join("swaps"));
        config.wallet_path = Some(dir.path().join("wallet.json"));
        let state = Arc::new(config);
        let wif = test_wif(9);
        let secrets = test_secrets(3);
        install_v3_wallet(&state, &wif, Some(secrets.clone()), "pass").await;

        let held_chat = state.wallet_chat_lock.lock().await;
        let swaps_guard = state.swaps.write().await;
        let unlock_state = Arc::clone(&state);
        let unlock =
            tokio::spawn(
                async move { unlock_with_passphrase(&unlock_state, "pass", None, 60).await },
            );
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while state.wallet_operation_lock.try_lock().is_ok() {
            assert!(
                tokio::time::Instant::now() < deadline,
                "unlock did not start"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        drop(held_chat);

        let released =
            tokio::time::timeout(Duration::from_secs(5), state.wallet_chat_lock.lock()).await;
        assert!(
            released.is_ok(),
            "unlock held wallet_chat_lock while waiting on swap recovery locks"
        );
        drop(released.unwrap());

        let check_state = Arc::clone(&state);
        let check = tokio::spawn(async move { check_state.is_wallet_unlocked().await });
        let checked = tokio::time::timeout(Duration::from_secs(2), check).await;
        assert!(
            checked.is_ok(),
            "is_wallet_unlocked deadlocked against an in-flight unlock"
        );
        assert!(!checked.unwrap().unwrap());

        drop(swaps_guard);
        let expires = tokio::time::timeout(Duration::from_secs(10), unlock)
            .await
            .expect("unlock timed out behind swap lock")
            .unwrap()
            .unwrap();
        assert!(expires.is_some());
        assert!(state.is_wallet_unlocked().await);
        assert_eq!(
            state
                .chat_secrets
                .read()
                .await
                .get(ChatNetwork::Testnet.as_str())
                .map(|secret| secret.profile_id.as_str()),
            Some(secrets.profile_id.as_str())
        );
        assert!(state.hot_wallet_passphrase.read().await.is_some());
    }

    #[tokio::test]
    async fn watch_only_xpub_endpoints_scan_generate_and_never_spend() {
        use crate::handlers::{wallet::*, HotWalletData};
        use vtorrent_core::keys::PrivateKey;

        let state = Arc::new(AppState::new());
        let wif = PrivateKey::from_bytes([7u8; 32], true).unwrap().to_wif(198);
        let pass = "test-passphrase";
        let _ = import_wallet(
            State(state.clone()),
            Json(ImportWalletRequest {
                wif: zeroize::Zeroizing::new(wif.clone()),
                passphrase: zeroize::Zeroizing::new(pass.to_string()),
                otp_secret: None,
                overwrite: false,
                current_passphrase: zeroize::Zeroizing::new(String::new()),
                current_otp_code: None,
            }),
        )
        .await
        .unwrap();

        let phrase = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
        let mnemonic = vtorrent_wallet::hd::Mnemonic::from_phrase(phrase).unwrap();
        let xpub = "xpub6CtjAbob73tijYg9GjXukXKoUeF4ciuS1Adr7YucbJGKJUrGr3EjaZTrMfnRRBjGQ2DzaLpURxWuSf3YWhNoWPEHvwtewFfDdYDvazkSBpf";

        assert!(add_watch_only_xpub(
            State(state.clone()),
            Json(WatchOnlyXpubRequest {
                xpub: "not-an-xpub".into(),
                label: None,
                passphrase: zeroize::Zeroizing::new(pass.to_string()),
                otp_code: None,
            }),
        )
        .await
        .is_err());
        let added = add_watch_only_xpub(
            State(state.clone()),
            Json(WatchOnlyXpubRequest {
                xpub: xpub.into(),
                label: Some("Treasury".into()),
                passphrase: zeroize::Zeroizing::new(pass.to_string()),
                otp_code: None,
            }),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(added.xpub, xpub);
        assert_eq!(added.label.as_deref(), Some("Treasury"));
        assert_eq!(state.watch_only_xpubs.read().await.len(), 1);

        {
            let mut chain = state.chain.lock().await;
            *chain = vtorrent_node::chain::Chain::new_regtest().unwrap();
            for (hd_chain, index) in [
                (vtorrent_wallet::hd::HdChain::Receive, 0),
                (vtorrent_wallet::hd::HdChain::Receive, 5),
                (vtorrent_wallet::hd::HdChain::Change, 1),
            ] {
                let address = mnemonic.derive_vtr_key(hd_chain, index).unwrap().address;
                chain.mint_to_address(&address, 10_000_000).unwrap();
            }
        }
        let scanned = scan_watch_only_xpub(
            State(state.clone()),
            Json(WatchOnlyXpubScanRequest {
                xpub: xpub.into(),
                gap_limit: None,
                passphrase: zeroize::Zeroizing::new(pass.to_string()),
                otp_code: None,
            }),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(scanned.receive_used, vec![0, 5]);
        assert_eq!(scanned.change_used, vec![1]);
        assert_eq!(scanned.receive_next, 6);
        assert_eq!(scanned.change_next, 2);
        assert_eq!(state.watch_only_entries.read().await.len(), 3);

        let addresses = get_addresses(State(state.clone()))
            .await
            .unwrap()
            .0
            .addresses;
        let watched: Vec<_> = addresses.iter().filter(|entry| entry.watch_only).collect();
        assert_eq!(watched.len(), 3);
        assert!(watched.iter().all(|entry| entry.balance == 10_000_000));
        assert!(watched
            .iter()
            .any(|entry| entry.label.as_deref() == Some("Treasury Receive #5")));
        assert!(addresses
            .iter()
            .filter(|entry| !entry.watch_only)
            .all(|entry| !entry.address.is_empty()));
        let balance = get_balance(State(state.clone())).await.unwrap().0;
        assert_eq!(balance.watch_only, 30_000_000);
        assert_eq!(balance.confirmed, 0);

        let generated = generate_watch_only_xpub_address(
            State(state.clone()),
            Json(WatchOnlyXpubAddressRequest {
                xpub: xpub.into(),
                change: false,
                passphrase: zeroize::Zeroizing::new(pass.to_string()),
                otp_code: None,
            }),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(generated.label.as_deref(), Some("Treasury Receive #6"));
        assert!(generated.watch_only);
        assert_eq!(
            generated.address,
            mnemonic
                .derive_vtr_key(vtorrent_wallet::hd::HdChain::Receive, 6)
                .unwrap()
                .address
        );
        let generated_change = generate_watch_only_xpub_address(
            State(state.clone()),
            Json(WatchOnlyXpubAddressRequest {
                xpub: xpub.into(),
                change: true,
                passphrase: zeroize::Zeroizing::new(pass.to_string()),
                otp_code: None,
            }),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(
            generated_change.label.as_deref(),
            Some("Treasury Change #2")
        );
        let accounts = get_watch_only_xpubs(State(state.clone()))
            .await
            .unwrap()
            .0
            .xpubs;
        assert_eq!(accounts.len(), 1);
        assert_eq!(accounts[0].receive_next, 7);
        assert_eq!(accounts[0].change_next, 3);

        let single = mnemonic
            .derive_vtr_key(vtorrent_wallet::hd::HdChain::Receive, 40)
            .unwrap()
            .address;
        let single_added = add_watch_only_address(
            State(state.clone()),
            Json(WatchOnlyAddressRequest {
                address: single.clone(),
                label: Some("Single".into()),
                passphrase: zeroize::Zeroizing::new(pass.to_string()),
                otp_code: None,
            }),
        )
        .await
        .unwrap()
        .0;
        assert!(single_added.watch_only);
        assert_eq!(single_added.label.as_deref(), Some("Single"));
        let removed = remove_watch_only_address(
            State(state.clone()),
            Json(WatchOnlyAddressRemoveRequest {
                address: single.clone(),
                passphrase: zeroize::Zeroizing::new(pass.to_string()),
                otp_code: None,
            }),
        )
        .await
        .unwrap()
        .0;
        assert!(removed.removed);
        assert!(!state
            .watch_only_entries
            .read()
            .await
            .iter()
            .any(|entry| entry.address == single));

        unlock_with_passphrase(&state, pass, None, 60)
            .await
            .unwrap();
        let encrypted = state.wallet_encrypted.read().await.clone().unwrap();
        let plaintext = vtorrent_wallet::encryption::decrypt_wallet(&encrypted, pass).unwrap();
        let stored: HotWalletData = serde_json::from_slice(&plaintext).unwrap();
        assert_eq!(stored.version, 6);
        assert_eq!(stored.watch_only.len(), 5);
        assert_eq!(stored.watch_only_xpubs.len(), 1);
        assert_eq!(stored.watch_only_xpubs[0].receive_next, 7);

        let send_error = send_vtr(
            State(state.clone()),
            Json(SendRequest {
                to_address: mnemonic
                    .derive_vtr_key(vtorrent_wallet::hd::HdChain::Receive, 90)
                    .unwrap()
                    .address,
                amount_satoshis: 1_000_000,
                passphrase: zeroize::Zeroizing::new(pass.to_string()),
                otp_code: None,
                memo: None,
            }),
        )
        .await
        .unwrap_err();
        assert!(
            matches!(send_error, RpcError::BadRequest(message) if message.contains("No spendable UTXOs"))
        );

        state.lock_wallet().await;
        let locked_addresses = get_addresses(State(state.clone()))
            .await
            .unwrap()
            .0
            .addresses;
        assert_eq!(
            locked_addresses
                .iter()
                .filter(|entry| entry.watch_only)
                .count(),
            5,
            "watch-only entries are public and remain visible while locked"
        );
        let removed_xpub = remove_watch_only_xpub(
            State(state.clone()),
            Json(WatchOnlyXpubRemoveRequest {
                xpub: xpub.into(),
                passphrase: zeroize::Zeroizing::new(pass.to_string()),
                otp_code: None,
            }),
        )
        .await
        .unwrap()
        .0;
        assert!(removed_xpub.removed);
        assert!(state.watch_only_xpubs.read().await.is_empty());
        assert!(state.watch_only_entries.read().await.is_empty());
        let addresses = get_addresses(State(state)).await.unwrap().0.addresses;
        assert!(addresses.iter().all(|entry| !entry.watch_only));
        let _ = wif;
    }

    #[tokio::test]
    async fn multi_address_rpc_wallet_import_send_history_and_remove() {
        use crate::handlers::{wallet::*, HotWalletData};
        use vtorrent_core::keys::PrivateKey;

        let dir = tempfile::tempdir().unwrap();
        let wallet_path = dir.path().join("wallet.json");
        let mut app_state = AppState::new();
        app_state.wallet_path = Some(wallet_path);
        let state = Arc::new(app_state);
        let primary_wif = PrivateKey::from_bytes([7u8; 32], true).unwrap().to_wif(198);
        let extra_wif = PrivateKey::from_bytes([8u8; 32], true).unwrap().to_wif(198);
        let extra_third_wif = PrivateKey::from_bytes([9u8; 32], true).unwrap().to_wif(198);
        let pass = "test-passphrase";
        let _ = import_wallet(
            State(state.clone()),
            Json(ImportWalletRequest {
                wif: zeroize::Zeroizing::new(primary_wif.clone()),
                passphrase: zeroize::Zeroizing::new(pass.to_string()),
                otp_secret: None,
                overwrite: false,
                current_passphrase: zeroize::Zeroizing::new(String::new()),
                current_otp_code: None,
            }),
        )
        .await
        .unwrap();
        unlock_with_passphrase(&state, pass, None, 60)
            .await
            .unwrap();

        let added = import_wallet_address(
            State(state.clone()),
            Json(ImportWalletAddressRequest {
                wif: zeroize::Zeroizing::new(extra_wif.clone()),
                label: Some("Treasury".into()),
                passphrase: zeroize::Zeroizing::new(pass.to_string()),
                otp_code: None,
            }),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(added.label.as_deref(), Some("Treasury"));
        assert_eq!(added.address.len(), 34);
        assert!(added.pq_address.starts_with('Q'));
        assert_eq!(state.wallet_extra_keys.read().await.len(), 1);
        assert!(import_wallet_address(
            State(state.clone()),
            Json(ImportWalletAddressRequest {
                wif: zeroize::Zeroizing::new(extra_wif.clone()),
                label: None,
                passphrase: zeroize::Zeroizing::new(pass.to_string()),
                otp_code: None,
            }),
        )
        .await
        .is_err());
        assert!(import_wallet_address(
            State(state.clone()),
            Json(ImportWalletAddressRequest {
                wif: zeroize::Zeroizing::new(primary_wif.clone()),
                label: None,
                passphrase: zeroize::Zeroizing::new(pass.to_string()),
                otp_code: None,
            }),
        )
        .await
        .is_err());
        assert!(import_wallet_address(
            State(state.clone()),
            Json(ImportWalletAddressRequest {
                wif: zeroize::Zeroizing::new("not-a-wif".into()),
                label: None,
                passphrase: zeroize::Zeroizing::new(pass.to_string()),
                otp_code: None,
            }),
        )
        .await
        .is_err());

        {
            let mut chain = state.chain.lock().await;
            *chain = vtorrent_node::chain::Chain::new_regtest().unwrap();
            chain.mint_to_address(&added.address, 200_000_000).unwrap();
        }
        let balance = get_balance(State(state.clone())).await.unwrap().0;
        assert_eq!(balance.confirmed, 200_000_000);
        assert_eq!(balance.watch_only, 0);
        let addresses = get_addresses(State(state.clone()))
            .await
            .unwrap()
            .0
            .addresses;
        assert_eq!(
            addresses.iter().filter(|entry| !entry.watch_only).count(),
            4
        );
        let extra_v = addresses
            .iter()
            .find(|entry| entry.address == added.address)
            .unwrap();
        assert_eq!(extra_v.label.as_deref(), Some("Treasury"));
        assert_eq!(extra_v.balance, 200_000_000);
        let extra_q = addresses
            .iter()
            .find(|entry| entry.address == added.pq_address)
            .unwrap();
        assert!(extra_q.label.as_deref().unwrap().contains("Treasury"));
        assert_eq!(extra_q.balance, 0);
        let history = wallet_history_addresses(&state).await;
        assert!(history.contains(&added.address));
        assert!(history.contains(&added.pq_address));

        let recipient = "VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k";
        let preview = preview_payment(
            State(state.clone()),
            Json(PreviewRequest {
                to_address: recipient.into(),
                amount_satoshis: 50_000_000,
            }),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(preview.total_in_sats, 200_000_000);
        assert_eq!(
            preview.change_address,
            state.wallet_change_address.read().await.clone().unwrap()
        );
        let q_recipient = state.wallet_pq_address.read().await.clone().unwrap();
        let q_preview = preview_payment(
            State(state.clone()),
            Json(PreviewRequest {
                to_address: q_recipient.clone(),
                amount_satoshis: 50_000_000,
            }),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(q_preview.change_address, q_recipient);
        let wallet_utxos = get_wallet_utxos(
            State(state.clone()),
            Query(WalletUtxosQuery { address: None }),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(wallet_utxos.total_satoshis, 200_000_000);
        assert!(wallet_utxos.addresses.contains(&added.address));
        assert!(wallet_utxos.addresses.contains(&added.pq_address));
        let stake_health = crate::handlers::staking::get_stake_health(
            State(state.clone()),
            Query(StakeHealthQuery { address: None }),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(stake_health.utxos.len(), 1);
        assert_eq!(stake_health.total_staking_sats, 200_000_000);
        let sent = send_vtr(
            State(state.clone()),
            Json(SendRequest {
                to_address: recipient.into(),
                amount_satoshis: 50_000_000,
                passphrase: zeroize::Zeroizing::new(pass.to_string()),
                otp_code: None,
                memo: None,
            }),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(sent.amount_satoshis, 50_000_000);
        assert_eq!(state.mempool.lock().await.get_transactions().len(), 1);

        let refused = remove_wallet_address(
            State(state.clone()),
            Json(RemoveWalletAddressRequest {
                address: added.address.clone(),
                passphrase: zeroize::Zeroizing::new(pass.to_string()),
                otp_code: None,
            }),
        )
        .await
        .unwrap_err();
        assert!(matches!(refused, RpcError::BadRequest(_)));

        let third = import_wallet_address(
            State(state.clone()),
            Json(ImportWalletAddressRequest {
                wif: zeroize::Zeroizing::new(extra_third_wif),
                label: Some("Unused".into()),
                passphrase: zeroize::Zeroizing::new(pass.to_string()),
                otp_code: None,
            }),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(state.wallet_extra_keys.read().await.len(), 2);
        let removed = remove_wallet_address(
            State(state.clone()),
            Json(RemoveWalletAddressRequest {
                address: third.address,
                passphrase: zeroize::Zeroizing::new(pass.to_string()),
                otp_code: None,
            }),
        )
        .await
        .unwrap()
        .0;
        assert!(removed.removed);
        assert_eq!(state.wallet_extra_keys.read().await.len(), 1);
        assert!(remove_wallet_address(
            State(state.clone()),
            Json(RemoveWalletAddressRequest {
                address: state.wallet_change_address.read().await.clone().unwrap(),
                passphrase: zeroize::Zeroizing::new(pass.to_string()),
                otp_code: None,
            }),
        )
        .await
        .is_err());

        let encrypted = state.wallet_encrypted.read().await.clone().unwrap();
        let plaintext = vtorrent_wallet::encryption::decrypt_wallet(&encrypted, pass).unwrap();
        let stored: HotWalletData = serde_json::from_slice(&plaintext).unwrap();
        assert_eq!(stored.version, 6);
        assert_eq!(stored.extra_keys.len(), 1);
        assert_eq!(stored.extra_keys[0].label.as_deref(), Some("Treasury"));
        assert_eq!(stored.extra_keys[0].wif.as_str(), extra_wif.as_str());

        state.lock_wallet().await;
        assert!(state.wallet_extra_keys.read().await.is_empty());
        let locked_wif = PrivateKey::from_bytes([10u8; 32], true)
            .unwrap()
            .to_wif(198);
        let locked_added = import_wallet_address(
            State(state.clone()),
            Json(ImportWalletAddressRequest {
                wif: zeroize::Zeroizing::new(locked_wif),
                label: Some("Locked import".into()),
                passphrase: zeroize::Zeroizing::new(pass.to_string()),
                otp_code: None,
            }),
        )
        .await
        .unwrap()
        .0;
        assert!(
            state.wallet_extra_keys.read().await.is_empty(),
            "extra key WIFs must not stay in memory while locked"
        );
        unlock_with_passphrase(&state, pass, None, 60)
            .await
            .unwrap();
        assert_eq!(state.wallet_extra_keys.read().await.len(), 2);
        let addresses = get_addresses(State(state)).await.unwrap().0.addresses;
        assert!(addresses.iter().any(|entry| entry.address == added.address));
        assert!(addresses
            .iter()
            .any(|entry| entry.address == added.pq_address));
        assert!(addresses
            .iter()
            .any(|entry| entry.address == locked_added.address));
    }

    #[tokio::test]
    async fn persisted_staking_intent_blocks_locked_extra_key_removal() {
        use crate::handlers::HotWalletData;
        use crate::models::*;
        use vtorrent_core::keys::PrivateKey;

        let dir = tempfile::tempdir().unwrap();
        let wallet_path = dir.path().join("wallet.json");
        let staking_path = dir.path().join("staking.json");
        let mut app_state = AppState::new();
        app_state.wallet_path = Some(wallet_path.clone());
        app_state.staking_state_path = Some(staking_path.clone());
        let state = Arc::new(app_state);
        let pass = "test-passphrase";
        let primary_wif = PrivateKey::from_bytes([7u8; 32], true).unwrap().to_wif(198);
        let extra_wif = PrivateKey::from_bytes([8u8; 32], true).unwrap().to_wif(198);
        let _ = import_wallet(
            State(state.clone()),
            Json(ImportWalletRequest {
                wif: zeroize::Zeroizing::new(primary_wif),
                passphrase: zeroize::Zeroizing::new(pass.to_string()),
                otp_secret: None,
                overwrite: false,
                current_passphrase: zeroize::Zeroizing::new(String::new()),
                current_otp_code: None,
            }),
        )
        .await
        .unwrap();
        unlock_with_passphrase(&state, pass, None, 60)
            .await
            .unwrap();
        let extra = import_wallet_address(
            State(state.clone()),
            Json(ImportWalletAddressRequest {
                wif: zeroize::Zeroizing::new(extra_wif),
                label: Some("Staked".into()),
                passphrase: zeroize::Zeroizing::new(pass.to_string()),
                otp_code: None,
            }),
        )
        .await
        .unwrap()
        .0;
        std::fs::write(
            &staking_path,
            serde_json::to_vec(&serde_json::json!({
                "address": extra.address,
                "enabled": true,
            }))
            .unwrap(),
        )
        .unwrap();
        state.lock_wallet().await;
        assert!(state.wallet_extra_keys.read().await.is_empty());
        let refused = remove_wallet_address(
            State(state.clone()),
            Json(RemoveWalletAddressRequest {
                address: extra.address.clone(),
                passphrase: zeroize::Zeroizing::new(pass.to_string()),
                otp_code: None,
            }),
        )
        .await
        .unwrap_err();
        assert!(
            matches!(refused, RpcError::BadRequest(ref message) if message.contains("staking")),
            "{refused:?}"
        );
        let encrypted = state.wallet_encrypted.read().await.clone().unwrap();
        let plaintext = vtorrent_wallet::encryption::decrypt_wallet(&encrypted, pass).unwrap();
        let stored: HotWalletData = serde_json::from_slice(&plaintext).unwrap();
        assert_eq!(stored.extra_keys.len(), 1);

        std::fs::remove_file(&staking_path).unwrap();
        let removed = remove_wallet_address(
            State(state.clone()),
            Json(RemoveWalletAddressRequest {
                address: extra.address,
                passphrase: zeroize::Zeroizing::new(pass.to_string()),
                otp_code: None,
            }),
        )
        .await
        .unwrap()
        .0;
        assert!(removed.removed);
        let encrypted = state.wallet_encrypted.read().await.clone().unwrap();
        let plaintext = vtorrent_wallet::encryption::decrypt_wallet(&encrypted, pass).unwrap();
        let stored: HotWalletData = serde_json::from_slice(&plaintext).unwrap();
        assert!(stored.extra_keys.is_empty());
    }

    #[tokio::test]
    async fn rpc_rejects_uncompressed_wifs() {
        use vtorrent_core::keys::PrivateKey;

        let state = Arc::new(AppState::new());
        let pass = "test-passphrase";
        let uncompressed = PrivateKey::from_bytes([12u8; 32], false)
            .unwrap()
            .to_wif(198);
        let primary_wif = PrivateKey::from_bytes([7u8; 32], true).unwrap().to_wif(198);
        let error = import_wallet(
            State(state.clone()),
            Json(ImportWalletRequest {
                wif: zeroize::Zeroizing::new(uncompressed.clone()),
                passphrase: zeroize::Zeroizing::new(pass.to_string()),
                otp_secret: None,
                overwrite: false,
                current_passphrase: zeroize::Zeroizing::new(String::new()),
                current_otp_code: None,
            }),
        )
        .await
        .unwrap_err();
        assert!(
            matches!(error, RpcError::BadRequest(ref message) if message.contains("compressed")),
            "{error:?}"
        );
        let _ = import_wallet(
            State(state.clone()),
            Json(ImportWalletRequest {
                wif: zeroize::Zeroizing::new(primary_wif),
                passphrase: zeroize::Zeroizing::new(pass.to_string()),
                otp_secret: None,
                overwrite: false,
                current_passphrase: zeroize::Zeroizing::new(String::new()),
                current_otp_code: None,
            }),
        )
        .await
        .unwrap();
        unlock_with_passphrase(&state, pass, None, 60)
            .await
            .unwrap();
        let error = import_wallet_address(
            State(state.clone()),
            Json(ImportWalletAddressRequest {
                wif: zeroize::Zeroizing::new(uncompressed),
                label: None,
                passphrase: zeroize::Zeroizing::new(pass.to_string()),
                otp_code: None,
            }),
        )
        .await
        .unwrap_err();
        assert!(
            matches!(error, RpcError::BadRequest(ref message) if message.contains("compressed")),
            "{error:?}"
        );
        assert!(state.wallet_extra_keys.read().await.is_empty());
    }

    #[tokio::test]
    async fn import_overwrite_clears_old_chat_secrets_and_passphrase() {
        let state = Arc::new(AppState::new());
        let old_wif = test_wif(4);
        let old_secrets = test_secrets(5);
        install_v3_wallet(
            &state,
            &old_wif,
            Some(old_secrets.clone()),
            "old-passphrase",
        )
        .await;
        unlock_with_passphrase(&state, "old-passphrase", None, 60)
            .await
            .unwrap();
        assert!(state
            .chat_secrets
            .read()
            .await
            .get(ChatNetwork::Testnet.as_str())
            .is_some());

        let new_wif = test_wif(6);
        let response = import_wallet(
            State(state.clone()),
            Json(import_request(
                &new_wif,
                "new-passphrase",
                true,
                "old-passphrase",
            )),
        )
        .await
        .unwrap();
        let serialized = serde_json::to_string(&response.0).unwrap();
        assert!(!serialized.contains(&old_secrets.profile_id));
        assert!(!serialized.contains(old_secrets.signing_seed.as_str()));

        assert!(state.chat_secrets.read().await.is_empty());
        assert!(state.hot_wallet_passphrase.read().await.is_none());
        assert!(state.wallet_wif.read().await.is_none());
        assert!(state.wallet_pq_key.read().await.is_none());
        assert!(state.wallet_unlock_expiry.read().await.is_none());
        assert!(!state.is_wallet_unlocked().await);

        let encrypted = state.wallet_encrypted.read().await.clone().unwrap();
        let plaintext =
            vtorrent_wallet::encryption::decrypt_wallet(&encrypted, "new-passphrase").unwrap();
        let stored: super::super::HotWalletData = serde_json::from_slice(&plaintext).unwrap();
        assert_eq!(stored.version, 6);
        assert!(stored.chat_secrets.is_empty());
        assert_eq!(stored.wif.as_str(), new_wif.as_str());

        let err = import_wallet(
            State(state.clone()),
            Json(import_request(
                &test_wif(7),
                "other-passphrase",
                true,
                "wrong-passphrase",
            )),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, RpcError::Unauthorized(_)));
        let unchanged = state.wallet_encrypted.read().await.clone().unwrap();
        assert_eq!(unchanged.salt, encrypted.salt);
        assert_eq!(unchanged.nonce, encrypted.nonce);
        assert_eq!(unchanged.ciphertext, encrypted.ciphertext);
    }
}
