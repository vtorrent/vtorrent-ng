/// Application state managed by Tauri's state system.
///
/// Holds both the wallet state and the embedded node state.
/// The node runs as a background tokio task; the RPC AppState is shared
/// between the node task and the Tauri command handlers so that all data
/// (chain, mempool, DEX, torrents, staking) is always consistent.
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::Mutex as TokioMutex;
use tokio_util::sync::CancellationToken;
use vtorrent_chat_runtime::ChatRuntimeHandle;
use vtorrent_rpc::state::AppState as RpcAppState;
use vtorrent_wallet::wallet::{Wallet, WalletFile};

const DESKTOP_SETTINGS_FILE: &str = "desktop-settings.json";

#[derive(Default)]
pub(crate) struct DesktopQuotes {
    pub generation: Arc<()>,
    pub node: Option<std::time::Instant>,
    pub quotes: HashMap<String, vtorrent_rpc::cpfp::Quote>,
}

/// A signed transaction prepared for a reviewed send quote.
pub struct PreparedSend {
    pub tx: vtorrent_node::block::Transaction,
    pub created_at: std::time::Instant,
    /// Wallet that signed this transaction. A quote must never be broadcast
    /// with another wallet's passphrase.
    pub from_address: String,
}

/// A P2PQCS withdrawal quote awaiting the cold-key signing step.
pub struct PreparedPqSpend {
    pub input: vtorrent_wallet::tx_builder::P2pqcsSpendInput,
    pub to_address: String,
    pub amount_satoshis: u64,
    pub fee_satoshis: u64,
    pub change_address: Option<String>,
    pub lock_time: u32,
    pub created_at: std::time::Instant,
}

/// Shared handle to the running node's RPC state.
///
/// Created when `start_node` is called and stored in `AppState`.
/// The `rpc_state` field is the same `Arc`-wrapped state used by the
/// embedded RPC server, so all Tauri commands see live data.
pub struct NodeHandle {
    /// The full RPC AppState — contains chain, mempool, DEX, torrents, staking.
    pub rpc_state: RpcAppState,
    /// Canonical network name (`vtorrent-mainnet` / `vtorrent-testnet`).
    pub network: String,
    /// When the node was started (for uptime calculation).
    pub start_time: std::time::Instant,
    /// Where the mempool is persisted, if persistence is enabled.
    pub mempool_path: Option<std::path::PathBuf>,
    /// Asks the node event loop to exit so its listeners and locks release.
    pub stop: tokio::sync::watch::Sender<bool>,
    pub tasks: NodeTasks,
}

/// Workers owned by a single run of the embedded node.
#[derive(Default)]
pub struct NodeTasks {
    pub services: Vec<tokio_util::task::AbortOnDropHandle<()>>,
    pub node_and_bridge: tokio::task::JoinSet<()>,
    pub commands: tokio_util::task::TaskTracker,
    pub incentive: Option<crate::incentive::worker::IncentiveShutdown>,
}

/// Keeps shutdown waiting for commands that release the node mutex during I/O.
pub(crate) struct CommandRpc {
    rpc: RpcAppState,
    _active: tokio_util::task::task_tracker::TaskTrackerToken,
}

impl std::ops::Deref for CommandRpc {
    type Target = RpcAppState;

    fn deref(&self) -> &Self::Target {
        &self.rpc
    }
}

impl NodeHandle {
    pub(crate) fn command_rpc(&self) -> CommandRpc {
        CommandRpc {
            rpc: self.rpc_state.clone(),
            _active: self.tasks.commands.token(),
        }
    }
}

/// A running local HTTP tracker spawned from the bundled `vtorrent-tracker`.
pub struct TrackerProcess {
    pub child: tokio::process::Child,
    /// Binary used to start this process, retained for crash supervision.
    pub binary: std::path::PathBuf,
    /// Address requested by the user (`host:port`, port may be 0).
    pub bind_address: String,
    /// Address reported by the tracker after binding.
    pub bound_address: String,
    pub announce_url: String,
    pub scrape_url: String,
}

