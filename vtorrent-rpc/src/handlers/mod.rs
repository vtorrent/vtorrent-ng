use axum::{extract::State, Json};

use crate::error::{RpcError, RpcResult};
use crate::models::*;
use crate::state::AppState;
use std::sync::Arc;
use vtorrent_core::time::now_secs;

pub mod blockchain;
pub mod btc;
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
pub mod swap;
pub mod torrent;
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
pub use swap::*;
pub use torrent::*;
pub use wallet::*;
pub use wallet_meta::*;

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

#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct HotWalletData {
    pub version: u8,
    pub wif: zeroize::Zeroizing<String>,
    pub otp_secret: Option<zeroize::Zeroizing<String>>,
    #[serde(default)]
    pub last_totp_step: Option<u64>,
}

/// Verify the passphrase and encrypted TOTP configuration before returning a signing key.
pub async fn verify_wallet_auth(
    state: &AppState,
    passphrase: &str,
    otp_code: Option<&str>,
) -> RpcResult<zeroize::Zeroizing<String>> {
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
    let (wif, secret, mut payload) = if text.starts_with('{') {
        let data: HotWalletData = serde_json::from_str(text)
            .map_err(|_| RpcError::Internal("Encrypted wallet payload is corrupted".into()))?;
        if data.version != 1 {
            return Err(RpcError::Internal(
                "Unsupported hot wallet payload version".into(),
            ));
        }
        let secret = data
            .otp_secret
            .as_ref()
            .map(|secret| vtorrent_wallet::otp::TotpSecret::from_base32(secret))
            .transpose()
            .map_err(|_| {
                RpcError::Internal("Encrypted wallet TOTP configuration is corrupted".into())
            })?;
        (data.wif.clone(), secret, Some(data))
    } else {
        let secret = state.wallet_totp_secret.read().await.clone();
        (zeroize::Zeroizing::new(text.to_owned()), secret, None)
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
                let plaintext =
                    zeroize::Zeroizing::new(serde_json::to_vec(data).map_err(|_| {
                        RpcError::Internal("Unable to serialize hot wallet".into())
                    })?);
                let updated = vtorrent_wallet::encryption::encrypt_wallet(&plaintext, passphrase)
                    .map_err(|error| {
                    RpcError::Internal(format!("Wallet encryption failed: {error}"))
                })?;
                {
                    let mut current = state.wallet_encrypted.write().await;
                    let unchanged = current.as_ref().is_some_and(|wallet| {
                        wallet.version == encrypted.version
                            && wallet.salt == encrypted.salt
                            && wallet.nonce == encrypted.nonce
                            && wallet.ciphertext == encrypted.ciphertext
                    });
                    if !unchanged {
                        return Err(RpcError::BadRequest(
                            "Wallet changed during TOTP verification; retry with a new code".into(),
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
                        *current = Some(encrypted);
                    }
                    return Err(error);
                }
            }
            *last = Some(step);
        }
    }

    Ok(wif)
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
            otp_secret: Some(zeroize::Zeroizing::new(secret.to_base32())),
            last_totp_step: None,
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
}
