//! Operator admin helpers. Rescan is wallet-scoped and read-only with respect
//! to chain state; it verifies wallet history over the requested height range.

use axum::{extract::State, Json};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::sync::Arc;

use crate::error::{RpcError, RpcResult};
use crate::state::AppState;

#[derive(Debug, Deserialize)]
pub struct RescanRequest {
    #[serde(default)]
    pub from_height: Option<u32>,
    #[serde(default)]
    pub confirm: bool,
}

#[derive(Debug, Serialize)]
pub struct RescanResponse {
    pub scanned_from: u32,
    pub tip_height: u32,
    pub wallet_addresses: usize,
    pub wallet_scripts: usize,
    pub matched_transactions: usize,
    pub received_sats: u64,
    pub spent_sats: u64,
    pub first_height: Option<u32>,
    pub last_height: Option<u32>,
}

/// POST /api/v1/admin/rescan
pub async fn rescan_wallet(
    State(state): State<Arc<AppState>>,
    Json(req): Json<RescanRequest>,
) -> RpcResult<Json<RescanResponse>> {
    if !req.confirm {
        return Err(RpcError::BadRequest(
            "confirm must be true to rescan wallet history".into(),
        ));
    }
    if !state.is_wallet_unlocked().await {
        return Err(RpcError::WalletLocked);
    }
    let _admin_guard = state
        .admin_operation_lock
        .try_lock()
        .map_err(|_| RpcError::BadRequest("another admin operation is already running".into()))?;
    let addresses = crate::handlers::wallet::wallet_history_addresses(&state).await;
    let extra_scripts = crate::handlers::wallet::wallet_history_scripts(&state).await;
    let mut scripts: HashSet<Vec<u8>> = extra_scripts
        .iter()
        .filter(|script| !script.is_empty())
        .cloned()
        .collect();
    for address in &addresses {
        if let Ok(script) = vtorrent_wallet::tx_builder::output_script_for_address(address) {
            if !script.is_empty() {
                scripts.insert(script);
            }
        }
    }
    if !addresses.is_empty() && scripts.is_empty() {
        return Err(RpcError::Internal(
            "wallet addresses could not be converted to scripts".into(),
        ));
    }
    let tip_height = state.chain.lock().await.best_height();
    let best_peer = *state.best_peer_height.read().await;
    if best_peer != 0 && u64::from(tip_height) + 2 < best_peer {
        return Err(RpcError::BadRequest(
            "node is syncing; retry the rescan after sync completes".into(),
        ));
    }
    let scanned_from = match req.from_height {
        Some(height) if height > tip_height => {
            return Err(RpcError::BadRequest(format!(
                "from_height {height} exceeds tip height {tip_height}"
            )))
        }
        Some(height) => height,
        None => 0,
    };
    let mut matched: HashSet<String> = HashSet::new();
    let mut received_sats = 0u64;
    let mut spent_sats = 0u64;
    let mut first_height = None;
    let mut last_height = None;
    // Lock the chain only for one block at a time so the node can keep
    // accepting blocks and serving requests during a long rescan.
    for height in scanned_from..=tip_height {
        let block_result = {
            let chain = state.chain.lock().await;
            let block = chain.get_block_at_height_owned(height).ok_or_else(|| {
                RpcError::Internal(format!(
                    "rescan block history is unavailable at height {height}"
                ))
            })?;
            let mut block_matches = Vec::new();
            for tx in &block.transactions {
                let mut matched_tx = false;
                let mut received = 0u64;
                for output in &tx.outputs {
                    if scripts.contains(&output.script_pubkey) {
                        received = received.saturating_add(output.value);
                        matched_tx = true;
                    }
                }
                let mut spent = 0u64;
                for input in &tx.inputs {
                    if input.prev_vout == u32::MAX {
                        continue;
                    }
                    let (previous, _, _) = chain
                        .get_transaction_owned(&input.prev_txid)
                        .ok_or_else(|| {
                            RpcError::Internal(
                                "rescan input history is unavailable; refusing partial result"
                                    .into(),
                            )
                        })?;
                    let output =
                        previous
                            .outputs
                            .get(input.prev_vout as usize)
                            .ok_or_else(|| {
                                RpcError::Internal(
                                    "rescan input history is missing the referenced output".into(),
                                )
                            })?;
                    if scripts.contains(&output.script_pubkey) {
                        spent = spent.saturating_add(output.value);
                        matched_tx = true;
                    }
                }
                if matched_tx {
                    block_matches.push((hex::encode(tx.txid()), received, spent));
                }
            }
            (block_matches, height)
        };
        let (block_matches, block_height) = block_result;
        if !block_matches.is_empty() {
            first_height.get_or_insert(block_height);
            last_height = Some(block_height);
            for (txid, received, spent) in block_matches {
                matched.insert(txid);
                received_sats = received_sats.saturating_add(received);
                spent_sats = spent_sats.saturating_add(spent);
            }
        }
    }
    Ok(Json(RescanResponse {
        scanned_from,
        tip_height,
        wallet_addresses: addresses.len(),
        wallet_scripts: scripts.len(),
        matched_transactions: matched.len(),
        received_sats,
        spent_sats,
        first_height,
        last_height,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use vtorrent_core::keys::PrivateKey;

    fn identity(byte: u8) -> (String, String) {
        let key = PrivateKey::from_bytes([byte; 32], true).unwrap();
        let wif = key.to_wif(198);
        let address = vtorrent_wallet::tx_builder::pubkey_to_vtorrent_address(
            &key.public_key().unwrap().serialize(),
        )
        .unwrap();
        (wif, address)
    }

    #[tokio::test]
    async fn rescan_requires_confirm_unlock_and_scans_height_range() {
        let (_wif, address) = identity(61);
        let state = Arc::new(AppState::new());
        {
            let mut chain = state.chain.lock().await;
            *chain = vtorrent_node::chain::Chain::new_regtest().unwrap();
            chain.mint_to_address(&address, 10_000).unwrap();
            chain.mint_to_address(&address, 20_000).unwrap();
        }
        *state.wallet_change_address.write().await = Some(address.clone());
        *state.wallet_unlock_expiry.write().await = Some(0);

        let err = rescan_wallet(
            State(state.clone()),
            Json(RescanRequest {
                from_height: None,
                confirm: false,
            }),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, RpcError::BadRequest(_)));

        let response = rescan_wallet(
            State(state.clone()),
            Json(RescanRequest {
                from_height: None,
                confirm: true,
            }),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(response.wallet_addresses, 1);
        assert_eq!(response.matched_transactions, 2);
        assert_eq!(response.received_sats, 30_000);
        assert_eq!(response.spent_sats, 0);
        assert_eq!(response.first_height, Some(1));
        assert_eq!(response.last_height, Some(2));

        let recent = rescan_wallet(
            State(state.clone()),
            Json(RescanRequest {
                from_height: Some(2),
                confirm: true,
            }),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(recent.scanned_from, 2);
        assert_eq!(recent.matched_transactions, 1);
        assert_eq!(recent.received_sats, 20_000);
        assert_eq!(recent.first_height, Some(2));

        let err = rescan_wallet(
            State(state.clone()),
            Json(RescanRequest {
                from_height: Some(response.tip_height + 1),
                confirm: true,
            }),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, RpcError::BadRequest(_)));

        *state.best_peer_height.write().await = u64::from(response.tip_height) + 10;
        let err = rescan_wallet(
            State(state.clone()),
            Json(RescanRequest {
                from_height: None,
                confirm: true,
            }),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, RpcError::BadRequest(_)));
        *state.best_peer_height.write().await = 0;

        let _held = state.admin_operation_lock.lock().await;
        let err = rescan_wallet(
            State(state.clone()),
            Json(RescanRequest {
                from_height: None,
                confirm: true,
            }),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, RpcError::BadRequest(_)));
        drop(_held);

        let locked = Arc::new(AppState::new());
        *locked.wallet_change_address.write().await = Some(address);
        let err = rescan_wallet(
            State(locked),
            Json(RescanRequest {
                from_height: None,
                confirm: true,
            }),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, RpcError::WalletLocked));
    }
}