impl TrackerProcess {
    pub fn status(&self) -> crate::commands::torrent_tools::TrackerStatus {
        crate::commands::torrent_tools::TrackerStatus {
            running: true,
            bind_address: self.bind_address.clone(),
            bound_address: Some(self.bound_address.clone()),
            announce_url: Some(self.announce_url.clone()),
            scrape_url: Some(self.scrape_url.clone()),
        }
    }

    pub async fn stop(mut self) {
        let _ = self.child.start_kill();
        let _ = self.child.wait().await;
    }
}

impl Drop for TrackerProcess {
    fn drop(&mut self) {
        let _ = self.child.start_kill();
    }
}

/// Crash-restart budget for the optional local tracker.
#[derive(Debug, Default)]
pub struct TrackerRestart {
    pub attempts: u32,
    pub last: Option<std::time::Instant>,
}

/// Global application state managed by Tauri.
pub struct AppState {
    /// The active wallet, if one has been loaded and unlocked.
    /// Uses `std::sync::Mutex` because wallet operations are synchronous.
    pub wallet: Mutex<Option<Wallet>>,
    /// Path to the wallet file on disk.
    pub wallet_path: Mutex<Option<std::path::PathBuf>>,
    /// Serializes wallet selection changes with operations that must remain
    /// bound to the wallet snapshot they authenticated (BTC state repair).
    wallet_selection: Mutex<()>,
    /// Keeps a recovery warning until the lock is confirmed, including retries.
    pub(crate) wallet_lock: TokioMutex<bool>,
    pub(crate) node_lifecycle: TokioMutex<()>,
    wallet_access: Mutex<CancellationToken>,
    /// Runs after BTC repair authorization but before the repair writes.
    #[cfg(test)]
    pub(crate) repair_authorized_hook: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// Signals each selection-guard acquisition attempt in tests.
    #[cfg(test)]
    pub(crate) selection_probe: Mutex<Option<std::sync::mpsc::Sender<()>>>,
    /// Signals each successful selection-guard acquisition in tests.
    #[cfg(test)]
    pub(crate) selection_acquired_probe: Mutex<Option<std::sync::mpsc::Sender<()>>>,
    /// The application data directory. Wallet paths supplied over IPC must
    /// resolve inside this directory.
    pub app_data_dir: Mutex<Option<std::path::PathBuf>>,
    /// The embedded node handle — `None` until `start_node` is called.
    /// Uses `tokio::sync::Mutex` so it can be held across `.await` points
    /// in async Tauri commands.
    pub node: TokioMutex<Option<NodeHandle>>,
    #[cfg(all(feature = "e2e-discovery-fixture", target_os = "linux"))]
    pub(crate) discovery_fixture: TokioMutex<Option<crate::discovery_fixture::Handle>>,
    /// P2CS scripts generated by this session. `fund_cold_stake` only accepts
    /// a script in this set, so a caller cannot redirect funds to an arbitrary
    /// cold key without first generating it through `create_cold_stake`.
    pub cold_stake_scripts: Mutex<HashSet<Vec<u8>>>,
    /// Signed transactions awaiting a reviewed send confirmation.
    pub prepared_sends: Mutex<HashMap<String, PreparedSend>>,
    pub(crate) cpfp: Mutex<DesktopQuotes>,
    /// P2PQCS withdrawal quotes awaiting the cold-key signing step.
    pub prepared_pq_spends: Mutex<HashMap<String, PreparedPqSpend>>,
    /// The listener and mapper must both finish before a seeder restart.
    pub desktop_seeder: TokioMutex<Option<vtorrent_rpc::services::TorrentSeeder>>,
    /// Local tracker child, if the user started one.
    pub tracker: TokioMutex<Option<TrackerProcess>>,
    /// Bounded restart budget for a crashed tracker child.
    pub tracker_restarts: Mutex<TrackerRestart>,
    /// Settlement budget applied the next time the node starts.
    incentive_budget_sats: AtomicU64,
    /// Per-payment settlement cap applied the next time the node starts.
    incentive_payment_cap_sats: AtomicU64,
    /// Persisted peer encryption policy. `None` until a setting or the env is
    /// read, so the startup path can distinguish "unset" from "prefer".
    torrent_encryption: Mutex<Option<vtorrent_torrent::mse::MseMode>>,
    /// Persisted automatic port-mapping preference for the desktop seeder.
    torrent_port_mapping_enabled: Mutex<Option<bool>>,
    /// Serializes chat store read-modify-write operations.
    pub chat_lock: TokioMutex<()>,
    /// Running chat worker for the embedded node, if any.
    pub chat_worker: TokioMutex<Option<ChatRuntimeHandle>>,
    pub(crate) chat_sends: Arc<TokioMutex<vtorrent_chat_runtime::ChatSendScope>>,
    /// Test-only hook between chat key generation and the wallet save.
    #[cfg(test)]
    pub(crate) chat_secret_save_probe: Mutex<Option<Box<dyn Fn() + Send>>>,
}

