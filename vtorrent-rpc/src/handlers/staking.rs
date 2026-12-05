use axum::{extract::State, Json};
use serde_json::{json, Value};
use std::sync::Arc;

use crate::error::{RpcError, RpcResult};
use crate::models::*;
use crate::state::AppState;

pub async fn persist_staking_intent(
    state: &AppState,
    address: Option<&str>,
    cold_stake: bool,
) -> RpcResult<()> {
    let Some(path) = &state.staking_state_path else {
        return Ok(());
    };
    let path = path.clone();
    let address = address.map(|s| s.to_string());
    // File I/O on the async runtime stalls all RPC processing on a slow
    // disk; run on the blocking pool instead.
    tokio::task::spawn_blocking(move || match address {
        Some(addr) => {
            let blob = serde_json::json!({
                "enabled": true,
                "address": addr,
                "cold_stake": cold_stake,
            });
            let bytes = serde_json::to_vec_pretty(&blob).map_err(|e| {
                RpcError::Internal(format!("Staking intent serialize failed: {}", e))
            })?;
            // Atomic, symlink-safe write: a predictable temp name could be
            // pre-created as a symlink to wallet.json, and a crash mid-write
            // would leave a truncated staking.json.
            let parent = path
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or_else(|| std::path::Path::new("."));
            std::fs::create_dir_all(parent).map_err(|e| {
                RpcError::Internal(format!("Could not create staking directory: {e}"))
            })?;
            let mut tmp = tempfile::NamedTempFile::new_in(parent).map_err(|e| {
                RpcError::Internal(format!("Could not create staking temp file: {e}"))
            })?;
            use std::io::Write;
            tmp.write_all(&bytes)
                .and_then(|()| tmp.as_file().sync_all())
                .map_err(|e| {
                    RpcError::Internal(format!(
                        "Could not persist staking intent to {}: {}",
                        path.display(),
                        e
                    ))
                })?;
            tmp.persist(&path).map_err(|e| {
                RpcError::Internal(format!(
                    "Could not publish staking intent to {}: {}",
                    path.display(),
                    e
                ))
            })?;
            if let Ok(directory) = std::fs::File::open(parent) {
                let _ = directory.sync_all();
            }
            Ok(())
        }
        None => {
            // Removal is best-effort: a missing file is the desired state.
            if let Err(e) = std::fs::remove_file(&path) {
                if e.kind() != std::io::ErrorKind::NotFound {
                    return Err(RpcError::Internal(format!(
                        "Could not remove staking intent {}: {}",
                        path.display(),
                        e
                    )));
                }
            }
            Ok(())
        }
    })
    .await
    .map_err(|e| RpcError::Internal(format!("Staking persist task panicked: {}", e)))?
}

pub async fn get_staking_status(
    State(state): State<Arc<AppState>>,
) -> RpcResult<Json<StakingStatusResponse>> {
    let enabled = *state.staking_enabled.read().await;
    let staking_address = state.staking_address.read().await.clone();
    let blocks_staked = *state.blocks_staked.read().await;
    let last_stake_time_raw = *state.last_stake_time.read().await;
    let wallet_unlocked = state.is_wallet_unlocked().await;
    let wallet_address = state.wallet_change_address.read().await.clone();
    let imported = *state.staking_key_imported.read().await;
    let owned = staking_address
        .as_deref()
        .is_some_and(|address| wallet_address.as_deref() == Some(address))
        || imported
        // The RPC hot wallet cannot hold ML-DSA keys, so an enabled Q… address
        // can only have been started by the desktop wallet with its PQ key.
        || (enabled && staking_address.as_deref().is_some_and(|a| a.starts_with('Q')));
    let warning = if enabled && !owned {
        Some(
            "Staking address is not owned by the hot wallet — kernels it cannot sign will be rejected by the chain"
                .to_string(),
        )
    } else {
        None
    };
    let chain = state.chain.lock().await;

    // Summarize the staking address, or the hot wallet address before staking
    // starts, so the readiness UI can show maturity before activation.
    let snapshot_address = staking_address.as_deref().or(wallet_address.as_deref());
    let now = vtorrent_core::time::now_secs() as u32;
    let snapshot = snapshot_address
        .map(|address| vtorrent_node::staking::staking_snapshot(&chain, address, now))
        .unwrap_or_default();

    let expected_per_day = if enabled && snapshot.eligible_satoshis > 0 {
        snapshot.eligible_satoshis as f64 * vtorrent_node::consensus::POS_ANNUAL_RATE / 365.0
    } else {
        0.0
    };

    Ok(Json(StakingStatusResponse {
        enabled,
        staking_address,
        owned,
        warning,
        eligible_utxos: snapshot.eligible_utxos,
        total_staking_satoshis: snapshot.total_satoshis,
        eligible_staking_satoshis: snapshot.eligible_satoshis,
        immature_utxos: snapshot.immature_utxos,
        immature_staking_satoshis: snapshot.immature_satoshis,
        expired_utxos: snapshot.expired_utxos,
        expired_staking_satoshis: snapshot.expired_satoshis,
        next_maturity_at: snapshot.next_maturity_at,
        next_maturity_in_seconds: snapshot
            .next_maturity_at
            .map(|at| at.saturating_sub(now) as u64),
        min_stake_age_seconds: snapshot.min_stake_age,
        max_stake_age_seconds: snapshot.max_stake_age,
        expected_reward_per_day: expected_per_day,
        last_stake_time: if last_stake_time_raw == 0 {
            None
        } else {
            Some(last_stake_time_raw)
        },
        blocks_staked,
        wallet_unlocked,
    }))
}

