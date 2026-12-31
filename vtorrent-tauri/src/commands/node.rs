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

pub(crate) fn apply_testnet_profile(
    config: &mut vtorrent_node::node::NodeConfig,
    seeds: Vec<String>,
) {
    config.public_testnet = true;
    config.testnet = false;
    config.regtest = true;
    config.regtest_fast_stake = true;
    config.isolated = false;
    config.use_dht = false;
    config.bootstrap_enabled = false;
    config.use_overlay = true;
    config.data_dir = config.data_dir.join("testnet");
    config.extra_seeds = if seeds.is_empty() {
        DEFAULT_TESTNET_SEEDS
            .iter()
            .map(|s| s.to_string())
            .collect()
    } else {
        seeds
    };
}

pub(crate) fn prepare_testnet_data_dir(
    testnet_dir: &std::path::Path,
    epoch: Option<&str>,
) -> crate::error::Result<()> {
    let epoch = epoch
        .map(str::trim)
        .filter(|epoch| !epoch.is_empty())
        .unwrap_or("v1");
    let marker = testnet_dir.join("chain-epoch");
    if testnet_dir.exists() {
        let same_epoch = std::fs::read_to_string(&marker)
            .map(|stored| stored.trim() == epoch)
            .unwrap_or(false);
        if same_epoch {
            return Ok(());
        }
        let parent = testnet_dir.parent().ok_or_else(|| {
            crate::error::TauriError::Io("testnet data directory has no parent".into())
        })?;
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let mut backup = parent.join(format!("testnet-backup-{stamp}"));
        let mut suffix = 1;
        while backup.exists() {
            backup = parent.join(format!("testnet-backup-{stamp}-{suffix}"));
            suffix += 1;
        }
        std::fs::rename(testnet_dir, &backup).map_err(|e| {
            crate::error::TauriError::Io(format!(
                "Could not archive testnet data directory {}: {e}",
                testnet_dir.display()
            ))
        })?;
        let notice = serde_json::json!({
            "archived_at": stamp,
            "backup": backup.display().to_string(),
            "epoch": epoch,
        });
        let _ = std::fs::write(parent.join("testnet-reset-notice.json"), notice.to_string());
        tracing::warn!(
            "Archived stale testnet chain at {} (epoch {epoch})",
            backup.display()
        );
    }
    std::fs::create_dir_all(testnet_dir).map_err(|e| {
        crate::error::TauriError::Io(format!(
            "Could not create fresh testnet data directory {}: {e}",
            testnet_dir.display()
        ))
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(testnet_dir, std::fs::Permissions::from_mode(0o700));
    }
    std::fs::write(&marker, epoch).map_err(|e| {
        crate::error::TauriError::Io(format!(
            "Could not write testnet epoch marker {}: {e}",
            marker.display()
        ))
    })?;
    Ok(())
}

pub(crate) fn read_testnet_reset_notice(
    base_data_dir: &std::path::Path,
) -> Option<serde_json::Value> {
    let bytes = std::fs::read(base_data_dir.join("testnet-reset-notice.json")).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Return the last desktop testnet reset notice, if any.
#[tauri::command]
pub fn testnet_reset_notice() -> Result<Option<serde_json::Value>> {
    let base = vtorrent_node::node::NodeConfig::default().data_dir;
    Ok(read_testnet_reset_notice(&base))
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

/// Resume a persisted `Q…` staking intent after the desktop wallet unlocks.
///
/// The RPC auto-resume path only has the hot wallet WIF, so it deliberately
/// skips Q addresses. The desktop process still holds the full wallet and can
/// rebuild the ML-DSA key from the encrypted seed.
async fn resume_pq_staking(state: &AppState, rpc_state: &vtorrent_rpc::state::AppState) {
    let Some(path) = &rpc_state.staking_state_path else {
        return;
    };
    let Ok(blob) = tokio::fs::read_to_string(path).await else {
        return;
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&blob) else {
        return;
    };
    let enabled = value
        .get("enabled")
        .and_then(|entry| entry.as_bool())
        .unwrap_or_else(|| value.get("address").is_some());
    let Some(address) = value
        .get("address")
        .and_then(|entry| entry.as_str())
        .map(str::to_string)
    else {
        return;
    };
    if !enabled || !address.starts_with('Q') {
        return;
    }

    let key = state.wallet.lock().ok().and_then(|guard| {
        guard
            .as_ref()
            .and_then(|wallet| wallet.pq_staking_keypair_for_address(&address))
    });
    let Some(key) = key else {
        tracing::warn!(
            staking_address = %address,
            "PQ staking intent has no matching key in the unlocked wallet"
        );
        return;
    };

    if let Some(tx) = &rpc_state.staking_control {
        if tx
            .send(vtorrent_node::staking::StakingCommand::Start {
                address: address.clone(),
                wif: None,
                pq_key: Some(key),
            })
            .await
            .is_ok()
        {
            *rpc_state.staking_enabled.write().await = true;
            *rpc_state.staking_address.write().await = Some(address.clone());
            tracing::info!(staking_address = %address, "Auto-resumed PQ staking after unlock");
        }
    }
}

pub(crate) fn select_start_btc_peer(
    env_peer: Option<String>,
    configured_peer: Option<String>,
) -> Result<Option<String>> {
    let configured_peer = configured_peer
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    if let Some(peer) = &configured_peer {
        crate::commands::settings::validate_btc_peer(peer)?;
    }
    let env_peer = env_peer
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    Ok(env_peer.or(configured_peer))
}

#[tauri::command]
pub async fn start_node(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    network: Option<String>,
    seeds: Option<Vec<String>>,
    chain_epoch: Option<String>,
    btc_peer: Option<String>,
) -> Result<NodeInfoResult> {
    start_node_with_app(app, state, network, seeds, chain_epoch, btc_peer).await
}

pub(crate) async fn start_node_with_app<R: tauri::Runtime + 'static>(
    app: tauri::AppHandle<R>,
    state: tauri::State<'_, AppState>,
    network: Option<String>,
    seeds: Option<Vec<String>>,
    chain_epoch: Option<String>,
    btc_peer: Option<String>,
) -> Result<NodeInfoResult> {
    use crate::state::{NodeHandle, NodeTasks};
    use vtorrent_node::node::{Node, NodeConfig};
    use vtorrent_rpc::state::AppState as RpcAppState;

    let effective_btc_peer =
        select_start_btc_peer(std::env::var("VTORRENT_BTC_PEER").ok(), btc_peer)?;
    let network_name = resolve_network(network.as_deref());
    #[cfg(all(feature = "e2e-discovery-fixture", target_os = "linux"))]
    let fixture = crate::discovery_fixture::requested().map_err(TauriError::InvalidInput)?;
    #[cfg(all(feature = "e2e-discovery-fixture", target_os = "linux"))]
    if fixture.is_some() && network_name != "vtorrent-regtest" {
        return Err(TauriError::InvalidInput(
            "desktop discovery fixture requires testnet".into(),
        ));
    }

    let access = state.wallet_access()?;
    let _lifecycle = state.inner().node_lifecycle.lock().await;
    let mut node_guard = state.node.lock().await;
    if access.is_cancelled() {
        return Err(TauriError::WalletLocked);
    }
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

    let persistence_barrier = vtorrent_node::node::PersistenceBarrier::new();
    let mut config = NodeConfig {
        load_persisted_checkpoint: true,
        persistence_barrier: Some(persistence_barrier.clone()),
        ..NodeConfig::default()
    };
    #[cfg(test)]
    if let Ok(base) = std::env::var("VTORRENT_TEST_NODE_DATA_DIR") {
        if !base.trim().is_empty() {
            config.data_dir = std::path::PathBuf::from(base);
        }
    }
    if network_name == "vtorrent-regtest" {
        apply_testnet_profile(&mut config, seeds.unwrap_or_default());
        prepare_testnet_data_dir(&config.data_dir, chain_epoch.as_deref())?;
    }
    #[cfg(all(feature = "e2e-discovery-fixture", target_os = "linux"))]
    crate::discovery_fixture::adjust_node_config(&mut config, fixture.is_some());
    // Keep the torrent engine's DHT fallback consistent with the node profile.
    vtorrent_torrent::dht::set_dht_enabled(!config.isolated && config.use_dht);
    // The saved desktop choice wins; the environment variable is the fallback
    // for a fresh profile. `require` hides the torrent from plaintext-only
    // peers; `off` is for local debugging.
    let encryption_mode = state.torrent_encryption().unwrap_or_else(|| {
        match std::env::var("VTR_TORRENT_ENCRYPTION") {
            Ok(value) => vtorrent_torrent::mse::MseMode::parse(&value).unwrap_or_else(|| {
                tracing::warn!("ignoring invalid VTR_TORRENT_ENCRYPTION={value:?}; using prefer");
                vtorrent_torrent::mse::MseMode::Prefer
            }),
            Err(_) => vtorrent_torrent::mse::MseMode::Prefer,
        }
    });
    vtorrent_torrent::mse::set_mode(encryption_mode);
    // Local and public-testnet swarms use loopback or LAN trackers. The
    // announcement path already permits them; the scrape endpoint must too.
    #[cfg(all(feature = "e2e-discovery-fixture", target_os = "linux"))]
    let fixture_active = fixture.is_some();
    #[cfg(not(all(feature = "e2e-discovery-fixture", target_os = "linux")))]
    let fixture_active = false;
    vtorrent_torrent::tracker::set_allow_private_tracker_targets(
        (config.testnet || config.regtest) && !fixture_active,
    );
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
    #[cfg(test)]
    if let Ok(listen_addr) = std::env::var("VTORRENT_TEST_NODE_LISTEN") {
        if !listen_addr.trim().is_empty() {
            config.listen_addr = listen_addr;
        }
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
    let public_testnet = config.public_testnet;
    let testnet = config.testnet;
    let mut node =
        Node::new_with_chain(config, chain).map_err(|e| TauriError::NodeError(e.to_string()))?;
    node.bind_listener()
        .await
        .map_err(|e| TauriError::NodeError(e.to_string()))?;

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
                if mempool.readmit(&chain, tx).is_ok() {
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
    rpc_state.chat_sends = state.chat_sends.clone();
    rpc_state.network = network_name.to_string();
    // Public testnet and mainnet enforce the 100 VTR holding policy. Local
    // regtest stays open unless an operator overrides it.
    let default_holding_vtr = if public_testnet || !regtest {
        100.0
    } else {
        0.0
    };
    let holding_vtr = std::env::var("VTR_MIN_HOLDING_VTR")
        .ok()
        .and_then(|value| value.parse::<f64>().ok())
        .filter(|value| value.is_finite() && *value >= 0.0)
        .unwrap_or(default_holding_vtr);
    rpc_state.vtr_min_holding_sats = (holding_vtr * 100_000_000.0).round() as u64;
    let default_holding_age = if public_testnet {
        3600
    } else if !regtest {
        86400
    } else {
        0
    };
    rpc_state.vtr_min_holding_age_secs = std::env::var("VTR_MIN_HOLDING_AGE_SECS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(default_holding_age);

    rpc_state.public_testnet = public_testnet;
    rpc_state.regtest = regtest;
    #[cfg(all(feature = "e2e-discovery-fixture", target_os = "linux"))]
    if let Some(slots) = fixture.as_ref().and_then(|cfg| cfg.max_active_downloads()) {
        rpc_state.max_active_downloads = slots;
    }
    rpc_state.chat_data_dir = state
        .app_data_dir
        .lock()
        .map_err(|_| TauriError::Internal("app data directory lock poisoned".into()))?
        .clone();
    rpc_state.chat_network = Some(vtorrent_rpc::state::chat_network_for_profile(
        rpc_state.public_testnet,
        false,
        rpc_state.regtest,
    ));
    rpc_state.staking_state_path = Some(data_dir.join("staking.json"));
    rpc_state.torrent_state_path = Some(data_dir.join("torrents.json"));
    rpc_state.incentive_ledger_path = Some(data_dir.join("incentive-ledger.json"));
    let receipt_history = vtorrent_torrent::acknowledgments::ReceiptHistory::open(
        &data_dir,
        vtorrent_torrent::acknowledgments::network_label(public_testnet, testnet, regtest),
        rpc_state.torrent_tasks.clone(),
    );
    rpc_state
        .torrent_sessions
        .write()
        .await
        .set_receipt_history(std::sync::Arc::new(receipt_history));
    rpc_state.incentive_cancel = access.clone();
    rpc_state.torrent_catalog_path = Some(data_dir.join("torrent-catalog.json"));
    *rpc_state.download_dir.write().await = data_dir.join("downloads");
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
    if let Some(peer) = effective_btc_peer {
        *rpc_state.btc_peer.write().await = Some(peer);
    }
    // Wire the P2P broadcast channel. Without this, desktop sends are admitted
    // to the local mempool but never relayed to peers.
    rpc_state.tx_submit = Some(node.tx_submit_sender());
    rpc_state.order_submit = Some(node.order_submit_sender());
    rpc_state.wallet_path = state
        .wallet_path
        .lock()
        .map_err(|_| TauriError::WalletLocked)?
        .clone();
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

    if access.is_cancelled() {
        return Err(TauriError::WalletLocked);
    }
    let incentive_shutdown = crate::incentive::worker::start(
        &rpc_state,
        &data_dir,
        state.incentive_budget_sats(),
        state.incentive_payment_cap_sats(),
        crate::incentive::worker::RetryPolicy::Desktop,
    )
    .await
    .map_err(|error| {
        TauriError::NodeError(format!("Could not start incentive settlement: {error:#}"))
    })?;

    let (event_tx, mut node_rx) = vtorrent_node::events::channel(1024);
    node.set_event_sender(event_tx);

    rpc_state.staking_control = Some(node.staking_control());
    rpc_state.ban_manager = Some(node.ban_manager_handle());
    if has_wallet && !access.is_cancelled() {
        vtorrent_rpc::handlers::wallet::resume_staking_if_requested(&rpc_state).await;
        resume_pq_staking(state.inner(), &rpc_state).await;
    }

    if let Err(error) = vtorrent_rpc::handlers::torrent::load_torrent_state(&rpc_state).await {
        tracing::warn!("Could not restore persisted desktop torrent sessions: {error}");
    }
    if let Err(error) = vtorrent_rpc::handlers::torrent_catalog::load_catalog(&rpc_state).await {
        tracing::warn!("Could not restore the desktop torrent catalog: {error}");
    }
    if *rpc_state.torrent_seeding_requested.read().await {
        if let Err(error) =
            crate::commands::torrent::enable_desktop_seeder(state.inner(), &rpc_state).await
        {
            tracing::warn!("Could not restore desktop inbound seeding: {error}");
        }
    }

    let (chat_rx, overlay_watch) = node.enable_chat();
    let stop = node.stop_handle();
    let chat_worker = crate::chat_runtime::start_chat_worker(app, chat_rx, overlay_watch);
    *state.chat_worker.lock().await = Some(chat_worker.clone());
    *rpc_state.chat_runtime.write().await = Some(chat_worker);
    // Both swap reconcilers are required: the BTC loop observes the maker's
    // claim, records the preimage, and submits the taker's automatic VTR claim.
    let mut services = vtorrent_rpc::services::spawn_swap_services(rpc_state.clone());
    services.push(tokio::spawn(
        vtorrent_rpc::handlers::torrent::run_torrent_queue_supervisor(rpc_state.clone()),
    ));
    services.push(tokio::spawn(vtorrent_rpc::btc_sync::run_sync_loop(
        Arc::new(rpc_state.clone()),
    )));
    let mempool_for_saver = Arc::clone(&rpc_state.mempool);
    let mempool_path_for_saver = mempool_path.clone();
    services.push(tokio::spawn(async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            let mempool = mempool_for_saver.lock().await;
            if let Err(error) = mempool.save_to(&mempool_path_for_saver) {
                tracing::warn!("mempool save failed: {}", error);
            }
        }
    }));

    let mut node_and_bridge = tokio::task::JoinSet::new();
    {
        let blocks_staked = Arc::clone(&rpc_state.blocks_staked);
        let last_stake_time = Arc::clone(&rpc_state.last_stake_time);
        let rewards_earned = Arc::clone(&rpc_state.rewards_earned_sats);
        let sync_status = vtorrent_rpc::sync_status::SyncStatus::new(&rpc_state);
        let store = Arc::clone(&block_store);
        let bridge_barrier = persistence_barrier.clone();
        let chain = Arc::clone(&rpc_state.chain);
        let catalog_state = rpc_state.clone();
        node_and_bridge.spawn(async move {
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
                            } else {
                                bridge_barrier.mark(*height);
                            }
                            vtorrent_rpc::handlers::torrent_catalog::index_catalog_block(
                                &catalog_state,
                                *height,
                                &block.header.hash(),
                                block.header.timestamp,
                                &block.transactions,
                            )
                            .await;
                        }
                        vtorrent_node::events::NodeEvent::Reorg {
                            rolled_back_blocks,
                            applied_fork_blocks,
                            ..
                        } => {
                            for rb in rolled_back_blocks.iter() {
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
                            for fb in applied_fork_blocks.iter() {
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
                            if let Some(height) =
                                rolled_back_blocks.iter().map(|rb| rb.height).min()
                            {
                                vtorrent_rpc::handlers::torrent_catalog::rollback_catalog(
                                    &catalog_state,
                                    height,
                                )
                                .await;
                            }
                            for fb in applied_fork_blocks.iter() {
                                vtorrent_rpc::handlers::torrent_catalog::index_catalog_block(
                                    &catalog_state,
                                    fb.height,
                                    &fb.block.header.hash(),
                                    fb.block.header.timestamp,
                                    &fb.block.transactions,
                                )
                                .await;
                            }
                            if let Some(fb) = applied_fork_blocks.last() {
                                bridge_barrier.mark(fb.height);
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
                        vtorrent_node::events::NodeEvent::PeerConnected { .. } |
                        vtorrent_node::events::NodeEvent::PeerDisconnected { .. } => {
                            let local_height = chain.lock().await.best_height();
                            sync_status.apply(&event,local_height).await;
                        }
                        _ => {}
                    },
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                        #[cfg(feature="discovery-lab")]
                        vtorrent_rpc::handlers::torrent_catalog::reconcile_discovery_catalog(&catalog_state).await;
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

    node_and_bridge.spawn(async move {
        if let Err(e) = node.start().await {
            tracing::error!("Node stopped with error: {}", e);
        }
    });

    #[cfg(all(feature = "e2e-discovery-fixture", target_os = "linux"))]
    let fixture_inputs = fixture.as_ref().map(|_| {
        (
            rpc_state.clone(),
            Arc::clone(&block_store),
            data_dir.clone(),
        )
    });
    *node_guard = Some(NodeHandle {
        rpc_state,
        network: network_name.to_string(),
        start_time: std::time::Instant::now(),
        mempool_path: Some(mempool_path),
        stop,
        tasks: NodeTasks {
            services: services
                .into_iter()
                .map(tokio_util::task::AbortOnDropHandle::new)
                .collect(),
            node_and_bridge,
            commands: Default::default(),
            incentive: Some(incentive_shutdown),
        },
    });

    tracing::info!("vTorrent node started in background");
    drop(node_guard);
    if access.is_cancelled() {
        return Err(TauriError::WalletLocked);
    }
    #[cfg(all(feature = "e2e-discovery-fixture", target_os = "linux"))]
    if let (Some(config), Some((live, store, data_dir))) = (fixture, fixture_inputs) {
        crate::discovery_fixture::start(state.inner(), live, store, data_dir, config)
            .await
            .map_err(TauriError::NodeError)?;
    }
    get_node_info(state).await
}

/// Stop the node so its listeners, RPC state, and wallet/state locks release.
///
/// The desktop previously required an app restart to switch wallets, restore a
/// backup, or change networks.
#[tauri::command]
pub async fn stop_node(state: tauri::State<'_, AppState>) -> Result<()> {
    shutdown_node(state.inner(), Shutdown::Stop).await
}

pub(crate) enum Shutdown<'a> {
    Stop,
    Lock(&'a mut bool),
}

pub(crate) async fn shutdown_node(state: &AppState, mode: Shutdown<'_>) -> Result<()> {
    let _lifecycle = state.node_lifecycle.lock().await;
    let mut guard = state.node.lock().await;
    let Some(mut handle) = guard.take() else {
        if matches!(mode, Shutdown::Stop) {
            return Err(TauriError::NodeError("Node is not running".into()));
        }
        drop(guard);
        return stop_chat(state).await;
    };
    let mut failed = false;
    let mut recovery_warning = false;
    handle.tasks.commands.close();
    #[cfg(all(feature = "e2e-discovery-fixture", target_os = "linux"))]
    crate::discovery_fixture::stop(state).await;
    #[cfg(feature = "discovery-lab")]
    handle.rpc_state.discovery.shutdown().await;
    if let Some(worker) = &mut handle.tasks.incentive {
        worker.request_stop();
    }
    vtorrent_rpc::services::cancel_torrents(&handle.rpc_state).await;
    if let Some(worker) = state.chat_worker.lock().await.as_ref() {
        let _ = worker
            .sender()
            .try_send(crate::chat_runtime::ChatCommand::Stop);
    }
    *handle.rpc_state.chat_runtime.write().await = None;
    for task in &handle.tasks.services {
        task.abort();
    }
    if matches!(mode, Shutdown::Lock(_)) {
        handle.rpc_state.incentive_cancel.cancel();
        handle.rpc_state.lock_wallet().await;
        if let Some(control) = &handle.rpc_state.staking_control {
            let _ = control.try_send(vtorrent_node::staking::StakingCommand::Stop);
        }
    }
    for task in handle.tasks.services {
        if let Err(error) = task.await {
            if !error.is_cancelled() {
                failed = true;
                tracing::error!("Desktop service failed: {error}");
            }
        }
    }
    failed |= !crate::commands::torrent::stop_desktop_seeder(state, &handle.rpc_state).await;
    handle.tasks.commands.wait().await;
    // A blocking recovery write owns this lock even if its caller was cancelled.
    drop(handle.rpc_state.swap_recovery_lock.lock().await);

    vtorrent_rpc::services::cancel_torrents(&handle.rpc_state).await;
    handle.rpc_state.torrent_tasks.wait().await;
    if let Some(incentive) = handle.tasks.incentive {
        recovery_warning = !crate::incentive::worker::shutdown(incentive).await;
    }
    if matches!(mode, Shutdown::Lock(_)) {
        handle.rpc_state.lock_wallet().await;
        *handle.rpc_state.btc_wallet.write().await = None;
    }

    // Dropping the node closes the event channel. Drain queued blocks and
    // reorgs before releasing the store and allowing the next start.
    let _ = handle.stop.send(true);
    while let Some(result) = handle.tasks.node_and_bridge.join_next().await {
        if let Err(error) = result {
            failed = true;
            tracing::error!("Desktop node or event bridge failed: {error}");
        }
    }
    if let Some(path) = &handle.mempool_path {
        if let Err(error) = handle.rpc_state.mempool.lock().await.save_to(path) {
            recovery_warning = true;
            tracing::warn!("mempool save on stop failed: {error}");
        }
    }
    if let Shutdown::Lock(warning) = mode {
        *warning |= recovery_warning;
    }
    drop(handle.rpc_state);
    drop(guard);
    stop_chat(state).await?;
    if failed {
        return Err(TauriError::NodeError(
            "A node service failed during shutdown".into(),
        ));
    }
    tracing::info!("Desktop node stopped");
    Ok(())
}

async fn stop_chat(state: &AppState) -> Result<()> {
    let mut worker = state.chat_worker.lock().await;
    if let Some(handle) = worker.as_ref() {
        let sender = handle.sender();
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            let _ = sender.send(crate::chat_runtime::ChatCommand::Stop).await;
            sender.closed().await;
        })
        .await
        .map_err(|_| TauriError::NodeError("Chat shutdown timed out".into()))?;
        *worker = None;
    }
    Ok(())
}

#[cfg(test)]
mod stop_tests {
    use super::*;

    #[tokio::test]
    async fn stop_waits_for_the_seeder_before_the_final_snapshot() {
        use tauri::Manager;
        use vtorrent_torrent::seed::{bind_seeder, SeederConfig, SeederRegistry};
        let app = tauri::test::mock_builder()
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .unwrap();
        app.manage(AppState::new());
        let state = app.state::<AppState>();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mempool.json");
        let rpc = vtorrent_rpc::state::AppState::new();
        let listener = bind_seeder("127.0.0.1:0".parse().unwrap()).await.unwrap();
        let listen_addr = listener.local_addr().unwrap();
        let registry = Arc::new(SeederRegistry::with_port_mapping(
            rpc.torrent_port_mapping.clone(),
        ));
        let config = SeederConfig {
            listen_addr,
            advertised_port: None,
            max_connections: 1,
        };
        let worker = vtorrent_rpc::services::TorrentSeeder::start(
            &rpc,
            listener,
            registry.clone(),
            config,
            false,
        )
        .unwrap();
        *state.desktop_seeder.lock().await = Some(worker);
        *rpc.torrent_seeder.write().await = Some(registry);
        let held = rpc.torrent_seeder.clone().read_owned().await;
        *state.node.lock().await = Some(crate::state::NodeHandle {
            rpc_state: rpc,
            network: "vtorrent-regtest".into(),
            start_time: std::time::Instant::now(),
            mempool_path: Some(path.clone()),
            stop: tokio::sync::watch::channel(false).0,
            tasks: Default::default(),
        });
        let mut lock = Box::pin(crate::commands::lock_wallet(state.clone()));
        tokio::select! { biased; _ = &mut lock => panic!("seeder is still active"), _ = tokio::task::yield_now() => {} }
        assert!(!path.exists());
        drop(held);
        assert!(!lock.await.unwrap().recovery_warning);
        assert_eq!(std::fs::read(path).unwrap(), b"[]");
        let _rebound = bind_seeder(listen_addr).await.unwrap();
    }

    #[tokio::test]
    async fn stop_cancels_throttled_download_before_waiting_for_a_retry() {
        throttled_download_during_shutdown(false).await;
    }

    #[tokio::test]
    async fn lock_cancels_throttled_download_before_waiting_for_the_session_list() {
        throttled_download_during_shutdown(true).await;
    }

    async fn throttled_download_during_shutdown(lock: bool) {
        use tauri::Manager;
        let app = tauri::test::mock_builder()
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .unwrap();
        app.manage(AppState::new());
        let state = app.state::<AppState>();
        let rpc = vtorrent_rpc::state::AppState::new();
        let cancel = tokio_util::sync::CancellationToken::new();
        rpc.torrent_cancels
            .write()
            .await
            .insert("active".into(), cancel.clone());
        let sessions = rpc.torrent_sessions.clone().write_owned().await;
        rpc.torrent_tasks.spawn(async move {
            vtorrent_torrent::limits::TorrentRateLimiter::new(1, 0)
                .consume_download(1024, &cancel)
                .await;
            drop(sessions);
        });
        let node = crate::state::NodeHandle {
            rpc_state: rpc,
            network: "vtorrent-regtest".into(),
            start_time: std::time::Instant::now(),
            mempool_path: None,
            stop: tokio::sync::watch::channel(false).0,
            tasks: Default::default(),
        };
        let command = node.command_rpc();
        *state.node.lock().await = Some(node);
        if lock {
            drop(command);
            let mut list = Box::pin(crate::commands::torrent::get_torrent_sessions(
                state.clone(),
            ));
            tokio::select! {
                biased;
                _ = &mut list => panic!("the session list should still be waiting"),
                _ = tokio::task::yield_now() => (),
            }
            let (_, locked) = tokio::time::timeout(std::time::Duration::from_secs(2), async {
                tokio::join!(list, crate::commands::lock_wallet(state.clone()))
            })
            .await
            .expect("lock waited for the rate limit");
            assert!(!locked.unwrap().recovery_warning);
            assert!(state.node.lock().await.is_none());
            return;
        }
        let retry = tokio::spawn(async move {
            vtorrent_rpc::incentive_failures::request_incentive_retry(&command, "active").await
        });
        tokio::time::timeout(std::time::Duration::from_secs(2), stop_node(state))
            .await
            .expect("stop waited for the rate limit")
            .unwrap();
        assert!(retry.await.unwrap().is_err());
    }

    #[tokio::test]
    async fn stop_waits_for_an_active_desktop_command_to_release_the_store() {
        use tauri::Manager;

        let app = tauri::test::mock_builder()
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .unwrap();
        app.manage(AppState::new());
        let state = app.state::<AppState>();
        let rpc_state = vtorrent_rpc::state::AppState::new();
        let chain = Arc::downgrade(&rpc_state.chain);
        let book = rpc_state.order_book.clone().write_owned().await;
        *state.node.lock().await = Some(crate::state::NodeHandle {
            rpc_state,
            network: "vtorrent-regtest".into(),
            start_time: std::time::Instant::now(),
            mempool_path: None,
            stop: tokio::sync::watch::channel(false).0,
            tasks: Default::default(),
        });
        let mut query = Box::pin(crate::commands::dex::get_vtr_refund_history(
            state.clone(),
            "missing".into(),
        ));
        tokio::select! {
            biased;
            _ = &mut query => panic!("lookup did not wait for the order book"),
            _ = tokio::task::yield_now() => {}
        }
        assert!(
            state.node.try_lock().is_ok(),
            "the lookup should leave other commands responsive"
        );
        let mut stop = Box::pin(stop_node(state));
        tokio::select! {
            biased;
            _ = &mut stop => panic!("stop returned while a command retained the chain"),
            _ = tokio::task::yield_now() => {}
        }
        drop(book);
        assert!(query.await.is_err());
        stop.await.unwrap();
        assert!(chain.upgrade().is_none());
    }

    #[tokio::test]
    async fn stop_node_releases_torrent_waiting_for_tracker() {
        use tauri::Manager;
        use vtorrent_torrent::metainfo::{MagnetLink, Metainfo};
        use vtorrent_torrent::session::TorrentSession;

        let app = tauri::test::mock_builder()
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .unwrap();
        app.manage(AppState::new());
        let state = app.state::<AppState>();
        let rpc = vtorrent_rpc::state::AppState::new();
        let chain = Arc::downgrade(&rpc.chain);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let magnet = MagnetLink::parse(&format!(
            "magnet:?xt=urn:btih:{}&tr=http://{}/announce",
            "a1".repeat(20),
            listener.local_addr().unwrap()
        ))
        .unwrap();
        let session = TorrentSession::new(Metainfo::from_magnet_link(&magnet), String::new());
        let id = rpc
            .torrent_sessions
            .write()
            .await
            .add_session(session)
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let _guard = super::tests::START_NODE_TEST_LOCK.lock().await;
        let previous = vtorrent_torrent::tracker::private_targets_allowed();
        vtorrent_torrent::tracker::set_allow_private_tracker_targets(true);
        vtorrent_rpc::handlers::torrent::start_or_queue_torrent(&rpc, &id, dir.path().to_owned())
            .await;
        *state.node.lock().await = Some(crate::state::NodeHandle {
            rpc_state: rpc,
            network: "vtorrent-regtest".into(),
            start_time: std::time::Instant::now(),
            mempool_path: None,
            stop: tokio::sync::watch::channel(false).0,
            tasks: Default::default(),
        });
        let accepted =
            tokio::time::timeout(std::time::Duration::from_secs(3), listener.accept()).await;
        vtorrent_torrent::tracker::set_allow_private_tracker_targets(previous);
        let (_stalled, _) = accepted.unwrap().unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(3), stop_node(state))
            .await
            .expect("stop waited for a tracker timeout")
            .unwrap();
        assert!(
            chain.upgrade().is_none(),
            "a stalled tracker kept the old chain open"
        );
    }

    #[tokio::test]
    async fn stop_node_releases_the_handle_and_signals_the_loop() {
        use tauri::Manager;

        let app = tauri::test::mock_builder()
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .unwrap();
        app.manage(AppState::new());
        let state = app.state::<AppState>();
        let (stop, stopped) = tokio::sync::watch::channel(false);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mempool.json");
        std::fs::write(&path, b"stale").unwrap();
        let rpc_state = vtorrent_rpc::state::AppState::new();
        let journal_write = rpc_state.swap_recovery_lock.clone().lock_owned().await;
        *state.node.lock().await = Some(crate::state::NodeHandle {
            rpc_state,
            network: "vtorrent-mainnet".into(),
            start_time: std::time::Instant::now(),
            mempool_path: Some(path.clone()),
            stop,
            tasks: Default::default(),
        });

        let mut stopping = Box::pin(stop_node(state.clone()));
        assert!(
            tokio::time::timeout(std::time::Duration::from_secs(1), &mut stopping)
                .await
                .is_err(),
            "stop returned before a pending recovery write finished"
        );
        drop(journal_write);
        stopping.await.unwrap();
        assert!(state.node.lock().await.is_none(), "handle must be released");
        assert!(*stopped.borrow(), "the event loop must be told to stop");
        assert_eq!(std::fs::read(path).unwrap(), b"[]");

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

fn wallet_history_addresses(wallet: &vtorrent_wallet::wallet::Wallet) -> Vec<String> {
    let mut addresses: Vec<String> = wallet
        .list_addresses()
        .into_iter()
        .map(|(address, _, _, _)| address)
        .collect();
    for (address, _, _) in wallet.list_pq_addresses() {
        if !addresses.contains(&address) {
            addresses.push(address);
        }
    }
    addresses
}

fn wallet_history_scripts(wallet: &vtorrent_wallet::wallet::Wallet) -> Vec<Vec<u8>> {
    wallet.cold_stake_scripts()
}

#[tauri::command]
pub async fn get_activity(
    state: tauri::State<'_, AppState>,
    limit: Option<usize>,
) -> Result<Vec<ActivityResult>> {
    let (addresses, scripts) = {
        let guard = state.wallet.lock().map_err(|_| TauriError::WalletLocked)?;
        let wallet = guard.as_ref().ok_or(TauriError::WalletNotInitialized)?;
        (
            wallet_history_addresses(wallet),
            wallet_history_scripts(wallet),
        )
    };
    let guard = state.node.lock().await;
    let handle = guard
        .as_ref()
        .ok_or_else(|| TauriError::NodeError("Node not running".into()))?;
    let chain = handle.rpc_state.chain.lock().await;
    let mempool = handle.rpc_state.mempool.lock().await;
    let now = vtorrent_core::time::now_secs() as u32;
    let limit = limit.unwrap_or(100).clamp(1, 500);
    let mut entries = vtorrent_node::activity::wallet_activity_with_scripts(
        &chain, &mempool, &addresses, &scripts, limit, now,
    );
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

struct WalletStatementInputs {
    addresses: Vec<String>,
    scripts: Vec<Vec<u8>>,
    wallet_path: Option<std::path::PathBuf>,
}

fn wallet_statement_inputs(state: &AppState) -> Result<WalletStatementInputs> {
    let wallet_guard = state.wallet.lock().map_err(|_| TauriError::WalletLocked)?;
    let wallet = wallet_guard
        .as_ref()
        .ok_or(TauriError::WalletNotInitialized)?;
    let wallet_path = state
        .wallet_path
        .lock()
        .map_err(|_| TauriError::WalletLocked)?
        .clone();
    Ok(WalletStatementInputs {
        addresses: wallet_history_addresses(wallet),
        scripts: wallet_history_scripts(wallet),
        wallet_path,
    })
}

#[tauri::command]
pub async fn get_wallet_statement(
    state: tauri::State<'_, AppState>,
    from: Option<u64>,
    to: Option<u64>,
    include_notes: Option<bool>,
) -> Result<vtorrent_rpc::handlers::statement::WalletStatement> {
    let inputs = wallet_statement_inputs(state.inner())?;
    let guard = state.node.lock().await;
    let handle = guard
        .as_ref()
        .ok_or_else(|| TauriError::NodeError("Node not running".into()))?;
    let rpc = std::sync::Arc::new(handle.rpc_state.clone());
    let statement = vtorrent_rpc::handlers::statement::build_wallet_statement_response(
        &rpc,
        &inputs.addresses,
        &inputs.scripts,
        inputs.wallet_path.as_deref(),
        from,
        to,
        include_notes.unwrap_or(false),
    )
    .await?;
    Ok(statement.0)
}

#[tauri::command]
pub async fn export_wallet_statement(
    state: tauri::State<'_, AppState>,
    from: Option<u64>,
    to: Option<u64>,
    include_notes: Option<bool>,
    format: String,
) -> Result<String> {
    let inputs = wallet_statement_inputs(state.inner())?;
    let guard = state.node.lock().await;
    let handle = guard
        .as_ref()
        .ok_or_else(|| TauriError::NodeError("Node not running".into()))?;
    let rpc = std::sync::Arc::new(handle.rpc_state.clone());
    let options = vtorrent_rpc::handlers::statement::StatementOptions::export(
        from,
        to,
        include_notes.unwrap_or(false),
        &format,
    )?;
    Ok(
        vtorrent_rpc::handlers::statement::build_wallet_statement_export(
            &rpc,
            &inputs.addresses,
            &inputs.scripts,
            inputs.wallet_path.as_deref(),
            &options,
        )
        .await?,
    )
}

fn write_private_export(path: &std::path::Path, contents: &str) -> Result<()> {
    if path.as_os_str().is_empty() {
        return Err(TauriError::InvalidInput("Export path is required".into()));
    }
    if path.is_dir() {
        return Err(TauriError::InvalidInput(
            "Export path points to a directory".into(),
        ));
    }
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::Path::new("."));
    if !parent.is_dir() {
        return Err(TauriError::InvalidInput(
            "Export directory does not exist".into(),
        ));
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let tmp = parent.join(format!(
        ".vtorrent-statement.{}.{}.tmp",
        std::process::id(),
        nanos
    ));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(&tmp)
        .map_err(|error| TauriError::Io(error.to_string()))?;
    if let Err(error) =
        std::io::Write::write_all(&mut file, contents.as_bytes()).and_then(|()| file.sync_all())
    {
        drop(file);
        let _ = std::fs::remove_file(&tmp);
        return Err(TauriError::Io(error.to_string()));
    }
    drop(file);
    if let Err(error) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(TauriError::Io(error.to_string()));
    }
    #[cfg(unix)]
    if let Ok(directory) = std::fs::File::open(parent) {
        let _ = directory.sync_all();
    }
    Ok(())
}

#[tauri::command]
pub async fn save_wallet_statement_file(
    state: tauri::State<'_, AppState>,
    path: String,
    from: Option<u64>,
    to: Option<u64>,
    include_notes: Option<bool>,
    format: String,
) -> Result<String> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return Err(TauriError::InvalidInput("Export path is required".into()));
    }
    let inputs = wallet_statement_inputs(state.inner())?;
    let contents = {
        let guard = state.node.lock().await;
        let handle = guard
            .as_ref()
            .ok_or_else(|| TauriError::NodeError("Node not running".into()))?;
        let rpc = std::sync::Arc::new(handle.rpc_state.clone());
        let options = vtorrent_rpc::handlers::statement::StatementOptions::export(
            from,
            to,
            include_notes.unwrap_or(false),
            &format,
        )?;
        vtorrent_rpc::handlers::statement::build_wallet_statement_export(
            &rpc,
            &inputs.addresses,
            &inputs.scripts,
            inputs.wallet_path.as_deref(),
            &options,
        )
        .await?
    };
    let target = std::path::PathBuf::from(trimmed);
    let write_path = target.clone();
    tokio::task::spawn_blocking(move || write_private_export(&write_path, &contents))
        .await
        .map_err(|error| TauriError::Internal(format!("Export write task panicked: {error}")))??;
    Ok(target.display().to_string())
}

#[tauri::command]
pub async fn get_transactions(
    state: tauri::State<'_, AppState>,
    limit: Option<usize>,
) -> Result<Vec<TxResult>> {
    let (addresses, scripts) = {
        let guard = state.wallet.lock().map_err(|_| TauriError::WalletLocked)?;
        let wallet = guard.as_ref().ok_or(TauriError::WalletNotInitialized)?;
        (
            wallet_history_addresses(wallet),
            wallet_history_scripts(wallet),
        )
    };
    let guard = state.node.lock().await;
    let handle = guard
        .as_ref()
        .ok_or_else(|| TauriError::NodeError("Node not running".into()))?;
    let chain = handle.rpc_state.chain.lock().await;
    let limit = limit.unwrap_or(50);
    let txs = chain.get_recent_transactions_for_addresses_and_scripts(&addresses, &scripts, limit);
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
mod tests;

fn parse_faucet_url(url: &str) -> Result<reqwest::Url> {
    let parsed = reqwest::Url::parse(url)
        .map_err(|e| TauriError::InvalidInput(format!("Invalid faucet URL: {e}")))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(TauriError::InvalidInput(
            "Faucet URL must use http or https".into(),
        ));
    }
    Ok(parsed)
}

fn faucet_client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .no_proxy()
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .map_err(|e| TauriError::NodeError(format!("Could not build faucet client: {e}")))
}

fn faucet_error(status: reqwest::StatusCode, body: &serde_json::Value) -> TauriError {
    let message = body
        .get("message")
        .and_then(|message| message.as_str())
        .or_else(|| body.get("error").and_then(|error| error.as_str()))
        .map(str::to_owned)
        .unwrap_or_else(|| body.to_string());
    TauriError::NodeError(format!(
        "Testnet faucet rejected the request ({status}): {message}"
    ))
}

#[cfg(feature = "e2e-faucet-fixture")]
fn e2e_faucet_fixture(status: bool) -> Option<serde_json::Value> {
    if std::env::var("VTORRENT_E2E_FAUCET_FIXTURE").ok().as_deref() != Some("1") {
        return None;
    }
    Some(if status {
        serde_json::json!({
            "enabled": true,
            "drip_satoshis": 10_000_000_000u64,
            "address_cooldown_secs": 0,
            "ip_cooldown_secs": 0,
            "global_limit": 10,
            "global_remaining": 10
        })
    } else {
        serde_json::json!({
            "address": "VFixture",
            "amount_satoshis": 10_000_000_000u64,
            "txid": "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff",
            "block_height": 1,
            "cooldown_secs": 0
        })
    })
}

/// Fetch the public faucet status without claiming.
#[tauri::command]
pub async fn testnet_faucet_status(faucet_url: String) -> Result<serde_json::Value> {
    #[cfg(feature = "e2e-faucet-fixture")]
    if let Some(value) = e2e_faucet_fixture(true) {
        return Ok(value);
    }
    let url = parse_faucet_url(&faucet_url)?;
    let response = faucet_client()?
        .get(url)
        .send()
        .await
        .map_err(|e| TauriError::NodeError(format!("Faucet request failed: {e}")))?;
    let status = response.status();
    let body: serde_json::Value = response.json().await.unwrap_or(serde_json::Value::Null);
    if !status.is_success() {
        return Err(faucet_error(status, &body));
    }
    Ok(body)
}

/// Claim the fixed public-testnet drip for `address`.
#[tauri::command]
pub async fn request_testnet_faucet(
    faucet_url: String,
    address: String,
) -> Result<serde_json::Value> {
    #[cfg(feature = "e2e-faucet-fixture")]
    if let Some(value) = e2e_faucet_fixture(false) {
        return Ok(value);
    }
    let url = parse_faucet_url(&faucet_url)?;
    let response = faucet_client()?
        .post(url)
        .json(&serde_json::json!({ "address": address }))
        .send()
        .await
        .map_err(|e| TauriError::NodeError(format!("Faucet request failed: {e}")))?;
    let status = response.status();
    let body: serde_json::Value = response.json().await.unwrap_or(serde_json::Value::Null);
    if !status.is_success() {
        return Err(faucet_error(status, &body));
    }
    Ok(body)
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
