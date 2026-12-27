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
    let admin_guard = state
        .admin_operation_lock
        .clone()
        .try_lock_owned()
        .map_err(|_| RpcError::BadRequest("another admin operation is already running".into()))?;
    let (addresses, extra_scripts) = {
        let _operation = state.wallet_operation_lock.lock().await;
        let _chat = state.wallet_chat_lock.lock().await;
        if !state.wallet_unlocked_under_lock().await {
            return Err(RpcError::WalletLocked);
        }
        let addresses = super::wallet::wallet_history_addresses(&state).await;
        let scripts = super::wallet::collect_history_scripts(&state, true).await;
        (addresses, scripts)
    };
    let mut scripts: HashSet<Vec<u8>> = extra_scripts
        .iter()
        .filter(|script| !script.is_empty())
        .cloned()
        .collect();
    for address in &addresses {
        let script = vtorrent_wallet::tx_builder::output_script_for_address(address)
            .ok()
            .filter(|script| !script.is_empty())
            .ok_or_else(|| RpcError::Internal("invalid wallet history address".into()))?;
        scripts.insert(script);
    }
    if scripts.is_empty() {
        return Err(RpcError::Internal(
            "wallet addresses could not be converted to scripts".into(),
        ));
    }
    let (tip_height, tip_hash) = {
        let chain = state.chain.lock().await;
        (
            chain.best_height(),
            chain
                .best_hash()
                .ok_or_else(|| RpcError::Internal("missing chain tip".into()))?,
        )
    };
    let best_peer = *state.best_peer_height.read().await;
    if *state.syncing.read().await || u64::from(tip_height) < best_peer {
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
    tokio::task::spawn_blocking(move || {
        let _guard = admin_guard;
        scan_history(
            &state,
            scripts,
            addresses.len(),
            scanned_from,
            tip_height,
            tip_hash,
        )
    })
    .await
    .map_err(|_| RpcError::Internal("rescan worker failed".into()))?
}

fn scan_history(
    state: &AppState,
    scripts: HashSet<Vec<u8>>,
    wallet_addresses: usize,
    scanned_from: u32,
    tip_height: u32,
    tip_hash: [u8; 32],
) -> RpcResult<Json<RescanResponse>> {
    let mut matched = HashSet::new();
    let mut received_sats = 0u64;
    let mut spent_sats = 0u64;
    let mut first_height = None;
    let mut last_height = None;
    // Lock the chain only for one block at a time so the node can keep
    // accepting blocks and serving requests during a long rescan.
    for height in scanned_from..=tip_height {
        if (height - scanned_from).is_multiple_of(1000) || height == tip_height {
            tracing::info!(height, tip_height, "scanning wallet history");
        }
        let chain = state.chain.blocking_lock();
        if chain.block_hash_at_height(tip_height) != Some(tip_hash) {
            return Err(RpcError::BadRequest(
                "chain changed during rescan; retry".into(),
            ));
        }
        let block = chain
            .block_at_height_with_source(height)
            .filter(|block| Some(block.hash()) == chain.block_hash_at_height(height))
            .ok_or_else(|| {
                RpcError::Internal(format!(
                    "rescan block history is unavailable at height {height}"
                ))
            })?;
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
            if !tx.is_coinbase() {
                for input in &tx.inputs {
                    let previous = chain
                        .get_transaction(&input.prev_txid)
                        .map(|(tx, _, _)| std::borrow::Cow::Borrowed(tx))
                        .or_else(|| {
                            chain
                                .get_transaction_owned(&input.prev_txid)
                                .filter(|(tx, _, _)| tx.txid() == input.prev_txid)
                                .map(|(tx, _, _)| std::borrow::Cow::Owned(tx))
                        })
                        .ok_or_else(|| {
                            RpcError::Internal("rescan input history is unavailable".into())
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
            }
            if matched_tx {
                first_height.get_or_insert(height);
                last_height = Some(height);
                matched.insert(tx.txid());
                received_sats = received_sats.saturating_add(received);
                spent_sats = spent_sats.saturating_add(spent);
            }
        }
    }
    Ok(Json(RescanResponse {
        scanned_from,
        tip_height,
        wallet_addresses,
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

    fn confirmed() -> Json<RescanRequest> {
        Json(RescanRequest {
            from_height: None,
            confirm: true,
        })
    }

    #[tokio::test]
    async fn rejects_replaced_tip_before_reading_history() {
        let state = Arc::new(AppState::new());
        let address = identity(61).1;
        *state.wallet_change_address.write().await = Some(address.clone());
        *state.wallet_unlock_expiry.write().await = Some(0);
        let mut original = vtorrent_node::chain::Chain::new_regtest_fast().unwrap();
        original.mint_to_address(&address, 10_000).unwrap();
        let mut replacement = vtorrent_node::chain::Chain::new_regtest_fast().unwrap();
        replacement.mint_to_address(&address, 20_000).unwrap();
        assert_ne!(original.best_hash(), replacement.best_hash());
        *state.chain.lock().await = original;
        let barrier = state.best_peer_height.write().await;
        let scan = rescan_wallet(State(state.clone()), confirmed());
        tokio::pin!(scan);
        tokio::select! {
            biased;
            result = &mut scan => panic!("unexpected early result: {result:?}"),
            _ = tokio::task::yield_now() => {}
        }
        *state.chain.lock().await = replacement;
        drop(barrier);
        assert!(
            matches!(scan.await, Err(RpcError::BadRequest(message)) if message.contains("chain changed"))
        );
    }

    #[tokio::test]
    async fn counts_spend_of_earlier_output_without_counting_unrelated_receipts() {
        let state = Arc::new(AppState::new());
        let (wif, address) = identity(61);
        let recipient = identity(62).1;
        let mut chain = vtorrent_node::chain::Chain::new_regtest_fast().unwrap();
        chain.mint_to_address(&address, 10_000).unwrap();
        let spend = vtorrent_wallet_service::build_governance_payments(
            &chain.get_utxos_for_address(&address),
            &[(
                vtorrent_wallet::tx_builder::output_script_for_address(&recipient).unwrap(),
                5_000,
            )],
            &recipient,
            1,
            &[wif.as_str()],
        )
        .unwrap();
        let mut pool = vtorrent_node::mempool::Mempool::new(100);
        pool.admit_with_chain_fee(&chain, spend).unwrap();
        chain.mint_to_address(&recipient, 1).unwrap();
        vtorrent_node::testnet::build_testnet_block(&mut chain, &mut pool, &[0x51], 1).unwrap();
        let tip = chain.best_hash();
        *state.chain.lock().await = chain;
        *state.wallet_change_address.write().await = Some(address);
        *state.wallet_unlock_expiry.write().await = Some(0);
        let report = rescan_wallet(
            State(state.clone()),
            Json(RescanRequest {
                from_height: Some(2),
                confirm: true,
            }),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(report.matched_transactions, 1);
        assert_eq!(report.first_height, Some(3));
        assert_eq!(report.received_sats, 0);
        assert_eq!(report.spent_sats, 10_000);
        assert_eq!(state.chain.lock().await.best_hash(), tip);
    }

    #[tokio::test]
    async fn refuses_syncing_even_without_a_peer_height() {
        let state = Arc::new(AppState::new());
        *state.wallet_change_address.write().await = Some(identity(61).1);
        *state.wallet_unlock_expiry.write().await = Some(0);
        *state.syncing.write().await = true;
        assert!(
            matches!(rescan_wallet(State(state), confirmed()).await, Err(RpcError::BadRequest(message)) if message.contains("syncing"))
        );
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
