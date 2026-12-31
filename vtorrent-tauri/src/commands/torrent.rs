use serde::Serialize;
use std::sync::Arc;

use crate::{
    error::{Result, TauriError},
    state::AppState,
};
use vtorrent_rpc::incentive_failures::{settlement_status, SettlementStatus};
use vtorrent_torrent::session::TorrentSession;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TorrentSettingsResult {
    pub download_dir: String,
    pub download_limit_bytes_per_sec: u64,
    pub upload_limit_bytes_per_sec: u64,
    pub seed_ratio_target: f64,
    /// Session-persisted settlement budget applied on the next node start.
    pub incentive_budget_sats: u64,
    /// Session-persisted per-payment cap applied on the next node start.
    pub incentive_payment_cap_sats: u64,
    /// Whether this node accepts inbound torrent connections.
    pub seeding: bool,
    /// Completed torrents currently served to inbound peers.
    pub seeded_torrents: usize,
    pub vtr_min_holding_sats: u64,
    pub vtr_min_holding_age_secs: u64,
    /// Current peer encryption policy: `off`, `prefer`, or `require`.
    pub torrent_encryption: String,
    /// Last incentive settlement failure across ledger debts.
    pub settlement_last_error: Option<String>,
    /// Unix seconds of the next settlement retry while a debt has an error.
    pub settlement_next_attempt_at: u64,
    /// Number of ledger debts carrying a settlement error.
    pub settlement_failed_debts: usize,
    pub settlement_review_required: usize,
    pub settlement_ledger_unavailable: bool,
    /// Automatic inbound-seeder port mapping state.
    pub port_mapping: vtorrent_torrent::portmap::PortMappingStatus,
    /// Persisted preference for automatic port mapping.
    pub port_mapping_enabled: bool,
}

const MAX_INCENTIVE_BUDGET_SATS: u64 = vtorrent_core::network::mainnet::MAX_SUPPLY;

pub(crate) fn validate_incentive_limits(budget_sats: u64, payment_cap_sats: u64) -> Result<()> {
    if payment_cap_sats < vtorrent_torrent::incentive::MIN_PAYMENT_SATS {
        return Err(TauriError::InvalidInput(format!(
            "Per-payment settlement cap must be at least {} satoshis",
            vtorrent_torrent::incentive::MIN_PAYMENT_SATS
        )));
    }
    if budget_sats < payment_cap_sats {
        return Err(TauriError::InvalidInput(
            "Settlement budget must be at least the per-payment cap".into(),
        ));
    }
    if budget_sats > MAX_INCENTIVE_BUDGET_SATS {
        return Err(TauriError::InvalidInput(format!(
            "Settlement budget cannot exceed {MAX_INCENTIVE_BUDGET_SATS} satoshis"
        )));
    }
    Ok(())
}

#[tauri::command]
pub async fn get_torrent_settings(
    state: tauri::State<'_, AppState>,
) -> Result<TorrentSettingsResult> {
    let guard = state.node.lock().await;
    let handle = guard
        .as_ref()
        .ok_or_else(|| TauriError::NodeError("Node not running".into()))?;
    let download_dir = handle
        .rpc_state
        .download_dir
        .read()
        .await
        .to_string_lossy()
        .to_string();
    let download_limit_bytes_per_sec = handle.rpc_state.torrent_limits.download_rate();
    let upload_limit_bytes_per_sec = handle.rpc_state.torrent_limits.upload_rate();
    let seed_ratio_target = *handle.rpc_state.seed_ratio_target.read().await;
    let seeder = handle.rpc_state.torrent_seeder.read().await.clone();
    let (seeding, seeded_torrents) = match seeder {
        Some(seeder) => (true, seeder.len().await),
        None => (false, 0),
    };
    let SettlementStatus {
        settlement_last_error,
        settlement_next_attempt_at,
        settlement_failed_debts,
        settlement_review_required,
        settlement_ledger_unavailable,
    } = settlement_status(&handle.rpc_state);
    let port_mapping = handle.rpc_state.torrent_port_mapping.read().await.clone();
    let port_mapping_enabled = state.use_torrent_port_mapping();
    Ok(TorrentSettingsResult {
        download_dir,
        download_limit_bytes_per_sec,
        upload_limit_bytes_per_sec,
        seed_ratio_target,
        incentive_budget_sats: state.incentive_budget_sats(),
        incentive_payment_cap_sats: state.incentive_payment_cap_sats(),
        seeding,
        seeded_torrents,
        vtr_min_holding_sats: handle.rpc_state.vtr_min_holding_sats,
        vtr_min_holding_age_secs: handle.rpc_state.vtr_min_holding_age_secs,
        torrent_encryption: vtorrent_torrent::mse::mode().as_str().to_string(),
        settlement_last_error,
        settlement_next_attempt_at,
        settlement_failed_debts,
        settlement_review_required,
        settlement_ledger_unavailable,
        port_mapping,
        port_mapping_enabled,
    })
}

#[allow(clippy::too_many_arguments)] // Tauri command; the UI passes named arguments.
#[tauri::command]
pub async fn set_torrent_settings(
    state: tauri::State<'_, AppState>,
    download_dir: String,
    download_limit_bytes_per_sec: u64,
    upload_limit_bytes_per_sec: u64,
    seed_ratio_target: f64,
    incentive_budget_sats: Option<u64>,
    incentive_payment_cap_sats: Option<u64>,
    torrent_encryption: Option<String>,
    port_mapping_enabled: Option<bool>,
) -> Result<TorrentSettingsResult> {
    let encryption = match torrent_encryption.as_deref() {
        Some(value) => Some(vtorrent_torrent::mse::MseMode::parse(value).ok_or_else(|| {
            TauriError::InvalidInput("Peer encryption must be one of: off, prefer, require".into())
        })?),
        None => None,
    };
    let incentive_budget_sats =
        incentive_budget_sats.unwrap_or_else(|| state.incentive_budget_sats());
    let incentive_payment_cap_sats =
        incentive_payment_cap_sats.unwrap_or_else(|| state.incentive_payment_cap_sats());
    validate_incentive_limits(incentive_budget_sats, incentive_payment_cap_sats)?;
    let download_dir = download_dir.trim();
    if download_dir.is_empty() {
        return Err(TauriError::InvalidInput(
            "Download directory is required".into(),
        ));
    }
    std::fs::create_dir_all(download_dir).map_err(|e| TauriError::Io(e.to_string()))?;
    let guard = state.node.lock().await;
    let handle = guard
        .as_ref()
        .ok_or_else(|| TauriError::NodeError("Node not running".into()))?;
    *handle.rpc_state.download_dir.write().await = std::path::PathBuf::from(download_dir);
    handle
        .rpc_state
        .torrent_limits
        .set_rates(download_limit_bytes_per_sec, upload_limit_bytes_per_sec);
    *handle.rpc_state.seed_ratio_target.write().await = seed_ratio_target.clamp(0.0, 100.0);
    state.set_incentive_limits(incentive_budget_sats, incentive_payment_cap_sats);
    if let Some(mode) = encryption {
        state.set_torrent_encryption(mode);
    }
    if let Some(enabled) = port_mapping_enabled {
        state.set_torrent_port_mapping_enabled(enabled);
    }
    if let Err(error) = vtorrent_rpc::handlers::torrent::save_torrent_state(&handle.rpc_state).await
    {
        tracing::warn!("Could not persist desktop torrent settings: {error}");
    }
    drop(guard);
    get_torrent_settings(state).await
}