impl AppState {
    pub(crate) fn wallet_access(&self) -> crate::error::Result<CancellationToken> {
        let access = self
            .wallet_access
            .lock()
            .map_err(|_| crate::error::TauriError::WalletLocked)?;
        if access.is_cancelled() {
            return Err(crate::error::TauriError::WalletLocked);
        }
        Ok(access.clone())
    }

    pub(crate) fn active_wallet_guard(
        &self,
    ) -> crate::error::Result<std::sync::MutexGuard<'_, CancellationToken>> {
        use crate::error::TauriError::WalletLocked;
        let guard = self.wallet_access.lock().map_err(|_| WalletLocked)?;
        if guard.is_cancelled() {
            return Err(WalletLocked);
        }
        Ok(guard)
    }

    pub(crate) fn revoke_wallet(&self) -> crate::error::Result<()> {
        use crate::error::TauriError::WalletLocked;
        self.wallet_access
            .lock()
            .map_err(|_| WalletLocked)?
            .cancel();
        let _selection = self.wallet_selection.lock().map_err(|_| WalletLocked)?;
        *self.cpfp.lock().map_err(|_| WalletLocked)? = Default::default();
        *self.wallet.lock().map_err(|_| WalletLocked)? = None;
        self.cold_stake_scripts
            .lock()
            .map_err(|_| WalletLocked)?
            .clear();
        self.prepared_sends
            .lock()
            .map_err(|_| WalletLocked)?
            .clear();
        self.prepared_pq_spends
            .lock()
            .map_err(|_| WalletLocked)?
            .clear();
        Ok(())
    }

    pub(crate) fn finish_wallet_lock(&self) -> crate::error::Result<()> {
        *self
            .wallet_access
            .lock()
            .map_err(|_| crate::error::TauriError::WalletLocked)? = CancellationToken::new();
        Ok(())
    }

    pub(crate) fn lock_wallet_selection(
        &self,
    ) -> crate::error::Result<std::sync::MutexGuard<'_, ()>> {
        #[cfg(test)]
        if let Some(probe) = self.selection_probe.lock().unwrap().as_ref() {
            let _ = probe.send(());
        }
        let guard = self
            .wallet_selection
            .lock()
            .map_err(|_| crate::error::TauriError::WalletLocked)?;
        #[cfg(test)]
        if let Some(probe) = self.selection_acquired_probe.lock().unwrap().as_ref() {
            let _ = probe.send(());
        }
        self.wallet_access()?;
        Ok(guard)
    }

    #[cfg(test)]
    pub(crate) fn try_lock_wallet_selection(
        &self,
    ) -> std::sync::TryLockResult<std::sync::MutexGuard<'_, ()>> {
        self.wallet_selection.try_lock()
    }

    pub(crate) async fn command_rpc(&self) -> crate::error::Result<CommandRpc> {
        let access = self.wallet_access()?;
        let node = self.node.lock().await;
        if access.is_cancelled() {
            return Err(crate::error::TauriError::WalletLocked);
        }
        node.as_ref()
            .map(NodeHandle::command_rpc)
            .ok_or_else(|| crate::error::TauriError::NodeError("Node not running".into()))
    }

    pub async fn sync_swap_wallet(&self, rpc: &RpcAppState) -> crate::error::Result<()> {
        self.wallet_access()?;
        let (wif, address, pq_key, pq_address, restore_wifs) = {
            let guard = self
                .wallet
                .lock()
                .map_err(|_| crate::error::TauriError::WalletLocked)?;
            let wallet = guard
                .as_ref()
                .ok_or(crate::error::TauriError::WalletLocked)?;
            let wif = zeroize::Zeroizing::new(
                wallet
                    .get_default_wif()
                    .ok_or(crate::error::TauriError::WalletLocked)?
                    .to_owned(),
            );
            let address = wallet
                .default_address()
                .ok_or(crate::error::TauriError::WalletLocked)?
                .to_string();
            let pq_key = wallet
                .default_pq_address()
                .and_then(|q| wallet.pq_keypair_for_address(q))
                .ok_or_else(|| {
                    crate::error::TauriError::Wallet(
                        "Wallet has no PQ authorisation key for swaps".into(),
                    )
                })?;
            let pq_address = pq_key.address().encode();
            let restore_wifs: Vec<String> =
                wallet.all_wifs().into_iter().map(str::to_owned).collect();
            (wif, address, pq_key, pq_address, restore_wifs)
        };
        let wallet_path = self
            .wallet_path
            .lock()
            .map_err(|_| crate::error::TauriError::WalletLocked)?
            .clone()
            .ok_or(crate::error::TauriError::WalletLocked)?;
        let json = std::fs::read_to_string(&wallet_path)
            .map_err(|error| crate::error::TauriError::Io(error.to_string()))?;
        let file: WalletFile = serde_json::from_str(&json)
            .map_err(|error| crate::error::TauriError::Wallet(error.to_string()))?;
        *rpc.wallet_encrypted.write().await = Some(file.encrypted);

        {
            let _guard = rpc.wallet_chat_lock.lock().await;
            let same_key = rpc
                .wallet_wif
                .read()
                .await
                .as_ref()
                .is_some_and(|current| current.as_str() == wif.as_str());
            if same_key {
                *rpc.wallet_pq_key.write().await = Some(pq_key);
                *rpc.wallet_pq_address.write().await = Some(pq_address);
                *rpc.wallet_unlock_expiry.write().await = Some(0);
                if rpc.incentive_lock_cancel.read().await.is_cancelled() {
                    rpc.arm_incentive_preparation().await;
                }
                return Ok(());
            }
        }
        if let Err(error) = vtorrent_rpc::swap_recovery::restore_with_wifs(rpc, &restore_wifs).await
        {
            rpc.lock_wallet().await;
            return Err(error.into());
        }
        self.wallet_access()?;
        let _guard = rpc.wallet_chat_lock.lock().await;
        *rpc.wallet_wif.write().await = Some(wif);
        *rpc.wallet_change_address.write().await = Some(address);
        *rpc.wallet_pq_key.write().await = Some(pq_key);
        *rpc.wallet_pq_address.write().await = Some(pq_address);
        *rpc.wallet_unlock_expiry.write().await = Some(0);
        rpc.arm_incentive_preparation().await;
        Ok(())
    }

    pub fn new() -> Self {
        Self {
            wallet: Mutex::new(None),
            wallet_path: Mutex::new(None),
            wallet_selection: Mutex::new(()),
            wallet_lock: TokioMutex::new(false),
            node_lifecycle: TokioMutex::new(()),
            wallet_access: Mutex::new(CancellationToken::new()),
            #[cfg(test)]
            repair_authorized_hook: Mutex::new(None),
            #[cfg(test)]
            selection_probe: Mutex::new(None),
            #[cfg(test)]
            selection_acquired_probe: Mutex::new(None),
            app_data_dir: Mutex::new(None),
            node: TokioMutex::new(None),
            #[cfg(all(feature = "e2e-discovery-fixture", target_os = "linux"))]
            discovery_fixture: TokioMutex::new(None),
            cold_stake_scripts: Mutex::new(HashSet::new()),
            prepared_sends: Mutex::new(HashMap::new()),
            cpfp: Default::default(),
            prepared_pq_spends: Mutex::new(HashMap::new()),
            desktop_seeder: TokioMutex::new(None),
            tracker: TokioMutex::new(None),
            tracker_restarts: Mutex::new(TrackerRestart::default()),
            incentive_budget_sats: AtomicU64::new(
                crate::incentive::worker::DEFAULT_INCENTIVE_BUDGET_SATS,
            ),
            incentive_payment_cap_sats: AtomicU64::new(
                crate::incentive::worker::DEFAULT_INCENTIVE_PAYMENT_CAP_SATS,
            ),
            torrent_encryption: Mutex::new(None),
            torrent_port_mapping_enabled: Mutex::new(None),
            chat_lock: TokioMutex::new(()),
            chat_worker: TokioMutex::new(None),
            chat_sends: Arc::default(),
            #[cfg(test)]
            chat_secret_save_probe: Mutex::new(None),
        }
    }

    pub fn incentive_budget_sats(&self) -> u64 {
        self.incentive_budget_sats.load(Ordering::Relaxed)
    }

    pub fn incentive_payment_cap_sats(&self) -> u64 {
        self.incentive_payment_cap_sats.load(Ordering::Relaxed)
    }

    pub fn set_incentive_limits(&self, budget_sats: u64, payment_cap_sats: u64) {
        self.incentive_budget_sats
            .store(budget_sats, Ordering::Relaxed);
        self.incentive_payment_cap_sats
            .store(payment_cap_sats, Ordering::Relaxed);
        self.persist_desktop_settings(&[
            ("incentive_budget_sats", serde_json::json!(budget_sats)),
            (
                "incentive_payment_cap_sats",
                serde_json::json!(payment_cap_sats),
            ),
        ]);
    }

    /// Current desktop peer encryption choice, if one has been loaded or set.
    pub fn torrent_encryption(&self) -> Option<vtorrent_torrent::mse::MseMode> {
        *self
            .torrent_encryption
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    /// Current desktop automatic port-mapping preference, if one was loaded
    /// or set.
    pub fn torrent_port_mapping_enabled(&self) -> Option<bool> {
        *self
            .torrent_port_mapping_enabled
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    pub fn use_torrent_port_mapping(&self) -> bool {
        self.torrent_port_mapping_enabled().unwrap_or_else(|| {
            !std::env::var("VTR_TORRENT_PORT_MAPPING")
                .is_ok_and(|mode| mode.trim().eq_ignore_ascii_case("off"))
        })
    }

    /// Apply and persist the desktop automatic port-mapping choice. The
    /// seeder reads it when it starts.
    pub fn set_torrent_port_mapping_enabled(&self, enabled: bool) {
        *self
            .torrent_port_mapping_enabled
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(enabled);
        self.persist_desktop_settings(&[("torrent_port_mapping", serde_json::json!(enabled))]);
    }

    /// Apply and persist the desktop peer encryption choice.
    pub fn set_torrent_encryption(&self, mode: vtorrent_torrent::mse::MseMode) {
        *self
            .torrent_encryption
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(mode);
        vtorrent_torrent::mse::set_mode(mode);
        self.persist_desktop_settings(&[("torrent_encryption", serde_json::json!(mode.as_str()))]);
    }

    /// Merge settings into `desktop-settings.json` without dropping keys
    /// written by another feature.
    fn persist_desktop_settings(&self, updates: &[(&str, serde_json::Value)]) {
        let Some(dir) = self.app_data_dir.lock().unwrap().clone() else {
            return;
        };
        let path = dir.join(DESKTOP_SETTINGS_FILE);
        let mut object = std::fs::read(&path)
            .ok()
            .and_then(|bytes| {
                serde_json::from_slice::<serde_json::Map<String, serde_json::Value>>(&bytes).ok()
            })
            .unwrap_or_default();
        for (key, value) in updates {
            object.insert((*key).to_string(), value.clone());
        }
        let write = || -> std::io::Result<()> {
            std::fs::create_dir_all(&dir)?;
            let bytes = serde_json::to_vec_pretty(&object)
                .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
            std::fs::write(&path, bytes)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
            }
            Ok(())
        };
        if let Err(error) = write() {
            tracing::warn!("Could not persist desktop settings: {error}");
        }
    }

    /// Record the application data directory used to confine wallet paths.
    /// Loading the persisted settlement limits and peer encryption policy here
    /// keeps them across restarts.
    pub fn set_app_data_dir(&self, dir: std::path::PathBuf) {
        *self.app_data_dir.lock().unwrap() = Some(dir.clone());
        let path = dir.join(DESKTOP_SETTINGS_FILE);
        let Ok(bytes) = std::fs::read(&path) else {
            return;
        };
        let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
            return;
        };
        let budget = value.get("incentive_budget_sats").and_then(|v| v.as_u64());
        let cap = value
            .get("incentive_payment_cap_sats")
            .and_then(|v| v.as_u64());
        if let (Some(budget), Some(cap)) = (budget, cap) {
            let valid = cap >= vtorrent_torrent::incentive::MIN_PAYMENT_SATS
                && budget >= cap
                && budget <= vtorrent_core::network::mainnet::MAX_SUPPLY;
            if valid {
                self.incentive_budget_sats.store(budget, Ordering::Relaxed);
                self.incentive_payment_cap_sats
                    .store(cap, Ordering::Relaxed);
            }
        }
        if let Some(value) = value.get("torrent_encryption").and_then(|v| v.as_str()) {
            if let Some(mode) = vtorrent_torrent::mse::MseMode::parse(value) {
                *self
                    .torrent_encryption
                    .lock()
                    .unwrap_or_else(|error| error.into_inner()) = Some(mode);
                vtorrent_torrent::mse::set_mode(mode);
            }
        }
        if let Some(enabled) = value.get("torrent_port_mapping").and_then(|v| v.as_bool()) {
            *self
                .torrent_port_mapping_enabled
                .lock()
                .unwrap_or_else(|error| error.into_inner()) = Some(enabled);
        }
    }
}

