use axum::{extract::State, Json};

use crate::error::{RpcError, RpcResult};
use crate::models::*;
use crate::state::AppState;
use std::sync::Arc;
use vtorrent_core::time::now_secs;

pub mod admin;
pub mod blockchain;
pub mod btc;
pub mod chat;
pub mod cold_stake;
pub mod deployments;
pub mod dex;
pub mod diagnostics;
pub mod earnings;
pub mod governance;
pub mod health;
pub mod prelude;
pub mod regtest;
pub mod staking;
pub mod statement;
pub mod swap;
pub mod torrent;
pub mod torrent_catalog;
pub mod wallet;
pub mod wallet_meta;

pub use blockchain::*;
pub use btc::*;
pub use deployments::*;
pub use dex::*;
pub use diagnostics::*;
pub use earnings::*;
pub use governance::*;
pub use regtest::*;
pub use staking::*;
pub use statement::*;
pub use swap::*;
pub use torrent::*;
pub use wallet::*;
pub use wallet_meta::*;

/// Spendable wallet UTXOs after filtering mempool spends, plus the structural
/// stake reserve for the configured staking address.
pub(crate) async fn spendable_and_stakeable(
    state: &AppState,
    address: &str,
) -> (
    Vec<vtorrent_node::chain::Utxo>,
    std::collections::HashSet<([u8; 32], u32)>,
) {
    let staking_address = state.staking_address.read().await.clone();
    let now = now_secs_mock(state).await.min(u64::from(u32::MAX)) as u32;
    let (utxos, stakeable) = {
        let chain = state.chain.lock().await;
        let stakeable =
            vtorrent_wallet_service::structural_stakeable(&chain, staking_address.as_deref(), now);
        (chain.get_utxos_for_address(address), stakeable)
    };
    let utxos = {
        let mempool = state.mempool.lock().await;
        utxos
            .into_iter()
            .filter(|utxo| !mempool.is_outpoint_spent(&utxo.txid, utxo.vout))
            .collect()
    };
    (utxos, stakeable)
}

/// Current time in seconds, honoring the regtest mock clock if set.
pub(crate) async fn now_secs_mock(state: &AppState) -> u64 {
    if let Some(t) = *state.mock_time.read().await {
        t
    } else {
        now_secs()
    }
}