async fn desktop_seed_candidates(
    rpc_state: &vtorrent_rpc::state::AppState,
) -> Vec<(
    String,
    vtorrent_torrent::metainfo::Metainfo,
    std::path::PathBuf,
)> {
    let download_dir = rpc_state.download_dir.read().await.clone();
    let sessions = rpc_state.torrent_sessions.read().await;
    let sources = rpc_state.torrent_sources.read().await;
    sessions
        .list_sessions()
        .iter()
        .filter(|session| session.can_seed())
        .map(|session| {
            let dir = sources
                .get(&session.id)
                .and_then(|source| source.download_dir.as_ref())
                .unwrap_or(&download_dir);
            (session.id.clone(), session.metainfo.clone(), dir.clone())
        })
        .collect()
}

pub(crate) async fn enable_desktop_seeder(
    state: &crate::state::AppState,
    rpc_state: &vtorrent_rpc::state::AppState,
) -> Result<()> {
    let mut seeder = rpc_state.torrent_seeder.write().await;
    if seeder.is_some() {
        return Ok(());
    }
    let listen: std::net::SocketAddr = "0.0.0.0:22630".parse().unwrap();
    let listener = vtorrent_torrent::seed::bind_seeder_auto(listen)
        .await
        .map_err(|error| TauriError::Torrent(error.to_string()))?;
    let registry = Arc::new(vtorrent_torrent::seed::SeederRegistry::with_port_mapping(
        Arc::clone(&rpc_state.torrent_port_mapping),
    ));
    for (id, metainfo, download_dir) in desktop_seed_candidates(rpc_state).await {
        let info_dict = rpc_state
            .torrent_state_path
            .as_ref()
            .and_then(|path| path.parent())
            .map(|dir| {
                dir.join("torrents")
                    .join(format!("{}.torrent", hex::encode(metainfo.info_hash)))
            })
            .and_then(|path| std::fs::read(path).ok())
            .and_then(|data| {
                vtorrent_torrent::metainfo::info_dict_bytes(&data).map(|bytes| bytes.to_vec())
            });
        registry
            .register_if_live(
                id,
                metainfo,
                download_dir,
                info_dict,
                &rpc_state.torrent_sessions,
            )
            .await;
    }
    let config = vtorrent_torrent::seed::SeederConfig {
        listen_addr: listen,
        advertised_port: None,
        max_connections: 32,
    };
    let worker = vtorrent_rpc::services::TorrentSeeder::start(
        rpc_state,
        listener,
        Arc::clone(&registry),
        config,
        state.use_torrent_port_mapping(),
    )
    .map_err(|error| TauriError::Torrent(error.to_string()))?;
    *state.desktop_seeder.lock().await = Some(worker);
    *seeder = Some(registry);
    drop(seeder);
    *rpc_state.torrent_seeding_requested.write().await = true;
    if let Err(error) = vtorrent_rpc::handlers::torrent::save_torrent_state(rpc_state).await {
        tracing::warn!("Could not persist desktop seeding intent: {error}");
    }
    Ok(())
}

pub(crate) async fn stop_desktop_seeder(
    state: &crate::state::AppState,
    rpc_state: &vtorrent_rpc::state::AppState,
) -> bool {
    let worker = state.desktop_seeder.lock().await.take();
    if let Some(worker) = worker {
        return worker.stop(rpc_state).await;
    }
    true
}

async fn disable_desktop_seeder(
    state: &crate::state::AppState,
    rpc_state: &vtorrent_rpc::state::AppState,
) {
    stop_desktop_seeder(state, rpc_state).await;
    *rpc_state.torrent_seeding_requested.write().await = false;
    if let Err(error) = vtorrent_rpc::handlers::torrent::save_torrent_state(rpc_state).await {
        tracing::warn!("Could not persist desktop seeding intent: {error}");
    }
}

#[tauri::command]
pub async fn set_torrent_seeding(
    state: tauri::State<'_, AppState>,
    enabled: bool,
) -> Result<TorrentSettingsResult> {
    let guard = state.node.lock().await;
    let handle = guard
        .as_ref()
        .ok_or_else(|| TauriError::NodeError("Node not running".into()))?;
    if enabled {
        enable_desktop_seeder(state.inner(), &handle.rpc_state).await?;
    } else {
        disable_desktop_seeder(state.inner(), &handle.rpc_state).await;
    }
    drop(guard);
    get_torrent_settings(state).await
}

#[derive(Debug, Serialize)]
pub struct AddTorrentResult {
    pub session_id: String,
    pub info_hash: String,
    pub name: String,
}

#[tauri::command]
pub async fn get_torrent_sessions(
    state: tauri::State<'_, AppState>,
) -> Result<Vec<vtorrent_rpc::models::TorrentSessionResponse>> {
    let rpc = state.command_rpc().await?;
    vtorrent_rpc::handlers::torrent::list_torrent_sessions_data(&rpc)
        .await
        .map_err(|error| TauriError::Torrent(error.to_string()))
}

async fn desktop_torrent_wallet(
    rpc: &vtorrent_rpc::state::AppState,
    requested: &str,
) -> Result<String> {
    if !rpc.is_wallet_unlocked().await {
        return Err(TauriError::InvalidInput(
            "wallet is locked or no wallet is imported; unlock the wallet before adding a torrent"
                .into(),
        ));
    }
    let requested = requested.trim();
    let hot = rpc.wallet_change_address.read().await.clone().ok_or_else(|| {
        TauriError::InvalidInput(if requested.is_empty() {
            "wallet is locked or no wallet is imported; unlock/import a wallet before adding a torrent".into()
        } else {
            "wallet is locked or no wallet is imported; unlock/import the wallet that owns wallet_address so receipts can be signed".into()
        })
    })?;
    if !requested.is_empty() && requested != hot {
        return Err(TauriError::InvalidInput(
            "wallet_address must match the unlocked hot wallet; unlock that wallet or omit wallet_address".into(),
        ));
    }
    vtorrent_core::address::validate_p2pkh(&hot)
        .map_err(|error| TauriError::InvalidInput(format!("invalid wallet_address: {error}")))?;
    if rpc.wallet_wif.read().await.is_none() {
        return Err(TauriError::InvalidInput(
            "wallet signing key is not loaded; unlock the wallet before adding a torrent".into(),
        ));
    }
    Ok(hot)
}

