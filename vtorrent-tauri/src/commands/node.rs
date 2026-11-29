use serde::Serialize;
use std::sync::Arc;

use crate::{
    error::{Result, TauriError},
    state::AppState,
};

#[derive(Debug, Serialize)]
pub struct NodeInfoResult {
    pub running: bool,
    pub version: String,
    pub network: String,
    pub block_height: u64,
    pub best_block_hash: String,
    pub connections: usize,
    pub syncing: bool,
    pub sync_percent: f64,
    pub mempool_size: usize,
    pub uptime_secs: u64,
}

#[derive(Debug, Serialize)]
pub struct TxResult {
    pub txid: String,
    pub block_height: u32,
    pub confirmations: u32,
    pub timestamp: u32,
    pub tx_type: String,
    pub amount_satoshis: u64,
    pub fee_satoshis: u64,
    pub display: String,
}

/// Default testnet (soak) bootstrap peers. Empty until phase-B infra lands a
/// stable public seed — until then the UI seed field is the only way in.
pub const DEFAULT_TESTNET_SEEDS: &[&str] = &[];

/// Resolve the requested network name to its canonical chain ID.
fn resolve_network(network: Option<&str>) -> &'static str {
    if matches!(network, Some("testnet")) {
        "vtorrent-regtest"
    } else {
        "vtorrent-mainnet"
    }
}

pub(crate) fn wallet_btc_seed(wallet: &vtorrent_wallet::wallet::Wallet) -> Option<[u8; 64]> {
    use sha2::{Digest, Sha512};
    wallet
        .mnemonic()
        .and_then(|m| vtorrent_wallet::hd::Mnemonic::from_phrase(m).ok())
        .and_then(|m| m.to_seed().ok())
        .map(|s| *s)
        .or_else(|| {
            let wif = wallet.btc_identity_wif()?;
            let mut hasher = Sha512::new();
            hasher.update(b"vtorrent-ng-btc-seed-v1");
            hasher.update(wif.as_bytes());
            Some(hasher.finalize().into())
        })
}

pub(crate) fn ensure_no_legacy_btc_wallet(
    wallet_path: Option<&std::path::Path>,
) -> crate::error::Result<()> {
    let mut candidates = Vec::new();
    if let Some(parent) = wallet_path.and_then(|path| path.parent()) {
        for name in [
            "btc_utxos.json",
            "btc_utxos-mainnet.json",
            "btc_utxos-testnet.json",
            "btc_utxos-regtest.json",
        ] {
            candidates.push(parent.join(name));
        }
    } else {
        for name in [
            "vtorrent_btc_utxos.json",
            "vtorrent_btc_utxos-mainnet.json",
            "vtorrent_btc_utxos-testnet.json",
            "vtorrent_btc_utxos-regtest.json",
        ] {
            candidates.push(std::env::temp_dir().join(name));
        }
    }
    for path in candidates {
        match std::fs::symlink_metadata(&path) {
            Ok(_) => {
                return Err(crate::error::TauriError::BtcAssistedRecovery(format!(
                    "legacy BTC wallet state exists at {}; preserve it and resolve its ownership before starting the BTC wallet",
                    path.display()
                )))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(crate::error::TauriError::Io(error.to_string()));
            }
        }
    }
    Ok(())
}

pub(crate) fn btc_wallet_id(seed: &[u8; 64]) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(b"vtorrent-btc-wallet-id-v1");
    hasher.update(seed);
    hasher.finalize().into()
}

pub(crate) fn btc_utxo_path(
    wallet_path: Option<&std::path::Path>,
    network: bitcoin::Network,
    seed: &[u8; 64],
) -> std::path::PathBuf {
    let wallet_id = hex::encode(&btc_wallet_id(seed)[..8]);
    let label = match network {
        bitcoin::Network::Bitcoin => "mainnet",
        bitcoin::Network::Testnet => "testnet",
        bitcoin::Network::Regtest => "regtest",
        _ => "other",
    };
    wallet_path
        .and_then(|path| path.parent())
        .map(|parent| parent.join(format!("btc_utxos-{label}-{wallet_id}.json")))
        .unwrap_or_else(|| {
            std::env::temp_dir().join(format!("vtorrent_btc_utxos-{wallet_id}.json"))
        })
}

/// Create the first BTC state for both supported networks before the wallet
/// file is published. The seed was just generated, so no prior history exists.
pub(crate) fn create_initial_btc_states(
    wallet_path: &std::path::Path,
    seed: &[u8; 64],
) -> crate::error::Result<()> {
    for network in [bitcoin::Network::Bitcoin, bitcoin::Network::Regtest] {
        let path = btc_utxo_path(Some(wallet_path), network, seed);
        vtorrent_btc::wallet::BtcWallet::with_persistence_attested_seed(*seed, network, path, true)
            .map_err(|error| {
                crate::error::TauriError::Io(format!(
                    "Could not create the initial BTC wallet state: {error}"
                ))
            })?;
    }
    Ok(())
}

fn btc_startup_error(error: std::io::Error) -> TauriError {
    if vtorrent_btc::repair::is_repair_pending(&error) {
        TauriError::BtcRepairPending(format!(
            "A BTC repair is pending or incomplete for this wallet; retry the authenticated repair, then start the node. If the repair reports a conflict, preserve the files and use assisted recovery: {error}"
        ))
    } else if vtorrent_btc::repair::requires_assisted_recovery(&error)
        || vtorrent_btc::utxo::is_invalid_state_path(&error)
    {
        TauriError::BtcAssistedRecovery(format!(
            "BTC state cannot be opened safely; preserve all files and use assisted recovery: {error}"
        ))
    } else if vtorrent_btc::repair::is_writer_contention(&error) {
        TauriError::Wallet(format!(
            "BTC state is in use by another process; close other app instances or quit them, then retry starting the node: {error}"
        ))
    } else if vtorrent_btc::utxo::is_missing_wallet_state(&error) {
        TauriError::BtcStateMissing(format!(
            "BTC state is missing for this wallet; if the wallet has no prior BTC history, authorize a repair before starting the node: {error}"
        ))
    } else {
        TauriError::Io(format!("Could not open BTC wallet state: {error}"))
    }
}