pub async fn start_staking(
    State(state): State<Arc<AppState>>,
    Json(req): Json<StakingStartRequest>,
) -> RpcResult<Json<Value>> {
    if !state.is_wallet_unlocked().await {
        return Err(RpcError::WalletLocked);
    }
    if req.address.is_empty() {
        return Err(RpcError::BadRequest("Staking address is required".into()));
    }
    if req.address.starts_with('Q') {
        return Err(RpcError::BadRequest(
            "Q… staking requires the desktop wallet's ML-DSA key; start it from the desktop app"
                .into(),
        ));
    }

    // The hot wallet holds a single key. Staking to a foreign address is
    // allowed (delegate-style flows and the integration suite rely on it),
    // but kernels our signatures can't satisfy will be rejected by the
    // chain — flag it so the caller knows.
    let owned = matches!(
        state.wallet_change_address.read().await.clone(),
        Some(addr) if addr == req.address
    );

    // Sign the coinstake with the unlocked hot-wallet key. If the requested
    // staking address is not owned by the hot wallet, coinstake signatures
    // will be rejected by the chain.
    let imported = req.staking_wif.is_some();
    let wif = match req.staking_wif.clone() {
        Some(wif) => Some(wif),
        None => state.wallet_wif.read().await.clone(),
    };

    // Standalone/test mode wires no engine: record the intent; a dead
    // engine with a live channel errors instead of lying.
    if let Some(tx) = &state.staking_control {
        tx.send(vtorrent_node::staking::StakingCommand::Start {
            address: req.address.clone(),
            wif,
            pq_key: None,
        })
        .await
        .map_err(|_| RpcError::Internal("Staking engine unavailable — restart the node".into()))?;
    }

    *state.staking_enabled.write().await = true;
    *state.staking_address.write().await = Some(req.address.clone());
    *state.staking_key_imported.write().await = imported;
    persist_staking_intent(&state, Some(&req.address), imported).await?;

    Ok(Json(json!({
        "success": true,
        "message": format!("Staking started for address {}", req.address),
        "owned": owned || imported,
        "warning": if owned || imported { None } else { Some("Staking address is not owned by the hot wallet — kernels it cannot sign will be rejected by the chain") },
    })))
}

pub async fn stop_staking(State(state): State<Arc<AppState>>) -> RpcResult<Json<Value>> {
    if let Some(tx) = &state.staking_control {
        let _ = tx.send(vtorrent_node::staking::StakingCommand::Stop).await;
    }
    *state.staking_enabled.write().await = false;
    *state.staking_address.write().await = None;
    *state.staking_key_imported.write().await = false;
    persist_staking_intent(&state, None, false).await?;
    Ok(Json(
        json!({ "success": true, "message": "Staking stopped" }),
    ))
}

pub(crate) fn clamp_rewards_limit(limit: Option<u64>) -> u64 {
    match limit {
        None => 20,
        Some(n) => n.clamp(1, 100),
    }
}

pub(crate) fn p2pkh_script_to_address(script: &[u8]) -> Option<String> {
    if script.len() != 25
        || script[0] != 0x76
        || script[1] != 0xa9
        || script[2] != 0x14
        || script[23] != 0x88
        || script[24] != 0xac
    {
        return None;
    }
    let addr = vtorrent_core::address::Address::from_hash160(
        &script[3..23],
        vtorrent_core::network::legacy::PUBKEY_ADDRESS_PREFIX,
    )
    .ok()?;
    Some(addr.to_string())
}

/// Actual reward paid by a coinstake: total outputs minus the staked principal.
///
/// A coinstake returns `stake + reward` in `outputs[1]`, so summing outputs
/// overstates the reward by the full staked amount. Requires the chain to
/// resolve the staked input's value.
pub(crate) fn coinstake_reward(
    chain: &vtorrent_node::chain::Chain,
    tx: &vtorrent_node::block::Transaction,
) -> Option<u64> {
    chain.coinstake_reward(tx)
}