fn desktop_download_dir(dir: impl AsRef<std::path::Path>) -> Result<std::path::PathBuf> {
    let dir = dir.as_ref();
    if !dir.is_absolute() {
        return Err(TauriError::InvalidInput(
            "download_dir must be an absolute path".into(),
        ));
    }
    if let Ok(meta) = std::fs::symlink_metadata(dir) {
        if meta.file_type().is_symlink() {
            return Err(TauriError::InvalidInput(
                "download_dir must not be a symlink".into(),
            ));
        }
        if !meta.is_dir() {
            return Err(TauriError::InvalidInput(
                "download_dir is not a directory".into(),
            ));
        }
    }
    std::fs::create_dir_all(dir).map_err(|error| {
        TauriError::InvalidInput(format!("Cannot create download_dir: {error}"))
    })?;
    dir.canonicalize()
        .map_err(|error| TauriError::InvalidInput(format!("Cannot resolve download_dir: {error}")))
}

#[cfg(feature = "discovery-lab")]
#[tauri::command]
pub async fn torrent_discovery(
    state: tauri::State<'_, AppState>,
    request: vtorrent_rpc::discovery::Action,
) -> Result<vtorrent_rpc::discovery::Status> {
    let rpc = state.command_rpc().await?;
    desktop_torrent_discovery(&Arc::new(rpc.clone()), request).await
}

#[cfg(feature = "discovery-lab")]
pub async fn desktop_torrent_discovery(
    rpc: &Arc<vtorrent_rpc::state::AppState>,
    mut request: vtorrent_rpc::discovery::Action,
) -> Result<vtorrent_rpc::discovery::Status> {
    use vtorrent_rpc::discovery::Action;
    match &mut request {
        Action::Add {
            wallet_address,
            download_dir,
            ..
        } => {
            *wallet_address = desktop_torrent_wallet(rpc, wallet_address).await?;
            let dir = match download_dir
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                Some(dir) => desktop_download_dir(dir)?,
                None => {
                    let default = rpc.download_dir.read().await.clone();
                    desktop_download_dir(default)?
                }
            };
            *download_dir = Some(dir.into_os_string().into_string().map_err(|_| {
                TauriError::InvalidInput("download_dir must be valid UTF-8".into())
            })?);
        }
        Action::Retry { session_id, .. } | Action::Tracker { session_id, .. } => {
            let address = rpc
                .torrent_sessions
                .read()
                .await
                .get_session(session_id)
                .map_err(|error| TauriError::Torrent(error.to_string()))?
                .wallet_address
                .clone();
            let hot = desktop_torrent_wallet(rpc, &address).await?;
            if hot != address {
                return Err(TauriError::InvalidInput(
                    "Session must belong to the unlocked hot wallet".into(),
                ));
            }
        }
        Action::Status | Action::Settings { .. } | Action::Consent { .. } => {}
    }
    vtorrent_rpc::discovery::execute(rpc, request)
        .await
        .map_err(TauriError::Torrent)
}

#[tauri::command]
pub async fn add_torrent(
    state: tauri::State<'_, AppState>,
    source: String,
    source_type: String,
    wallet_address: String,
    download_dir: Option<String>,
) -> Result<AddTorrentResult> {
    use base64::{engine::general_purpose::STANDARD as B64, Engine};
    use vtorrent_torrent::metainfo::{MagnetLink, Metainfo};
    use vtorrent_torrent::session::TorrentSession;

    let mut torrent_bytes: Option<Vec<u8>> = None;
    let metainfo = if source_type == "magnet" {
        let magnet = MagnetLink::parse(&source).map_err(|e| TauriError::Torrent(e.to_string()))?;
        Metainfo::from_magnet_link(&magnet)
    } else {
        let bytes = B64
            .decode(&source)
            .map_err(|e| TauriError::Torrent(e.to_string()))?;
        torrent_bytes = Some(bytes.clone());
        Metainfo::from_bytes(&bytes).map_err(|e| TauriError::Torrent(e.to_string()))?
    };

    let info_hash = hex::encode(metainfo.info_hash);
    let info_hash_bytes = metainfo.info_hash;
    let name = metainfo.name.clone();

    let guard = state.node.lock().await;
    let handle = guard
        .as_ref()
        .ok_or_else(|| TauriError::NodeError("Node not running".into()))?;
    let wallet_address = desktop_torrent_wallet(&handle.rpc_state, &wallet_address).await?;
    vtorrent_rpc::handlers::wallet::require_vtr_holding(&handle.rpc_state, "Adding a torrent")
        .await
        .map_err(TauriError::InvalidInput)?;
    let session = TorrentSession::new(metainfo, wallet_address);
    let session_id = {
        let mut sessions = handle.rpc_state.torrent_sessions.write().await;
        let duplicate = sessions
            .list_sessions()
            .iter()
            .any(|existing| hex::encode(existing.metainfo.info_hash) == info_hash);
        if duplicate {
            return Err(TauriError::InvalidInput("Torrent is already added".into()));
        }
        sessions.add_session(session).ok_or_else(|| {
            TauriError::InvalidInput(format!(
                "Too many active torrent sessions (max {})",
                vtorrent_torrent::session::MAX_TORRENT_SESSIONS
            ))
        })?
    };

    let persisted_source = if source_type == "magnet" {
        source.clone()
    } else {
        torrent_bytes
            .as_deref()
            .and_then(|bytes| {
                vtorrent_rpc::handlers::torrent::write_torrent_sidecar(
                    &handle.rpc_state,
                    &info_hash_bytes,
                    bytes,
                )
            })
            .unwrap_or_default()
    };
    let download_dir = match download_dir
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        Some(dir) => desktop_download_dir(dir)?,
        None => handle.rpc_state.download_dir.read().await.clone(),
    };
    handle.rpc_state.torrent_sources.write().await.insert(
        session_id.clone(),
        vtorrent_rpc::state::TorrentSource {
            source_type: source_type.clone(),
            source: persisted_source,
            download_dir: Some(download_dir.clone()),
        },
    );
    if let Err(error) = vtorrent_rpc::handlers::torrent::save_torrent_state(&handle.rpc_state).await
    {
        tracing::warn!("Could not persist desktop torrent state: {error}");
    }

    let cancel = tokio_util::sync::CancellationToken::new();
    handle
        .rpc_state
        .torrent_cancels
        .write()
        .await
        .insert(session_id.clone(), cancel.clone());
    // Same completion/seeding path as the daemon.
    vtorrent_rpc::handlers::torrent::spawn_torrent_engine(
        handle.rpc_state.clone(),
        session_id.clone(),
        download_dir,
        cancel,
    )
    .await;

    Ok(AddTorrentResult {
        session_id,
        info_hash,
        name,
    })
}

fn ensure_torrent_removable(session: &TorrentSession) -> Result<()> {
    if session.has_outstanding_incentives() {
        return Err(TauriError::Torrent(
            "Session has unpaid or in-flight incentive payments; settle them before removal".into(),
        ));
    }
    Ok(())
}

#[tauri::command]
pub async fn pause_torrent(state: tauri::State<'_, AppState>, id: String) -> Result<()> {
    let guard = state.node.lock().await;
    let handle = guard
        .as_ref()
        .ok_or_else(|| TauriError::NodeError("Node not running".into()))?;
    vtorrent_rpc::handlers::torrent::pause_torrent_session(&handle.rpc_state, &id)
        .await
        .map_err(TauriError::Torrent)
}