/// Open the selected network's state after refusing any pending repair while
/// holding that network's writer lock.
pub(crate) fn open_btc_wallet_for_startup(
    wallet_path: &std::path::Path,
    seed: &[u8; 64],
    network: bitcoin::Network,
) -> crate::error::Result<vtorrent_btc::wallet::BtcWallet> {
    ensure_no_legacy_btc_wallet(Some(wallet_path))?;
    let paths = vtorrent_btc::repair::RepairPaths::new(
        btc_utxo_path(Some(wallet_path), bitcoin::Network::Bitcoin, seed),
        btc_utxo_path(Some(wallet_path), bitcoin::Network::Regtest, seed),
    )
    .map_err(btc_startup_error)?;
    let utxo_path = btc_utxo_path(Some(wallet_path), network, seed);
    vtorrent_btc::wallet::BtcWallet::with_persistence_checked(*seed, network, utxo_path, || {
        paths.ensure_idle()
    })
    .map_err(btc_startup_error)
}

pub(crate) struct LoadedBtcWallet {
    pub wallet: vtorrent_btc::wallet::BtcWallet,
    pub path: std::path::PathBuf,
}

#[cfg(test)]
pub(crate) static START_NODE_BTC_ONLY: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Take the wallet selection snapshot and open the node's BTC wallet under the
/// selection guard. Kept separate from node/network startup so it is testable.
pub(crate) fn load_btc_wallet_for_node(
    state: &AppState,
    network: bitcoin::Network,
) -> crate::error::Result<Option<LoadedBtcWallet>> {
    let _selection = state.lock_wallet_selection()?;
    let (seed, wallet_path) = {
        let wallet_guard = state.wallet.lock().map_err(|_| TauriError::WalletLocked)?;
        let seed = wallet_guard.as_ref().and_then(wallet_btc_seed);
        let path = state
            .wallet_path
            .lock()
            .map_err(|_| TauriError::WalletLocked)?
            .clone();
        (seed, path)
    };
    match (seed, wallet_path) {
        (Some(seed), Some(wallet_path)) => {
            let seed = zeroize::Zeroizing::new(seed);
            let path = btc_utxo_path(Some(&wallet_path), network, &seed);
            let wallet = open_btc_wallet_for_startup(&wallet_path, &seed, network)?;
            Ok(Some(LoadedBtcWallet { wallet, path }))
        }
        (Some(_), None) => Err(TauriError::InvalidInput(
            "Wallet has a BTC seed but no wallet path; open or create the wallet again".into(),
        )),
        (None, _) => Ok(None),
    }
}