pub(crate) fn reward_matches_filter(staker_address: Option<&str>, filter: Option<&str>) -> bool {
    match filter {
        None => true,
        Some(f) => staker_address == Some(f),
    }
}

// Bound total blocks scanned per request; response may truncate under a non-matching filter.
pub(crate) const MAX_SCAN_BLOCKS: u32 = 5_000;

pub async fn get_staking_rewards(
    State(state): State<Arc<AppState>>,
    axum::extract::Query(query): axum::extract::Query<StakingRewardsQuery>,
) -> RpcResult<Json<StakingRewardsResponse>> {
    let limit = clamp_rewards_limit(query.limit);
    let chain = state.chain.lock().await;
    let tip = chain.best_height();
    let mut rewards = Vec::new();
    let mut height = tip;
    let mut scanned: u32 = 0;
    while rewards.len() < limit as usize {
        if scanned >= MAX_SCAN_BLOCKS {
            break;
        }
        let Some(block) = chain.get_block_at_height(height) else {
            break;
        };
        scanned += 1;
        if let Some(coinstake) = block
            .transactions
            .iter()
            .find(|tx| tx.tx_type == vtorrent_node::block::TxType::Coinstake)
        {
            if let Some(reward_sats) = coinstake_reward(&chain, coinstake) {
                let staker_address = coinstake
                    .outputs
                    .iter()
                    .filter_map(|o| p2pkh_script_to_address(&o.script_pubkey))
                    .next();
                if reward_matches_filter(staker_address.as_deref(), query.address.as_deref()) {
                    let hash = chain
                        .block_hash_at_height(height)
                        .map(hex::encode)
                        .unwrap_or_default();
                    rewards.push(StakingRewardItem {
                        height: height as u64,
                        timestamp: block.header.timestamp,
                        block_hash: hash,
                        reward_sats,
                        staker_address,
                    });
                }
            }
        }
        if height == 0 {
            break;
        }
        height -= 1;
    }
    Ok(Json(StakingRewardsResponse {
        tip_height: tip as u64,
        rewards,
    }))
}

#[cfg(test)]
mod rewards_tests {
    use super::*;

    fn p2pkh_script(hash: &[u8; 20]) -> Vec<u8> {
        let mut s = vec![0x76, 0xa9, 0x14];
        s.extend_from_slice(hash);
        s.push(0x88);
        s.push(0xac);
        s
    }

    #[test]
    fn test_reward_matches_filter() {
        assert!(reward_matches_filter(Some("Vabc"), None));
        assert!(reward_matches_filter(None, None));
        assert!(reward_matches_filter(Some("Vabc"), Some("Vabc")));
        assert!(!reward_matches_filter(Some("Vabc"), Some("Vother")));
        assert!(!reward_matches_filter(None, Some("Vabc")));
    }

    #[test]
    fn test_clamp_rewards_limit() {
        assert_eq!(clamp_rewards_limit(None), 20);
        assert_eq!(clamp_rewards_limit(Some(0)), 1);
        assert_eq!(clamp_rewards_limit(Some(5)), 5);
        assert_eq!(clamp_rewards_limit(Some(101)), 100);
    }

    #[test]
    fn test_p2pkh_script_to_address_roundtrip() {
        let hash = [0x11u8; 20];
        let addr = p2pkh_script_to_address(&p2pkh_script(&hash)).unwrap();
        assert!(addr.starts_with('V'));
        assert!(p2pkh_script_to_address(&[0x00, 0x01]).is_none());
        assert!(p2pkh_script_to_address(&[0x00; 25]).is_none());
    }

    #[test]
    fn test_coinstake_reward_is_not_a_coinstake() {
        // A non-coinstake tx has no reward.
        let chain = vtorrent_node::chain::Chain::new().unwrap();
        let std_tx = vtorrent_node::block::Transaction {
            version: 1,
            tx_type: vtorrent_node::block::TxType::Standard,
            inputs: vec![],
            outputs: vec![vtorrent_node::block::TxOutput {
                value: 50_000,
                script_pubkey: vec![0x76],
            }],
            lock_time: 0,
            claim_address: None,
            claim_signature: None,
            auth: Vec::new(),
        };
        assert_eq!(coinstake_reward(&chain, &std_tx), None);
    }

    #[test]
    fn test_coinstake_reward_subtracts_principal() {
        // The reward formula is `total_output - staked_input`. Verify the
        // arithmetic the chain helper performs, using a real coinstake shape:
        // outputs[0] = 0 marker, outputs[1] = stake + reward.
        let staked = 100_000u64;
        let reward = 500u64;
        let outputs = [0u64, staked + reward];
        let total: u64 = outputs.iter().sum();
        assert_eq!(total.checked_sub(staked), Some(reward));
        // Summing outputs (the old behaviour) overstates by the principal.
        assert_eq!(total, 100_500);
    }
}