#[tauri::command]
pub async fn resume_torrent(state: tauri::State<'_, AppState>, id: String) -> Result<()> {
    let guard = state.node.lock().await;
    let handle = guard
        .as_ref()
        .ok_or_else(|| TauriError::NodeError("Node not running".into()))?;
    vtorrent_rpc::handlers::torrent::resume_torrent_session(&handle.rpc_state, &id)
        .await
        .map_err(TauriError::Torrent)
}

#[tauri::command]
pub async fn recheck_torrent(state: tauri::State<'_, AppState>, id: String) -> Result<()> {
    let guard = state.node.lock().await;
    let handle = guard
        .as_ref()
        .ok_or_else(|| TauriError::NodeError("Node not running".into()))?;
    vtorrent_rpc::handlers::torrent::recheck_torrent_session(&handle.rpc_state, &id)
        .await
        .map_err(TauriError::Torrent)?;
    Ok(())
}

#[tauri::command]
pub async fn set_torrent_file_priorities(
    state: tauri::State<'_, AppState>,
    id: String,
    priorities: Vec<vtorrent_torrent::metainfo::FilePriority>,
) -> Result<()> {
    let guard = state.node.lock().await;
    let handle = guard
        .as_ref()
        .ok_or_else(|| TauriError::NodeError("Node not running".into()))?;
    vtorrent_rpc::handlers::torrent::set_torrent_file_priorities(&handle.rpc_state, &id, priorities)
        .await
        .map_err(TauriError::Torrent)
}

#[tauri::command]
pub async fn set_torrent_sequential(
    state: tauri::State<'_, AppState>,
    id: String,
    sequential: bool,
) -> Result<()> {
    let guard = state.node.lock().await;
    let handle = guard
        .as_ref()
        .ok_or_else(|| TauriError::NodeError("Node not running".into()))?;
    vtorrent_rpc::handlers::torrent::set_torrent_sequential(&handle.rpc_state, &id, sequential)
        .await
        .map_err(TauriError::Torrent)
}

#[tauri::command]
pub async fn move_torrent(
    state: tauri::State<'_, AppState>,
    id: String,
    download_dir: String,
) -> Result<()> {
    let guard = state.node.lock().await;
    let handle = guard
        .as_ref()
        .ok_or_else(|| TauriError::NodeError("Node not running".into()))?;
    vtorrent_rpc::handlers::torrent::move_torrent_session(&handle.rpc_state, &id, &download_dir)
        .await
        .map_err(TauriError::Torrent)?;
    Ok(())
}

#[tauri::command]
pub async fn set_torrent_limits(
    state: tauri::State<'_, AppState>,
    id: String,
    download_bytes_per_sec: u64,
    upload_bytes_per_sec: u64,
) -> Result<()> {
    let guard = state.node.lock().await;
    let handle = guard
        .as_ref()
        .ok_or_else(|| TauriError::NodeError("Node not running".into()))?;
    vtorrent_rpc::handlers::torrent::set_torrent_limits_inner(
        &handle.rpc_state,
        &id,
        download_bytes_per_sec,
        upload_bytes_per_sec,
    )
    .await
    .map_err(TauriError::Torrent)
}

#[tauri::command]
pub async fn retry_torrent_incentive_payment(
    state: tauri::State<'_, AppState>,
    torrent_id: String,
) -> Result<serde_json::Value> {
    let rpc_state = state.command_rpc().await?;
    vtorrent_rpc::incentive_failures::request_incentive_retry(&rpc_state, &torrent_id).await?;
    Ok(serde_json::json!({
        "success": true,
        "message": "payment retry requested",
    }))
}

#[tauri::command]
pub async fn remove_torrent(state: tauri::State<'_, AppState>, id: String) -> Result<()> {
    remove_torrent_inner(state, id, false).await
}

/// Explicit operator override for a session whose incentive debt is disputed
/// or cannot settle. Requires the wallet passphrase/TOTP and leaves the
/// recorded debt in the daemon ledger for separate settlement.
#[tauri::command]
pub async fn force_remove_torrent(
    state: tauri::State<'_, AppState>,
    id: String,
    passphrase: String,
    otp_code: Option<String>,
) -> Result<()> {
    let passphrase = zeroize::Zeroizing::new(passphrase);
    let otp_code = otp_code.map(zeroize::Zeroizing::new);
    crate::commands::wallet::authorize_wallet(
        state.inner(),
        &passphrase,
        otp_code.as_deref().map(|code| code.as_str()),
    )?;
    tracing::warn!(session = %id, "Force-removing desktop torrent with outstanding incentive state");
    remove_torrent_inner(state, id, true).await
}