#[tauri::command]
pub async fn start_node(
    state: tauri::State<'_, AppState>,
    network: Option<String>,
    seeds: Option<Vec<String>>,
) -> Result<NodeInfoResult> {
    use crate::state::NodeHandle;
    use vtorrent_node::node::{Node, NodeConfig};
    use vtorrent_rpc::state::AppState as RpcAppState;

    let network_name = resolve_network(network.as_deref());

    let mut node_guard = state.node.lock().await;
    {
        if let Some(handle) = node_guard.as_ref() {
            if handle.network != network_name {
                return Err(TauriError::NodeError(format!(
                    "node running on {}; restart the app to switch networks",
                    handle.network
                )));
            }
            drop(node_guard);
            return get_node_info(state).await;
        }
    }

    let mut config = NodeConfig {
        load_persisted_checkpoint: true,
        ..NodeConfig::default()
    };
    if network_name == "vtorrent-regtest" {
        // Soak recipe: regtest consensus chain, MAINNET P2P magic (the soak
        // fleet runs without --testnet), isolated (no mainnet DHT/DNS), and
        // explicit seeds only.
        config.regtest = true;
        config.regtest_fast_stake = true;
        config.isolated = true;
        config.data_dir = config.data_dir.join("testnet");
        let seeds = seeds.unwrap_or_default();
        config.extra_seeds = if seeds.is_empty() {
            DEFAULT_TESTNET_SEEDS
                .iter()
                .map(|s| s.to_string())
                .collect()
        } else {
            seeds
        };
    }
    let btc_network = if config.regtest {
        bitcoin::Network::Regtest
    } else if config.testnet {
        bitcoin::Network::Testnet
    } else {
        bitcoin::Network::Bitcoin
    };
    // Open the selected BTC state before creating or loading node state. A
    // pending/missing state must fail before the node touches its data dir.
    let btc_wallet = load_btc_wallet_for_node(state.inner(), btc_network)?;
    #[cfg(test)]
    if START_NODE_BTC_ONLY.swap(false, std::sync::atomic::Ordering::SeqCst) {
        return Ok(NodeInfoResult {
            running: false,
            version: env!("CARGO_PKG_VERSION").to_string(),
            network: network_name.to_string(),
            block_height: 0,
            best_block_hash: String::new(),
            connections: 0,
            syncing: false,
            sync_percent: 0.0,
            mempool_size: 0,
            uptime_secs: 0,
        });
    }
    std::fs::create_dir_all(&config.data_dir).map_err(|e| {
        TauriError::Io(format!(
            "Could not create data directory {}: {e}",
            config.data_dir.display()
        ))
    })?;
    let data_dir = config.data_dir.clone();
    let chain_db_path = config.data_dir.join("chain.db");
    let block_store = Arc::new(
        vtorrent_store::BlockStore::open(&chain_db_path)
            .map_err(|e| TauriError::NodeError(format!("Could not open chain store: {e}")))?,
    );
    let mut chain = if config.regtest_fast_stake {
        block_store.load_into_fast_regtest_chain_with_cache(4096)
    } else if config.regtest {
        block_store.load_into_regtest_chain_with_cache(4096)
    } else {
        block_store.load_into_chain_with_cache(4096)
    }
    .map_err(|e| TauriError::NodeError(format!("Could not load chain: {e}")))?;
    chain.set_body_source(block_store.clone());
    let regtest = config.regtest;
    let regtest_fast_stake = config.regtest_fast_stake;
    let mut node =
        Node::new_with_chain(config, chain).map_err(|e| TauriError::NodeError(e.to_string()))?;

    let mempool_path = data_dir.join("mempool.json");
    {
        let saved = vtorrent_node::mempool::Mempool::load_saved(&mempool_path);
        if !saved.is_empty() {
            let chain = node.chain_arc();
            let mempool = node.mempool_arc();
            let chain = chain.lock().await;
            let mut mempool = mempool.lock().await;
            let mut admitted = 0usize;
            for (tx, _old_fee) in saved {
                if mempool.admit_with_chain_fee(&chain, tx).is_ok() {
                    admitted += 1;
                }
            }
            drop(chain);
            drop(mempool);
            if admitted > 0 {
                tracing::info!("Restored {} mempool transactions from disk", admitted);
            }
        }
    }

    let mut rpc_state = RpcAppState::new_with_shared(node.chain_arc(), node.mempool_arc());
    rpc_state.network = network_name.to_string();
    rpc_state.regtest = regtest;
    rpc_state.staking_state_path = Some(data_dir.join("staking.json"));
    *rpc_state.btc_network.write().await = btc_network;
    rpc_state
        .spv_chain
        .write()
        .await
        .set_genesis(
            vtorrent_node::genesis::GENESIS_HASH,
            vtorrent_node::genesis::GENESIS_BITS,
        )
        .map_err(|error| TauriError::InvalidInput(format!("SPV genesis: {error}")))?;
    if let Ok(peer) = std::env::var("VTORRENT_BTC_PEER") {
        if !peer.trim().is_empty() {
            *rpc_state.btc_peer.write().await = Some(peer);
        }
    }
    // Wire the P2P broadcast channel. Without this, desktop sends are admitted
    // to the local mempool but never relayed to peers.
    rpc_state.tx_submit = Some(node.tx_submit_sender());
    rpc_state.order_submit = Some(node.order_submit_sender());
    rpc_state.swap_recovery_dir = Some({
        let path = state
            .wallet_path
            .lock()
            .map_err(|_| TauriError::WalletLocked)?;
        path.as_ref()
            .map(|p| p.with_extension("swaps"))
            .unwrap_or_else(|| std::path::PathBuf::from("swaps"))
    });

    if let Some(loaded) = btc_wallet {
        let utxo_path = loaded.path;
        *rpc_state.btc_wallet.write().await = Some(loaded.wallet);
        tracing::info!(
            "BTC wallet loaded with UTXO persistence: {}",
            utxo_path.display()
        );
    }

    let has_wallet = state
        .wallet
        .lock()
        .map_err(|_| TauriError::WalletLocked)?
        .is_some();
    if has_wallet {
        state.sync_swap_wallet(&rpc_state).await?;
    }

    let (event_tx, mut node_rx) = vtorrent_node::events::channel(1024);
    node.set_event_sender(event_tx);

    rpc_state.staking_control = Some(node.staking_control());
    rpc_state.ban_manager = Some(node.ban_manager_handle());
    if has_wallet {
        vtorrent_rpc::handlers::wallet::resume_staking_if_requested(&rpc_state).await;
    }

    let handle = NodeHandle {
        rpc_state: rpc_state.clone(),
        network: network_name.to_string(),
        start_time: std::time::Instant::now(),
        mempool_path: Some(mempool_path.clone()),
        stop: node.stop_handle(),
    };
    *node_guard = Some(handle);
    // Both swap reconcilers are required: the BTC loop observes the maker's
    // claim, records the preimage, and submits the taker's automatic VTR claim.
    let _swap_services = vtorrent_rpc::services::spawn_swap_services(rpc_state.clone());
    // The desktop previously created a BTC wallet but never synced headers or
    // scanned for UTXOs. Use the same shared loop as the daemon.
    tokio::spawn(vtorrent_rpc::btc_sync::run_sync_loop(std::sync::Arc::new(
        rpc_state.clone(),
    )));
    let mempool_for_saver = Arc::clone(&rpc_state.mempool);
    let mempool_path_for_saver = mempool_path.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            let mempool = mempool_for_saver.lock().await;
            if let Err(error) = mempool.save_to(&mempool_path_for_saver) {
                tracing::warn!("mempool save failed: {}", error);
            }
        }
    });

    {
        let blocks_staked = Arc::clone(&rpc_state.blocks_staked);
        let last_stake_time = Arc::clone(&rpc_state.last_stake_time);
        let rewards_earned = Arc::clone(&rpc_state.rewards_earned_sats);
        let peer_count = Arc::clone(&rpc_state.peer_count);
        let best_peer_height = Arc::clone(&rpc_state.best_peer_height);
        let store = Arc::clone(&block_store);
        let chain = Arc::clone(&rpc_state.chain);
        tokio::spawn(async move {
            loop {
                match node_rx.recv().await {
                    Ok(event) => match &*event {
                        vtorrent_node::events::NodeEvent::NewBlock {
                            height,
                            block,
                            utxos_added,
                            utxos_removed,
                            claimed_addresses,
                            ..
                        } => {
                            if let Err(e) = store.append_block(
                                block,
                                *height,
                                utxos_added,
                                utxos_removed,
                                claimed_addresses,
                            ) {
                                tracing::error!(
                                    "BlockStore::append_block failed at height {}: {}",
                                    height,
                                    e
                                );
                            }
                        }
                        vtorrent_node::events::NodeEvent::Reorg {
                            rolled_back_blocks,
                            applied_fork_blocks,
                            ..
                        } => {
                            for rb in rolled_back_blocks {
                                if let Err(e) = store.rollback_tip(
                                    &rb.utxos_to_restore,
                                    &rb.utxos_to_remove,
                                    &rb.claimed_to_remove,
                                ) {
                                    tracing::error!(
                                        "BlockStore::rollback_tip failed for block {} at height {}: {}",
                                        hex::encode(rb.hash),
                                        rb.height,
                                        e
                                    );
                                }
                            }
                            for fb in applied_fork_blocks {
                                if let Err(e) = store.append_block(
                                    &fb.block,
                                    fb.height,
                                    &fb.utxos_added,
                                    &fb.utxos_removed,
                                    &fb.claimed_addresses,
                                ) {
                                    tracing::error!(
                                        "BlockStore::append_block (reorg) failed at height {}: {}",
                                        fb.height,
                                        e
                                    );
                                }
                            }
                        }
                        vtorrent_node::events::NodeEvent::StakingReward { reward_sats, .. } => {
                            *blocks_staked.write().await += 1;
                            *last_stake_time.write().await = std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)
                                .unwrap_or_default()
                                .as_secs()
                                as u32;
                            let current = *rewards_earned.read().await;
                            *rewards_earned.write().await = current.saturating_add(*reward_sats);
                        }
                        vtorrent_node::events::NodeEvent::PeerConnected { height, .. } => {
                            *peer_count.write().await += 1;
                            let mut best = best_peer_height.write().await;
                            *best = (*best).max(u64::from(*height));
                        }
                        vtorrent_node::events::NodeEvent::PeerDisconnected { .. } => {
                            let mut count = peer_count.write().await;
                            *count = count.saturating_sub(1);
                        }
                        _ => {}
                    },
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                        // Dropped events may include NewBlock/Reorg persistence.
                        // Rebuild the store from the chain so a restart cannot
                        // replay a stale or diverged tail.
                        tracing::error!(
                            "desktop event bridge lagged, {} events lost; checking block store",
                            n
                        );
                        let (tip, store_height, diverged) = {
                            let chain = chain.lock().await;
                            let tip = chain.best_height();
                            let store_height = store.best_height().unwrap_or(0);
                            let store_hash = store.best_hash().ok().flatten();
                            let diverged = store_hash.is_some_and(|hash| {
                                chain.block_hash_at_height(store_height) != Some(hash)
                            });
                            (tip, store_height, diverged)
                        };
                        if !diverged && store_height >= tip {
                            tracing::debug!(
                                "desktop event bridge lagged but the block store is current; no rebuild"
                            );
                            continue;
                        }
                        let blocks = {
                            let chain = chain.lock().await;
                            (0..=chain.best_height())
                                .map(|h| chain.get_block_at_height_owned(h))
                                .collect::<Option<Vec<_>>>()
                        };
                        let Some(blocks) = blocks else {
                            tracing::error!(
                                "desktop event bridge lagged and a pruned body is unavailable; \
                                 the block store may be behind"
                            );
                            continue;
                        };
                        let result = if regtest && regtest_fast_stake {
                            store.rebuild_from_fast_regtest_blocks(&blocks)
                        } else if regtest {
                            store.rebuild_from_regtest_blocks(&blocks)
                        } else {
                            store.rebuild_from_blocks(&blocks)
                        };
                        if let Err(e) = result {
                            tracing::error!("desktop block store rebuild after lag failed: {}", e);
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
        });
    }

    tokio::spawn(async move {
        if let Err(e) = node.start().await {
            tracing::error!("Node stopped with error: {}", e);
        }
    });

    tracing::info!("vTorrent node started in background");
    drop(node_guard);
    get_node_info(state).await
}

/// Stop the node so its listeners, RPC state, and wallet/state locks release.
///
/// The desktop previously required an app restart to switch wallets, restore a
/// backup, or change networks.
#[tauri::command]
pub async fn stop_node(state: tauri::State<'_, AppState>) -> Result<()> {
    let mut guard = state.node.lock().await;
    let handle = guard
        .take()
        .ok_or_else(|| TauriError::NodeError("Node is not running".into()))?;
    let _ = handle.stop.send(true);
    // Give the event loop a moment to drop its listeners before the caller
    // opens a wallet or starts a new node.
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    tracing::info!("vTorrent node stop requested from the desktop");
    Ok(())
}

#[cfg(test)]
mod stop_tests {
    use super::*;

    #[tokio::test]
    async fn stop_node_releases_the_handle_and_signals_the_loop() {
        use tauri::Manager;

        let app = tauri::test::mock_builder()
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .unwrap();
        app.manage(AppState::new());
        let state = app.state::<AppState>();
        let (stop, stopped) = tokio::sync::watch::channel(false);
        *state.node.lock().await = Some(crate::state::NodeHandle {
            rpc_state: vtorrent_rpc::state::AppState::new(),
            network: "vtorrent-mainnet".into(),
            start_time: std::time::Instant::now(),
            mempool_path: None,
            stop,
        });

        stop_node(state.clone()).await.unwrap();
        assert!(state.node.lock().await.is_none(), "handle must be released");
        assert!(*stopped.borrow(), "the event loop must be told to stop");

        let error = stop_node(state).await.expect_err("a second stop must fail");
        assert!(error.to_string().contains("not running"), "{error}");
    }
}

#[tauri::command]
pub async fn get_node_info(state: tauri::State<'_, AppState>) -> Result<NodeInfoResult> {
    let guard = state.node.lock().await;
    match &*guard {
        None => Ok(NodeInfoResult {
            running: false,
            version: env!("CARGO_PKG_VERSION").into(),
            network: "vtorrent-mainnet".into(),
            block_height: 0,
            best_block_hash: String::new(),
            connections: 0,
            syncing: false,
            sync_percent: 0.0,
            mempool_size: 0,
            uptime_secs: 0,
        }),
        Some(handle) => {
            let rpc = &handle.rpc_state;
            let chain = rpc.chain.lock().await;
            let mempool = rpc.mempool.lock().await;
            let peer_count = *rpc.peer_count.read().await;
            let uptime = handle.start_time.elapsed().as_secs();
            let height = chain.best_height();
            let best_hash = chain.best_hash().map(hex::encode).unwrap_or_default();
            let mempool_size = mempool.size();
            drop(chain);
            drop(mempool);
            // Progress is measured against the best height advertised by our
            // peers. Using our own height as the denominator always yields
            // 100% — the bug this replaces.
            let best_peer_height = *rpc.best_peer_height.read().await;
            let syncing = peer_count > 0 && (height as u64) < best_peer_height;
            let sync_pct = if syncing {
                let target = best_peer_height.max(1) as f64;
                ((height as f64 / target) * 100.0).min(100.0)
            } else {
                100.0
            };
            Ok(NodeInfoResult {
                running: true,
                version: env!("CARGO_PKG_VERSION").into(),
                block_height: height as u64,
                best_block_hash: best_hash,
                connections: peer_count,
                syncing,
                sync_percent: sync_pct,
                mempool_size,
                uptime_secs: uptime,
                network: rpc.network.clone(),
            })
        }
    }
}

#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivityResult {
    pub txid: String,
    pub status: String,
    pub tx_type: String,
    pub amount_satoshis: u64,
    pub timestamp: u32,
    pub block_height: u32,
    pub confirmations: u32,
    pub fee_satoshis: u64,
    pub error: Option<String>,
}