impl Default for AppState {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const COIN: u64 = 100_000_000;

    #[test]
    fn desktop_settings_merge_encryption_without_dropping_other_keys() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(DESKTOP_SETTINGS_FILE),
            r#"{"custom_key":true}"#,
        )
        .unwrap();
        let state = AppState::new();
        state.set_app_data_dir(dir.path().to_path_buf());
        state.set_incentive_limits(25 * COIN, 2 * COIN);
        state.set_torrent_encryption(vtorrent_torrent::mse::MseMode::Require);
        state.set_torrent_port_mapping_enabled(false);

        let value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(dir.path().join(DESKTOP_SETTINGS_FILE)).unwrap())
                .unwrap();
        assert_eq!(value["incentive_budget_sats"], 25 * COIN);
        assert_eq!(value["incentive_payment_cap_sats"], 2 * COIN);
        assert_eq!(value["torrent_encryption"], "require");
        assert_eq!(value["torrent_port_mapping"], false);
        assert_eq!(
            value["custom_key"], true,
            "unrelated settings must survive a merge"
        );

        vtorrent_torrent::mse::set_mode(vtorrent_torrent::mse::MseMode::Off);
    }

    #[test]
    fn desktop_settings_load_encryption_and_limits() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(DESKTOP_SETTINGS_FILE),
            format!(
                r#"{{"incentive_budget_sats":{},"incentive_payment_cap_sats":{},"torrent_encryption":"require","torrent_port_mapping":false}}"#,
                25 * COIN,
                2 * COIN
            ),
        )
        .unwrap();
        let state = AppState::new();
        state.set_app_data_dir(dir.path().to_path_buf());

        assert_eq!(
            state.torrent_encryption(),
            Some(vtorrent_torrent::mse::MseMode::Require)
        );
        assert_eq!(state.incentive_budget_sats(), 25 * COIN);
        assert_eq!(state.incentive_payment_cap_sats(), 2 * COIN);
        assert_eq!(state.torrent_port_mapping_enabled(), Some(false));

        vtorrent_torrent::mse::set_mode(vtorrent_torrent::mse::MseMode::Off);
    }
}