async fn remove_torrent_inner(
    state: tauri::State<'_, AppState>,
    id: String,
    force: bool,
) -> Result<()> {
    let guard = state.node.lock().await;
    let handle = guard
        .as_ref()
        .ok_or_else(|| TauriError::NodeError("Node not running".into()))?;
    let removal_guard = handle
        .rpc_state
        .torrent_removal_guard
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone();
    // Snapshot the session without holding a lock across the guard's journal
    // and ledger I/O.
    let snapshot = {
        let sessions = handle.rpc_state.torrent_sessions.read().await;
        let session = sessions
            .get_session(&id)
            .map_err(|_| TauriError::Torrent(format!("Session {} not found", id)))?;
        if !force {
            ensure_torrent_removable(session)?;
        }
        session.clone()
    };
    if !force {
        if let Some(guard) = removal_guard {
            match tokio::task::spawn_blocking(move || guard(&snapshot)).await {
                Ok(Ok(())) => {}
                Ok(Err(reason)) => return Err(TauriError::Torrent(reason)),
                Err(error) => {
                    return Err(TauriError::Torrent(format!(
                        "torrent removal guard failed: {error}"
                    )))
                }
            }
        }
    }
    // Re-check after the guard: a receipt may have arrived while the guard was
    // reading. A forced removal deliberately skips this check.
    let info_hash = {
        let mut sessions = handle.rpc_state.torrent_sessions.write().await;
        let session = sessions
            .get_session(&id)
            .map_err(|_| TauriError::Torrent(format!("Session {} not found", id)))?;
        if !force {
            ensure_torrent_removable(session)?;
        }
        let info_hash = session.metainfo.info_hash;
        sessions
            .remove_session(&id)
            .ok_or_else(|| TauriError::Torrent(format!("Session {} not found", id)))?;
        info_hash
    };
    if let Some(cancel) = handle.rpc_state.torrent_cancels.write().await.remove(&id) {
        cancel.cancel();
    }
    // Stop serving immediately, exactly like the RPC path.
    if let Some(seeder) = handle.rpc_state.torrent_seeder.read().await.clone() {
        seeder.unregister_session(&info_hash, &id).await;
    }
    handle.rpc_state.torrent_sources.write().await.remove(&id);
    if let Err(error) = vtorrent_rpc::handlers::torrent::save_torrent_state(&handle.rpc_state).await
    {
        tracing::warn!("Could not persist desktop torrent removal: {error}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use vtorrent_torrent::incentive::{COIN, MIN_PAYMENT_SATS};
    use vtorrent_torrent::metainfo::{Metainfo, TorrentFile};

    #[cfg(feature = "discovery-lab")]
    #[tokio::test]
    async fn torrent_discovery_uses_live_node_and_checks_retry_wallet() {
        use tauri::Manager;
        use vtorrent_rpc::discovery::Action;
        let app = tauri::test::mock_builder()
            .invoke_handler(crate::guard_wallet_commands(tauri::generate_handler![
                crate::commands::torrent_discovery
            ]))
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .unwrap();
        app.manage(AppState::new());
        let state = app.state::<AppState>();
        assert!(torrent_discovery(state.clone(), Action::Status)
            .await
            .is_err());
        let rpc = vtorrent_rpc::state::AppState::new();
        let session_id = rpc
            .torrent_sessions
            .write()
            .await
            .add_session(TorrentSession::new(test_metainfo(), "other".into()))
            .unwrap();
        *state.node.lock().await = Some(crate::state::NodeHandle {
            rpc_state: rpc.clone(),
            network: rpc.network.clone(),
            start_time: std::time::Instant::now(),
            mempool_path: None,
            stop: tokio::sync::watch::channel(false).0,
            tasks: Default::default(),
        });
        let actual = torrent_discovery(state.clone(), Action::Status)
            .await
            .unwrap();
        assert!(!actual.available);
        assert_eq!(actual.sent, 0);
        let result = torrent_discovery(
            state.clone(),
            Action::Tracker {
                session_id: session_id.clone(),
                tracker: "http://127.0.0.1/announce".into(),
            },
        )
        .await;
        assert!(
            matches!(result, Err(TauriError::InvalidInput(message)) if message.contains("wallet is locked"))
        );
        let listing = vtorrent_rpc::discovery::Listing {
            network: rpc.network.clone(),
            block_hash: "ab".repeat(32),
            txid: "01".repeat(32),
            info_hash: hex::encode(test_metainfo().info_hash),
        };
        *rpc.wallet_unlock_expiry.write().await = Some(0);
        *rpc.wallet_change_address.write().await =
            Some("VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUT".into());
        let result = torrent_discovery(
            state.clone(),
            Action::Retry {
                listing: listing.clone(),
                session_id,
            },
        )
        .await;
        assert!(
            matches!(result, Err(TauriError::InvalidInput(message)) if message.contains("must match the unlocked hot wallet"))
        );
        *rpc.wallet_wif.write().await = Some(zeroize::Zeroizing::new("fixture".into()));
        let result = torrent_discovery(
            state,
            Action::Add {
                listing,
                wallet_address: String::new(),
                download_dir: Some("relative".into()),
            },
        )
        .await;
        assert!(
            matches!(result, Err(TauriError::InvalidInput(message)) if message.contains("absolute path"))
        );
        assert_eq!(rpc.torrent_sessions.read().await.list_sessions().len(), 1);
    }

    #[cfg(feature = "discovery-lab")]
    #[test]
    fn torrent_discovery_rejects_relative_and_non_directory_destinations() {
        assert!(desktop_download_dir("relative").is_err());
        let file = tempfile::NamedTempFile::new().unwrap();
        assert!(desktop_download_dir(file.path().to_str().unwrap()).is_err());
        #[cfg(unix)]
        {
            let dir = tempfile::tempdir().unwrap();
            let link = dir.path().join("link");
            std::os::unix::fs::symlink(dir.path(), &link).unwrap();
            assert!(desktop_download_dir(link.to_str().unwrap()).is_err());
        }
    }

    fn test_metainfo() -> Metainfo {
        Metainfo {
            info_hash: [0xCD; 20],
            name: "desktop-removal-guard.iso".into(),
            total_size: 1024 * 1024,
            piece_length: 262144,
            piece_count: 4,
            pieces: Vec::new(),
            announce: None,
            announce_list: Vec::new(),
            files: vec![TorrentFile {
                path: vec!["desktop-removal-guard.iso".into()],
                length: 1024 * 1024,
                md5sum: None,
            }],
            created_at: None,
            comment: None,
            single_file: false,
            is_private: false,
        }
    }

    #[test]
    fn a_payable_account_blocks_removal() {
        let mut session =
            TorrentSession::new(test_metainfo(), "VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUT".into());
        session.record_download("VH6w62jDRYpYHjR2eJjFzXRC4MQvvs93a6", 1);
        session
            .incentive_accounts
            .get_mut("VH6w62jDRYpYHjR2eJjFzXRC4MQvvs93a6")
            .unwrap()
            .unpaid_satoshis = MIN_PAYMENT_SATS;
        assert!(ensure_torrent_removable(&session).is_err());
    }

    #[tokio::test]
    async fn enabling_seeding_preserves_the_original_download_directory() {
        use vtorrent_torrent::session::SessionState;

        let rpc = vtorrent_rpc::state::AppState::new();
        let dir = tempfile::tempdir().unwrap();
        let original = dir.path().join("adopted");
        *rpc.download_dir.write().await = original.clone();
        for (hash, state) in [(1, SessionState::Seeding), (2, SessionState::Paused)] {
            let mut info = test_metainfo();
            info.info_hash = [hash; 20];
            info.pieces = vec![[0; 20]; info.piece_count as usize];
            let mut session = TorrentSession::new(info, String::new());
            session.bytes_downloaded = session.metainfo.total_size;
            session.selected_bytes_done = session.selected_bytes_total;
            session.state = state;
            let id = rpc
                .torrent_sessions
                .write()
                .await
                .add_session(session)
                .unwrap();
            rpc.torrent_sources.write().await.insert(
                id,
                vtorrent_rpc::state::TorrentSource {
                    source_type: "file".into(),
                    source: "fixture.torrent".into(),
                    download_dir: Some(original.clone()),
                },
            );
        }
        *rpc.download_dir.write().await = dir.path().join("new-default");
        let candidates = desktop_seed_candidates(&rpc).await;
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].1.info_hash, [1; 20]);
        assert_eq!(candidates[0].2, original);
    }

    #[test]
    fn dust_only_account_is_removable() {
        let mut session =
            TorrentSession::new(test_metainfo(), "VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUT".into());
        session.record_download("VH6w62jDRYpYHjR2eJjFzXRC4MQvvs93a6", 1);
        session
            .incentive_accounts
            .get_mut("VH6w62jDRYpYHjR2eJjFzXRC4MQvvs93a6")
            .unwrap()
            .unpaid_satoshis = MIN_PAYMENT_SATS - 1;
        assert!(ensure_torrent_removable(&session).is_ok());
    }

    #[tokio::test]
    async fn the_installed_guard_blocks_desktop_removal() {
        use tauri::Manager;

        let app = tauri::test::mock_builder()
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .unwrap();
        app.manage(AppState::new());
        let state = app.state::<AppState>();
        let rpc = vtorrent_rpc::state::AppState::new();
        let session =
            TorrentSession::new(test_metainfo(), "VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUT".into());
        let id = session.id.clone();
        rpc.torrent_sessions.write().await.add_session(session);
        let guard: vtorrent_rpc::state::TorrentRemovalGuard =
            std::sync::Arc::new(|_| Err("outstanding ledger debt".into()));
        *rpc.torrent_removal_guard.lock().unwrap() = Some(guard);
        *state.node.lock().await = Some(crate::state::NodeHandle {
            rpc_state: rpc.clone(),
            network: "vtorrent-mainnet".into(),
            start_time: std::time::Instant::now(),
            mempool_path: None,
            stop: tokio::sync::watch::channel(false).0,
            tasks: Default::default(),
        });

        let error = remove_torrent(state, id.clone())
            .await
            .expect_err("the ledger guard must block desktop removal");

        assert!(
            error.to_string().contains("outstanding ledger debt"),
            "{error}"
        );
        assert!(
            rpc.torrent_sessions.read().await.get_session(&id).is_ok(),
            "the session must survive a refused removal"
        );
    }

    #[tokio::test]
    async fn desktop_session_list_returns_the_full_rpc_shape() {
        use tauri::Manager;

        let app = tauri::test::mock_builder()
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .unwrap();
        app.manage(AppState::new());
        let state = app.state::<AppState>();
        let rpc = vtorrent_rpc::state::AppState::new();
        let mut session =
            TorrentSession::new(test_metainfo(), "VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUT".into());
        session.state = vtorrent_torrent::session::SessionState::Paused;
        session.peers = vec![vtorrent_torrent::tracker::TrackerPeer {
            ip: "8.8.8.8".into(),
            port: 6881,
            peer_id: Some([7u8; 20]),
        }];
        session.sequential = true;
        rpc.torrent_sessions.write().await.add_session(session);
        *state.node.lock().await = Some(crate::state::NodeHandle {
            rpc_state: rpc,
            network: "vtorrent-mainnet".into(),
            start_time: std::time::Instant::now(),
            mempool_path: None,
            stop: tokio::sync::watch::channel(false).0,
            tasks: Default::default(),
        });

        let sessions = get_torrent_sessions(state).await.unwrap();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].files.len(), 1);
        assert_eq!(sessions[0].files[0].path, "desktop-removal-guard.iso");
        assert_eq!(sessions[0].peers.len(), 1);
        assert_eq!(sessions[0].peers[0].ip, "8.8.8.8");
        assert!(sessions[0].sequential);
        assert!(sessions[0].trackers.is_empty());
        assert_eq!(sessions[0].vtr_failed_payment_peers, 0);
        assert_eq!(sessions[0].vtr_last_payment_error, None);
        assert_eq!(sessions[0].vtr_next_payment_retry_at, 0);
    }

    #[tokio::test]
    async fn unresolvable_tracker_preview_does_not_block_desktop_session_list_or_lock() {
        use tauri::Manager;
        use vtorrent_torrent::metainfo::Metainfo;
        use vtorrent_torrent::session::{SessionState, TorrentSession};

        let app = tauri::test::mock_builder()
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .unwrap();
        app.manage(AppState::new());
        let state = app.state::<AppState>();
        let rpc = vtorrent_rpc::state::AppState::new();
        let tracker = "http://unresolvable-preview.invalid/announce";
        let meta = Metainfo {
            info_hash: [0xAB; 20],
            name: "slow-preview.iso".into(),
            total_size: 4096,
            piece_length: 4096,
            piece_count: 1,
            pieces: vec![[0x22; 20]],
            announce: Some(tracker.into()),
            announce_list: Vec::new(),
            files: vec![TorrentFile {
                path: vec!["slow-preview.iso".into()],
                length: 4096,
                md5sum: None,
            }],
            created_at: None,
            comment: None,
            single_file: true,
            is_private: false,
        };
        let mut session = TorrentSession::new(meta.clone(), String::new());
        session.state = SessionState::Seeding;
        session.selected_bytes_done = 4096;
        session.bytes_downloaded = 4096;
        let id = rpc
            .torrent_sessions
            .write()
            .await
            .add_session(session)
            .unwrap();
        let registry = Arc::new(vtorrent_torrent::seed::SeederRegistry::new());
        *rpc.torrent_seeder.write().await = Some(registry.clone());
        registry
            .register(id, meta, std::path::PathBuf::new(), None)
            .await;
        let cache = rpc.catalog_tracker_cache.clone();
        *state.node.lock().await = Some(crate::state::NodeHandle {
            rpc_state: rpc,
            network: "vtorrent-regtest".into(),
            start_time: std::time::Instant::now(),
            mempool_path: None,
            stop: tokio::sync::watch::channel(false).0,
            tasks: Default::default(),
        });

        let started = std::time::Instant::now();
        let mut list = Box::pin(get_torrent_sessions(state.clone()));
        let mut completed = None;
        tokio::select! {
            biased;
            result = &mut list => completed = Some(result),
            _ = tokio::task::yield_now() => {}
        }
        let (sessions, locked) = if let Some(result) = completed {
            let locked = tokio::time::timeout(
                std::time::Duration::from_secs(2),
                crate::commands::wallet::lock_wallet(state.clone()),
            )
            .await
            .expect("desktop lock waited for tracker DNS")
            .unwrap();
            (result, locked)
        } else {
            let (result, locked) = tokio::time::timeout(std::time::Duration::from_secs(2), async {
                let lock = crate::commands::wallet::lock_wallet(state.clone());
                let (result, lock) = tokio::join!(list, lock);
                (result, lock)
            })
            .await
            .expect("session listing or desktop lock waited for tracker DNS");
            (result, locked.unwrap())
        };
        assert!(started.elapsed() < std::time::Duration::from_millis(1500));
        let sessions = sessions.unwrap();
        assert_eq!(sessions.len(), 1);
        let preview = sessions[0].catalog_preview.as_ref().unwrap();
        assert_eq!(preview.name, "slow-preview.iso");
        assert_eq!(preview.tracker, None);
        assert!(!locked.recovery_warning);
        assert!(state.node.lock().await.is_none());
        assert!(cache
            .lock()
            .await
            .get(tracker)
            .is_some_and(|(_, valid)| !*valid));
    }

    #[tokio::test]
    async fn settlement_status_reads_the_ledger_failure_and_retry() {
        use tauri::Manager;

        let app = tauri::test::mock_builder()
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .unwrap();
        app.manage(AppState::new());
        let state = app.state::<AppState>();
        let dir = tempfile::tempdir().unwrap();
        state.set_app_data_dir(dir.path().to_path_buf());
        let network = tempfile::tempdir().unwrap();
        let path = network.path().join("incentive-ledger.json");
        std::fs::write(
            &path,
            serde_json::json!({
                "next_id": 2,
                "emitted_total": 0,
                "debts": [{
                    "id": 1,
                    "key": "aa:Vtest:1",
                    "peer_address": "Vtest",
                    "unpaid_satoshis": 10_000,
                    "pending_txid": null,
                    "pending_satoshis": 0,
                    "payment_in_flight": false,
                    "last_error": "insufficient funds",
                    "last_attempt_at": 100,
                    "next_attempt": 200
                }]
            })
            .to_string(),
        )
        .unwrap();
        let mut rpc = vtorrent_rpc::state::AppState::new();
        rpc.incentive_ledger_path = Some(path.clone());
        *rpc.torrent_port_mapping.write().await = vtorrent_torrent::portmap::PortMappingStatus {
            enabled: true,
            mapped: true,
            internal_port: 22630,
            external_port: 22630,
            external_address: Some("203.0.113.5".into()),
            error: None,
        };
        *state.node.lock().await = Some(crate::state::NodeHandle {
            rpc_state: rpc,
            network: "vtorrent-mainnet".into(),
            start_time: std::time::Instant::now(),
            mempool_path: None,
            stop: tokio::sync::watch::channel(false).0,
            tasks: Default::default(),
        });

        let settings = get_torrent_settings(state.clone()).await.unwrap();
        assert_eq!(
            settings.settlement_last_error.as_deref(),
            Some("insufficient funds")
        );
        assert_eq!(settings.settlement_next_attempt_at, 200);
        assert_eq!(settings.settlement_failed_debts, 1);
        assert_eq!(
            settings.port_mapping.external_address.as_deref(),
            Some("203.0.113.5")
        );
        assert!(settings.port_mapping_enabled);
        std::fs::write(&path, b"invalid").unwrap();
        let unreadable =
            serde_json::to_value(get_torrent_settings(state.clone()).await.unwrap()).unwrap();
        assert_eq!(unreadable["settlementLedgerUnavailable"], true);
        let mut ledger = crate::incentive::ledger::IncentiveLedger::default();
        ledger.debts.push(crate::incentive::ledger::IncentiveDebt {
            review_required: true,
            next_attempt_at: 1,
            ..Default::default()
        });
        ledger.save(&path).unwrap();
        let held = serde_json::to_value(get_torrent_settings(state).await.unwrap()).unwrap();
        assert_eq!(held["settlementReviewRequired"], 1);
        assert_eq!(held["settlementNextAttemptAt"], 0);
    }

    #[tokio::test]
    async fn settlement_status_sanitizes_stored_ledger_error_on_read() {
        use tauri::Manager;

        let app = tauri::test::mock_builder()
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .unwrap();
        app.manage(AppState::new());
        let state = app.state::<AppState>();
        let dir = tempfile::tempdir().unwrap();
        state.set_app_data_dir(dir.path().to_path_buf());
        let stored_error = format!("  insufficient\n\tfunds\u{0001} {}", "x".repeat(400));
        std::fs::write(
            dir.path().join("incentive-ledger.json"),
            serde_json::json!({
                "next_id": 2,
                "emitted_total": 0,
                "debts": [{
                    "id": 1,
                    "key": "aa:Vtest:1",
                    "peer_address": "Vtest",
                    "unpaid_satoshis": 10_000,
                    "pending_txid": null,
                    "pending_satoshis": 0,
                    "payment_in_flight": false,
                    "last_error": stored_error,
                    "last_attempt_at": 100,
                    "next_attempt_at": 200
                }]
            })
            .to_string(),
        )
        .unwrap();
        let mut rpc = vtorrent_rpc::state::AppState::new();
        rpc.incentive_ledger_path = Some(dir.path().join("incentive-ledger.json"));
        *state.node.lock().await = Some(crate::state::NodeHandle {
            rpc_state: rpc,
            network: "vtorrent-mainnet".into(),
            start_time: std::time::Instant::now(),
            mempool_path: None,
            stop: tokio::sync::watch::channel(false).0,
            tasks: Default::default(),
        });

        let settings = get_torrent_settings(state).await.unwrap();
        let error = settings
            .settlement_last_error
            .as_deref()
            .expect("stored ledger error must still surface");
        assert!(error.starts_with("insufficient funds "), "got: {error:?}");
        assert!(error.len() <= vtorrent_torrent::incentive::MAX_PAYMENT_ERROR_BYTES);
        assert!(!error.chars().any(|ch| ch.is_control()));
        assert_eq!(settings.settlement_next_attempt_at, 200);
        assert_eq!(settings.settlement_failed_debts, 1);
    }

    #[test]
    fn settlement_status_keeps_a_null_ledger_error_as_none() {
        let mut state = vtorrent_rpc::state::AppState::new();
        let dir = tempfile::tempdir().unwrap();
        state.incentive_ledger_path = Some(dir.path().join("incentive-ledger.json"));
        std::fs::write(
            dir.path().join("incentive-ledger.json"),
            serde_json::json!({
                "next_id": 1,
                "emitted_total": 0,
                "debts": [{
                    "id": 0,
                    "key": "aa:Vtest:1",
                    "peer_address": "Vtest",
                    "unpaid_satoshis": 10_000,
                    "pending_txid": null,
                    "pending_satoshis": 0,
                    "payment_in_flight": false,
                    "last_error": null,
                    "last_attempt_at": 100,
                    "next_attempt_at": 200
                }]
            })
            .to_string(),
        )
        .unwrap();

        let status = settlement_status(&state);
        assert!(!status.settlement_ledger_unavailable);
        assert_eq!(status.settlement_last_error, None);
        assert_eq!(status.settlement_next_attempt_at, 0);
        assert_eq!(status.settlement_failed_debts, 0);
    }

    #[test]
    fn settlement_limits_default_to_the_daemon_values() {
        let state = AppState::new();
        assert_eq!(
            state.incentive_budget_sats(),
            crate::incentive::worker::DEFAULT_INCENTIVE_BUDGET_SATS
        );
        assert_eq!(
            state.incentive_payment_cap_sats(),
            crate::incentive::worker::DEFAULT_INCENTIVE_PAYMENT_CAP_SATS
        );
        assert_eq!(state.incentive_budget_sats(), 10 * COIN);
        assert_eq!(state.incentive_payment_cap_sats(), COIN);
    }

    #[test]
    fn settlement_limits_reject_a_cap_above_the_budget() {
        assert!(validate_incentive_limits(10 * COIN, COIN).is_ok());
        assert!(validate_incentive_limits(2 * COIN, 3 * COIN).is_err());
        assert!(validate_incentive_limits(COIN, COIN - 1).is_ok());
        assert!(validate_incentive_limits(COIN, MIN_PAYMENT_SATS - 1).is_err());
        assert!(validate_incentive_limits(MIN_PAYMENT_SATS - 1, 1).is_err());
        assert!(validate_incentive_limits(u64::MAX, COIN).is_err());
    }

    #[tokio::test]
    async fn settlement_limits_persist_across_settings_reads() {
        use tauri::Manager;

        let app = tauri::test::mock_builder()
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .unwrap();
        app.manage(AppState::new());
        let state = app.state::<AppState>();
        *state.node.lock().await = Some(crate::state::NodeHandle {
            rpc_state: vtorrent_rpc::state::AppState::new(),
            network: "vtorrent-mainnet".into(),
            start_time: std::time::Instant::now(),
            mempool_path: None,
            stop: tokio::sync::watch::channel(false).0,
            tasks: Default::default(),
        });
        let downloads = tempfile::tempdir().unwrap();

        let updated = set_torrent_settings(
            state.clone(),
            downloads.path().to_string_lossy().into_owned(),
            0,
            0,
            0.0,
            Some(25 * COIN),
            Some(2 * COIN),
            Some("require".into()),
            Some(false),
        )
        .await
        .unwrap();
        assert_eq!(updated.incentive_budget_sats, 25 * COIN);
        assert_eq!(updated.incentive_payment_cap_sats, 2 * COIN);
        assert_eq!(updated.torrent_encryption, "require");
        assert!(!updated.port_mapping_enabled);
        assert_eq!(state.torrent_port_mapping_enabled(), Some(false));
        assert_eq!(state.incentive_budget_sats(), 25 * COIN);
        assert_eq!(state.incentive_payment_cap_sats(), 2 * COIN);
        assert_eq!(
            state.torrent_encryption(),
            Some(vtorrent_torrent::mse::MseMode::Require)
        );
        assert_eq!(
            vtorrent_torrent::mse::mode(),
            vtorrent_torrent::mse::MseMode::Require
        );

        let reread = get_torrent_settings(state.clone()).await.unwrap();
        assert_eq!(reread.incentive_budget_sats, 25 * COIN);
        assert_eq!(reread.incentive_payment_cap_sats, 2 * COIN);
        assert_eq!(reread.torrent_encryption, "require");
        assert!(!reread.port_mapping_enabled);

        let error = set_torrent_settings(
            state.clone(),
            downloads.path().to_string_lossy().into_owned(),
            0,
            0,
            0.0,
            Some(2 * COIN),
            Some(3 * COIN),
            None,
            None,
        )
        .await
        .expect_err("a cap above the budget must be rejected");
        assert!(error.to_string().contains("at least"), "{error}");
        assert_eq!(
            state.incentive_budget_sats(),
            25 * COIN,
            "a rejected update must not change the persisted budget"
        );
        assert_eq!(
            vtorrent_torrent::mse::mode(),
            vtorrent_torrent::mse::MseMode::Require,
            "a rejected update must not change the encryption mode"
        );

        let error = set_torrent_settings(
            state.clone(),
            downloads.path().to_string_lossy().into_owned(),
            0,
            0,
            0.0,
            Some(25 * COIN),
            Some(2 * COIN),
            Some("bogus".into()),
            None,
        )
        .await
        .expect_err("an unknown encryption mode must be rejected");
        assert!(
            error.to_string().contains("off, prefer, require"),
            "{error}"
        );
        vtorrent_torrent::mse::set_mode(vtorrent_torrent::mse::MseMode::Off);
    }

    #[tokio::test]
    async fn torrent_settings_report_the_holding_policy_enforced_on_add() {
        use tauri::Manager;

        let app = tauri::test::mock_builder()
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .unwrap();
        app.manage(AppState::new());
        let state = app.state::<AppState>();
        let dir = tempfile::tempdir().unwrap();
        state.set_app_data_dir(dir.path().to_path_buf());
        let wallet = vtorrent_wallet::wallet::Wallet::create("test-passphrase").unwrap();
        let address = wallet.default_address().unwrap().to_string();
        let wif = wallet.get_default_wif().unwrap().to_string();
        let wallet_path = dir.path().join("wallet.json");
        wallet.save(&wallet_path).unwrap();
        *state.wallet.lock().unwrap() = Some(wallet);
        *state.wallet_path.lock().unwrap() = Some(wallet_path);

        let mut rpc = vtorrent_rpc::state::AppState::new();
        rpc.vtr_min_holding_sats = 2_500_000_000;
        rpc.vtr_min_holding_age_secs = 900;
        *rpc.wallet_change_address.write().await = Some(address.clone());
        *rpc.wallet_wif.write().await = Some(zeroize::Zeroizing::new(wif));
        *rpc.wallet_unlock_expiry.write().await = Some(0);
        *state.node.lock().await = Some(crate::state::NodeHandle {
            rpc_state: rpc.clone(),
            network: "vtorrent-mainnet".into(),
            start_time: std::time::Instant::now(),
            mempool_path: None,
            stop: tokio::sync::watch::channel(false).0,
            tasks: Default::default(),
        });

        let settings = get_torrent_settings(state.clone()).await.unwrap();
        let response = serde_json::to_value(settings).unwrap();
        assert_eq!(response["vtrMinHoldingSats"], 2_500_000_000_u64);
        assert_eq!(response["vtrMinHoldingAgeSecs"], 900);

        let source = format!(
            "magnet:?xt=urn:btih:{}&dn=holding-gate.bin",
            "ab".repeat(20)
        );
        let error = add_torrent(state.clone(), source, "magnet".into(), address, None)
            .await
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("requires holding at least 25.00 VTR"),
            "{error}"
        );
        assert!(rpc.torrent_sessions.read().await.list_sessions().is_empty());
    }

    #[tokio::test]
    async fn tauri_retry_command_delegates_and_maps_errors() {
        use tauri::Manager;

        let app = tauri::test::mock_builder()
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .unwrap();
        app.manage(AppState::new());
        let state = app.state::<AppState>();

        let offline = retry_torrent_incentive_payment(state.clone(), "missing".into())
            .await
            .expect_err("a stopped node must report not running");
        match offline {
            crate::error::TauriError::NodeError(message) => {
                assert_eq!(message, "Node not running")
            }
            other => panic!("unexpected offline error: {other}"),
        }

        let rpc = vtorrent_rpc::state::AppState::new();
        let session =
            TorrentSession::new(test_metainfo(), "VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUT".into());
        let info_hash = session.metainfo.info_hash;
        let id = rpc
            .torrent_sessions
            .write()
            .await
            .add_session(session)
            .unwrap();
        *state.node.lock().await = Some(crate::state::NodeHandle {
            rpc_state: rpc.clone(),
            network: "vtorrent-mainnet".into(),
            start_time: std::time::Instant::now(),
            mempool_path: None,
            stop: tokio::sync::watch::channel(false).0,
            tasks: Default::default(),
        });

        let unknown = retry_torrent_incentive_payment(state.clone(), "missing".into())
            .await
            .expect_err("an unknown session must map to NotFound");
        match unknown {
            crate::error::TauriError::NotFound(message) => {
                assert_eq!(message, "torrent session not found")
            }
            other => panic!("unexpected unknown-session error: {other}"),
        }

        let response = retry_torrent_incentive_payment(state.clone(), id.clone())
            .await
            .expect("retry command must succeed for a live session");
        assert_eq!(response["success"], true);
        assert_eq!(response["message"], "payment retry requested");
        assert_eq!(
            rpc.incentive_retry_requests.lock().unwrap().as_slice(),
            &[info_hash]
        );

        retry_torrent_incentive_payment(state.clone(), id)
            .await
            .expect("a duplicate retry request is idempotent");
        assert_eq!(
            rpc.incentive_retry_requests.lock().unwrap().as_slice(),
            &[info_hash]
        );
    }
}