#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TransactionOutputResult {
    pub value_satoshis: u64,
    pub script_pubkey: String,
}

#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TransactionLookupResult {
    pub txid: String,
    pub block_height: Option<u32>,
    pub block_hash: Option<String>,
    pub outputs: Vec<TransactionOutputResult>,
}

#[tauri::command]
pub async fn get_transaction(
    state: tauri::State<'_, AppState>,
    txid: String,
) -> Result<TransactionLookupResult> {
    let bytes = hex::decode(&txid)
        .map_err(|_| TauriError::InvalidInput("Invalid transaction ID".into()))?;
    let txid_bytes: [u8; 32] = bytes
        .try_into()
        .map_err(|_| TauriError::InvalidInput("Invalid transaction ID".into()))?;
    let guard = state.node.lock().await;
    let handle = guard
        .as_ref()
        .ok_or_else(|| TauriError::NodeError("Node not running".into()))?;
    let chain = handle.rpc_state.chain.lock().await;
    if let Some((tx, block_hash, height)) = chain.get_transaction(&txid_bytes) {
        return Ok(TransactionLookupResult {
            txid,
            block_height: Some(height),
            block_hash: Some(hex::encode(block_hash)),
            outputs: tx
                .outputs
                .iter()
                .map(|output| TransactionOutputResult {
                    value_satoshis: output.value,
                    script_pubkey: hex::encode(&output.script_pubkey),
                })
                .collect(),
        });
    }
    drop(chain);
    let mempool = handle.rpc_state.mempool.lock().await;
    let tx = mempool
        .get_transaction(&txid_bytes)
        .ok_or_else(|| TauriError::NodeError("Transaction not found".into()))?;
    Ok(TransactionLookupResult {
        txid,
        block_height: None,
        block_hash: None,
        outputs: tx
            .outputs
            .iter()
            .map(|output| TransactionOutputResult {
                value_satoshis: output.value,
                script_pubkey: hex::encode(&output.script_pubkey),
            })
            .collect(),
    })
}