/// Broadcast a raw BTC transaction to the configured network/peer.
pub(crate) async fn broadcast_btc(state: &AppState, raw: &[u8]) -> RpcResult<[u8; 32]> {
    let network = *state.btc_network.read().await;
    let peer = state.btc_peer.read().await.clone();
    if let Some(host) = peer {
        // Resolve per broadcast: container peers may change IPs across restarts.
        let addr = tokio::net::lookup_host(&host)
            .await
            .ok()
            .and_then(|mut it| it.next())
            .ok_or_else(|| {
                RpcError::Internal(format!(
                    "BTC peer {} DNS resolution failed — check btc_peer config",
                    host
                ))
            })?;
        vtorrent_btc::sync::broadcast_tx_to(raw, network, &[addr])
            .await
            .map_err(|e| RpcError::Internal(format!("BTC broadcast to {} failed: {}", host, e)))
    } else if network == bitcoin::Network::Bitcoin {
        vtorrent_btc::sync::broadcast_tx(raw).await.map_err(|e| {
            RpcError::Internal(format!("BTC broadcast (no peer configured) failed: {}", e))
        })
    } else {
        Err(RpcError::Internal(
            "BTC peer required for non-mainnet broadcast".into(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn broadcast_btc_requires_a_peer_for_non_mainnet() {
        let state = AppState::new();
        *state.btc_network.write().await = bitcoin::Network::Regtest;
        let error = broadcast_btc(&state, &[]).await.unwrap_err();
        assert!(matches!(error, RpcError::Internal(message) if message.contains("peer required")));
    }
}

/// Verify the wallet credentials and return the signing key for the requested
/// owned V address (or the primary key when no address is supplied).
pub(crate) async fn verify_wallet_auth_key_for_address(
    state: &AppState,
    passphrase: &str,
    otp_code: Option<&str>,
    address: Option<&str>,
) -> RpcResult<zeroize::Zeroizing<String>> {
    let (primary_wif, _, extra_keys) =
        verify_wallet_auth_details(state, passphrase, otp_code).await?;
    let Some(address) = address.map(str::trim).filter(|address| !address.is_empty()) else {
        return Ok(primary_wif);
    };
    if derive_hot_wallet_key_material(primary_wif.as_str(), None)
        .is_ok_and(|key| key.address == address)
    {
        return Ok(primary_wif);
    }
    if let Some(key) = extra_keys.into_iter().find(|key| key.address == address) {
        return Ok(key.wif);
    }
    Err(RpcError::BadRequest(
        "address is not owned by the unlocked wallet".into(),
    ))
}

/// Require an unlocked wallet and reauthenticate whenever the wallet is encrypted.
pub async fn authorize_wallet_operation(
    state: &AppState,
    passphrase: &str,
    otp_code: Option<&str>,
) -> RpcResult<()> {
    if !state.is_wallet_unlocked().await {
        return Err(RpcError::WalletLocked);
    }
    if state.wallet_encrypted.read().await.is_some() {
        verify_wallet_auth(state, passphrase, otp_code).await?;
    }
    Ok(())
}

/// Truncate a string to at most `max` characters for display in error
/// messages. Byte-slicing arbitrary UTF-8 can split a multi-byte character and
/// panic the handler task, so this counts chars, not bytes.
pub(crate) fn truncate_chars(value: &str, max: usize) -> String {
    if value.chars().count() <= max {
        value.to_string()
    } else {
        value.chars().take(max).collect()
    }
}

pub(crate) fn parse_hash32(value: &str, field: &str) -> RpcResult<[u8; 32]> {
    let bytes = hex::decode(value).map_err(|_| {
        RpcError::BadRequest(format!(
            "Invalid {} hex: expected 64 hex characters, got \"{}\"",
            field,
            truncate_chars(value, 64)
        ))
    })?;
    if bytes.len() != 32 {
        return Err(RpcError::BadRequest(format!(
            "{} must be exactly 32 bytes (64 hex chars), got {} bytes ({} hex chars)",
            field,
            bytes.len(),
            value.len()
        )));
    }
    let mut hash = [0u8; 32];
    hash.copy_from_slice(&bytes);
    Ok(hash)
}

/// Encode a Bitcoin txid stored in internal (little-endian) byte order as the
/// display-order hex string used by Bitcoin Core and block explorers.
pub fn btc_txid_hex(bytes: &[u8; 32]) -> String {
    let mut display = *bytes;
    display.reverse();
    hex::encode(display)
}

/// Reject swap operations whose current lifecycle stage makes them invalid
/// (e.g. double-funding, claiming after refund, refunding after claim).
pub fn require_swap_stage(
    swap: Option<&vtorrent_node::atomic_swap::SwapState>,
    forbidden: &[vtorrent_node::atomic_swap::SwapStatus],
) -> RpcResult<()> {
    if let Some(swap) = swap {
        if forbidden.contains(&swap.status) {
            return Err(RpcError::BadRequest(format!(
                "Swap is in state {:?}; operation not allowed",
                swap.status
            )));
        }
    }
    Ok(())
}

pub(crate) fn block_response(
    hash: [u8; 32],
    height: u32,
    block: &vtorrent_node::block::Block,
) -> BlockResponse {
    BlockResponse {
        hash: hex::encode(hash),
        height: height as u64,
        version: block.header.version,
        prev_hash: hex::encode(block.header.prev_block_hash),
        merkle_root: hex::encode(block.header.merkle_root),
        timestamp: block.header.timestamp,
        bits: block.header.bits,
        nonce: block.header.nonce,
        tx_count: block.transactions.len(),
        size_bytes: bincode::serialized_size(block).unwrap_or(0) as usize,
    }
}

pub(crate) fn transaction_lookup_response(
    txid: [u8; 32],
    tx: &vtorrent_node::block::Transaction,
    block_hash: Option<[u8; 32]>,
    block_height: Option<u32>,
) -> TransactionLookupResponse {
    TransactionLookupResponse {
        txid: hex::encode(txid),
        block_hash: block_hash.map(hex::encode),
        block_height,
        version: tx.version,
        tx_type: tx.type_str().to_string(),
        inputs: tx
            .inputs
            .iter()
            .map(|input| TransactionInputResponse {
                prev_txid: hex::encode(input.prev_txid),
                prev_vout: input.prev_vout,
                script_sig: hex::encode(&input.script_sig),
                sequence: input.sequence,
            })
            .collect(),
        outputs: tx
            .outputs
            .iter()
            .map(|output| TransactionOutputResponse {
                value_satoshis: output.value,
                script_pubkey: hex::encode(&output.script_pubkey),
            })
            .collect(),
        lock_time: tx.lock_time,
        claim_address: tx.claim_address.clone(),
    }
}

pub fn validate_p2pkh(addr: &str) -> RpcResult<()> {
    vtorrent_core::address::validate_p2pkh(addr)
        .map(|_| ())
        .map_err(|e| {
            RpcError::BadRequest(format!(
                "Invalid address: must be a VTR address with prefix V, got \"{}\": {}",
                truncate_chars(addr, 80),
                e
            ))
        })
}

pub(crate) const HOT_WALLET_VERSION: u8 = 6;

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct HotWalletExtraKey {
    pub wif: zeroize::Zeroizing<String>,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub chat_secrets: std::collections::BTreeMap<String, vtorrent_chat::ChatSecrets>,
}

pub(crate) fn validate_hot_wallet_chat_secrets(data: &HotWalletData) -> RpcResult<()> {
    for stored in data.chat_secrets.values().chain(
        data.extra_keys
            .iter()
            .flat_map(|key| key.chat_secrets.values()),
    ) {
        stored.validate().map_err(|_| {
            RpcError::Internal("Encrypted wallet chat secrets are corrupted".into())
        })?;
    }
    Ok(())
}

#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct HotWalletData {
    pub version: u8,
    pub wif: zeroize::Zeroizing<String>,
    /// ML-DSA seed derived from the WIF for swap authorisation. Absent in v1.
    #[serde(default)]
    pub pq_seed: Option<zeroize::Zeroizing<String>>,
    pub otp_secret: Option<zeroize::Zeroizing<String>>,
    #[serde(default)]
    pub last_totp_step: Option<u64>,
    #[serde(default)]
    pub chat_secrets: std::collections::BTreeMap<String, vtorrent_chat::ChatSecrets>,
    /// Public-only watch-only addresses. Absent before v4.
    #[serde(default)]
    pub watch_only: Vec<vtorrent_wallet::wallet::WatchOnlyEntry>,
    /// Public-only account-level xpub metadata. Absent before v4.
    #[serde(default)]
    pub watch_only_xpubs: Vec<vtorrent_wallet::wallet::WatchOnlyXpub>,
    /// Additional spendable hot-wallet keys. Absent before v5.
    #[serde(default)]
    pub extra_keys: Vec<HotWalletExtraKey>,
}

pub(crate) fn derive_hot_wallet_v_address(wif: &str) -> RpcResult<String> {
    use secp256k1::{Secp256k1, SecretKey};
    let key = vtorrent_core::keys::PrivateKey::from_wif(wif).map_err(|error| {
        RpcError::BadRequest(format!(
            "Invalid WIF key: {error} — expected base58 with valid checksum"
        ))
    })?;
    if !key.is_compressed() {
        return Err(RpcError::BadRequest(
            "Invalid WIF key: uncompressed WIF keys are not supported — use a compressed WIF"
                .into(),
        ));
    }
    let secret_key = SecretKey::from_slice(key.as_bytes()).map_err(|error| {
        RpcError::BadRequest(format!(
            "Invalid key bytes: {error} — WIF decoded but secret key is malformed"
        ))
    })?;
    let secp = Secp256k1::new();
    let pubkey = secp256k1::PublicKey::from_secret_key(&secp, &secret_key);
    vtorrent_wallet::tx_builder::pubkey_to_vtorrent_address(&pubkey.serialize())
        .map_err(|error| RpcError::Internal(format!("Failed to derive VTR address: {error}")))
}

pub(crate) fn generate_hot_wallet_key_material(
    label: Option<String>,
) -> RpcResult<crate::state::UnlockedHotWalletKey> {
    use rand::RngCore;
    use secp256k1::SecretKey;
    let mut bytes = zeroize::Zeroizing::new([0u8; 32]);
    for _ in 0..1_000 {
        rand::thread_rng().fill_bytes(&mut *bytes);
        if SecretKey::from_slice(&*bytes).is_ok() {
            let key = vtorrent_core::keys::PrivateKey::from_bytes(*bytes, true)
                .map_err(|error| RpcError::Internal(format!("Generated key invalid: {error}")))?;
            let wif = key.to_wif(vtorrent_core::network::mainnet::SECRET_KEY_PREFIX);
            return derive_hot_wallet_key_material(&wif, label);
        }
    }
    Err(RpcError::Internal(
        "Could not generate wallet key after 1000 attempts".into(),
    ))
}

pub(crate) fn derive_hot_wallet_key_material(
    wif: &str,
    label: Option<String>,
) -> RpcResult<crate::state::UnlockedHotWalletKey> {
    let address = derive_hot_wallet_v_address(wif)?;
    let pq_key = vtorrent_pq::PqKeypair::from_seed(derive_hot_wallet_pq_seed(wif));
    let pq_address = pq_key.address().encode();
    Ok(crate::state::UnlockedHotWalletKey {
        wif: zeroize::Zeroizing::new(wif.to_string()),
        label,
        address,
        pq_key,
        pq_address,
        chat_secrets: std::collections::BTreeMap::new(),
    })
}

pub(crate) fn build_extra_key_materials(
    data: &HotWalletData,
) -> RpcResult<Vec<crate::state::UnlockedHotWalletKey>> {
    let primary_address = derive_hot_wallet_v_address(data.wif.as_str()).map_err(|error| {
        RpcError::Internal(format!(
            "Decrypted wallet key is invalid or unsupported: {error}"
        ))
    })?;
    let primary_pq_key = data
        .pq_seed
        .as_ref()
        .and_then(|seed| hex::decode(seed.as_str()).ok())
        .and_then(|bytes| <[u8; 32]>::try_from(bytes).ok())
        .map(vtorrent_pq::PqKeypair::from_seed)
        .unwrap_or_else(|| {
            vtorrent_pq::PqKeypair::from_seed(derive_hot_wallet_pq_seed(data.wif.as_str()))
        });
    let primary_pq_address = primary_pq_key.address().encode();
    let mut seen_v = std::collections::HashSet::from([primary_address]);
    let mut seen_pq = std::collections::HashSet::from([primary_pq_address]);
    let mut materials = Vec::with_capacity(data.extra_keys.len());
    for extra in &data.extra_keys {
        let mut material = derive_hot_wallet_key_material(extra.wif.as_str(), extra.label.clone())
            .map_err(|_| RpcError::Internal("Encrypted wallet extra key is corrupted".into()))?;
        if !seen_v.insert(material.address.clone()) || !seen_pq.insert(material.pq_address.clone())
        {
            return Err(RpcError::Internal(
                "Encrypted wallet contains duplicate extra keys".into(),
            ));
        }
        material.chat_secrets = extra.chat_secrets.clone();
        materials.push(material);
    }
    Ok(materials)
}

pub(crate) fn install_hot_wallet_extra_key(
    data: &mut HotWalletData,
    material: crate::state::UnlockedHotWalletKey,
) {
    data.watch_only
        .retain(|entry| entry.address != material.address && entry.address != material.pq_address);
    data.extra_keys.push(HotWalletExtraKey {
        wif: material.wif,
        label: material.label,
        chat_secrets: material.chat_secrets,
    });
}

/// The deterministic first PQ seed for a hot wallet, matching the desktop
/// wallet's v1 migration.
pub(crate) fn derive_hot_wallet_pq_seed(wif: &str) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(b"vtorrent-ng-pq-seed-v1");
    hasher.update(wif.as_bytes());
    hasher.finalize().into()
}

/// Verify the passphrase and encrypted TOTP configuration before returning a signing key.
pub async fn verify_wallet_auth(
    state: &AppState,
    passphrase: &str,
    otp_code: Option<&str>,
) -> RpcResult<zeroize::Zeroizing<String>> {
    let (wif, _, _) = verify_wallet_auth_details(state, passphrase, otp_code).await?;
    Ok(wif)
}

pub(crate) async fn verify_wallet_auth_details(
    state: &AppState,
    passphrase: &str,
    otp_code: Option<&str>,
) -> RpcResult<(
    zeroize::Zeroizing<String>,
    std::collections::BTreeMap<String, vtorrent_chat::ChatSecrets>,
    Vec<crate::state::UnlockedHotWalletKey>,
)> {
    let encrypted = state.wallet_encrypted.read().await.clone().ok_or_else(|| {
        RpcError::BadRequest("No wallet imported. Call POST /api/v1/wallet/import first. (hint: import a WIF key before unlocking)".into())
    })?;

    let plaintext =
        vtorrent_wallet::encryption::decrypt_wallet(&encrypted, passphrase).map_err(|_| {
            RpcError::Unauthorized("Incorrect passphrase — wallet decryption failed".into())
        })?;
    let text = std::str::from_utf8(&plaintext).map_err(|_| {
        RpcError::Internal(
            "Wallet decryption produced invalid UTF-8 data — key may be corrupted".into(),
        )
    })?;
    let (wif, secret, mut payload, chat_secrets, watch_only, watch_only_xpubs) =
        if text.starts_with('{') {
            let data: HotWalletData = serde_json::from_str(text)
                .map_err(|_| RpcError::Internal("Encrypted wallet payload is corrupted".into()))?;
            if !(1..=HOT_WALLET_VERSION).contains(&data.version) {
                return Err(RpcError::Internal(
                    "Unsupported hot wallet payload version".into(),
                ));
            }
            validate_hot_wallet_chat_secrets(&data)?;
            for entry in &data.watch_only_xpubs {
                vtorrent_wallet::hd::XpubDeriver::parse(&entry.xpub).map_err(|_| {
                    RpcError::Internal("Encrypted wallet watch-only xpub is corrupted".into())
                })?;
            }
            for entry in &data.watch_only {
                vtorrent_core::address::validate_vtr_address(&entry.address).map_err(|_| {
                    RpcError::Internal("Encrypted wallet watch-only address is corrupted".into())
                })?;
            }
            let secret = data
                .otp_secret
                .as_ref()
                .map(|secret| vtorrent_wallet::otp::TotpSecret::from_base32(secret))
                .transpose()
                .map_err(|_| {
                    RpcError::Internal("Encrypted wallet TOTP configuration is corrupted".into())
                })?;
            let chat_secrets = data.chat_secrets.clone();
            let watch_only = data.watch_only.clone();
            let watch_only_xpubs = data.watch_only_xpubs.clone();
            (
                data.wif.clone(),
                secret,
                Some(data),
                chat_secrets,
                watch_only,
                watch_only_xpubs,
            )
        } else {
            let secret = state.wallet_totp_secret.read().await.clone();
            (
                zeroize::Zeroizing::new(text.to_owned()),
                secret,
                None,
                std::collections::BTreeMap::new(),
                Vec::new(),
                Vec::new(),
            )
        };

    // Every hot wallet has a deterministic PQ authorisation key derived from
    // its WIF. Older payloads are upgraded to the current format on successful
    // verification.
    let mut needs_persist = false;
    if let Some(data) = payload.as_mut() {
        if data.version < HOT_WALLET_VERSION {
            data.version = HOT_WALLET_VERSION;
            needs_persist = true;
        }
    }
    let seed = match payload.as_ref().and_then(|data| data.pq_seed.as_ref()) {
        Some(seed) if !seed.is_empty() => {
            let bytes = hex::decode(seed.as_str())
                .map_err(|_| RpcError::Internal("Encrypted PQ seed is not valid hex".into()))?;
            let seed: [u8; 32] = bytes
                .try_into()
                .map_err(|_| RpcError::Internal("Encrypted PQ seed must be 32 bytes".into()))?;
            seed
        }
        _ => {
            let seed = derive_hot_wallet_pq_seed(wif.as_str());
            if let Some(data) = payload.as_mut() {
                data.version = HOT_WALLET_VERSION;
                data.pq_seed = Some(zeroize::Zeroizing::new(hex::encode(seed)));
                needs_persist = true;
            }
            seed
        }
    };
    let pq_key = vtorrent_pq::PqKeypair::from_seed(seed);
    let extra_keys = if let Some(data) = payload.as_ref() {
        build_extra_key_materials(data)?
    } else {
        Vec::new()
    };

    if let Some(secret) = secret {
        let code = otp_code.filter(|c| !c.is_empty()).ok_or_else(|| {
            RpcError::Unauthorized(
                "TOTP code required — 2FA is enabled on this wallet, provide otp_code".into(),
            )
        })?;
        let step = secret
            .verify_step(code)
            .map_err(|_| RpcError::Unauthorized("Invalid TOTP code".into()))?
            .ok_or_else(|| {
                RpcError::Unauthorized("Invalid TOTP code — check your authenticator app".into())
            })?;
        // Replay guard: a code stays valid for a ±1-step window, so reject any
        // step already accepted. This is what stops an observed code from
        // being reused within ~90 seconds.
        {
            let mut last = state.wallet_totp_last_step.write().await;
            if last.is_some_and(|previous| step <= previous) {
                return Err(RpcError::Unauthorized(
                    "TOTP code has already been used — wait for the next code".into(),
                ));
            }
            let secret_text = zeroize::Zeroizing::new(secret.to_base32());
            let embedded = payload.as_ref().and_then(|data| data.last_totp_step);
            let consumed = if let Some(path) = state.wallet_path.as_deref() {
                vtorrent_wallet::otp::consume_account_totp_step(path, &secret_text, step, embedded)
            } else {
                vtorrent_wallet::otp::consume_account_totp_step_unbound(
                    &secret_text,
                    step,
                    embedded,
                )
            };
            let _replay_guard = consumed.map_err(|error| match error {
                vtorrent_wallet::error::WalletError::OtpReplay => RpcError::Unauthorized(
                    "TOTP code has already been used — wait for the next code".into(),
                ),
                _ => RpcError::Internal(format!("TOTP replay state unavailable: {error}")),
            })?;
            if let Some(data) = payload.as_mut() {
                data.last_totp_step = Some(step);
                needs_persist = true;
            }
            *last = Some(step);
        }
    }

    if needs_persist {
        if let Some(data) = payload.as_ref() {
            persist_hot_wallet_payload(state, &encrypted, data, passphrase).await?;
        }
    }

    // Install the key only after every authentication and persistence step has
    // succeeded. A desktop-synced wallet key is authoritative; the WIF-derived
    // key is the fallback for the RPC-only hot wallet.
    if state.wallet_pq_key.read().await.is_none() {
        *state.wallet_pq_key.write().await = Some(pq_key);
    }
    let pq_address = state
        .wallet_pq_key
        .read()
        .await
        .as_ref()
        .map(|key| key.address().encode());
    if let Some(pq_address) = pq_address {
        *state.wallet_pq_address.write().await = Some(pq_address);
    }
    *state.watch_only_entries.write().await = watch_only;
    *state.watch_only_xpubs.write().await = watch_only_xpubs;

    Ok((wif, chat_secrets, extra_keys))
}

/// Re-encrypt an updated hot-wallet payload and atomically swap it in.
pub(crate) async fn persist_hot_wallet_payload(
    state: &AppState,
    before: &vtorrent_wallet::encryption::EncryptedWallet,
    data: &HotWalletData,
    passphrase: &str,
) -> RpcResult<()> {
    let plaintext = zeroize::Zeroizing::new(
        serde_json::to_vec(data)
            .map_err(|_| RpcError::Internal("Unable to serialize hot wallet".into()))?,
    );
    let updated = vtorrent_wallet::encryption::encrypt_wallet(&plaintext, passphrase)
        .map_err(|error| RpcError::Internal(format!("Wallet encryption failed: {error}")))?;
    {
        let mut current = state.wallet_encrypted.write().await;
        let unchanged = current.as_ref().is_some_and(|wallet| {
            wallet.version == before.version
                && wallet.salt == before.salt
                && wallet.nonce == before.nonce
                && wallet.ciphertext == before.ciphertext
        });
        if !unchanged {
            return Err(RpcError::BadRequest(
                "Wallet changed during verification; retry".into(),
            ));
        }
        *current = Some(updated.clone());
    }
    if let Err(error) = crate::handlers::wallet::persist_wallet(state).await {
        let mut current = state.wallet_encrypted.write().await;
        if current.as_ref().is_some_and(|wallet| {
            wallet.version == updated.version
                && wallet.salt == updated.salt
                && wallet.nonce == updated.nonce
                && wallet.ciphertext == updated.ciphertext
        }) {
            *current = Some(before.clone());
        }
        return Err(error);
    }
    Ok(())
}

pub async fn get_spv_status(
    State(state): State<Arc<AppState>>,
) -> RpcResult<Json<SpvStatusResponse>> {
    let chain = state.spv_chain.read().await;
    let best_hash = chain.best_hash().map(hex::encode).unwrap_or_default();
    Ok(Json(SpvStatusResponse {
        header_count: chain.len(),
        best_height: chain.best_height(),
        best_hash,
    }))
}

/// POST /api/v1/spv/headers - submit a batch of block headers to the SPV chain.
pub async fn add_spv_headers(
    State(state): State<Arc<AppState>>,
    Json(req): Json<SpvAddHeadersRequest>,
) -> RpcResult<Json<SpvAddHeadersResponse>> {
    use vtorrent_spv::SpvHeader;

    // Bound the batch: the request body is caller-supplied and each header is
    // retained in the chain, so an unbounded batch is a memory-growth vector.
    const MAX_SPV_HEADERS_PER_REQUEST: usize = 2_000;
    if req.headers.len() > MAX_SPV_HEADERS_PER_REQUEST {
        return Err(RpcError::BadRequest(format!(
            "Too many headers in one request ({} > {})",
            req.headers.len(),
            MAX_SPV_HEADERS_PER_REQUEST
        )));
    }

    let mut headers: Vec<SpvHeader> = Vec::with_capacity(req.headers.len());
    for h in req.headers {
        let ph = parse_hash32(&h.prev_hash, "prev_hash")?;
        let mr = parse_hash32(&h.merkle_root, "merkle_root")?;

        headers.push(SpvHeader {
            version: h.version,
            prev_hash: ph,
            merkle_root: mr,
            utxo_root: h
                .utxo_root
                .as_deref()
                .map(|s| parse_hash32(s, "utxo_root"))
                .transpose()?
                .unwrap_or([0u8; 32]),
            timestamp: h.timestamp,
            bits: h.bits,
            nonce: h.nonce,
            stake_modifier: h.stake_modifier.unwrap_or(0),
            height: h.height,
        });
    }

    let added = {
        let mut chain = state.spv_chain.write().await;
        chain.add_headers(headers).map_err(|e| {
            RpcError::BadRequest(format!("SPV header chain rejected batch of headers: {}", e))
        })?
    };

    let chain = state.spv_chain.read().await;
    let best_hash = chain.best_hash().map(hex::encode).unwrap_or_default();

    tracing::info!(
        "SPV: added {} headers, best height now {}",
        added,
        chain.best_height()
    );

    Ok(Json(SpvAddHeadersResponse {
        added,
        best_height: chain.best_height(),
        best_hash,
    }))
}

/// GET /api/v1/spv/proof/:hash — retrieve a stored StakeProof for a PoS header (if available).
pub async fn spv_get_proof(
    State(state): State<Arc<AppState>>,
    axum::extract::Path(hash_hex): axum::extract::Path<String>,
) -> RpcResult<Json<SpvProofResponse>> {
    let hash = parse_hash32(&hash_hex, "hash")?;
    let full_node_header = state.chain.lock().await.get_header(&hash).is_some();
    let spv_header = state.spv_chain.read().await.get_header(&hash).is_some();
    if !full_node_header && !spv_header {
        return Err(RpcError::NotFound(format!("header {} not found", hash_hex)));
    }
    let proof = state
        .stake_proofs
        .read()
        .await
        .get(&hash)
        .map(serde_json::to_value)
        .transpose()
        .map_err(|e| RpcError::Internal(format!("serialize stake proof: {}", e)))?;
    Ok(Json(SpvProofResponse {
        block_hash: hash_hex,
        proof,
    }))
}

// ─── Peers ────────────────────────────────────────────────────────────────────

/// GET /api/v1/peers
///
/// Returns the list of currently connected P2P peers with their metadata.
/// The list is updated live by the daemon event bridge on `PeerConnected` /
/// `PeerDisconnected` events.
pub async fn get_peers(State(state): State<Arc<AppState>>) -> RpcResult<Json<PeersResponse>> {
    let peer_list = state.peer_list.read().await;
    let peers: Vec<PeerInfoResponse> = peer_list
        .iter()
        .map(|p| PeerInfoResponse {
            addr: p.addr.clone(),
            user_agent: p.user_agent.clone(),
            services: p.services,
            best_height: p.best_height,
        })
        .collect();
    let count = peers.len();
    Ok(Json(PeersResponse { count, peers }))
}

/// POST /api/v1/peers/unban
///
/// Removes a ban for an IP (operator recourse for false positives).
/// Requires API key (protected route).
pub async fn unban_peer(
    State(state): State<Arc<AppState>>,
    Json(req): Json<UnbanRequest>,
) -> RpcResult<Json<serde_json::Value>> {
    let ip: std::net::IpAddr =
        req.ip.trim().parse().map_err(|_| {
            RpcError::BadRequest("Invalid IP address — provide a bare v4/v6 IP".into())
        })?;
    match &state.ban_manager {
        Some(handle) => {
            handle.write().await.unban(ip);
            Ok(Json(serde_json::json!({ "success": true, "ip": req.ip })))
        }
        None => Err(RpcError::Internal(
            "Ban manager unavailable — node not running".into(),
        )),
    }
}

// ─── Bitcoin wallet ────────────────────────────────────────────────────────────

#[cfg(test)]
mod relay_floor_lockstep {
    use super::truncate_chars;

    #[test]
    fn truncate_chars_does_not_split_multibyte() {
        // 63 ASCII + a 2-byte char = 65 bytes; byte index 64 is mid-character.
        let value = format!("{}é", "a".repeat(63));
        let out = truncate_chars(&value, 64);
        assert_eq!(out.chars().count(), 64);
        assert!(out.ends_with('é'));
    }

    #[test]
    fn truncate_chars_short_input_unchanged() {
        assert_eq!(truncate_chars("abc", 64), "abc");
    }

    #[test]
    fn wallet_minimum_matches_mempool_relay_policy() {
        assert_eq!(
            vtorrent_node::mempool::MIN_RELAY_FEE,
            vtorrent_wallet::tx_builder::MIN_ABSOLUTE_FEE_SATS,
            "wallet builder floor drifted from mempool relay policy"
        );
    }

    #[cfg(test)]
    mod swap_guard_tests {
        use crate::handlers::require_swap_stage;
        use vtorrent_node::atomic_swap::{SwapState, SwapStatus};

        fn state_at(status: SwapStatus) -> SwapState {
            let mut s = SwapState::new([7u8; 32], [9u8; 32]);
            s.status = status;
            s
        }

        #[test]
        fn absent_state_is_allowed() {
            assert!(require_swap_stage(None, &[SwapStatus::Refunded]).is_ok());
        }

        #[test]
        fn terminal_states_block_everything() {
            for status in [SwapStatus::Claimed, SwapStatus::Refunded] {
                let s = state_at(status);
                assert!(
                    require_swap_stage(Some(&s), &[SwapStatus::Claimed, SwapStatus::Refunded])
                        .is_err()
                );
            }
        }

        #[test]
        fn funded_states_allow_claims() {
            for status in [
                SwapStatus::Funding,
                SwapStatus::VtrFunded,
                SwapStatus::BtcFunded,
            ] {
                let s = state_at(status);
                assert!(require_swap_stage(Some(&s), &[SwapStatus::Refunded]).is_ok());
            }
        }
    }
}

#[cfg(test)]
mod totp_replay {
    use super::*;

    /// Build a state with an imported wallet protected by a known TOTP secret.
    async fn state_with_totp() -> (AppState, vtorrent_wallet::otp::TotpSecret) {
        let secret = vtorrent_wallet::otp::TotpSecret::generate();
        let state = AppState::new();
        let wif = vtorrent_core::keys::PrivateKey::from_bytes([5u8; 32], true)
            .unwrap()
            .to_wif(198);
        let data = HotWalletData {
            version: 1,
            wif: zeroize::Zeroizing::new(wif.to_string()),
            pq_seed: None,
            otp_secret: Some(zeroize::Zeroizing::new(secret.to_base32())),
            last_totp_step: None,
            chat_secrets: std::collections::BTreeMap::new(),
            watch_only: Vec::new(),
            watch_only_xpubs: Vec::new(),
            extra_keys: Vec::new(),
        };
        let plaintext = zeroize::Zeroizing::new(serde_json::to_vec(&data).unwrap());
        let encrypted = vtorrent_wallet::encryption::encrypt_wallet(&plaintext, "pass").unwrap();
        *state.wallet_encrypted.write().await = Some(encrypted);
        (state, secret)
    }

    #[tokio::test]
    async fn totp_code_cannot_be_replayed() {
        let (state, secret) = state_with_totp().await;
        let code = secret.current_code().unwrap();
        // First use succeeds.
        verify_wallet_auth(&state, "pass", Some(&code))
            .await
            .expect("first use of a fresh code must succeed");
        // Replaying the same code must be rejected even though it is still
        // inside the ±1-step validity window.
        let err = verify_wallet_auth(&state, "pass", Some(&code))
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("already been used"),
            "replay must be rejected, got: {err}"
        );
    }

    #[tokio::test]
    async fn totp_step_is_shared_across_independent_rpc_states_and_encrypted() {
        let (first, secret) = state_with_totp().await;
        let second = AppState::new();
        *second.wallet_encrypted.write().await = first.wallet_encrypted.read().await.clone();
        let code = secret.current_code().unwrap();
        verify_wallet_auth(&first, "pass", Some(&code))
            .await
            .unwrap();
        assert!(matches!(
            verify_wallet_auth(&second, "pass", Some(&code)).await,
            Err(RpcError::Unauthorized(_))
        ));
        let encrypted = first.wallet_encrypted.read().await.clone().unwrap();
        let plaintext = vtorrent_wallet::encryption::decrypt_wallet(&encrypted, "pass").unwrap();
        let data: HotWalletData = serde_json::from_slice(&plaintext).unwrap();
        assert!(data.last_totp_step.is_some());
    }

    #[tokio::test]
    async fn totp_still_required_when_enabled() {
        let (state, _secret) = state_with_totp().await;
        let err = verify_wallet_auth(&state, "pass", None).await.unwrap_err();
        assert!(err.to_string().contains("TOTP code required"));
    }

    #[tokio::test]
    async fn failed_totp_does_not_install_the_pq_key() {
        let (state, _secret) = state_with_totp().await;
        assert!(verify_wallet_auth(&state, "pass", None).await.is_err());
        assert!(state.wallet_pq_key.read().await.is_none());
        assert!(state.wallet_pq_address.read().await.is_none());
    }
}

#[cfg(test)]
mod pq_hot_wallet_tests {
    use super::*;
    use vtorrent_core::keys::PrivateKey;
    use vtorrent_pq::PqKeypair;

    #[tokio::test]
    async fn v1_wallet_upgrades_to_v3_and_derives_pq_key() {
        let wif = PrivateKey::from_bytes([5u8; 32], true).unwrap().to_wif(198);
        let data = HotWalletData {
            version: 1,
            wif: zeroize::Zeroizing::new(wif.clone()),
            pq_seed: None,
            otp_secret: None,
            last_totp_step: None,
            chat_secrets: std::collections::BTreeMap::new(),
            watch_only: Vec::new(),
            watch_only_xpubs: Vec::new(),
            extra_keys: Vec::new(),
        };
        let plaintext = zeroize::Zeroizing::new(serde_json::to_vec(&data).unwrap());
        let encrypted = vtorrent_wallet::encryption::encrypt_wallet(&plaintext, "pass").unwrap();
        let state = AppState::new();
        *state.wallet_encrypted.write().await = Some(encrypted);

        verify_wallet_auth(&state, "pass", None).await.unwrap();

        let key = state.wallet_pq_key.read().await.clone().unwrap();
        let expected = PqKeypair::from_seed(derive_hot_wallet_pq_seed(&wif));
        assert_eq!(key.address().encode(), expected.address().encode());
        assert_eq!(
            state.wallet_pq_address.read().await.as_deref(),
            Some(expected.address().encode().as_str())
        );

        let encrypted = state.wallet_encrypted.read().await.clone().unwrap();
        let plaintext = vtorrent_wallet::encryption::decrypt_wallet(&encrypted, "pass").unwrap();
        let upgraded: HotWalletData = serde_json::from_slice(&plaintext).unwrap();
        assert_eq!(upgraded.version, 6);
        assert!(upgraded.pq_seed.is_some());
        assert!(upgraded.chat_secrets.is_empty());
        assert!(upgraded.watch_only.is_empty());
        assert!(upgraded.watch_only_xpubs.is_empty());
        assert!(upgraded.extra_keys.is_empty());
    }

    #[tokio::test]
    async fn lock_wallet_clears_pq_authorisation_key() {
        let state = AppState::new();
        *state.wallet_pq_key.write().await = Some(PqKeypair::from_seed([7u8; 32]));
        *state.wallet_pq_address.write().await = Some("Qtest".into());
        state.lock_wallet().await;
        assert!(state.wallet_pq_key.read().await.is_none());
        assert!(state.wallet_pq_address.read().await.is_none());
    }

    #[tokio::test]
    async fn verify_preserves_a_desktop_synced_pq_key() {
        let wif = PrivateKey::from_bytes([5u8; 32], true).unwrap().to_wif(198);
        let data = HotWalletData {
            version: 2,
            wif: zeroize::Zeroizing::new(wif),
            pq_seed: None,
            otp_secret: None,
            last_totp_step: None,
            chat_secrets: std::collections::BTreeMap::new(),
            watch_only: Vec::new(),
            watch_only_xpubs: Vec::new(),
            extra_keys: Vec::new(),
        };
        let plaintext = zeroize::Zeroizing::new(serde_json::to_vec(&data).unwrap());
        let encrypted = vtorrent_wallet::encryption::encrypt_wallet(&plaintext, "pass").unwrap();
        let state = AppState::new();
        *state.wallet_encrypted.write().await = Some(encrypted);
        let synced = PqKeypair::from_seed([7u8; 32]);
        *state.wallet_pq_key.write().await = Some(synced.clone());
        *state.wallet_pq_address.write().await = Some(synced.address().encode());

        verify_wallet_auth(&state, "pass", None).await.unwrap();

        let held = state.wallet_pq_key.read().await.clone().unwrap();
        assert_eq!(held.address().encode(), synced.address().encode());
        assert_eq!(
            state.wallet_pq_address.read().await.as_deref(),
            Some(synced.address().encode().as_str())
        );
    }

    #[tokio::test]
    async fn import_reports_the_pq_address() {
        let state = Arc::new(AppState::new());
        let wif = PrivateKey::from_bytes([6u8; 32], true).unwrap().to_wif(198);
        let response = crate::handlers::wallet::import_wallet(
            axum::extract::State(state.clone()),
            axum::Json(crate::models::ImportWalletRequest {
                wif: zeroize::Zeroizing::new(wif.clone()),
                passphrase: zeroize::Zeroizing::new("strong-pass".into()),
                otp_secret: None,
                overwrite: false,
                current_passphrase: zeroize::Zeroizing::new(String::new()),
                current_otp_code: None,
            }),
        )
        .await
        .unwrap();
        let expected = PqKeypair::from_seed(derive_hot_wallet_pq_seed(&wif))
            .address()
            .encode();
        assert_eq!(response.0.pq_address, expected);
        assert_eq!(
            state.wallet_pq_address.read().await.as_deref(),
            Some(expected.as_str())
        );
    }
}

#[cfg(test)]
mod hot_wallet_v3_tests {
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

    async fn install_encrypted_json(state: &AppState, value: serde_json::Value, pass: &str) {
        let plaintext = zeroize::Zeroizing::new(serde_json::to_vec(&value).unwrap());
        let encrypted = vtorrent_wallet::encryption::encrypt_wallet(&plaintext, pass).unwrap();
        *state.wallet_encrypted.write().await = Some(encrypted);
    }

    async fn unlock_state(state: &AppState, pass: &str) -> RpcResult<Option<u64>> {
        crate::handlers::wallet::unlock_with_passphrase(state, pass, None, 60).await
    }

    #[tokio::test]
    async fn hot_wallet_v5_round_trips_watch_only_and_extra_keys_and_upgrades_older() {
        let wif = test_wif(9);
        let extra_wif = test_wif(10);
        let xpub = "xpub6CtjAbob73tijYg9GjXukXKoUeF4ciuS1Adr7YucbJGKJUrGr3EjaZTrMfnRRBjGQ2DzaLpURxWuSf3YWhNoWPEHvwtewFfDdYDvazkSBpf";
        let data = HotWalletData {
            version: 5,
            wif: zeroize::Zeroizing::new(wif.clone()),
            pq_seed: None,
            otp_secret: None,
            last_totp_step: None,
            chat_secrets: std::collections::BTreeMap::new(),
            watch_only: vec![vtorrent_wallet::wallet::WatchOnlyEntry {
                address: "VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k".into(),
                label: Some("Treasury".into()),
                xpub: Some(xpub.into()),
                created_at: 1,
                balance: 0,
            }],
            watch_only_xpubs: vec![vtorrent_wallet::wallet::WatchOnlyXpub {
                xpub: xpub.into(),
                label: Some("Treasury".into()),
                receive_next: 6,
                change_next: 2,
                created_at: 1,
            }],
            extra_keys: vec![HotWalletExtraKey {
                wif: zeroize::Zeroizing::new(extra_wif.clone()),
                label: Some("Imported".into()),
                chat_secrets: std::collections::BTreeMap::new(),
            }],
        };
        let state = AppState::new();
        let plaintext = zeroize::Zeroizing::new(serde_json::to_vec(&data).unwrap());
        *state.wallet_encrypted.write().await =
            Some(vtorrent_wallet::encryption::encrypt_wallet(&plaintext, "pass").unwrap());
        unlock_state(&state, "pass").await.unwrap();
        assert_eq!(state.watch_only_entries.read().await.len(), 1);
        assert_eq!(state.watch_only_xpubs.read().await.len(), 1);
        assert_eq!(state.watch_only_xpubs.read().await[0].receive_next, 6);
        assert_eq!(state.wallet_extra_keys.read().await.len(), 1);
        assert_eq!(
            state.wallet_extra_keys.read().await[0].label.as_deref(),
            Some("Imported")
        );
        let encrypted = state.wallet_encrypted.read().await.clone().unwrap();
        let plaintext = vtorrent_wallet::encryption::decrypt_wallet(&encrypted, "pass").unwrap();
        let stored: HotWalletData = serde_json::from_slice(&plaintext).unwrap();
        assert_eq!(stored.version, 6);
        assert_eq!(stored.watch_only.len(), 1);
        assert_eq!(stored.watch_only_xpubs[0].change_next, 2);
        assert_eq!(stored.extra_keys.len(), 1);

        for version in [1u8, 2u8, 3u8, 4u8] {
            let state = AppState::new();
            let mut value = serde_json::json!({
                "version": version,
                "wif": wif,
                "otp_secret": null,
                "last_totp_step": null,
            });
            if version == 3 {
                value["chat_secrets"] = serde_json::json!({});
            }
            if version == 4 {
                value["watch_only"] = serde_json::json!([]);
                value["watch_only_xpubs"] = serde_json::json!([]);
            }
            install_encrypted_json(&state, value, "pass").await;
            unlock_state(&state, "pass").await.unwrap();
            let encrypted = state.wallet_encrypted.read().await.clone().unwrap();
            let plaintext =
                vtorrent_wallet::encryption::decrypt_wallet(&encrypted, "pass").unwrap();
            let upgraded: HotWalletData = serde_json::from_slice(&plaintext).unwrap();
            assert_eq!(upgraded.version, 6);
            assert!(upgraded.watch_only.is_empty());
            assert!(upgraded.watch_only_xpubs.is_empty());
            assert!(upgraded.extra_keys.is_empty());
        }
    }

    #[tokio::test]
    async fn hot_wallet_v3_round_trips_chat_secrets_and_upgrades_v1_v2_to_v3() {
        let wif = test_wif(9);
        let pq_seed = hex::encode(derive_hot_wallet_pq_seed(&wif));
        let secrets = test_secrets(3);
        let mut chat_map = std::collections::BTreeMap::new();
        chat_map.insert(ChatNetwork::Testnet.as_str().to_string(), secrets.clone());
        let data = HotWalletData {
            version: 3,
            wif: zeroize::Zeroizing::new(wif.clone()),
            pq_seed: Some(zeroize::Zeroizing::new(pq_seed.clone())),
            otp_secret: None,
            last_totp_step: None,
            chat_secrets: chat_map,
            watch_only: Vec::new(),
            watch_only_xpubs: Vec::new(),
            extra_keys: Vec::new(),
        };
        let state = AppState::new();
        let plaintext = zeroize::Zeroizing::new(serde_json::to_vec(&data).unwrap());
        *state.wallet_encrypted.write().await =
            Some(vtorrent_wallet::encryption::encrypt_wallet(&plaintext, "pass").unwrap());

        unlock_state(&state, "pass").await.unwrap();
        let held = state.chat_secrets.read().await;
        let stored = held
            .get(ChatNetwork::Testnet.as_str())
            .expect("testnet secrets installed on unlock");
        assert_eq!(stored.profile_id, secrets.profile_id);
        assert_eq!(stored.signing_seed.as_str(), secrets.signing_seed.as_str());
        assert_eq!(stored.history_key.as_str(), secrets.history_key.as_str());
        stored.validate().unwrap();

        for version in [1u8, 2u8] {
            let state = AppState::new();
            let value = if version == 1 {
                serde_json::json!({
                    "version": 1,
                    "wif": wif,
                    "pq_seed": null,
                    "otp_secret": null,
                    "last_totp_step": null,
                })
            } else {
                serde_json::json!({
                    "version": 2,
                    "wif": wif,
                    "pq_seed": pq_seed,
                    "otp_secret": null,
                    "last_totp_step": null,
                })
            };
            install_encrypted_json(&state, value, "pass").await;

            let (verified_wif, map, extra_keys) = verify_wallet_auth_details(&state, "pass", None)
                .await
                .unwrap();
            assert_eq!(verified_wif.as_str(), wif.as_str());
            assert!(map.is_empty());
            assert!(extra_keys.is_empty());

            let encrypted = state.wallet_encrypted.read().await.clone().unwrap();
            let plaintext =
                vtorrent_wallet::encryption::decrypt_wallet(&encrypted, "pass").unwrap();
            let upgraded: HotWalletData = serde_json::from_slice(&plaintext).unwrap();
            assert_eq!(upgraded.version, 6);
            assert!(upgraded.chat_secrets.is_empty());
            assert!(upgraded.pq_seed.is_some());
            assert!(upgraded.watch_only.is_empty());
            assert!(upgraded.watch_only_xpubs.is_empty());
            assert!(upgraded.extra_keys.is_empty());
        }

        let state = AppState::new();
        let invalid = serde_json::json!({
            "version": 3,
            "wif": wif,
            "pq_seed": pq_seed,
            "otp_secret": null,
            "last_totp_step": null,
            "chat_secrets": {
                "vtorrent-testnet": {
                    "profile_id": "00112233445566778899aabbccddeeff",
                    "signing_seed": "not-hex-value",
                    "noise_seed": "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff",
                    "history_key": "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff",
                    "created_at": 1,
                }
            },
        });
        install_encrypted_json(&state, invalid, "pass").await;
        let err = verify_wallet_auth_details(&state, "pass", None)
            .await
            .unwrap_err();
        assert!(matches!(err, RpcError::Internal(_)), "got: {err}");
        assert!(!err.to_string().contains("not-hex-value"));
    }

    #[tokio::test]
    async fn synced_pq_key_is_preferred_for_vq_resolution() {
        let key = PrivateKey::from_bytes([15u8; 32], true).unwrap();
        let wif = key.to_wif(198);
        let address = vtorrent_wallet::tx_builder::pubkey_to_vtorrent_address(
            &key.public_key().unwrap().serialize(),
        )
        .unwrap();
        let custom_pq = vtorrent_pq::PqKeypair::from_seed([77u8; 32]);
        let custom_pq_address = custom_pq.address().encode();
        let state = AppState::new();
        *state.wallet_wif.write().await = Some(zeroize::Zeroizing::new(wif.clone()));
        *state.wallet_change_address.write().await = Some(address.clone());
        *state.wallet_pq_key.write().await = Some(custom_pq.clone());
        *state.wallet_pq_address.write().await = Some(custom_pq_address.clone());
        let resolved = crate::handlers::wallet::wallet_signing_key_for_vq_address(
            &state,
            &address,
            Some(&custom_pq_address),
            Some(&wif),
        )
        .await
        .unwrap();
        assert_eq!(resolved.pq_address, custom_pq_address);
        assert_eq!(resolved.pq_key.address().encode(), custom_pq_address);
    }

    #[test]
    fn install_extra_key_cleans_matching_watch_only_entries() {
        let wif = test_wif(11);
        let material = derive_hot_wallet_key_material(&wif, Some("Consolidation".into())).unwrap();
        let address = material.address.clone();
        let pq_address = material.pq_address.clone();
        let mut data = HotWalletData {
            version: 5,
            wif: zeroize::Zeroizing::new(test_wif(12)),
            pq_seed: None,
            otp_secret: None,
            last_totp_step: None,
            chat_secrets: std::collections::BTreeMap::new(),
            watch_only: vec![
                vtorrent_wallet::wallet::WatchOnlyEntry {
                    address: address.clone(),
                    label: Some("Matching V".into()),
                    xpub: None,
                    created_at: 1,
                    balance: 0,
                },
                vtorrent_wallet::wallet::WatchOnlyEntry {
                    address: pq_address.clone(),
                    label: Some("Matching PQ".into()),
                    xpub: None,
                    created_at: 1,
                    balance: 0,
                },
                vtorrent_wallet::wallet::WatchOnlyEntry {
                    address: "VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k".into(),
                    label: Some("Keep".into()),
                    xpub: None,
                    created_at: 1,
                    balance: 0,
                },
            ],
            watch_only_xpubs: Vec::new(),
            extra_keys: Vec::new(),
        };
        install_hot_wallet_extra_key(&mut data, material);
        assert_eq!(data.extra_keys.len(), 1);
        assert_eq!(data.extra_keys[0].wif.as_str(), wif);
        assert_eq!(data.extra_keys[0].label.as_deref(), Some("Consolidation"));
        assert_eq!(data.watch_only.len(), 1);
        assert_eq!(data.watch_only[0].label.as_deref(), Some("Keep"));
    }
}