#[tauri::command]
pub async fn get_activity(
    state: tauri::State<'_, AppState>,
    limit: Option<usize>,
) -> Result<Vec<ActivityResult>> {
    let addresses: Vec<String> = state
        .wallet
        .lock()
        .map_err(|_| TauriError::WalletLocked)?
        .as_ref()
        .ok_or(TauriError::WalletNotInitialized)?
        .list_addresses()
        .into_iter()
        .map(|(address, _, _, _)| address)
        .collect();
    let guard = state.node.lock().await;
    let handle = guard
        .as_ref()
        .ok_or_else(|| TauriError::NodeError("Node not running".into()))?;
    let chain = handle.rpc_state.chain.lock().await;
    let mempool = handle.rpc_state.mempool.lock().await;
    let now = vtorrent_core::time::now_secs() as u32;
    let limit = limit.unwrap_or(100).clamp(1, 500);
    let mut entries =
        vtorrent_node::activity::wallet_activity(&chain, &mempool, &addresses, limit, now);
    drop(chain);
    drop(mempool);
    drop(guard);
    crate::activity_journal::merge(state.inner(), &mut entries, now);
    entries.sort_by(|a, b| {
        b.timestamp
            .cmp(&a.timestamp)
            .then_with(|| b.status.cmp(&a.status))
    });
    entries.truncate(limit);
    Ok(entries
        .into_iter()
        .map(|entry| ActivityResult {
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
        .collect())
}

#[tauri::command]
pub async fn get_transactions(
    state: tauri::State<'_, AppState>,
    limit: Option<usize>,
) -> Result<Vec<TxResult>> {
    let addresses: Vec<String> = state
        .wallet
        .lock()
        .map_err(|_| TauriError::WalletLocked)?
        .as_ref()
        .ok_or(TauriError::WalletNotInitialized)?
        .list_addresses()
        .into_iter()
        .map(|(address, _, _, _)| address)
        .collect();
    let guard = state.node.lock().await;
    let handle = guard
        .as_ref()
        .ok_or_else(|| TauriError::NodeError("Node not running".into()))?;
    let chain = handle.rpc_state.chain.lock().await;
    let limit = limit.unwrap_or(50);
    let txs = chain.get_recent_transactions_for_addresses(&addresses, limit);
    let best = chain.best_height();
    Ok(txs
        .into_iter()
        .map(|(txid, height, ts, dir, amount, fee)| {
            let display = format!(
                "{} {} VTR",
                match dir.as_str() {
                    "receive" => "Received",
                    "stake" => "Staked",
                    _ => "Sent",
                },
                amount as f64 / 100_000_000.0
            );
            TxResult {
                txid,
                block_height: height,
                confirmations: best.saturating_sub(height).saturating_add(1),
                timestamp: ts,
                tx_type: dir,
                amount_satoshis: amount,
                fee_satoshis: fee,
                display,
            }
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_legacy_desktop_btc_state() {
        let dir = std::env::temp_dir().join(format!("vtr-tauri-legacy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let wallet = dir.join("wallet.vtr");
        std::fs::write(&wallet, b"wallet").unwrap();
        std::fs::write(dir.join("btc_utxos.json"), b"legacy").unwrap();
        assert!(ensure_no_legacy_btc_wallet(Some(&wallet)).is_err());
        std::fs::remove_file(dir.join("btc_utxos.json")).unwrap();
        assert!(ensure_no_legacy_btc_wallet(Some(&wallet)).is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn startup_refuses_a_pending_repair_for_both_networks() {
        let dir = std::env::temp_dir().join(format!(
            "vtr-tauri-pending-repair-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let wallet_path = dir.join("wallet.vtr");
        std::fs::write(&wallet_path, b"wallet").unwrap();
        let seed = [9u8; 64];
        create_initial_btc_states(&wallet_path, &seed).unwrap();
        let mainnet = btc_utxo_path(Some(&wallet_path), bitcoin::Network::Bitcoin, &seed);
        let regtest = btc_utxo_path(Some(&wallet_path), bitcoin::Network::Regtest, &seed);
        let before = [
            std::fs::read(&mainnet).unwrap(),
            std::fs::read(&regtest).unwrap(),
        ];
        let pending = mainnet.with_extension("repair-pending");
        std::fs::write(&pending, b"pending").unwrap();

        for network in [bitcoin::Network::Bitcoin, bitcoin::Network::Regtest] {
            let error = open_btc_wallet_for_startup(&wallet_path, &seed, network)
                .err()
                .expect("startup must refuse a pending repair");
            assert!(
                matches!(error, TauriError::BtcRepairPending(_)),
                "{error:?}"
            );
            let message = error.to_string();
            assert!(
                message.contains("retry the authenticated repair"),
                "{message}"
            );
            assert!(message.contains("assisted recovery"), "{message}");
        }
        assert_eq!(
            [
                std::fs::read(&mainnet).unwrap(),
                std::fs::read(&regtest).unwrap()
            ],
            before,
            "refused startup must not change either network's state"
        );

        let held = vtorrent_btc::utxo::lock_state_path(&mainnet).unwrap();
        let error = open_btc_wallet_for_startup(&wallet_path, &seed, bitcoin::Network::Bitcoin)
            .err()
            .expect("an active writer must refuse startup");
        assert!(matches!(error, TauriError::Wallet(_)), "{error:?}");
        assert!(
            error
                .to_string()
                .contains("close other app instances or quit"),
            "{error}"
        );
        drop(held);

        std::fs::remove_file(&pending).unwrap();
        for network in [bitcoin::Network::Bitcoin, bitcoin::Network::Regtest] {
            drop(open_btc_wallet_for_startup(&wallet_path, &seed, network).unwrap());
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn startup_refuses_pending_before_missing_state_and_classifies_missing_state() {
        let dir = std::env::temp_dir().join(format!(
            "vtr-tauri-pending-missing-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let wallet_path = dir.join("wallet.vtr");
        std::fs::write(&wallet_path, b"wallet").unwrap();
        let seed = [11u8; 64];
        let mainnet = btc_utxo_path(Some(&wallet_path), bitcoin::Network::Bitcoin, &seed);
        let pending = mainnet.with_extension("repair-pending");
        std::fs::write(&pending, b"pending").unwrap();

        for network in [bitcoin::Network::Bitcoin, bitcoin::Network::Regtest] {
            let error = open_btc_wallet_for_startup(&wallet_path, &seed, network)
                .err()
                .expect("a pending repair must win over a missing state");
            assert!(
                matches!(error, TauriError::BtcRepairPending(_)),
                "{error:?}"
            );
            let state_path = btc_utxo_path(Some(&wallet_path), network, &seed);
            assert!(
                !state_path.exists(),
                "startup created {}",
                state_path.display()
            );
        }

        std::fs::remove_file(&pending).unwrap();
        for network in [bitcoin::Network::Bitcoin, bitcoin::Network::Regtest] {
            let error = open_btc_wallet_for_startup(&wallet_path, &seed, network)
                .err()
                .expect("missing state must be classified");
            assert!(matches!(error, TauriError::BtcStateMissing(_)), "{error:?}");
            assert!(error.to_string().contains("authorize a repair"), "{error}");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn startup_error_classes_use_wrapper_text_and_variants() {
        let dir = std::env::temp_dir().join(format!(
            "vtr-tauri-startup-classes-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();

        let state_path = dir.join("state.json");
        std::fs::write(&state_path, b"{}").unwrap();
        let held = vtorrent_btc::utxo::lock_state_path(&state_path).unwrap();
        let contended = vtorrent_btc::utxo::lock_state_path(&state_path).unwrap_err();
        drop(held);
        let error = btc_startup_error(contended);
        assert!(matches!(error, TauriError::Wallet(_)), "{error:?}");
        assert!(
            error
                .to_string()
                .contains("close other app instances or quit"),
            "{error}"
        );

        let invalid_path = dir.join("directory-state.json");
        std::fs::create_dir(&invalid_path).unwrap();
        let invalid = vtorrent_btc::utxo::lock_state_path(&invalid_path).unwrap_err();
        let error = btc_startup_error(invalid);
        assert!(
            matches!(error, TauriError::BtcAssistedRecovery(_)),
            "{error:?}"
        );
        assert!(error.to_string().contains("preserve all files"), "{error}");

        let missing = vtorrent_btc::utxo::UtxoSet::validate_wallet_state(&dir.join("missing.json"))
            .unwrap_err();
        let error = btc_startup_error(missing);
        assert!(matches!(error, TauriError::BtcStateMissing(_)), "{error:?}");
        assert!(error.to_string().contains("authorize a repair"), "{error}");

        let assisted_dir = dir.join("assisted");
        std::fs::create_dir(&assisted_dir).unwrap();
        let paths = vtorrent_btc::repair::RepairPaths::new(
            assisted_dir.join("btc_utxos-mainnet-0000000000000000.json"),
            assisted_dir.join("btc_utxos-regtest-0000000000000000.json"),
        )
        .unwrap();
        std::fs::write(assisted_dir.join("btc_utxos.json"), b"legacy").unwrap();
        let assisted = paths.run(&[0u8; 32]).unwrap_err();
        assert!(vtorrent_btc::repair::requires_assisted_recovery(&assisted));
        let error = btc_startup_error(assisted);
        assert!(
            matches!(error, TauriError::BtcAssistedRecovery(_)),
            "{error:?}"
        );
        assert!(error.to_string().contains("preserve all files"), "{error}");

        // Unrelated errors must not advertise an unusable repair.
        let unrelated_input = std::io::Error::new(std::io::ErrorKind::InvalidInput, "parse");
        assert!(matches!(
            btc_startup_error(unrelated_input),
            TauriError::Io(_)
        ));
        let unrelated_missing = std::io::Error::from(std::io::ErrorKind::NotFound);
        assert!(matches!(
            btc_startup_error(unrelated_missing),
            TauriError::Io(_)
        ));
        let unix_edom = std::io::Error::from_raw_os_error(33);
        assert!(matches!(btc_startup_error(unix_edom), TauriError::Io(_)));

        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn node_wallet_loader_refuses_a_pending_repair_before_loading_state() {
        use tauri::Manager;

        let app = tauri::test::mock_builder()
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .unwrap();
        app.manage(AppState::new());
        let state = app.state::<AppState>();
        let dir = std::env::temp_dir().join(format!(
            "vtr-tauri-node-loader-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let wallet_path = dir.join("wallet.vtr");
        let wallet = vtorrent_wallet::wallet::Wallet::create("test-pass").unwrap();
        wallet.save(&wallet_path).unwrap();
        let seed = wallet_btc_seed(&wallet).unwrap();
        *state.wallet.lock().unwrap() = Some(wallet);
        *state.wallet_path.lock().unwrap() = Some(wallet_path.clone());
        let pending = btc_utxo_path(Some(&wallet_path), bitcoin::Network::Bitcoin, &seed)
            .with_extension("repair-pending");
        std::fs::write(&pending, b"pending").unwrap();

        let error = load_btc_wallet_for_node(state.inner(), bitcoin::Network::Bitcoin)
            .err()
            .expect("the node's wallet loader must refuse a pending repair");
        assert!(
            matches!(error, TauriError::BtcRepairPending(_)),
            "{error:?}"
        );
        let state_path = btc_utxo_path(Some(&wallet_path), bitcoin::Network::Bitcoin, &seed);
        assert!(
            !state_path.exists(),
            "the loader must not create {}",
            state_path.display()
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn node_wallet_loader_reports_a_missing_wallet_path() {
        use tauri::Manager;

        let app = tauri::test::mock_builder()
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .unwrap();
        app.manage(AppState::new());
        let state = app.state::<AppState>();
        *state.wallet.lock().unwrap() =
            Some(vtorrent_wallet::wallet::Wallet::create("pw").unwrap());
        *state.wallet_path.lock().unwrap() = None;

        let error = load_btc_wallet_for_node(state.inner(), bitcoin::Network::Bitcoin)
            .err()
            .expect("a wallet with a seed but no path must fail");
        assert!(matches!(error, TauriError::InvalidInput(_)), "{error:?}");
        assert!(error.to_string().contains("no wallet path"), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn startup_classifies_a_symlinked_state_as_assisted_recovery() {
        let dir = std::env::temp_dir().join(format!(
            "vtr-tauri-symlink-startup-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let wallet_path = dir.join("wallet.vtr");
        std::fs::write(&wallet_path, b"wallet").unwrap();
        let seed = [13u8; 64];
        create_initial_btc_states(&wallet_path, &seed).unwrap();
        let mainnet = btc_utxo_path(Some(&wallet_path), bitcoin::Network::Bitcoin, &seed);
        let real = dir.join("real-btc-state.json");
        std::fs::rename(&mainnet, &real).unwrap();
        std::os::unix::fs::symlink(&real, &mainnet).unwrap();

        let error = open_btc_wallet_for_startup(&wallet_path, &seed, bitcoin::Network::Bitcoin)
            .err()
            .expect("a symlinked state must be refused");
        assert!(
            matches!(error, TauriError::BtcAssistedRecovery(_)),
            "{error:?}"
        );
        assert!(error.to_string().contains("preserve all files"), "{error}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn start_node_refuses_pending_repair_through_the_guarded_loader() {
        use std::sync::atomic::Ordering;
        use tauri::Manager;

        let app = tauri::test::mock_builder()
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .unwrap();
        app.manage(AppState::new());
        let state = app.state::<AppState>();
        let dir = std::env::temp_dir().join(format!(
            "vtr-tauri-start-node-repair-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let wallet_path = dir.join("wallet.vtr");
        let wallet = vtorrent_wallet::wallet::Wallet::create("test-pass").unwrap();
        wallet.save(&wallet_path).unwrap();
        let seed = wallet_btc_seed(&wallet).unwrap();
        *state.wallet.lock().unwrap() = Some(wallet);
        *state.wallet_path.lock().unwrap() = Some(wallet_path.clone());
        let mainnet = btc_utxo_path(Some(&wallet_path), bitcoin::Network::Bitcoin, &seed);
        let pending = mainnet.with_extension("repair-pending");
        std::fs::write(&pending, b"pending").unwrap();

        START_NODE_BTC_ONLY.store(true, Ordering::SeqCst);
        let error = start_node(state.clone(), Some("testnet".into()), None)
            .await
            .expect_err("start_node must refuse a pending repair");
        assert!(
            matches!(error, TauriError::BtcRepairPending(_)),
            "{error:?}"
        );
        assert!(
            error.to_string().contains("retry the authenticated repair"),
            "{error}"
        );
        assert!(
            state.node.try_lock().unwrap().is_none(),
            "a refused start must not publish a node handle"
        );

        std::fs::remove_file(&pending).unwrap();
        crate::commands::wallet::repair_btc_state(state.clone(), "test-pass".into(), None, true)
            .unwrap();
        START_NODE_BTC_ONLY.store(true, Ordering::SeqCst);
        let info = start_node(state.clone(), Some("testnet".into()), None)
            .await
            .unwrap();
        assert!(!info.running);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn btc_utxo_path_is_scoped_by_wallet_seed() {
        let first = [1u8; 64];
        let second = [2u8; 64];
        let path = std::path::Path::new("/tmp/wallet.vtr");
        let first_path = btc_utxo_path(Some(path), bitcoin::Network::Regtest, &first);
        let second_path = btc_utxo_path(Some(path), bitcoin::Network::Regtest, &second);
        assert_ne!(first_path, second_path);
        assert!(first_path.to_string_lossy().contains("btc_utxos-regtest-"));
        assert_eq!(
            first_path.parent(),
            Some(std::path::Path::new("/tmp")),
            "the scoped file must stay next to the wallet"
        );
    }

    #[test]
    fn created_wallet_gets_openable_state_for_both_networks() {
        let dir = std::env::temp_dir().join(format!(
            "vtr-tauri-initial-btc-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let wallet = dir.join("wallet.vtr");
        let seed = [5u8; 64];
        create_initial_btc_states(&wallet, &seed).unwrap();
        for network in [bitcoin::Network::Bitcoin, bitcoin::Network::Regtest] {
            let path = btc_utxo_path(Some(&wallet), network, &seed);
            assert!(path.exists());
            let opened =
                vtorrent_btc::wallet::BtcWallet::with_persistence(seed, network, path).unwrap();
            drop(opened);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn imported_wallet_rebind_keeps_openable_btc_state() {
        use vtorrent_wallet::wallet::Wallet;

        let dir = std::env::temp_dir().join(format!(
            "vtr-tauri-import-btc-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let wallet_path = dir.join("wallet.vtr");
        let mut wallet = Wallet::create("test-pass").unwrap();
        let seed_before = wallet_btc_seed(&wallet).unwrap();

        let other = Wallet::create("other-pass").unwrap();
        let imported = wallet
            .import_wif(
                other.get_default_wif().unwrap(),
                Some(other.default_address().unwrap()),
            )
            .unwrap();
        wallet.set_default_address(&imported).unwrap();

        let seed_after = wallet_btc_seed(&wallet).unwrap();
        assert_eq!(
            seed_after, seed_before,
            "rebinding the VTR default must not move the BTC state"
        );
        create_initial_btc_states(&wallet_path, &seed_after).unwrap();
        for network in [bitcoin::Network::Bitcoin, bitcoin::Network::Regtest] {
            let path = btc_utxo_path(Some(&wallet_path), network, &seed_after);
            assert!(path.exists());
            vtorrent_btc::wallet::BtcWallet::with_persistence(seed_after, network, path).unwrap();
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn test_resolve_network() {
        assert_eq!(resolve_network(None), "vtorrent-mainnet");
        assert_eq!(resolve_network(Some("mainnet")), "vtorrent-mainnet");
        assert_eq!(resolve_network(Some("testnet")), "vtorrent-regtest");
        assert_eq!(resolve_network(Some("bogus")), "vtorrent-mainnet");
    }

    #[tokio::test]
    async fn test_probe_seed_peers_rejects_loopback() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let found = probe_seed_peers(vec![addr]).await.unwrap();
        assert!(found.is_empty(), "loopback probes must be filtered");
    }
}

/// Probe candidate seed peers with a short TCP connect; returns the reachable
/// subset. This is reachability only (no handshake) — the node validates
/// peers properly when it starts.
#[tauri::command]
pub async fn probe_seed_peers(candidates: Vec<String>) -> Result<Vec<String>> {
    use std::time::Duration;

    // Bound the scan: each candidate costs up to the connect timeout, and the
    // UI blocks on the full result.
    const MAX_PROBE_CANDIDATES: usize = 10;

    let mut reachable = Vec::new();
    for addr in candidates.into_iter().take(MAX_PROBE_CANDIDATES) {
        let socket: std::net::SocketAddr = match addr.parse() {
            Ok(a) => a,
            Err(_) => continue,
        };
        let ip = socket.ip();
        let non_public = ip.is_loopback()
            || ip.is_unspecified()
            || ip.is_multicast()
            || match ip {
                std::net::IpAddr::V4(v4) => v4.is_private() || v4.is_link_local(),
                std::net::IpAddr::V6(v6) => v6.is_unique_local() || v6.is_unicast_link_local(),
            };
        if non_public {
            continue;
        }
        if tokio::time::timeout(
            Duration::from_secs(2),
            tokio::net::TcpStream::connect(socket),
        )
        .await
        .is_ok_and(|r| r.is_ok())
        {
            reachable.push(addr);
        }
    }
    Ok(reachable)
}
