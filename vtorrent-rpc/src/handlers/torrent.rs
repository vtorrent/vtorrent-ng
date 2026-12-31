use axum::{
    extract::{Path, State},
    Json,
};
use serde_json::{json, Value};
use std::sync::Arc;

use crate::error::{RpcError, RpcResult};
use crate::models::*;
use crate::state::{AppState, TorrentSource};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use tokio_util::sync::CancellationToken;
use vtorrent_torrent::metainfo::FilePriority;
use vtorrent_torrent::session::{SessionState, TorrentSession};

#[cfg(feature = "discovery-lab")]
mod discovery_queue;
#[cfg(all(test, feature = "discovery-lab"))]
mod discovery_queue_tests;
#[cfg(feature = "discovery-lab")]
pub use discovery_queue::{discovery_action, discovery_sessions, DiscoverySessions};

pub async fn list_torrent_sessions(
    State(state): State<Arc<AppState>>,
) -> RpcResult<Json<Vec<TorrentSessionResponse>>> {
    Ok(Json(list_torrent_sessions_data(&state).await?))
}

/// The session list without the HTTP wrapper. The Tauri bridge uses this so
/// the desktop and the RPC API cannot drift into different shapes.
pub async fn list_torrent_sessions_data(
    state: &AppState,
) -> RpcResult<Vec<TorrentSessionResponse>> {
    let ledger_failures =
        crate::incentive_failures::load_ledger_failures(state.incentive_ledger_path.as_deref());
    let sessions: Vec<TorrentSession> = {
        let guard = state.torrent_sessions.read().await;
        guard.list_sessions().into_iter().cloned().collect()
    };
    let mut previews: Vec<Option<CatalogPreview>> = std::iter::repeat_with(|| None)
        .take(sessions.len())
        .collect();
    {
        let mut tasks = tokio::task::JoinSet::new();
        for (index, session) in sessions.iter().cloned().enumerate() {
            let state = state.clone();
            tasks.spawn(async move {
                (
                    index,
                    super::torrent_catalog::catalog_preview(&state, &session).await,
                )
            });
        }
        while let Some(joined) = tasks.join_next().await {
            if let Ok((index, preview)) = joined {
                previews[index] = preview;
            }
        }
    }
    let retries_available = state.incentive_retries_available();
    let result: Vec<TorrentSessionResponse> = sessions
        .iter()
        .zip(previews)
        .map(|(s, catalog_preview)| {
            let summary = s.incentive_summary();
            let failure = crate::incentive_failures::merge_session_payment_failure(
                &summary,
                ledger_failures.get(&s.metainfo.info_hash),
            );
            let files = s
                .metainfo
                .files
                .iter()
                .enumerate()
                .map(|(index, file)| TorrentFileResponse {
                    index: index as u32,
                    path: file.path.join("/"),
                    length: file.length,
                    priority: s
                        .file_priorities
                        .get(index)
                        .copied()
                        .unwrap_or(FilePriority::Normal),
                })
                .collect();
            let peers = s
                .peers
                .iter()
                .map(|peer| TorrentPeerResponse {
                    ip: peer.ip.clone(),
                    port: peer.port,
                    peer_id: peer.peer_id.map(hex::encode),
                })
                .collect();
            TorrentSessionResponse {
                id: s.id.clone(),
                name: s.metainfo.name.clone(),
                info_hash: hex::encode(s.metainfo.info_hash),
                state: s.state.to_string(),
                progress: s.progress(),
                size_bytes: if s.selected_bytes_total > 0 {
                    s.selected_bytes_total
                } else {
                    s.metainfo.total_size
                },
                downloaded_bytes: if s.selected_bytes_total > 0 {
                    s.selected_bytes_done
                } else {
                    s.bytes_downloaded
                },
                uploaded_bytes: s.bytes_uploaded,
                download_speed: s.download_speed,
                upload_speed: s.upload_speed,
                peer_count: s.peers.len(),
                error: s.error.clone(),
                files,
                selected_bytes_total: s.selected_bytes_total,
                selected_bytes_done: s.selected_bytes_done,
                eta_secs: s.eta_secs(),
                peers,
                trackers: s.metainfo.all_trackers(),
                catalog_preview,
                download_limit_bytes_per_sec: s.download_limit_bytes_per_sec,
                upload_limit_bytes_per_sec: s.upload_limit_bytes_per_sec,
                sequential: s.sequential,
                vtr_earned_satoshis: summary.total_earned_satoshis,
                vtr_paid_satoshis: summary.total_paid_satoshis,
                vtr_pending_earned_satoshis: summary.pending_earned_satoshis,
                vtr_pending_owed_satoshis: summary.pending_owed_satoshis,
                vtr_settled_earned_satoshis: summary.total_earned_satoshis,
                vtr_settled_paid_satoshis: summary.total_paid_satoshis,
                vtr_failed_payment_peers: failure.failed_peers,
                vtr_last_payment_error: failure.last_error,
                vtr_next_payment_retry_at: if retries_available {
                    failure.next_retry_at
                } else {
                    0
                },
            }
        })
        .collect();

    Ok(result)
}

pub async fn retry_torrent_payment(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> RpcResult<Json<Value>> {
    crate::incentive_failures::request_incentive_retry(&state, &id).await?;
    Ok(Json(json!({
        "success": true,
        "message": "payment retry requested",
    })))
}

pub async fn get_torrent_settings(
    State(state): State<Arc<AppState>>,
) -> RpcResult<Json<TorrentSettingsResponse>> {
    let seeder = state.torrent_seeder.read().await.clone();
    let (seeding, seeded_torrents) = match seeder {
        Some(seeder) => (true, seeder.len().await),
        None => (false, 0),
    };
    Ok(Json(TorrentSettingsResponse {
        incentive_policy: state.incentive_policy,
        settlement: crate::incentive_failures::settlement_status(&state),
        download_dir: state
            .download_dir
            .read()
            .await
            .to_string_lossy()
            .to_string(),
        download_limit_bytes_per_sec: state.torrent_limits.download_rate(),
        upload_limit_bytes_per_sec: state.torrent_limits.upload_rate(),
        seed_ratio_target: *state.seed_ratio_target.read().await,
        seeding,
        seeded_torrents,
        vtr_min_holding_sats: state.vtr_min_holding_sats,
        vtr_min_holding_age_secs: state.vtr_min_holding_age_secs,
        torrent_encryption: vtorrent_torrent::mse::mode().as_str().to_string(),
        port_mapping: state.torrent_port_mapping.read().await.clone(),
    }))
}

pub async fn set_torrent_settings(
    State(state): State<Arc<AppState>>,
    Json(req): Json<TorrentSettingsRequest>,
) -> RpcResult<Json<TorrentSettingsResponse>> {
    let encryption = match req.torrent_encryption.as_deref() {
        Some(value) => Some(vtorrent_torrent::mse::MseMode::parse(value).ok_or_else(|| {
            RpcError::BadRequest("torrent_encryption must be off, prefer, or require".into())
        })?),
        None => None,
    };
    let download_dir = req.download_dir.trim();
    if download_dir.is_empty() {
        return Err(RpcError::BadRequest(
            "Download directory is required".into(),
        ));
    }
    std::fs::create_dir_all(download_dir)
        .map_err(|e| RpcError::Internal(format!("Could not create download directory: {e}")))?;
    *state.download_dir.write().await = std::path::PathBuf::from(download_dir);
    state.torrent_limits.set_rates(
        req.download_limit_bytes_per_sec,
        req.upload_limit_bytes_per_sec,
    );
    {
        let limits_by_session: Vec<(String, u64, u64)> = state
            .torrent_sessions
            .read()
            .await
            .list_sessions()
            .iter()
            .map(|session| {
                (
                    session.id.clone(),
                    session.download_limit_bytes_per_sec,
                    session.upload_limit_bytes_per_sec,
                )
            })
            .collect();
        let limiters = state.torrent_session_limiters.lock().await;
        for (id, download_override, upload_override) in limits_by_session {
            if let Some(limiter) = limiters.get(&id) {
                limiter.set_rates(
                    if download_override > 0 {
                        download_override
                    } else {
                        req.download_limit_bytes_per_sec
                    },
                    if upload_override > 0 {
                        upload_override
                    } else {
                        req.upload_limit_bytes_per_sec
                    },
                );
            }
        }
    }
    *state.seed_ratio_target.write().await = req.seed_ratio_target.clamp(0.0, 100.0);
    if let Some(mode) = encryption {
        // The RPC setting is process-wide and lasts until restart. The desktop
        // persists its own copy; the daemon's CLI flag remains the startup
        // default.
        vtorrent_torrent::mse::set_mode(mode);
    }
    if let Err(error) = save_torrent_state(&state).await {
        tracing::warn!("Could not persist torrent settings: {error}");
    }
    get_torrent_settings(State(state)).await
}

/// Resolve the wallet address a torrent session will be paid at.
///
/// Receipts are signed with the unlocked hot wallet, so accepting an address
/// the hot key does not own would produce unpayable receipts. When the wallet
/// is locked there is no key to check against, so a caller-supplied address is
/// refused rather than trusted.
fn resolve_torrent_wallet_address(
    requested: &str,
    hot: Option<&str>,
    owned: &[String],
) -> Result<String, String> {
    let requested = requested.trim();
    if requested.is_empty() {
        return hot.map(str::to_owned).ok_or_else(|| {
            "wallet is locked or no wallet is imported; unlock/import a wallet before adding a torrent"
                .to_string()
        });
    }
    if owned.iter().any(|address| address == requested) || hot == Some(requested) {
        return Ok(requested.to_owned());
    }
    if hot.is_some() {
        Err(
            "wallet_address must belong to the unlocked wallet; unlock that wallet or omit wallet_address"
                .to_string(),
        )
    } else {
        Err(
            "wallet is locked or no wallet is imported; unlock/import the wallet that owns wallet_address so receipts can be signed"
                .to_string(),
        )
    }
}

/// Persisted torrent settings and session sources.
#[derive(Debug, Serialize, Deserialize, Default)]
struct TorrentStateFile {
    #[serde(default)]
    download_dir: Option<String>,
    #[serde(default)]
    download_limit_bytes_per_sec: u64,
    #[serde(default)]
    upload_limit_bytes_per_sec: u64,
    #[serde(default)]
    seed_ratio_target: f64,
    #[serde(default)]
    seeding: bool,
    #[serde(default)]
    sessions: Vec<PersistedTorrentSession>,
}

#[derive(Debug, Serialize, Deserialize)]
struct PersistedTorrentSession {
    #[cfg(feature = "discovery-lab")]
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    discover_origin: bool,
    source_type: String,
    source: String,
    wallet_address: String,
    #[serde(default)]
    download_dir: String,
    #[serde(default)]
    paused: bool,
    #[serde(default)]
    created_at: u64,
    #[serde(default)]
    file_priorities: Vec<FilePriority>,
    #[serde(default)]
    waiting: bool,
    #[serde(default)]
    download_limit_bytes_per_sec: u64,
    #[serde(default)]
    upload_limit_bytes_per_sec: u64,
    #[serde(default)]
    sequential: bool,
}

/// Write the original `.torrent` bytes beside the state file and return the
/// sidecar path. Magnets are stored inline as their URI.
pub fn write_torrent_sidecar(
    state: &AppState,
    info_hash: &[u8; 20],
    bytes: &[u8],
) -> Option<String> {
    let path = state.torrent_state_path.as_ref()?;
    let dir = path.parent()?.join("torrents");
    std::fs::create_dir_all(&dir).ok()?;
    let file = dir.join(format!("{}.torrent", hex::encode(info_hash)));
    let tmp = file.with_extension("torrent.tmp");
    std::fs::write(&tmp, bytes).ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600)).ok()?;
    }
    std::fs::rename(&tmp, &file).ok()?;
    Some(file.to_string_lossy().into_owned())
}

/// Persist the live session list, sources, and torrent settings. Best effort:
/// the caller logs a warning on failure without failing the torrent operation.
pub async fn save_torrent_state(state: &AppState) -> std::io::Result<()> {
    #[cfg(feature = "discovery-lab")]
    let _save = state.discovery_sessions.save.lock().await;
    #[cfg(feature = "discovery-lab")]
    discovery_queue::prune_removed(state).await;
    let Some(path) = state.torrent_state_path.as_ref() else {
        return Ok(());
    };
    let download_dir = state
        .download_dir
        .read()
        .await
        .to_string_lossy()
        .to_string();
    let download_limit = state.torrent_limits.download_rate();
    let upload_limit = state.torrent_limits.upload_rate();
    let seed_ratio = *state.seed_ratio_target.read().await;
    let seeding = *state.torrent_seeding_requested.read().await;

    let mut sessions = Vec::new();
    {
        let live = state.torrent_sessions.read().await;
        let sources = state.torrent_sources.read().await;
        for session in live.list_sessions() {
            let Some(source) = sources.get(&session.id) else {
                continue;
            };
            #[cfg(feature = "discovery-lab")]
            let discover_origin =
                state.discovery_sessions.contains(&session.id) && !session.can_seed();
            #[cfg(not(feature = "discovery-lab"))]
            let discover_origin = false;
            sessions.push(PersistedTorrentSession {
                #[cfg(feature = "discovery-lab")]
                discover_origin,
                source_type: source.source_type.clone(),
                source: source.source.clone(),
                wallet_address: session.wallet_address.clone(),
                download_dir: source
                    .download_dir
                    .as_ref()
                    .map(|dir| dir.to_string_lossy().to_string())
                    .unwrap_or_default(),
                paused: discover_origin
                    || matches!(
                        session.state,
                        SessionState::Paused | SessionState::Stopped | SessionState::Error
                    ),
                created_at: session.created_at,
                file_priorities: session.file_priorities.clone(),
                waiting: !discover_origin && session.state == SessionState::Waiting,
                download_limit_bytes_per_sec: session.download_limit_bytes_per_sec,
                upload_limit_bytes_per_sec: session.upload_limit_bytes_per_sec,
                sequential: session.sequential,
            });
        }
    }

    let body = TorrentStateFile {
        download_dir: Some(download_dir),
        download_limit_bytes_per_sec: download_limit,
        upload_limit_bytes_per_sec: upload_limit,
        seed_ratio_target: seed_ratio,
        seeding,
        sessions,
    };
    let bytes = serde_json::to_vec_pretty(&body)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
    }
    std::fs::rename(&tmp, path)
}

/// Rebuild the persisted sessions after a node start. Sessions added while the
/// wallet was locked stay `Paused` and are resumed by `resume_torrents_after_unlock`.
pub async fn load_torrent_state(state: &AppState) -> std::io::Result<()> {
    use vtorrent_torrent::metainfo::{MagnetLink, Metainfo};
    use vtorrent_torrent::session::TorrentSession;

    let Some(path) = state.torrent_state_path.as_ref() else {
        return Ok(());
    };
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    let file: TorrentStateFile = serde_json::from_slice(&bytes)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;

    if let Some(dir) = file.download_dir.as_deref() {
        if !dir.trim().is_empty() {
            *state.download_dir.write().await = std::path::PathBuf::from(dir);
        }
    }
    state.torrent_limits.set_rates(
        file.download_limit_bytes_per_sec,
        file.upload_limit_bytes_per_sec,
    );
    *state.seed_ratio_target.write().await = file.seed_ratio_target.clamp(0.0, 100.0);
    *state.torrent_seeding_requested.write().await = file.seeding;

    let unlocked = state.is_wallet_unlocked().await;
    for entry in file.sessions {
        let metainfo = if entry.source_type == "magnet" {
            MagnetLink::parse(&entry.source)
                .ok()
                .map(|magnet| Metainfo::from_magnet_link(&magnet))
        } else {
            std::fs::read(&entry.source)
                .ok()
                .and_then(|bytes| Metainfo::from_bytes(&bytes).ok())
        };
        let Some(metainfo) = metainfo else {
            tracing::warn!(source = %entry.source, "Could not restore persisted torrent source");
            continue;
        };
        let info_hash = metainfo.info_hash;
        let duplicate = state
            .torrent_sessions
            .read()
            .await
            .list_sessions()
            .iter()
            .any(|session| session.metainfo.info_hash == info_hash);
        if duplicate {
            continue;
        }

        let global_dir = state.download_dir.read().await.clone();
        let download_dir = if entry.download_dir.trim().is_empty() {
            global_dir
        } else {
            std::path::PathBuf::from(&entry.download_dir)
        };
        if let Err(error) = std::fs::create_dir_all(&download_dir) {
            tracing::warn!(
                path = %download_dir.display(),
                "Could not create the restored torrent download directory: {error}"
            );
            continue;
        }
        #[cfg(feature = "discovery-lab")]
        let discover_origin = entry.discover_origin;
        #[cfg(not(feature = "discovery-lab"))]
        let discover_origin = false;
        let wait_for_unlock = !unlocked && !entry.paused && !discover_origin;
        let mut session = TorrentSession::new(metainfo.clone(), entry.wallet_address);
        session.download_limit_bytes_per_sec = entry.download_limit_bytes_per_sec;
        session.upload_limit_bytes_per_sec = entry.upload_limit_bytes_per_sec;
        session.sequential = entry.sequential;
        if !session.metainfo.files.is_empty() {
            let priorities = if entry.file_priorities.len() == session.metainfo.files.len() {
                entry.file_priorities
            } else {
                vec![FilePriority::Normal; session.metainfo.files.len()]
            };
            session.file_priorities = priorities;
            let (selected_total, selected_done) =
                selection_progress(&session.metainfo, &session.file_priorities, &download_dir);
            session.selected_bytes_total = selected_total;
            session.selected_bytes_done = selected_done;
            if discover_origin {
                session.bytes_downloaded =
                    verified_bytes_from_resume(&session.metainfo, &download_dir);
            }
        }
        if entry.created_at > 0 {
            session.created_at = entry.created_at;
        }
        if discover_origin || entry.paused || wait_for_unlock {
            session.state = SessionState::Paused;
        } else if entry.waiting {
            session.state = SessionState::Waiting;
        }
        let session_id = {
            let mut sessions = state.torrent_sessions.write().await;
            match sessions.add_session(session) {
                Some(id) => id,
                None => {
                    tracing::warn!(
                        info_hash = %hex::encode(info_hash),
                        "Could not restore persisted torrent session: limit reached"
                    );
                    continue;
                }
            }
        };
        state.torrent_sources.write().await.insert(
            session_id.clone(),
            TorrentSource {
                source_type: entry.source_type,
                source: entry.source,
                download_dir: Some(download_dir.clone()),
            },
        );
        #[cfg(feature = "discovery-lab")]
        if discover_origin {
            state.discovery_sessions.restore(&session_id);
            continue;
        }
        if wait_for_unlock {
            state
                .torrent_resume_on_unlock
                .write()
                .await
                .insert(session_id.clone());
        } else if entry.waiting {
            state
                .torrent_queue
                .lock()
                .await
                .push_back(session_id.clone());
        } else if !entry.paused {
            start_or_queue_torrent(state, &session_id, download_dir).await;
        }
        tracing::info!(
            session = %session_id,
            info_hash = %hex::encode(info_hash),
            paused = entry.paused || wait_for_unlock,
            "Restored torrent session"
        );
    }
    pump_torrent_queue(state).await;
    Ok(())
}

/// Resume persisted sessions that waited for the wallet to unlock.
pub async fn resume_torrents_after_unlock(state: &AppState) {
    let ids: Vec<String> = state
        .torrent_resume_on_unlock
        .write()
        .await
        .drain()
        .collect();
    for id in ids {
        if let Err(error) = resume_torrent_session(state, &id).await {
            tracing::warn!(session = %id, "Could not resume persisted torrent: {error}");
        }
    }
}

/// Recheck the holding policy while an engine is running. The first check is
/// one interval after the engine starts, so a normal short download can finish
/// without an extra chain lock.
const HOLDING_RECHECK_INTERVAL: std::time::Duration = std::time::Duration::from_secs(60);

async fn holding_watch(state: &AppState) -> String {
    loop {
        tokio::time::sleep(HOLDING_RECHECK_INTERVAL).await;
        if let Err(error) =
            crate::handlers::wallet::require_vtr_holding(state, "Downloading a torrent").await
        {
            return error;
        }
    }
}

fn is_active_download(state: SessionState) -> bool {
    matches!(
        state,
        SessionState::Queued | SessionState::Connecting | SessionState::Downloading
    )
}

async fn active_download_count(state: &AppState, exclude: Option<&str>) -> usize {
    let sessions = state.torrent_sessions.read().await;
    sessions
        .list_sessions()
        .iter()
        .filter(|session| Some(session.id.as_str()) != exclude && is_active_download(session.state))
        .count()
}

fn download_slot_limit(state: &AppState) -> usize {
    if state.max_active_downloads == 0 {
        usize::MAX
    } else {
        state.max_active_downloads
    }
}

/// Start an engine if a slot is free; otherwise mark the session `Waiting` and
/// append it to the FIFO queue.
pub async fn start_or_queue_torrent(state: &AppState, id: &str, download_dir: PathBuf) {
    if active_download_count(state, Some(id)).await >= download_slot_limit(state) {
        {
            let mut sessions = state.torrent_sessions.write().await;
            if let Ok(session) = sessions.get_session_mut(id) {
                session.state = SessionState::Waiting;
                session.error = None;
            }
        }
        let mut queue = state.torrent_queue.lock().await;
        if !queue.iter().any(|queued| queued == id) {
            queue.push_back(id.to_string());
        }
        drop(queue);
        if let Err(error) = save_torrent_state(state).await {
            tracing::warn!("Could not persist waiting torrent state: {error}");
        }
        return;
    }
    {
        let mut sessions = state.torrent_sessions.write().await;
        if let Ok(session) = sessions.get_session_mut(id) {
            session.state = SessionState::Queued;
            session.error = None;
        }
    }
    let cancel = CancellationToken::new();
    state
        .torrent_cancels
        .write()
        .await
        .insert(id.to_string(), cancel.clone());
    spawn_torrent_engine(state.clone(), id.to_string(), download_dir, cancel).await;
}

/// Start waiting sessions until the download slots are full or the queue is
/// empty. Stale ids are dropped.
pub async fn pump_torrent_queue(state: &AppState) {
    #[cfg(feature = "discovery-lab")]
    let _dispatch = state.discovery_sessions.dispatch.lock().await;
    #[cfg(feature = "discovery-lab")]
    discovery_queue::expire_waiting(state).await;
    loop {
        if active_download_count(state, None).await >= download_slot_limit(state) {
            return;
        }
        let next = {
            let mut queue = state.torrent_queue.lock().await;
            loop {
                let Some(id) = queue.pop_front() else {
                    return;
                };
                let waiting = {
                    let sessions = state.torrent_sessions.read().await;
                    sessions
                        .get_session(&id)
                        .ok()
                        .is_some_and(|session| session.state == SessionState::Waiting)
                };
                if waiting {
                    break Some(id);
                }
            }
        };
        let Some(id) = next else {
            return;
        };
        let download_dir = session_download_dir(state, &id).await;
        {
            let mut sessions = state.torrent_sessions.write().await;
            let Ok(session) = sessions.get_session_mut(&id) else {
                continue;
            };
            if session.state != SessionState::Waiting {
                continue;
            }
            #[cfg(feature = "discovery-lab")]
            if state.discovery_sessions.paused(&id) {
                session.state = SessionState::Paused;
                session.error = Some("Discovery authorization expired".into());
                continue;
            }
            session.state = SessionState::Queued;
            session.error = None;
        }
        let cancel = CancellationToken::new();
        state
            .torrent_cancels
            .write()
            .await
            .insert(id.clone(), cancel.clone());
        spawn_torrent_engine(state.clone(), id, download_dir, cancel).await;
    }
}

/// Fill open download slots every couple of seconds. The daemon and desktop
/// spawn this once after building the RPC state; tests call
/// `pump_torrent_queue` directly.
pub async fn run_torrent_queue_supervisor(state: AppState) {
    let mut ticker = tokio::time::interval(std::time::Duration::from_secs(2));
    loop {
        ticker.tick().await;
        pump_torrent_queue(&state).await;
    }
}

async fn tracker_port(state: &AppState) -> u16 {
    let mapping = state.torrent_port_mapping.read().await;
    mapping.announce_port(
        state
            .torrent_announce_port
            .load(std::sync::atomic::Ordering::Relaxed),
    )
}

#[cfg(test)]
tokio::task_local! {
    pub(crate) static INTRODUCTION: std::cell::RefCell<Option<vtorrent_torrent::lab::Attempt>>;
}

/// Spawn the download/seed engine for a session and register it with the
/// inbound seeder when it completes. Shared by the daemon RPC and the desktop
/// Tauri commands so pause/resume/add all use the same completion path.
pub async fn spawn_torrent_engine(
    state: AppState,
    session_id: String,
    download_dir: PathBuf,
    cancel: CancellationToken,
) {
    #[cfg(feature = "discovery-lab")]
    let Ok(discovery_run) = state.discovery_sessions.begin(&session_id) else {
        return;
    };
    let sessions = Arc::clone(&state.torrent_sessions);
    // If inbound seeding is enabled, publish this torrent as soon as the
    // engine completes. The engine flips the session to `Seeding` and returns,
    // so registration has to happen outside it. Read the seeder after the
    // engine finishes so toggling seeding on mid-download still registers.
    let seeder_slot = Arc::clone(&state.torrent_seeder);
    let seeder_session_id = session_id.clone();
    let seeder_download_dir = download_dir.clone();
    let (session_download_limit, session_upload_limit) = {
        let guard = state.torrent_sessions.read().await;
        guard
            .get_session(&session_id)
            .map(|session| {
                (
                    session.download_limit_bytes_per_sec,
                    session.upload_limit_bytes_per_sec,
                )
            })
            .unwrap_or((0, 0))
    };
    let limits = Arc::new(vtorrent_torrent::limits::TorrentRateLimiter::new(
        if session_download_limit > 0 {
            session_download_limit
        } else {
            state.torrent_limits.download_rate()
        },
        if session_upload_limit > 0 {
            session_upload_limit
        } else {
            state.torrent_limits.upload_rate()
        },
    ));
    state
        .torrent_session_limiters
        .lock()
        .await
        .insert(session_id.clone(), Arc::clone(&limits));
    let seed_ratio_target = Arc::clone(&state.seed_ratio_target);
    let session_wallet_address = {
        let guard = state.torrent_sessions.read().await;
        guard
            .get_session(&session_id)
            .ok()
            .map(|session| session.wallet_address.clone())
    };
    let local_wif = match session_wallet_address.as_deref().map(str::trim) {
        Some(address) if !address.is_empty() => {
            crate::handlers::wallet::wallet_wif_for_address(&state, address).await
        }
        _ => state.wallet_wif.read().await.clone(),
    };
    let metadata_path = {
        let info_hash = {
            let guard = state.torrent_sessions.read().await;
            guard
                .get_session(&session_id)
                .ok()
                .map(|session| session.metainfo.info_hash)
        };
        match (state.torrent_state_path.as_ref(), info_hash) {
            (Some(state_path), Some(hash)) => state_path.parent().map(|dir| {
                dir.join("torrents")
                    .join(format!("{}.torrent", hex::encode(hash)))
            }),
            _ => None,
        }
    };
    let state_for_metadata = state.clone();
    let sid = session_id.clone();
    let engine_sessions = Arc::clone(&sessions);
    #[cfg(test)]
    let mut introduction = INTRODUCTION.try_with(|slot| slot.take()).ok().flatten();
    state.torrent_tasks.spawn(async move {
        #[cfg(feature = "discovery-lab")]
        let mut discovery_error = None;
        if cancel.is_cancelled() || state_for_metadata.torrent_tasks.is_closed() {
            return;
        }
        // Adoption is best effort and runs in the engine task so adding a
        // torrent returns without hashing a large existing download.
        let adopt_metainfo = {
            let guard = engine_sessions.read().await;
            guard
                .get_session(&sid)
                .ok()
                .map(|session| session.metainfo.clone())
        };
        let mut verified_pieces = 0;
        if let Some(metainfo) = adopt_metainfo.filter(|info| !info.name.is_empty()) {
            match vtorrent_torrent::engine_disk::adopt_for_download(&metainfo, &download_dir, &cancel).await {
                Ok(0) => {}
                Ok(verified) => {
                    verified_pieces = verified;
                    tracing::info!(info_hash = %hex::encode(metainfo.info_hash), verified, "Adopted existing torrent pieces");
                }
                Err(_) if cancel.is_cancelled() => return,
                Err(error) => tracing::debug!(info_hash = %hex::encode(metainfo.info_hash), "Existing torrent data was not adopted: {error}"),
            }
        }

        // A torrent added immediately after node start can race the engine's
        // tracker/listener setup, and a tracker can briefly return no peers.
        // Retry any incomplete session with backoff, resetting the budget when
        // it makes progress, so a late seeder is still discovered.
        let mut attempt = 0;
        let mut last_bytes = 0u64;
        loop {
            if cancel.is_cancelled() {
                break;
            }
            if state_for_metadata.vtr_min_holding_sats > 0 {
                if let Err(error) = crate::handlers::wallet::require_vtr_holding(
                    &state_for_metadata,
                    "Downloading a torrent",
                )
                .await
                {
                    #[cfg(feature = "discovery-lab")]
                    if discovery_run.is_some() {
                        discovery_error = Some("VTR holding unavailable".into());
                        break;
                    }
                    let progress = if attempt == 0 {
                        let (info, priorities) = {
                            let guard = engine_sessions.read().await;
                            let Ok(session) = guard.get_session(&sid) else { return };
                            (session.metainfo.clone(), session.file_priorities.clone())
                        };
                        Some(verified_progress(&info, &priorities, &download_dir, verified_pieces))
                    } else {
                        None
                    };
                    let mut guard = engine_sessions.write().await;
                    if let Ok(session) = guard.get_session_mut(&sid) {
                        if cancel.is_cancelled() || session.state == SessionState::Paused {
                            return;
                        }
                        if let Some((bytes, total, done)) = progress {
                            session.bytes_downloaded = bytes;
                            session.selected_bytes_total = total;
                            session.selected_bytes_done = done;
                        }
                        if attempt == 0 && verified_pieces > 0 && verified_pieces == session.metainfo.piece_count {
                            session.state = SessionState::Seeding;
                            session.error = None;
                        } else {
                            session.state = SessionState::Paused;
                            session.error = Some(error);
                        }
                        session.download_speed = 0;
                        session.upload_speed = 0;
                    }
                    break;
                }
            }
            #[cfg(feature = "discovery-lab")]
            let peer = if discovery_run.is_some() {
                if local_wif.is_none() {
                    discovery_error = Some("Wallet locked".into());
                    break;
                }
                match discovery_queue::lookup(&state_for_metadata, &sid, &cancel).await {
                    Ok(peer) => Some(peer),
                    Err(error) => {
                        discovery_error = Some(error);
                        break;
                    }
                }
            } else {
                None
            };
            let run = async {
                let port = tracker_port(&state_for_metadata).await;
                #[cfg(feature = "discovery-lab")]
                if let Some(peer) = peer {
                    return vtorrent_torrent::engine::run_engine_with_discovery(
                        sid.clone(), engine_sessions.clone(), download_dir.clone(), port,
                        Arc::clone(&limits), Arc::clone(&seed_ratio_target), cancel.clone(),
                        local_wif.clone(), metadata_path.clone(), peer,
                    ).await;
                }
                vtorrent_torrent::engine::run_engine(
                    sid.clone(), engine_sessions.clone(), download_dir.clone(), port,
                    Arc::clone(&limits), Arc::clone(&seed_ratio_target), cancel.clone(),
                    local_wif.clone(), metadata_path.clone(),
                ).await
            };
            #[cfg(test)]
            let run = vtorrent_torrent::lab::scope(
                introduction.take().map(|mut attempt| {
                    attempt.cancel = cancel.clone();
                    attempt
                }),
                run,
            );
            if state_for_metadata.vtr_min_holding_sats > 0 {
                tokio::select! {
                    _ = run => {}
                    error = holding_watch(&state_for_metadata) => {
                        #[cfg(feature = "discovery-lab")]
                        if discovery_run.is_some() {
                            discovery_error = Some("VTR holding unavailable".into());
                        }
                        let complete = {
                            let guard = engine_sessions.read().await;
                            guard
                                .get_session(&sid)
                                .ok()
                                .is_some_and(|session| session.is_complete())
                        };
                        cancel.cancel();
                        let mut guard = engine_sessions.write().await;
                        if let Ok(session) = guard.get_session_mut(&sid) {
                            if complete {
                                session.state = SessionState::Seeding;
                                session.error = None;
                            } else {
                                session.state = SessionState::Paused;
                                session.error = Some(error);
                            }
                            session.download_speed = 0;
                            session.upload_speed = 0;
                        }
                        break;
                    }
                }
            } else {
                run.await;
            }
            // A magnet that fetched BEP-9 metadata now has a raw `.torrent`
            // sidecar; switch the persisted source to it so a restart does not
            // re-fetch the metadata.
            if let Some(path) = metadata_path.as_ref() {
                #[cfg(feature = "discovery-lab")]
                let accepted = discovery_run.is_none() || discovery_queue::accepted_sidecar(&state_for_metadata, &sid, path).await;
                #[cfg(not(feature = "discovery-lab"))]
                let accepted = true;
                if accepted && path.exists() {
                    let switched = {
                        let mut sources = state_for_metadata.torrent_sources.write().await;
                        match sources.get_mut(&sid) {
                            Some(source) if source.source_type == "magnet" => {
                                source.source_type = "file".into();
                                source.source = path.to_string_lossy().into_owned();
                                true
                            }
                            _ => false,
                        }
                    };
                    if switched {
                        if let Err(error) = save_torrent_state(&state_for_metadata).await {
                            tracing::warn!(
                                "Could not persist the fetched torrent metadata source: {error}"
                            );
                        }
                    }
                }
            }
            #[cfg(feature = "discovery-lab")]
            if discovery_run.is_some() {
                break;
            }
            let (state_now, total) = {
                let guard = engine_sessions.read().await;
                match guard.get_session(&sid) {
                    Ok(session) => (
                        Some((session.state, session.bytes_downloaded)),
                        session.metainfo.total_size,
                    ),
                    Err(_) => (None, 0),
                }
            };
            let bytes = state_now.map(|(_, bytes)| bytes).unwrap_or(0);
            let progressed = bytes > last_bytes;
            if progressed {
                last_bytes = bytes;
                attempt = 0;
            }
            match engine_step(cancel.is_cancelled(), state_now, total, progressed, attempt) {
                EngineStep::Done => break,
                EngineStep::Retry(base) => {
                    attempt += 1;
                    // `Queued` rather than `Stopped`: the pause control refuses
                    // a Stopped session, and a retrying torrent is still live.
                    {
                        let mut guard = engine_sessions.write().await;
                        if let Ok(session) = guard.get_session_mut(&sid) {
                            if session.state == SessionState::Stopped {
                                session.state = SessionState::Queued;
                            }
                        }
                    }
                    let delay = engine_retry_delay_with_jitter(base, &sid, attempt);
                    tracing::warn!(
                        session = %sid,
                        attempt,
                        bytes,
                        total,
                        delay_secs = delay,
                        "Torrent engine returned without completing; retrying with backoff"
                    );
                    tokio::select! {
                        _ = cancel.cancelled() => break,
                        _ = tokio::time::sleep(std::time::Duration::from_secs(delay)) => {}
                    }
                }
                EngineStep::Fail => {
                    let progress = if total > 0 {
                        format!("at {bytes} of {total} bytes")
                    } else {
                        "before metadata was available".to_string()
                    };
                    let mut guard = engine_sessions.write().await;
                    if let Ok(session) = guard.get_session_mut(&sid) {
                        session.state = SessionState::Error;
                        session.error = Some(format!(
                            "torrent stopped {progress} after {attempt} retries; re-add it when a peer is available"
                        ));
                    }
                    break;
                }
            }
        }
        #[cfg(feature = "discovery-lab")]
        if discovery_run.is_some() {
            discovery_queue::finish(&state_for_metadata, &sid, discovery_error).await;
        }
        let final_state = {
            let guard = engine_sessions.read().await;
            guard.get_session(&sid).ok().map(|session| session.state)
        };
        tracing::info!(
            session = %sid,
            state = ?final_state,
            "Torrent engine task finished"
        );
        let seeder = seeder_slot.read().await.clone();
        if let Some(seeder) = seeder {
            // Read the metainfo *after* the engine: a magnet link starts with
            // an empty stub and is only filled in once BEP-9 metadata arrives.
            // Never re-register a paused session based on stale resume bits.
            let completed = {
                let guard = engine_sessions.read().await;
                guard
                    .get_session(&seeder_session_id)
                    .ok()
                    .filter(|session| session.can_seed())
                    .map(|session| session.metainfo.clone())
            };
            if let Some(metainfo) = completed {
                let info_hash = metainfo.info_hash;
                let info_dict = metadata_path
                    .as_ref()
                    .and_then(|path| std::fs::read(path).ok())
                    .and_then(|data| {
                        vtorrent_torrent::metainfo::info_dict_bytes(&data)
                            .map(|bytes| bytes.to_vec())
                    });
                let registered = seeder
                    .register_if_live(
                        seeder_session_id.clone(),
                        metainfo,
                        seeder_download_dir,
                        info_dict,
                        &engine_sessions,
                    )
                    .await;
                if registered {
                    tracing::info!(
                        info_hash = %hex::encode(info_hash),
                        "Torrent complete; now serving it to inbound peers"
                    );
                }
            }
        }
    });
}

/// What the engine supervisor should do after one engine run.
#[derive(Debug, PartialEq)]
enum EngineStep {
    Done,
    Retry(u64),
    Fail,
}

/// Engine retries before a stalled session becomes a terminal error. The delay
/// grows to a minute, so a seeder that starts late is still discovered.
const MAX_ENGINE_ATTEMPTS: u32 = 10;

fn engine_retry_delay(attempt: u32) -> u64 {
    match attempt {
        0 | 1 => 2,
        2 => 5,
        3 => 10,
        4 => 20,
        5 => 30,
        _ => 60,
    }
}

/// Spread retries by up to ±20% so several stalled torrents do not announce in
/// lockstep. Deterministic for a (session, attempt) pair.
fn engine_retry_delay_with_jitter(base: u64, session_id: &str, attempt: u32) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    session_id.hash(&mut hasher);
    attempt.hash(&mut hasher);
    let span = base / 5;
    if span == 0 {
        return base;
    }
    base - span + hasher.finish() % (2 * span + 1)
}

fn engine_step(
    cancelled: bool,
    session: Option<(SessionState, u64)>,
    total: u64,
    progressed: bool,
    attempt: u32,
) -> EngineStep {
    let Some((state, bytes)) = session else {
        return EngineStep::Done;
    };
    if cancelled {
        return EngineStep::Done;
    }
    if state == SessionState::Seeding || (total > 0 && bytes >= total) {
        return EngineStep::Done;
    }
    if !matches!(state, SessionState::Queued | SessionState::Stopped) {
        return EngineStep::Done;
    }
    if progressed || attempt < MAX_ENGINE_ATTEMPTS {
        return EngineStep::Retry(engine_retry_delay(if progressed { 1 } else { attempt }));
    }
    EngineStep::Fail
}

/// Pause a live torrent session. Cancelling the engine preserves the resume
/// bitfield; the engine's final state update must not overwrite `Paused`.
pub async fn pause_torrent_session(state: &AppState, id: &str) -> Result<(), String> {
    #[cfg(feature = "discovery-lab")]
    let dispatch = state.discovery_sessions.dispatch.lock().await;
    let info_hash = {
        let mut sessions = state.torrent_sessions.write().await;
        let session = sessions
            .get_session_mut(id)
            .map_err(|_| format!("Session {id} not found"))?;
        match session.state {
            SessionState::Paused => return Ok(()),
            SessionState::Error | SessionState::Stopped => {
                return Err("Torrent is not running".into())
            }
            _ => {}
        }
        session.state = SessionState::Paused;
        session.error = None;
        session.metainfo.info_hash
    };
    #[cfg(feature = "discovery-lab")]
    discovery_queue::stop(state, id).await;
    if let Some(seeder) = state.torrent_seeder.read().await.clone() {
        seeder.unregister_session(&info_hash, id).await;
    }
    if let Some(cancel) = state.torrent_cancels.write().await.remove(id) {
        cancel.cancel();
    }
    state
        .torrent_queue
        .lock()
        .await
        .retain(|queued| queued.as_str() != id);
    state.torrent_session_limiters.lock().await.remove(id);
    if let Err(error) = save_torrent_state(state).await {
        tracing::warn!("Could not persist paused torrent state: {error}");
    }
    #[cfg(feature = "discovery-lab")]
    drop(dispatch);
    pump_torrent_queue(state).await;
    Ok(())
}

/// Resume a paused session from its persisted resume bitfield.
pub async fn resume_torrent_session(state: &AppState, id: &str) -> Result<(), String> {
    #[cfg(feature = "discovery-lab")]
    if state.discovery_sessions.contains(id) {
        return Err("Use Try again or choose a tracker for this Discover download".into());
    }
    let complete = {
        let sessions = state.torrent_sessions.read().await;
        let session = sessions
            .get_session(id)
            .map_err(|_| format!("Session {id} not found"))?;
        session.is_complete()
    };
    if !complete {
        crate::handlers::wallet::require_vtr_holding(state, "Resuming a torrent").await?;
    }
    let download_dir = match state
        .torrent_sources
        .read()
        .await
        .get(id)
        .and_then(|source| source.download_dir.clone())
    {
        Some(dir) => dir,
        None => state.download_dir.read().await.clone(),
    };
    {
        let sessions = state.torrent_sessions.read().await;
        let session = sessions
            .get_session(id)
            .map_err(|_| format!("Session {id} not found"))?;
        if session.state != SessionState::Paused {
            return Err("Torrent is not paused".into());
        }
    }
    start_or_queue_torrent(state, id, download_dir).await;
    if let Err(error) = save_torrent_state(state).await {
        tracing::warn!("Could not persist resumed torrent state: {error}");
    }
    Ok(())
}

#[derive(Debug, Serialize)]
pub struct RecheckTorrentResponse {
    pub verified_pieces: u32,
    pub total_pieces: u32,
    pub verified_bytes: u64,
}

fn verified_bytes_from_resume(
    metainfo: &vtorrent_torrent::metainfo::Metainfo,
    download_dir: &std::path::Path,
) -> u64 {
    let path = vtorrent_torrent::engine_disk::resume_file_path(download_dir, &metainfo.info_hash);
    let Ok(bytes) = std::fs::read(path) else {
        return 0;
    };
    let mut tracker = vtorrent_torrent::scheduler::PieceTracker::new(metainfo.piece_count);
    tracker.load_have_bitfield(&bytes);
    (0..metainfo.piece_count)
        .filter(|&index| tracker.has_piece(index))
        .map(|index| vtorrent_torrent::engine_disk::piece_length(metainfo, index))
        .sum()
}

fn selection_progress(
    metainfo: &vtorrent_torrent::metainfo::Metainfo,
    priorities: &[FilePriority],
    download_dir: &std::path::Path,
) -> (u64, u64) {
    let path = vtorrent_torrent::engine_disk::resume_file_path(download_dir, &metainfo.info_hash);
    let mut tracker = vtorrent_torrent::scheduler::PieceTracker::new(metainfo.piece_count);
    if let Ok(bytes) = std::fs::read(path) {
        tracker.load_have_bitfield(&bytes);
    }
    match vtorrent_torrent::scheduler::PieceSelection::new(
        &metainfo.files,
        metainfo.piece_length,
        metainfo.piece_count,
        priorities,
    ) {
        Some(selection) => (
            selection.selected_total(),
            selection.selected_bytes_done(&tracker),
        ),
        None => (0, 0),
    }
}

fn verified_progress(
    metainfo: &vtorrent_torrent::metainfo::Metainfo,
    priorities: &[FilePriority],
    download_dir: &std::path::Path,
    verified_pieces: u32,
) -> (u64, u64, u64) {
    let (total, done) = selection_progress(metainfo, priorities, download_dir);
    // A scan with no matches leaves any old bitfield in place. A complete
    // scan may skip rewriting it if the data already has an ownership marker.
    if verified_pieces == 0 {
        (0, total, 0)
    } else if verified_pieces == metainfo.piece_count {
        (metainfo.total_size, total, total)
    } else {
        (
            verified_bytes_from_resume(metainfo, download_dir),
            total,
            done,
        )
    }
}

async fn session_download_dir(state: &AppState, id: &str) -> PathBuf {
    let source_dir = {
        let sources = state.torrent_sources.read().await;
        sources
            .get(id)
            .and_then(|source| source.download_dir.clone())
    };
    match source_dir {
        Some(dir) => dir,
        None => state.download_dir.read().await.clone(),
    }
}

/// Re-hash a stopped session's data and rebuild its resume bitfield. The scan
/// must not race an engine write, so the caller pauses the torrent first.
pub async fn recheck_torrent_session(
    state: &AppState,
    id: &str,
) -> Result<RecheckTorrentResponse, String> {
    let (metainfo, session_state, file_priorities) = {
        let sessions = state.torrent_sessions.read().await;
        let session = sessions
            .get_session(id)
            .map_err(|_| format!("Session {id} not found"))?;
        (
            session.metainfo.clone(),
            session.state,
            session.file_priorities.clone(),
        )
    };
    if !matches!(
        session_state,
        SessionState::Paused | SessionState::Stopped | SessionState::Error
    ) {
        return Err("Pause the torrent before rechecking".into());
    }
    if metainfo.pieces.is_empty() || metainfo.piece_count == 0 {
        return Err("Metadata is not available yet; resume once to fetch it, then pause".into());
    }
    let priorities = if file_priorities.len() == metainfo.files.len() {
        file_priorities
    } else {
        vec![FilePriority::Normal; metainfo.files.len()]
    };
    if let Some(seeder) = state.torrent_seeder.read().await.clone() {
        seeder.unregister_session(&metainfo.info_hash, id).await;
    }
    if let Some(cancel) = state.torrent_cancels.write().await.remove(id) {
        cancel.cancel();
    }

    let download_dir = session_download_dir(state, id).await;
    let verified_pieces =
        vtorrent_torrent::engine_disk::adopt_partial_torrent(&metainfo, &download_dir)
            .await
            .map_err(|error| format!("Could not recheck {}: {error}", metainfo.name))?;
    let (verified_bytes, selected_total, selected_done) =
        verified_progress(&metainfo, &priorities, &download_dir, verified_pieces);

    {
        let mut sessions = state.torrent_sessions.write().await;
        let session = sessions
            .get_session_mut(id)
            .map_err(|_| format!("Session {id} not found"))?;
        if !matches!(
            session.state,
            SessionState::Paused | SessionState::Stopped | SessionState::Error
        ) {
            return Err("Torrent started during the recheck; pause it and retry".into());
        }
        session.state = SessionState::Paused;
        session.bytes_downloaded = verified_bytes;
        session.file_priorities = priorities;
        session.selected_bytes_total = selected_total;
        session.selected_bytes_done = selected_done;
        session.download_speed = 0;
        session.upload_speed = 0;
        session.error = None;
    }
    if let Err(error) = save_torrent_state(state).await {
        tracing::warn!("Could not persist rechecked torrent state: {error}");
    }
    Ok(RecheckTorrentResponse {
        verified_pieces,
        total_pieces: metainfo.piece_count,
        verified_bytes,
    })
}

#[derive(Debug, Deserialize)]
pub struct SetTorrentFilesRequest {
    pub priorities: Vec<FilePriority>,
}

pub async fn set_torrent_files(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(req): Json<SetTorrentFilesRequest>,
) -> RpcResult<Json<Value>> {
    set_torrent_file_priorities(&state, &id, req.priorities)
        .await
        .map_err(RpcError::BadRequest)?;
    Ok(Json(json!({ "success": true })))
}

/// Change a paused session's file selection. The session is left paused so the
/// next resume builds a scheduler from the new priorities.
pub async fn set_torrent_file_priorities(
    state: &AppState,
    id: &str,
    priorities: Vec<FilePriority>,
) -> Result<(), String> {
    let (metainfo, session_state) = {
        let sessions = state.torrent_sessions.read().await;
        let session = sessions
            .get_session(id)
            .map_err(|_| format!("Session {id} not found"))?;
        (session.metainfo.clone(), session.state)
    };
    if !matches!(
        session_state,
        SessionState::Paused | SessionState::Stopped | SessionState::Error
    ) {
        return Err("Pause the torrent before changing files".into());
    }
    if metainfo.files.is_empty() {
        return Err("Metadata is not available yet; resume once to fetch it, then pause".into());
    }
    if priorities.len() != metainfo.files.len() {
        return Err(format!(
            "Expected {} file priorities, received {}",
            metainfo.files.len(),
            priorities.len()
        ));
    }
    if !priorities.iter().any(|priority| priority.is_selected()) {
        return Err("Select at least one file".into());
    }
    if let Some(seeder) = state.torrent_seeder.read().await.clone() {
        seeder.unregister_session(&metainfo.info_hash, id).await;
    }
    if let Some(cancel) = state.torrent_cancels.write().await.remove(id) {
        cancel.cancel();
    }
    let download_dir = session_download_dir(state, id).await;
    let (selected_total, selected_done) = selection_progress(&metainfo, &priorities, &download_dir);
    if selected_total == 0 {
        return Err("The selected files are empty".into());
    }
    {
        let mut sessions = state.torrent_sessions.write().await;
        let session = sessions
            .get_session_mut(id)
            .map_err(|_| format!("Session {id} not found"))?;
        if !matches!(
            session.state,
            SessionState::Paused | SessionState::Stopped | SessionState::Error
        ) {
            return Err("Torrent started while files changed; pause it and retry".into());
        }
        session.state = SessionState::Paused;
        session.error = None;
        session.file_priorities = priorities;
        session.selected_bytes_total = selected_total;
        session.selected_bytes_done = selected_done;
    }
    if let Err(error) = save_torrent_state(state).await {
        tracing::warn!("Could not persist torrent file priorities: {error}");
    }
    Ok(())
}

#[derive(Debug, Deserialize)]
pub struct SetTorrentSequentialRequest {
    pub sequential: bool,
}

pub async fn set_torrent_sequential_route(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(req): Json<SetTorrentSequentialRequest>,
) -> RpcResult<Json<Value>> {
    set_torrent_sequential(&state, &id, req.sequential)
        .await
        .map_err(RpcError::BadRequest)?;
    Ok(Json(json!({ "success": true })))
}

/// Change a paused session's piece order. The engine reads the flag on the
/// next resume.
pub async fn set_torrent_sequential(
    state: &AppState,
    id: &str,
    sequential: bool,
) -> Result<(), String> {
    {
        let mut sessions = state.torrent_sessions.write().await;
        let session = sessions
            .get_session_mut(id)
            .map_err(|_| format!("Session {id} not found"))?;
        if !matches!(
            session.state,
            SessionState::Paused | SessionState::Stopped | SessionState::Error
        ) {
            return Err("Pause the torrent before changing sequential download".into());
        }
        session.sequential = sequential;
    }
    if let Err(error) = save_torrent_state(state).await {
        tracing::warn!("Could not persist sequential download setting: {error}");
    }
    Ok(())
}

#[derive(Debug, Deserialize)]
pub struct MoveTorrentRequest {
    pub download_dir: String,
}

pub async fn move_torrent_route(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(req): Json<MoveTorrentRequest>,
) -> RpcResult<Json<Value>> {
    let download_dir = move_torrent_session(&state, &id, &req.download_dir)
        .await
        .map_err(RpcError::BadRequest)?;
    Ok(Json(json!({
        "success": true,
        "download_dir": download_dir.to_string_lossy(),
    })))
}

/// Move a paused, complete torrent's payload to another directory. The disk
/// helper verifies every piece at the destination and removes the source only
/// after verification.
pub async fn move_torrent_session(
    state: &AppState,
    id: &str,
    new_download_dir: &str,
) -> Result<PathBuf, String> {
    let new_download_dir = new_download_dir.trim();
    if new_download_dir.is_empty() {
        return Err("Destination directory is required".into());
    }
    let destination = PathBuf::from(new_download_dir);
    if !destination.is_absolute() {
        return Err("Destination directory must be absolute".into());
    }
    let (metainfo, session_state) = {
        let sessions = state.torrent_sessions.read().await;
        let session = sessions
            .get_session(id)
            .map_err(|_| format!("Session {id} not found"))?;
        (session.metainfo.clone(), session.state)
    };
    if !matches!(
        session_state,
        SessionState::Paused | SessionState::Stopped | SessionState::Error
    ) {
        return Err("Pause the torrent before moving its data".into());
    }
    let old_download_dir = session_download_dir(state, id).await;
    if let Some(seeder) = state.torrent_seeder.read().await.clone() {
        seeder.unregister_session(&metainfo.info_hash, id).await;
    }
    vtorrent_torrent::engine_disk::move_completed_torrent(
        &metainfo,
        &old_download_dir,
        &destination,
    )
    .await?;
    {
        let mut sources = state.torrent_sources.write().await;
        let source = sources
            .get_mut(id)
            .ok_or_else(|| format!("Session {id} has no persisted source"))?;
        source.download_dir = Some(destination.clone());
    }
    if let Err(error) = save_torrent_state(state).await {
        tracing::warn!("Could not persist the torrent move: {error}");
    }
    Ok(destination)
}

#[derive(Debug, Deserialize)]
pub struct SetTorrentLimitsRequest {
    pub download_bytes_per_sec: u64,
    pub upload_bytes_per_sec: u64,
}

pub async fn set_torrent_limits(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(req): Json<SetTorrentLimitsRequest>,
) -> RpcResult<Json<Value>> {
    set_torrent_limits_inner(
        &state,
        &id,
        req.download_bytes_per_sec,
        req.upload_bytes_per_sec,
    )
    .await
    .map_err(RpcError::BadRequest)?;
    Ok(Json(json!({ "success": true })))
}

/// Set or clear per-torrent speed overrides. Zero inherits the global limit.
/// A live engine sees the change through its session limiter.
pub async fn set_torrent_limits_inner(
    state: &AppState,
    id: &str,
    download_bytes_per_sec: u64,
    upload_bytes_per_sec: u64,
) -> Result<(), String> {
    {
        let mut sessions = state.torrent_sessions.write().await;
        let session = sessions
            .get_session_mut(id)
            .map_err(|_| format!("Session {id} not found"))?;
        session.download_limit_bytes_per_sec = download_bytes_per_sec;
        session.upload_limit_bytes_per_sec = upload_bytes_per_sec;
    }
    let effective_download = if download_bytes_per_sec > 0 {
        download_bytes_per_sec
    } else {
        state.torrent_limits.download_rate()
    };
    let effective_upload = if upload_bytes_per_sec > 0 {
        upload_bytes_per_sec
    } else {
        state.torrent_limits.upload_rate()
    };
    if let Some(limiter) = state.torrent_session_limiters.lock().await.get(id) {
        limiter.set_rates(effective_download, effective_upload);
    }
    if let Err(error) = save_torrent_state(state).await {
        tracing::warn!("Could not persist torrent limits: {error}");
    }
    Ok(())
}

pub async fn add_torrent(
    State(state): State<Arc<AppState>>,
    Json(req): Json<AddTorrentRequest>,
) -> RpcResult<Json<AddTorrentResponse>> {
    use base64::Engine as _;
    use vtorrent_torrent::metainfo::{MagnetLink, Metainfo};

    let (metainfo, persisted_source) = if req.source_type == "magnet" {
        let magnet =
            MagnetLink::parse(&req.source).map_err(|e| RpcError::BadRequest(e.to_string()))?;
        (Metainfo::from_magnet_link(&magnet), req.source.clone())
    } else {
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(&req.source)
            .map_err(|_| RpcError::BadRequest("Invalid base64 torrent data".into()))?;
        let metainfo =
            Metainfo::from_bytes(&bytes).map_err(|e| RpcError::BadRequest(e.to_string()))?;
        let source = write_torrent_sidecar(&state, &metainfo.info_hash, &bytes).unwrap_or_default();
        (metainfo, source)
    };

    let download_dir = state.download_dir.read().await.clone();
    if let Err(error) = std::fs::create_dir_all(&download_dir) {
        return Err(RpcError::Internal(format!(
            "Could not create download directory {}: {error}",
            download_dir.display()
        )));
    }
    let response = add_torrent_metainfo(
        &state,
        metainfo,
        req.source_type,
        persisted_source,
        download_dir,
        req.wallet_address.as_str(),
    )
    .await?;
    Ok(Json(response))
}

/// Add an already-parsed metainfo to the session list and spawn its engine.
/// Shared by the normal add handler and the headless adoption endpoint.
async fn add_torrent_metainfo(
    state: &Arc<AppState>,
    metainfo: vtorrent_torrent::metainfo::Metainfo,
    source_type: String,
    persisted_source: String,
    download_dir: std::path::PathBuf,
    requested_address: &str,
) -> Result<AddTorrentResponse, RpcError> {
    use vtorrent_torrent::session::TorrentSession;

    let info_hash = hex::encode(metainfo.info_hash);
    let name = metainfo.name.clone();
    let wallet_address = torrent_signer(state, requested_address).await?;
    let session = TorrentSession::new(metainfo, wallet_address);
    let session_id = {
        let mut sessions = state.torrent_sessions.write().await;
        // The seeder registry is keyed by info-hash; two sessions for the same
        // torrent would alias one registry entry and make deletion ambiguous.
        let duplicate = sessions
            .list_sessions()
            .iter()
            .any(|existing| existing.metainfo.info_hash == session.metainfo.info_hash);
        if duplicate {
            return Err(RpcError::BadRequest("Torrent is already added".into()));
        }
        sessions.add_session(session).ok_or_else(|| {
            RpcError::BadRequest(format!(
                "Too many active torrent sessions (max {})",
                vtorrent_torrent::session::MAX_TORRENT_SESSIONS
            ))
        })?
    };

    state.torrent_sources.write().await.insert(
        session_id.clone(),
        TorrentSource {
            source_type,
            source: persisted_source,
            download_dir: Some(download_dir.clone()),
        },
    );
    if let Err(error) = save_torrent_state(state).await {
        tracing::warn!("Could not persist torrent state: {error}");
    }

    // Start the download engine, or queue it behind the active-download limit.
    start_or_queue_torrent(state.as_ref(), &session_id, download_dir).await;

    Ok(AddTorrentResponse {
        session_id,
        info_hash,
        name,
    })
}

async fn torrent_signer(state: &AppState, requested_address: &str) -> Result<String, RpcError> {
    // Receipts are signed with this wallet and addressed back to it. A locked
    // hot wallet has an address but no signing key; accepting the address would
    // produce receipts the engine can never sign. Require the live key here.
    if !state.is_wallet_unlocked().await {
        return Err(RpcError::BadRequest(
            "wallet is locked or no wallet is imported; unlock the wallet before adding a torrent"
                .into(),
        ));
    }
    let hot_address = state.wallet_change_address.read().await.clone();
    let owned_addresses = crate::handlers::wallet::wallet_spendable_v_addresses(state).await;
    let wallet_address =
        resolve_torrent_wallet_address(requested_address, hot_address.as_deref(), &owned_addresses)
            .map_err(RpcError::BadRequest)?;
    vtorrent_core::address::validate_p2pkh(&wallet_address)
        .map_err(|error| RpcError::BadRequest(format!("invalid wallet_address: {error}")))?;
    let live_wif = crate::handlers::wallet::wallet_wif_for_address(state, &wallet_address).await;
    if live_wif.is_none() {
        return Err(RpcError::BadRequest(
            "wallet signing key is not loaded; unlock the wallet before adding a torrent".into(),
        ));
    }
    crate::handlers::wallet::require_vtr_holding(state, "Adding a torrent")
        .await
        .map_err(RpcError::BadRequest)?;
    Ok(wallet_address)
}

pub async fn adopt_torrent(
    State(state): State<Arc<AppState>>,
    Json(req): Json<AdoptTorrentRequest>,
) -> RpcResult<Json<AdoptTorrentResponse>> {
    use vtorrent_torrent::engine_disk::{
        adopt_existing_torrent, adopt_partial_torrent, adopt_unowned_partial_torrent,
    };
    use vtorrent_torrent::metainfo::Metainfo;

    let (torrent_path, download_dir) =
        validate_adopt_paths(&state, &req.torrent_path, req.download_dir.as_deref()).await?;
    let bytes = tokio::fs::read(&torrent_path)
        .await
        .map_err(|error| RpcError::BadRequest(format!("Cannot read torrent file: {error}")))?;
    if bytes.len() > 4 * 1024 * 1024 {
        return Err(RpcError::BadRequest("torrent exceeds 4 MiB".into()));
    }
    let metainfo =
        Metainfo::from_bytes(&bytes).map_err(|error| RpcError::BadRequest(error.to_string()))?;
    let adopted_pieces = match adopt_existing_torrent(&metainfo, &download_dir).await {
        Ok(()) => metainfo.piece_count,
        Err(error) if error.kind() == std::io::ErrorKind::InvalidData => {
            match adopt_partial_torrent(&metainfo, &download_dir).await {
                Ok(0) => adopt_unowned_partial_torrent(&metainfo, &download_dir)
                    .await
                    .map_err(|error| RpcError::BadRequest(error.to_string()))?,
                Ok(verified) => verified,
                Err(error) => {
                    return Err(RpcError::BadRequest(format!(
                        "Could not adopt existing torrent data: {error}"
                    )))
                }
            }
        }
        Err(error) => {
            return Err(RpcError::BadRequest(format!(
                "Could not adopt existing torrent data: {error}"
            )))
        }
    };
    if adopted_pieces == 0 {
        return Err(RpcError::BadRequest(
            "existing torrent data is incomplete or unsafe; no verified pieces were adopted".into(),
        ));
    }
    let persisted_source =
        write_torrent_sidecar(&state, &metainfo.info_hash, &bytes).unwrap_or_default();
    let response = add_torrent_metainfo(
        &state,
        metainfo,
        "file".into(),
        persisted_source,
        download_dir,
        req.wallet_address.as_deref().unwrap_or(""),
    )
    .await?;
    Ok(Json(AdoptTorrentResponse {
        session_id: response.session_id,
        info_hash: response.info_hash,
        name: response.name,
        adopted_pieces,
    }))
}

async fn validate_adopt_paths(
    state: &AppState,
    torrent_path: &str,
    download_dir: Option<&str>,
) -> Result<(std::path::PathBuf, std::path::PathBuf), RpcError> {
    let torrent_path = torrent_path.trim();
    if torrent_path.is_empty() {
        return Err(RpcError::BadRequest("torrent_path is required".into()));
    }
    let torrent = std::path::PathBuf::from(torrent_path);
    if !torrent.is_absolute() {
        return Err(RpcError::BadRequest(
            "torrent_path must be an absolute path".into(),
        ));
    }
    let metadata = std::fs::symlink_metadata(&torrent)
        .map_err(|error| RpcError::BadRequest(format!("Cannot read torrent_path: {error}")))?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(RpcError::BadRequest(
            "torrent_path must be a regular non-symlink file".into(),
        ));
    }
    if torrent.extension().and_then(|value| value.to_str()) != Some("torrent") {
        return Err(RpcError::BadRequest(
            "torrent_path must end in .torrent".into(),
        ));
    }
    if metadata.len() > 4 * 1024 * 1024 {
        return Err(RpcError::BadRequest("torrent exceeds 4 MiB".into()));
    }
    let torrent = torrent
        .canonicalize()
        .map_err(|error| RpcError::BadRequest(format!("Cannot resolve torrent_path: {error}")))?;

    let download = match download_dir
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        Some(dir) => std::path::PathBuf::from(dir),
        None => state.download_dir.read().await.clone(),
    };
    if !download.is_absolute() {
        return Err(RpcError::BadRequest(
            "download_dir must be an absolute path".into(),
        ));
    }
    match std::fs::symlink_metadata(&download) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
            return Err(RpcError::BadRequest(
                "download_dir must be a non-symlink directory".into(),
            ))
        }
        _ => {}
    }
    std::fs::create_dir_all(&download)
        .map_err(|error| RpcError::BadRequest(format!("Cannot create download_dir: {error}")))?;
    let download = download
        .canonicalize()
        .map_err(|error| RpcError::BadRequest(format!("Cannot resolve download_dir: {error}")))?;
    if download == torrent {
        return Err(RpcError::BadRequest(
            "download_dir must differ from torrent_path".into(),
        ));
    }
    Ok((torrent, download))
}

pub async fn pause_torrent(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> RpcResult<Json<Value>> {
    pause_torrent_session(&state, &id)
        .await
        .map_err(RpcError::BadRequest)?;
    Ok(Json(json!({ "success": true, "state": "Paused" })))
}

pub async fn resume_torrent(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> RpcResult<Json<Value>> {
    resume_torrent_session(&state, &id)
        .await
        .map_err(RpcError::BadRequest)?;
    Ok(Json(json!({ "success": true, "state": "Queued" })))
}

pub async fn recheck_torrent(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> RpcResult<Json<RecheckTorrentResponse>> {
    Ok(Json(
        recheck_torrent_session(&state, &id)
            .await
            .map_err(RpcError::BadRequest)?,
    ))
}

pub async fn remove_torrent(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> RpcResult<Json<Value>> {
    remove_torrent_inner(&state, &id, false).await
}

/// Explicit operator override for a session whose incentive debt is disputed
/// or cannot settle. The session is removed and the peer connection cancelled;
/// the ledger debt remains recorded for separate settlement or write-off.
pub async fn force_remove_torrent(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> RpcResult<Json<Value>> {
    tracing::warn!(session = %id, "Force-removing torrent with outstanding incentive state");
    remove_torrent_inner(&state, &id, true).await
}

async fn remove_torrent_inner(
    state: &Arc<AppState>,
    id: &str,
    force: bool,
) -> RpcResult<Json<Value>> {
    let removal_guard = state
        .torrent_removal_guard
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone()
        .or_else(|| {
            (!state.incentive_payments_enabled()).then(|| {
                crate::incentive::read_only_removal_guard(state.incentive_ledger_path.clone())
            })
        });
    // Snapshot the session without holding a lock across the guard's journal
    // and ledger I/O. The guard may block on disk; holding the sessions write
    // lock there would stall every other torrent operation.
    let snapshot = {
        let sessions = state.torrent_sessions.read().await;
        let session = sessions
            .get_session(id)
            .map_err(|_| RpcError::NotFound(format!("Session {id} not found")))?;
        session.clone()
    };
    if !force && snapshot.has_outstanding_incentives() {
        return Err(RpcError::BadRequest(
            "Session has unpaid or in-flight incentive payments; retry after settlement".into(),
        ));
    }
    let info_hash = snapshot.metainfo.info_hash;
    if !force {
        if let Some(guard) = removal_guard {
            let result = tokio::task::spawn_blocking(move || guard(&snapshot)).await;
            match result {
                Ok(Ok(())) => {}
                Ok(Err(reason)) => return Err(RpcError::BadRequest(reason)),
                Err(error) => {
                    return Err(RpcError::Internal(format!(
                        "torrent removal guard failed: {error}"
                    )))
                }
            }
        }
    }
    // Re-check after the guard: a receipt may have arrived while the guard was
    // reading. The peer task updates the session account before journaling, so
    // this check sees any receipt that landed during the I/O. A forced removal
    // deliberately skips this check.
    let mut sessions = state.torrent_sessions.write().await;
    let Some(session) = sessions.get_session(id).ok() else {
        return Err(RpcError::NotFound(format!("Session {id} not found")));
    };
    if !force && session.has_outstanding_incentives() {
        return Err(RpcError::BadRequest(
            "Session has unpaid or in-flight incentive payments; retry after settlement".into(),
        ));
    }
    sessions.remove_session(id);
    #[cfg(feature = "discovery-lab")]
    state.discovery.cancel(id);
    drop(sessions);
    if let Some(cancel) = state.torrent_cancels.write().await.remove(id) {
        cancel.cancel();
    }
    state
        .torrent_queue
        .lock()
        .await
        .retain(|queued| queued.as_str() != id);
    state.torrent_session_limiters.lock().await.remove(id);
    // Stop serving it immediately, even if the engine task is still winding
    // down: the session it would read from is gone.
    if let Some(seeder) = state.torrent_seeder.read().await.clone() {
        // Only remove this session's entry; a concurrent re-add may have
        // registered a newer one for the same info-hash.
        seeder.unregister_session(&info_hash, id).await;
    }
    state.torrent_sources.write().await.remove(id);
    if let Err(error) = save_torrent_state(state).await {
        tracing::warn!("Could not persist removed torrent state: {error}");
    }
    pump_torrent_queue(state.as_ref()).await;
    Ok(Json(
        json!({ "success": true, "message": format!("Session {} removed", id) }),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use vtorrent_torrent::incentive::MIN_PAYMENT_SATS;
    use vtorrent_torrent::metainfo::{Metainfo, TorrentFile};
    use vtorrent_torrent::session::TorrentSession;

    #[tokio::test]
    async fn download_attempts_use_the_current_advertised_torrent_port() {
        let state = AppState::new();
        let clone = state.clone();
        clone
            .torrent_announce_port
            .store(22_630, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(tracker_port(&state).await, 22_630);
        *clone.torrent_port_mapping.write().await = vtorrent_torrent::portmap::PortMappingStatus {
            enabled: true,
            mapped: true,
            internal_port: 22_630,
            external_port: 32_022,
            external_address: Some("203.0.113.5".into()),
            error: None,
        };
        assert_eq!(tracker_port(&state).await, 32_022);
        clone.torrent_port_mapping.write().await.mapped = false;
        assert_eq!(tracker_port(&state).await, 22_630);
    }

    pub(super) fn test_metainfo() -> Metainfo {
        Metainfo {
            info_hash: [0xAB; 20],
            name: "removal-guard-test.iso".into(),
            total_size: 1024 * 1024,
            piece_length: 262144,
            piece_count: 4,
            pieces: Vec::new(),
            announce: None,
            announce_list: Vec::new(),
            files: vec![TorrentFile {
                path: vec!["removal-guard-test.iso".into()],
                length: 1024 * 1024,
                md5sum: None,
            }],
            created_at: None,
            comment: None,
            single_file: false,
            is_private: false,
        }
    }

    fn metainfo_with_hash(info_hash: [u8; 20]) -> Metainfo {
        let mut metainfo = test_metainfo();
        metainfo.info_hash = info_hash;
        metainfo
    }

    #[tokio::test]
    async fn session_list_merges_live_and_ledger_failures() {
        let dir = tempfile::tempdir().unwrap();
        let live_hash = [0x11; 20];
        let ledger_hash = [0x22; 20];
        let clean_hash = [0x33; 20];
        let mut state = AppState::new();
        state.incentive_ledger_path = Some(dir.path().join("incentive-ledger.json"));

        let mut live_session = TorrentSession::new(
            metainfo_with_hash(live_hash),
            "VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUT".into(),
        );
        live_session.record_download("VPeerLive", 1);
        {
            let account = live_session
                .incentive_accounts
                .get_mut("VPeerLive")
                .unwrap();
            account.failures = 1;
            account.last_payment_error = Some("insufficient funds".into());
            account.next_attempt = 200;
        }
        let live_id = state
            .torrent_sessions
            .write()
            .await
            .add_session(live_session)
            .unwrap();
        let ledger_id = state
            .torrent_sessions
            .write()
            .await
            .add_session(TorrentSession::new(
                metainfo_with_hash(ledger_hash),
                "VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUT".into(),
            ))
            .unwrap();
        let clean_id = state
            .torrent_sessions
            .write()
            .await
            .add_session(TorrentSession::new(
                metainfo_with_hash(clean_hash),
                "VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUT".into(),
            ))
            .unwrap();

        std::fs::write(
            state.incentive_ledger_path.as_ref().unwrap(),
            serde_json::json!({
                "debts": [
                    {
                        "key": format!("{}:VPeerLedger1:1", hex::encode(live_hash)),
                        "last_error": "mempool rejected",
                        "failures": 1,
                        "next_attempt_at": 150
                    },
                    {
                        "key": format!("{}:VPeerLedger2:1", hex::encode(live_hash)),
                        "last_error": "mempool rejected",
                        "failures": 2,
                        "next_attempt_at": 400
                    },
                    {
                        "key": format!("{}:VPeerLedger3:1", hex::encode(ledger_hash)),
                        "last_error": "wallet locked",
                        "next_attempt_at": 120
                    }
                ]
            })
            .to_string(),
        )
        .unwrap();

        let responses = list_torrent_sessions_data(&state).await.unwrap();
        let response_for = |id: &str| responses.iter().find(|response| response.id == id).unwrap();

        let live = response_for(&live_id);
        assert_eq!(live.vtr_failed_payment_peers, 2);
        assert_eq!(
            live.vtr_last_payment_error.as_deref(),
            Some("insufficient funds")
        );
        assert_eq!(live.vtr_next_payment_retry_at, 150);

        let ledger = response_for(&ledger_id);
        assert_eq!(ledger.vtr_failed_payment_peers, 1);
        assert_eq!(
            ledger.vtr_last_payment_error.as_deref(),
            Some("wallet locked")
        );
        assert_eq!(ledger.vtr_next_payment_retry_at, 120);

        let clean = response_for(&clean_id);
        assert_eq!(clean.vtr_failed_payment_peers, 0);
        assert_eq!(clean.vtr_last_payment_error, None);
        assert_eq!(clean.vtr_next_payment_retry_at, 0);

        state.incentive_policy = Some(IncentivePolicy {
            incentive_payments_enabled: false,
            incentive_budget_sats: 123_000,
            incentive_payment_cap_sats: 45_000,
        });
        let paused = list_torrent_sessions_data(&state).await.unwrap();
        assert!(paused
            .iter()
            .all(|entry| entry.vtr_next_payment_retry_at == 0));
        assert!(paused
            .iter()
            .any(|entry| entry.vtr_failed_payment_peers == 2));
    }

    #[test]
    fn torrent_wallet_address_must_match_the_unlocked_hot_wallet() {
        let hot = "VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUT";
        let extra = "VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUU";
        let other = "VH6w62jDRYpYHjR2eJjFzJxRC4MQvvs93a6";
        let owned = vec![hot.to_string(), extra.to_string()];
        assert_eq!(
            resolve_torrent_wallet_address("", Some(hot), &owned).unwrap(),
            hot
        );
        assert_eq!(
            resolve_torrent_wallet_address(hot, Some(hot), &owned).unwrap(),
            hot
        );
        assert_eq!(
            resolve_torrent_wallet_address(extra, Some(hot), &owned).unwrap(),
            extra
        );
        assert!(
            resolve_torrent_wallet_address(other, Some(hot), &owned).is_err(),
            "a foreign address would produce receipts the hot key cannot sign"
        );
        assert!(
            resolve_torrent_wallet_address(other, None, &[]).is_err(),
            "ownership cannot be checked while the wallet is locked"
        );
        assert!(resolve_torrent_wallet_address("", None, &[]).is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn holding_watch_reports_a_shortfall() {
        let mut state = AppState::new();
        state.vtr_min_holding_sats = 100 * 100_000_000;
        let watch = tokio::spawn(async move { holding_watch(&state).await });
        tokio::task::yield_now().await;
        tokio::time::advance(HOLDING_RECHECK_INTERVAL).await;
        let error = watch.await.unwrap();
        assert!(error.contains("100.00 VTR"), "{error}");
    }

    #[tokio::test]
    async fn unresolved_magnet_resume_rejects_a_holding_shortfall_before_queueing() {
        let mut state = AppState::new();
        state.vtr_min_holding_sats = 100 * 100_000_000;
        let magnet = vtorrent_torrent::metainfo::MagnetLink::parse(&format!(
            "magnet:?xt=urn:btih:{}",
            "ab".repeat(20)
        ))
        .unwrap();
        let mut session = TorrentSession::new(Metainfo::from_magnet_link(&magnet), String::new());
        session.state = SessionState::Paused;
        let id = state
            .torrent_sessions
            .write()
            .await
            .add_session(session)
            .unwrap();
        let error = resume_torrent_session(&state, &id).await.unwrap_err();
        assert!(error.contains("100.00 VTR"));
        assert!(state.torrent_cancels.read().await.is_empty());
        assert_eq!(
            state
                .torrent_sessions
                .read()
                .await
                .get_session(&id)
                .unwrap()
                .state,
            SessionState::Paused
        );
    }

    #[tokio::test]
    async fn late_engine_completion_cannot_register_a_paused_seed() {
        let state = AppState::new();
        let seeder = vtorrent_torrent::seed::SeederRegistry::new();
        let info = recheck_metainfo();
        let mut session = TorrentSession::new(info.clone(), String::new());
        session.selected_bytes_done = info.total_size;
        session.bytes_downloaded = info.total_size;
        session.state = SessionState::Seeding;
        let id = state
            .torrent_sessions
            .write()
            .await
            .add_session(session)
            .unwrap();
        pause_torrent_session(&state, &id).await.unwrap();
        assert!(
            !seeder
                .register_if_live(id, info, PathBuf::new(), None, &state.torrent_sessions)
                .await
        );
        assert!(seeder.info_hashes().await.is_empty());
    }

    #[tokio::test]
    async fn only_verified_complete_files_resume_seeding_after_a_holding_shortfall() {
        for (payload, expected, done) in [
            (b"goodgood", SessionState::Seeding, 8),
            (b"goodoops", SessionState::Paused, 4),
            (b"oopsoops", SessionState::Paused, 0),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let mut state = AppState::new();
            state.vtr_min_holding_sats = 100 * 100_000_000;
            *state.download_dir.write().await = dir.path().to_owned();
            let seeder = Arc::new(vtorrent_torrent::seed::SeederRegistry::new());
            *state.torrent_seeder.write().await = Some(seeder.clone());
            std::fs::create_dir(dir.path().join("payload")).unwrap();
            std::fs::write(dir.path().join("payload/data"), payload).unwrap();
            let mut info = recheck_metainfo();
            info.files[0].length = 8;
            info.total_size = 8;
            info.piece_count = 2;
            info.pieces.push(info.pieces[0]);
            let mut session = TorrentSession::new(info, String::new());
            session.state = SessionState::Paused;
            session.selected_bytes_done = 8;
            let id = state
                .torrent_sessions
                .write()
                .await
                .add_session(session)
                .unwrap();
            resume_torrent_session(&state, &id).await.unwrap();
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                while !state.torrent_tasks.is_empty() {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            let sessions = state.torrent_sessions.read().await;
            let session = sessions.get_session(&id).unwrap();
            assert_eq!(session.state, expected);
            assert_eq!(session.is_complete(), expected == SessionState::Seeding);
            assert_eq!(session.selected_bytes_done, done);
            assert_eq!(session.error.is_some(), expected == SessionState::Paused);
            assert_eq!(
                seeder
                    .info_hashes()
                    .await
                    .contains(&session.metainfo.info_hash),
                expected == SessionState::Seeding
            );
        }
    }

    #[tokio::test]
    async fn resume_requires_the_configured_vtr_holding() {
        let mut state = AppState::new();
        state.vtr_min_holding_sats = 100 * 100_000_000;
        let mut session =
            TorrentSession::new(test_metainfo(), "VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUT".into());
        session.state = SessionState::Paused;
        let id = state
            .torrent_sessions
            .write()
            .await
            .add_session(session)
            .unwrap();

        let error = resume_torrent_session(&state, &id).await.unwrap_err();
        assert!(error.contains("100.00 VTR"), "{error}");
        let sessions = state.torrent_sessions.read().await;
        assert_eq!(
            sessions.get_session(&id).unwrap().state,
            SessionState::Paused,
            "a failed holding check must leave the session paused"
        );
    }

    #[tokio::test]
    async fn per_torrent_limits_update_the_session_and_live_limiter() {
        let state = AppState::new();
        let mut session =
            TorrentSession::new(test_metainfo(), "VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUT".into());
        session.state = SessionState::Downloading;
        let id = state
            .torrent_sessions
            .write()
            .await
            .add_session(session)
            .unwrap();
        let limiter = Arc::new(vtorrent_torrent::limits::TorrentRateLimiter::new(0, 0));
        state
            .torrent_session_limiters
            .lock()
            .await
            .insert(id.clone(), Arc::clone(&limiter));

        set_torrent_limits_inner(&state, &id, 1024, 2048)
            .await
            .unwrap();
        {
            let sessions = state.torrent_sessions.read().await;
            let session = sessions.get_session(&id).unwrap();
            assert_eq!(session.download_limit_bytes_per_sec, 1024);
            assert_eq!(session.upload_limit_bytes_per_sec, 2048);
        }
        assert_eq!(limiter.download_rate(), 1024);
        assert_eq!(limiter.upload_rate(), 2048);

        state.torrent_limits.set_rates(111, 222);
        set_torrent_limits_inner(&state, &id, 0, 0).await.unwrap();
        assert_eq!(limiter.download_rate(), 111);
        assert_eq!(limiter.upload_rate(), 222);
    }

    #[tokio::test]
    async fn download_queue_counts_only_active_sessions() {
        let mut state = AppState::new();
        state.max_active_downloads = 1;
        let mut ids = Vec::new();
        for session_state in [
            SessionState::Downloading,
            SessionState::Waiting,
            SessionState::Seeding,
            SessionState::Paused,
        ] {
            let mut session =
                TorrentSession::new(test_metainfo(), "VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUT".into());
            session.state = session_state;
            ids.push(
                state
                    .torrent_sessions
                    .write()
                    .await
                    .add_session(session)
                    .unwrap(),
            );
        }
        assert_eq!(active_download_count(&state, None).await, 1);
        assert_eq!(
            active_download_count(&state, Some(&ids[0])).await,
            0,
            "the session being started must not count itself"
        );
        assert_eq!(download_slot_limit(&state), 1);
        state.max_active_downloads = 0;
        assert_eq!(download_slot_limit(&state), usize::MAX);
    }

    #[tokio::test]
    async fn pause_marks_the_session_paused_and_cancels_the_engine() {
        let state = AppState::new();
        let session =
            TorrentSession::new(test_metainfo(), "VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUT".into());
        let id = session.id.clone();
        state.torrent_sessions.write().await.add_session(session);
        let token = tokio_util::sync::CancellationToken::new();
        state
            .torrent_cancels
            .write()
            .await
            .insert(id.clone(), token.clone());

        pause_torrent_session(&state, &id).await.unwrap();

        let sessions = state.torrent_sessions.read().await;
        assert_eq!(
            sessions.get_session(&id).unwrap().state,
            SessionState::Paused
        );
        assert!(token.is_cancelled(), "the engine token must be cancelled");
    }

    fn recheck_metainfo() -> Metainfo {
        let piece: [u8; 20] = hex::decode("fc19318dd13128ce14344d066510a982269c241b")
            .unwrap()
            .try_into()
            .unwrap();
        Metainfo {
            info_hash: [0xCD; 20],
            name: "payload".into(),
            total_size: 4,
            piece_length: 4,
            piece_count: 1,
            pieces: vec![piece],
            announce: None,
            announce_list: Vec::new(),
            files: vec![TorrentFile {
                path: vec!["data".into()],
                length: 4,
                md5sum: None,
            }],
            created_at: None,
            comment: None,
            single_file: false,
            is_private: false,
        }
    }

    #[tokio::test]
    async fn cancelling_during_verification_does_not_adopt_the_directory() {
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::new();
        let mut info = recheck_metainfo();
        info.piece_count = 128;
        info.total_size = 512;
        info.files[0].length = 512;
        info.pieces = vec![info.pieces[0]; 128];
        std::fs::create_dir(dir.path().join("payload")).unwrap();
        std::fs::write(dir.path().join("payload/data"), b"good".repeat(128)).unwrap();
        let session = TorrentSession::new(info, String::new());
        let id = state
            .torrent_sessions
            .write()
            .await
            .add_session(session)
            .unwrap();
        start_or_queue_torrent(&state, &id, dir.path().to_owned()).await;
        let sessions = state.torrent_sessions.write().await;
        tokio::task::yield_now().await;
        state.torrent_cancels.read().await[&id].cancel();
        drop(sessions);
        state.torrent_tasks.close();
        state.torrent_tasks.wait().await;
        assert!(
            !dir.path().join("payload/.vtorrent-torrent").exists(),
            "cancelled engine claimed the directory"
        );
    }

    #[tokio::test]
    async fn cancelling_after_a_verified_adoption_piece_prevents_marker_commit() {
        let dir = tempfile::tempdir().unwrap();
        let mut info = recheck_metainfo();
        info.piece_count = 128;
        info.total_size = 512;
        info.files[0].length = 512;
        info.pieces = vec![info.pieces[0]; 128];
        std::fs::create_dir(dir.path().join("payload")).unwrap();
        std::fs::write(dir.path().join("payload/data"), b"good".repeat(128)).unwrap();
        let cancel = tokio_util::sync::CancellationToken::new();
        let (tx, rx) = tokio::sync::oneshot::channel();
        let notify = std::sync::Mutex::new(Some(tx));
        let verified = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let callback_verified = Arc::clone(&verified);
        let task_cancel = cancel.clone();
        let task_dir = dir.path().to_owned();
        let task = tokio::spawn(async move {
            vtorrent_torrent::engine_disk::adopt_for_download_observed(
                &info,
                &task_dir,
                &task_cancel,
                &move |piece| {
                    callback_verified.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    if piece == 0 {
                        if let Some(sender) = notify.lock().unwrap().take() {
                            let _ = sender.send(());
                        }
                    }
                },
            )
            .await
        });
        rx.await.unwrap();
        cancel.cancel();
        let error = task.await.unwrap().unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::Interrupted);
        let callback_verified = verified.load(std::sync::atomic::Ordering::SeqCst);
        assert!((1..128).contains(&callback_verified));
        assert!(
            !dir.path().join("payload/.vtorrent-torrent").exists(),
            "cancelled adoption claimed the directory after verification"
        );
    }

    #[tokio::test]
    async fn cancelling_owned_or_unowned_partial_adoption_prevents_resume_commit() {
        for owned in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let mut info = recheck_metainfo();
            info.piece_count = 128;
            info.total_size = 512;
            info.files[0].length = 512;
            info.pieces = vec![info.pieces[0]; 128];
            let payload = dir.path().join("payload");
            std::fs::create_dir(&payload).unwrap();
            let mut data = b"good".repeat(127);
            data.extend_from_slice(b"oops");
            std::fs::write(payload.join("data"), data).unwrap();
            if owned {
                std::fs::write(
                    payload.join(".vtorrent-torrent"),
                    format!("v1:{}\n", hex::encode(info.info_hash)),
                )
                .unwrap();
            }
            let cancel = tokio_util::sync::CancellationToken::new();
            let (tx, rx) = tokio::sync::oneshot::channel();
            let notify = std::sync::Mutex::new(Some(tx));
            let verified = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let callback_verified = Arc::clone(&verified);
            let task_cancel = cancel.clone();
            let task_dir = dir.path().to_owned();
            let task = tokio::spawn(async move {
                vtorrent_torrent::engine_disk::adopt_for_download_observed(
                    &info,
                    &task_dir,
                    &task_cancel,
                    &move |piece| {
                        callback_verified.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        if piece == 0 {
                            if let Some(sender) = notify.lock().unwrap().take() {
                                let _ = sender.send(());
                            }
                        }
                    },
                )
                .await
            });
            rx.await.unwrap();
            cancel.cancel();
            let error = task.await.unwrap().unwrap_err();
            assert_eq!(error.kind(), std::io::ErrorKind::Interrupted);
            let callback_verified = verified.load(std::sync::atomic::Ordering::SeqCst);
            assert!((1..128).contains(&callback_verified), "owned={owned}");
            assert_eq!(payload.join(".vtorrent-torrent").exists(), owned);
            assert!(!vtorrent_torrent::engine_disk::resume_file_path(
                dir.path(),
                &recheck_metainfo().info_hash
            )
            .exists());
        }
    }

    #[tokio::test]
    async fn recheck_verifies_owned_pieces_and_updates_progress() {
        let dir = tempfile::tempdir().unwrap();
        let download_dir = dir.path().join("downloads");
        std::fs::create_dir_all(download_dir.join("payload")).unwrap();
        std::fs::write(download_dir.join("payload/data"), b"good").unwrap();
        let metainfo = recheck_metainfo();
        vtorrent_torrent::engine_disk::adopt_existing_torrent(&metainfo, &download_dir)
            .await
            .unwrap();

        let state = AppState::new();
        let mut session =
            TorrentSession::new(metainfo, "VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUT".into());
        session.state = SessionState::Paused;
        let id = state
            .torrent_sessions
            .write()
            .await
            .add_session(session)
            .unwrap();
        state.torrent_sources.write().await.insert(
            id.clone(),
            TorrentSource {
                source_type: "file".into(),
                source: String::new(),
                download_dir: Some(download_dir),
            },
        );

        let result = recheck_torrent_session(&state, &id).await.unwrap();
        assert_eq!(result.verified_pieces, 1);
        assert_eq!(result.verified_bytes, 4);
        let sessions = state.torrent_sessions.read().await;
        let session = sessions.get_session(&id).unwrap();
        assert_eq!(session.state, SessionState::Paused);
        assert_eq!(session.bytes_downloaded, 4);
        assert_eq!(session.selected_bytes_total, 4);
        assert_eq!(session.selected_bytes_done, 4);
    }

    fn two_file_metainfo() -> Metainfo {
        let piece = |hash: &str| -> [u8; 20] { hex::decode(hash).unwrap().try_into().unwrap() };
        Metainfo {
            info_hash: [0xCE; 20],
            name: "payload".into(),
            total_size: 8,
            piece_length: 4,
            piece_count: 2,
            pieces: vec![
                piece("fc19318dd13128ce14344d066510a982269c241b"),
                piece("645e81b374a5e2063f6073bb9cbf1ddbc500fc9e"),
            ],
            announce: None,
            announce_list: Vec::new(),
            files: vec![
                TorrentFile {
                    path: vec!["a".into()],
                    length: 4,
                    md5sum: None,
                },
                TorrentFile {
                    path: vec!["b".into()],
                    length: 4,
                    md5sum: None,
                },
            ],
            created_at: None,
            comment: None,
            single_file: false,
            is_private: false,
        }
    }

    #[tokio::test]
    async fn file_priorities_update_progress_and_persist() {
        let dir = tempfile::tempdir().unwrap();
        let download_dir = dir.path().join("downloads");
        std::fs::create_dir_all(download_dir.join("payload")).unwrap();
        std::fs::write(download_dir.join("payload/a"), b"good").unwrap();
        std::fs::write(download_dir.join("payload/b"), b"bad!").unwrap();
        let metainfo = two_file_metainfo();
        vtorrent_torrent::engine_disk::adopt_existing_torrent(&metainfo, &download_dir)
            .await
            .unwrap();

        let mut state = AppState::new();
        state.torrent_state_path = Some(dir.path().join("torrents.json"));
        let mut session =
            TorrentSession::new(metainfo, "VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUT".into());
        session.state = SessionState::Paused;
        let id = state
            .torrent_sessions
            .write()
            .await
            .add_session(session)
            .unwrap();
        state.torrent_sources.write().await.insert(
            id.clone(),
            TorrentSource {
                source_type: "file".into(),
                source: String::new(),
                download_dir: Some(download_dir),
            },
        );

        set_torrent_file_priorities(&state, &id, vec![FilePriority::Normal, FilePriority::Skip])
            .await
            .unwrap();
        {
            let sessions = state.torrent_sessions.read().await;
            let session = sessions.get_session(&id).unwrap();
            assert_eq!(session.state, SessionState::Paused);
            assert_eq!(session.selected_bytes_total, 4);
            assert_eq!(session.selected_bytes_done, 4);
            assert_eq!(
                session.file_priorities,
                vec![FilePriority::Normal, FilePriority::Skip]
            );
        }
        let raw = std::fs::read_to_string(dir.path().join("torrents.json")).unwrap();
        assert!(raw.contains("\"skip\""), "{raw}");

        let error =
            set_torrent_file_priorities(&state, &id, vec![FilePriority::Skip, FilePriority::Skip])
                .await
                .unwrap_err();
        assert!(error.contains("at least one"), "{error}");
    }

    #[tokio::test]
    async fn file_priorities_refuse_an_active_session() {
        let state = AppState::new();
        let mut session =
            TorrentSession::new(test_metainfo(), "VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUT".into());
        session.state = SessionState::Downloading;
        let id = state
            .torrent_sessions
            .write()
            .await
            .add_session(session)
            .unwrap();
        let error = set_torrent_file_priorities(&state, &id, vec![FilePriority::High])
            .await
            .unwrap_err();
        assert!(error.contains("Pause"), "{error}");
    }

    #[tokio::test]
    async fn recheck_refuses_an_active_session() {
        let state = AppState::new();
        let mut session = TorrentSession::new(
            recheck_metainfo(),
            "VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUT".into(),
        );
        session.state = SessionState::Connecting;
        let id = state
            .torrent_sessions
            .write()
            .await
            .add_session(session)
            .unwrap();
        let error = recheck_torrent_session(&state, &id).await.unwrap_err();
        assert!(error.contains("Pause"), "{error}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn receipt_during_the_guard_blocks_removal() {
        let state = Arc::new(AppState::new());
        let session =
            TorrentSession::new(test_metainfo(), "VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUT".into());
        let id = session.id.clone();
        state.torrent_sessions.write().await.add_session(session);

        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        let started_tx = std::sync::Mutex::new(Some(started_tx));
        let release_rx = std::sync::Mutex::new(Some(release_rx));
        let guard: crate::state::TorrentRemovalGuard = Arc::new(move |_| {
            if let Some(tx) = started_tx.lock().unwrap().take() {
                let _ = tx.send(());
            }
            if let Some(rx) = release_rx.lock().unwrap().take() {
                let _ = rx.blocking_recv();
            }
            Ok(())
        });
        *state.torrent_removal_guard.lock().unwrap() = Some(guard);

        let removal = {
            let state = Arc::clone(&state);
            let id = id.clone();
            tokio::spawn(async move { remove_torrent(State(state), Path(id)).await })
        };
        started_rx.await.unwrap();

        // A receipt lands while the guard is running. The post-guard re-check
        // must see the new debt and refuse the removal.
        {
            let mut sessions = state.torrent_sessions.write().await;
            let session = sessions.get_session_mut(&id).unwrap();
            session.record_download("VH6w62jDRYpYHjR2eJjFzJxRC4MQvvs93a6", 1);
            session
                .incentive_accounts
                .get_mut("VH6w62jDRYpYHjR2eJjFzJxRC4MQvvs93a6")
                .unwrap()
                .unpaid_satoshis = MIN_PAYMENT_SATS;
        }
        release_tx.send(()).unwrap();

        let result = removal.await.unwrap();
        assert!(
            result.is_err(),
            "debt that arrived during the guard must block removal"
        );
        assert!(
            state.torrent_sessions.read().await.get_session(&id).is_ok(),
            "the session must survive the refused removal"
        );
    }

    #[tokio::test]
    async fn add_torrent_requires_an_unlocked_signing_wallet() {
        let state = Arc::new(AppState::new());
        let address = "VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUT";
        *state.wallet_change_address.write().await = Some(address.into());

        let result = add_torrent(
            State(Arc::clone(&state)),
            Json(AddTorrentRequest {
                source: "magnet:?xt=urn:btih:0000000000000000000000000000000000000000&dn=test"
                    .into(),
                source_type: "magnet".into(),
                wallet_address: address.into(),
            }),
        )
        .await;

        assert!(
            result.is_err(),
            "a locked wallet has no signing key for incentive receipts"
        );
        assert!(state.torrent_sessions.read().await.is_empty());
    }

    #[tokio::test]
    async fn add_torrent_accepts_an_extra_wallet_key_address() {
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::new();
        *state.download_dir.write().await = dir.path().to_owned();
        let (extra_wif, _) = {
            let key = vtorrent_core::keys::PrivateKey::from_bytes([45u8; 32], true).unwrap();
            let wif = key.to_wif(198);
            let address = vtorrent_wallet::tx_builder::pubkey_to_vtorrent_address(
                &key.public_key().unwrap().serialize(),
            )
            .unwrap();
            (wif, address)
        };
        let extra_key =
            crate::handlers::derive_hot_wallet_key_material(&extra_wif, Some("Extra".into()))
                .unwrap();
        let extra_address = extra_key.address.clone();
        let (primary_wif, primary_address) = {
            let key = vtorrent_core::keys::PrivateKey::from_bytes([44u8; 32], true).unwrap();
            let wif = key.to_wif(198);
            let address = vtorrent_wallet::tx_builder::pubkey_to_vtorrent_address(
                &key.public_key().unwrap().serialize(),
            )
            .unwrap();
            (wif, address)
        };
        *state.wallet_wif.write().await = Some(zeroize::Zeroizing::new(primary_wif));
        *state.wallet_change_address.write().await = Some(primary_address);
        *state.wallet_extra_keys.write().await = vec![extra_key];
        *state.wallet_unlock_expiry.write().await = Some(0);
        let state = Arc::new(state);

        let _added = add_torrent(
            State(Arc::clone(&state)),
            Json(AddTorrentRequest {
                source: "magnet:?xt=urn:btih:0000000000000000000000000000000000000000&dn=test"
                    .into(),
                source_type: "magnet".into(),
                wallet_address: extra_address.clone(),
            }),
        )
        .await
        .unwrap();
        let sessions = state.torrent_sessions.read().await;
        let listed = sessions.list_sessions();
        let session = listed.first().unwrap();
        assert_eq!(session.wallet_address, extra_address);
        drop(sessions);
        crate::services::cancel_torrents(&state).await;
    }

    #[tokio::test]
    async fn add_torrent_requires_the_configured_vtr_holding() {
        let mut state = AppState::new();
        let address = "VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUT";
        let wif = vtorrent_core::keys::PrivateKey::from_bytes([4u8; 32], true)
            .unwrap()
            .to_wif(198);
        *state.wallet_change_address.write().await = Some(address.into());
        *state.wallet_wif.write().await = Some(zeroize::Zeroizing::new(wif));
        *state.wallet_unlock_expiry.write().await = Some(0);
        state.vtr_min_holding_sats = 100 * 100_000_000;
        let state = Arc::new(state);

        let result = add_torrent(
            State(Arc::clone(&state)),
            Json(AddTorrentRequest {
                source: "magnet:?xt=urn:btih:0000000000000000000000000000000000000000&dn=test"
                    .into(),
                source_type: "magnet".into(),
                wallet_address: address.into(),
            }),
        )
        .await;

        let error = result.expect_err("the holding gate must reject the add");
        assert!(
            error
                .to_string()
                .contains("Adding a torrent requires holding"),
            "{error}"
        );
        assert!(state.torrent_sessions.read().await.is_empty());
    }

    #[tokio::test]
    async fn force_removal_skips_the_incentive_guard_with_an_audit() {
        let state = Arc::new(AppState::new());
        let mut session =
            TorrentSession::new(test_metainfo(), "VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUT".into());
        session.record_download("VH6w62jDRYpYHjR2eJjFzJxRC4MQvvs93a6", 1);
        session
            .incentive_accounts
            .get_mut("VH6w62jDRYpYHjR2eJjFzJxRC4MQvvs93a6")
            .unwrap()
            .unpaid_satoshis = MIN_PAYMENT_SATS;
        let id = session.id.clone();
        state.torrent_sessions.write().await.add_session(session);

        let result = force_remove_torrent(State(Arc::clone(&state)), Path(id.clone())).await;
        assert!(result.is_ok(), "force removal must bypass the debt guard");
        assert!(state
            .torrent_sessions
            .read()
            .await
            .get_session(&id)
            .is_err());
    }

    #[tokio::test]
    async fn torrent_settings_apply_and_validate_the_encryption_mode() {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(AppState::new());
        let request = |mode: Option<&str>| TorrentSettingsRequest {
            download_dir: dir.path().to_string_lossy().into_owned(),
            download_limit_bytes_per_sec: 0,
            upload_limit_bytes_per_sec: 0,
            seed_ratio_target: 0.0,
            torrent_encryption: mode.map(str::to_string),
        };

        let response =
            set_torrent_settings(State(Arc::clone(&state)), Json(request(Some("require"))))
                .await
                .unwrap();
        assert_eq!(response.0.torrent_encryption, "require");
        assert_eq!(
            vtorrent_torrent::mse::mode(),
            vtorrent_torrent::mse::MseMode::Require
        );

        let response = set_torrent_settings(State(Arc::clone(&state)), Json(request(None)))
            .await
            .unwrap();
        assert_eq!(
            response.0.torrent_encryption, "require",
            "an omitted mode must not reset the policy"
        );

        let error = set_torrent_settings(State(Arc::clone(&state)), Json(request(Some("bogus"))))
            .await
            .expect_err("an unknown mode must be rejected");
        assert!(
            error.to_string().contains("off, prefer, or require"),
            "{error}"
        );
        assert_eq!(
            vtorrent_torrent::mse::mode(),
            vtorrent_torrent::mse::MseMode::Require
        );

        vtorrent_torrent::mse::set_mode(vtorrent_torrent::mse::MseMode::Off);
    }

    #[tokio::test]
    async fn move_torrent_session_moves_completed_data_and_updates_the_source() {
        use sha1::{Digest, Sha1};
        use vtorrent_torrent::engine_disk::{resume_file_path, write_piece_to_disk};

        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source");
        let destination = dir.path().join("destination");
        std::fs::create_dir_all(&source).unwrap();
        let metainfo = Metainfo {
            info_hash: [0x63; 20],
            name: "payload".into(),
            total_size: 4,
            piece_length: 4,
            piece_count: 1,
            pieces: vec![Sha1::digest(b"good").into()],
            announce: None,
            announce_list: Vec::new(),
            files: vec![TorrentFile {
                path: vec!["data".into()],
                length: 4,
                md5sum: None,
            }],
            created_at: None,
            comment: None,
            single_file: false,
            is_private: false,
        };
        assert!(write_piece_to_disk(&metainfo, &source, 0, b"good").await);
        let resume = resume_file_path(&source, &metainfo.info_hash);
        std::fs::write(&resume, [0x80]).unwrap();

        let state = Arc::new(AppState::new());
        let mut session =
            TorrentSession::new(metainfo, "VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUT".into());
        session.state = SessionState::Paused;
        let id = session.id.clone();
        state.torrent_sessions.write().await.add_session(session);
        state.torrent_sources.write().await.insert(
            id.clone(),
            TorrentSource {
                source_type: "file".into(),
                source: "test".into(),
                download_dir: Some(source.clone()),
            },
        );

        let moved = move_torrent_session(&state, &id, destination.to_str().unwrap())
            .await
            .unwrap();
        assert_eq!(moved, destination);
        assert_eq!(
            std::fs::read(destination.join("payload/data")).unwrap(),
            b"good"
        );
        assert!(!source.join("payload").exists());
        assert_eq!(
            state
                .torrent_sources
                .read()
                .await
                .get(&id)
                .unwrap()
                .download_dir
                .clone(),
            Some(destination.clone())
        );

        state
            .torrent_sessions
            .write()
            .await
            .get_session_mut(&id)
            .unwrap()
            .state = SessionState::Downloading;
        let error = move_torrent_session(&state, &id, destination.to_str().unwrap())
            .await
            .expect_err("a running session must be paused first");
        assert!(error.contains("Pause"), "{error}");
    }

    #[tokio::test]
    async fn sequential_download_requires_a_paused_session_and_persists() {
        let state = Arc::new(AppState::new());
        let mut session =
            TorrentSession::new(test_metainfo(), "VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUT".into());
        session.state = SessionState::Paused;
        let id = session.id.clone();
        state.torrent_sessions.write().await.add_session(session);

        set_torrent_sequential(&state, &id, true).await.unwrap();
        assert!(
            state
                .torrent_sessions
                .read()
                .await
                .get_session(&id)
                .unwrap()
                .sequential
        );

        state
            .torrent_sessions
            .write()
            .await
            .get_session_mut(&id)
            .unwrap()
            .state = SessionState::Downloading;
        let error = set_torrent_sequential(&state, &id, false)
            .await
            .expect_err("a running session must be paused first");
        assert!(error.contains("Pause"), "{error}");
        assert!(
            state
                .torrent_sessions
                .read()
                .await
                .get_session(&id)
                .unwrap()
                .sequential,
            "a rejected change must not alter the mode"
        );
    }

    #[tokio::test]
    async fn disabled_payments_still_guard_saved_debts_without_replaying_them() {
        use crate::incentive::{journal::JsonlJournal, ledger::IncentiveLedger};
        use vtorrent_torrent::incentive::{IncentiveJournal, PeerBandwidthAccount};

        let dir = tempfile::tempdir().unwrap();
        let ledger_path = dir.path().join("incentive-ledger.json");
        let journal_path = dir.path().join("incentive-journal.jsonl");
        let mut state = AppState::new();
        state.incentive_ledger_path = Some(ledger_path.clone());
        state.incentive_policy = Some(IncentivePolicy {
            incentive_payments_enabled: false,
            incentive_budget_sats: 100_000,
            incentive_payment_cap_sats: 20_000,
        });
        let state = Arc::new(state);
        let mut ids = Vec::new();
        for n in 1..=4 {
            let session = TorrentSession::new(metainfo_with_hash([n; 20]), "VWallet".into());
            ids.push(
                state
                    .torrent_sessions
                    .write()
                    .await
                    .add_session(session)
                    .unwrap(),
            );
        }
        let mut account = PeerBandwidthAccount::new("VPeer".into());
        account.unpaid_satoshis = MIN_PAYMENT_SATS - 1;
        let mut ledger = IncentiveLedger::default();
        ledger.add_account(&[1; 20], "VPeer", &account);
        ledger.debts[0].review_required = true;
        ledger.emitted_total = MIN_PAYMENT_SATS;
        ledger.save(&ledger_path).unwrap();
        account.unpaid_satoshis = MIN_PAYMENT_SATS;
        account.record_payment_broadcast([9; 32], MIN_PAYMENT_SATS);
        let journal = JsonlJournal::open(&journal_path).unwrap();
        journal
            .upsert([2; 20], "VPeer", account.receipt_epoch, &account)
            .unwrap();
        journal
            .upsert([3; 20], "VPeer", account.receipt_epoch, &account)
            .unwrap();
        journal
            .remove([3; 20], "VPeer", account.receipt_epoch)
            .unwrap();
        drop(journal);
        let mut bytes = std::fs::read(&journal_path).unwrap();
        bytes.extend_from_slice(b"{\"version\":");
        std::fs::write(&journal_path, &bytes).unwrap();

        for id in &ids[..2] {
            let result = remove_torrent(State(state.clone()), Path(id.clone())).await;
            assert!(
                matches!(result, Err(RpcError::BadRequest(_))),
                "removed a saved debt"
            );
        }
        assert!(remove_torrent(State(state.clone()), Path(ids[2].clone()))
            .await
            .is_ok());
        assert!(std::fs::read(&journal_path).unwrap() == bytes);
        assert!(state.torrent_sessions.read().await.journal().is_none());
        assert!(state.mempool.lock().await.get_transactions().is_empty());
        std::fs::write(&journal_path, b"bad record\n").unwrap();
        assert!(remove_torrent(State(state.clone()), Path(ids[3].clone()))
            .await
            .is_err());
        assert!(
            force_remove_torrent(State(state.clone()), Path(ids[3].clone()))
                .await
                .is_ok()
        );
        assert_eq!(state.torrent_sessions.read().await.list_sessions().len(), 2);
    }

    #[tokio::test]
    async fn removal_is_refused_when_the_ledger_guard_reports_debt() {
        let state = Arc::new(AppState::new());
        let session =
            TorrentSession::new(test_metainfo(), "VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUT".into());
        let id = session.id.clone();
        state.torrent_sessions.write().await.add_session(session);

        let guard: crate::state::TorrentRemovalGuard =
            Arc::new(|_| Err("outstanding ledger debt".into()));
        *state.torrent_removal_guard.lock().unwrap() = Some(guard);

        let result = remove_torrent(State(Arc::clone(&state)), Path(id.clone())).await;

        assert!(result.is_err(), "the ledger guard must block removal");
        assert!(
            state.torrent_sessions.read().await.get_session(&id).is_ok(),
            "the session must survive a refused removal"
        );
    }

    #[tokio::test]
    async fn torrent_state_round_trips_paused_sessions_and_settings() {
        let dir = tempfile::tempdir().unwrap();
        let state_path = dir.path().join("torrents.json");
        let mut state = AppState::new();
        state.torrent_state_path = Some(state_path.clone());
        *state.download_dir.write().await = dir.path().join("downloads");
        state.torrent_limits.set_rates(1024, 2048);
        *state.seed_ratio_target.write().await = 1.5;

        let uri = "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567&dn=persist-test";
        let magnet = vtorrent_torrent::metainfo::MagnetLink::parse(uri).unwrap();
        let metainfo = Metainfo::from_magnet_link(&magnet);
        let info_hash = metainfo.info_hash;
        let mut session =
            TorrentSession::new(metainfo, "VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUT".into());
        session.state = SessionState::Paused;
        session.sequential = true;
        let id = state
            .torrent_sessions
            .write()
            .await
            .add_session(session)
            .unwrap();
        state.torrent_sources.write().await.insert(
            id.clone(),
            TorrentSource {
                source_type: "magnet".into(),
                source: uri.into(),
                download_dir: Some(dir.path().join("downloads")),
            },
        );
        save_torrent_state(&state).await.unwrap();
        let raw = std::fs::read_to_string(&state_path).unwrap();
        assert!(raw.contains(uri));
        assert!(raw.contains("seed_ratio_target"));

        let mut restored = AppState::new();
        restored.torrent_state_path = Some(state_path);
        load_torrent_state(&restored).await.unwrap();

        let (restored_id, restored_hash, restored_state, restored_sequential) = {
            let sessions = restored.torrent_sessions.read().await;
            let list = sessions.list_sessions();
            assert_eq!(list.len(), 1);
            (
                list[0].id.clone(),
                list[0].metainfo.info_hash,
                list[0].state,
                list[0].sequential,
            )
        };
        assert_eq!(restored_hash, info_hash);
        assert_eq!(restored_state, SessionState::Paused);
        assert!(restored_sequential);
        assert_eq!(*restored.seed_ratio_target.read().await, 1.5);
        assert_eq!(restored.torrent_limits.download_rate(), 1024);
        assert_eq!(restored.torrent_limits.upload_rate(), 2048);
        assert_eq!(
            restored
                .torrent_sources
                .read()
                .await
                .get(&restored_id)
                .unwrap()
                .source,
            uri
        );
        assert!(restored.torrent_resume_on_unlock.read().await.is_empty());
    }

    #[tokio::test]
    async fn restored_sessions_wait_for_wallet_unlock() {
        let dir = tempfile::tempdir().unwrap();
        let state_path = dir.path().join("torrents.json");
        let mut state = AppState::new();
        state.torrent_state_path = Some(state_path.clone());
        *state.download_dir.write().await = dir.path().join("downloads");

        let uri = "magnet:?xt=urn:btih:89abcdef0123456789abcdef0123456789abcdef&dn=locked-test";
        let magnet = vtorrent_torrent::metainfo::MagnetLink::parse(uri).unwrap();
        let metainfo = Metainfo::from_magnet_link(&magnet);
        let session = TorrentSession::new(metainfo, "VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUT".into());
        let id = state
            .torrent_sessions
            .write()
            .await
            .add_session(session)
            .unwrap();
        state.torrent_sources.write().await.insert(
            id.clone(),
            TorrentSource {
                source_type: "magnet".into(),
                source: uri.into(),
                download_dir: Some(dir.path().join("downloads")),
            },
        );
        save_torrent_state(&state).await.unwrap();

        let mut restored = AppState::new();
        restored.torrent_state_path = Some(state_path);
        load_torrent_state(&restored).await.unwrap();

        let restored_id = {
            let sessions = restored.torrent_sessions.read().await;
            let list = sessions.list_sessions();
            assert_eq!(list.len(), 1);
            assert_eq!(list[0].state, SessionState::Paused);
            list[0].id.clone()
        };
        assert!(restored
            .torrent_resume_on_unlock
            .read()
            .await
            .contains(&restored_id));
    }

    pub(super) fn single_file_torrent_bytes(data: &[u8]) -> Vec<u8> {
        use sha1::{Digest, Sha1};
        let digest = Sha1::digest(data);
        let mut info = Vec::new();
        info.extend_from_slice(b"d6:lengthi");
        info.extend_from_slice(data.len().to_string().as_bytes());
        info.push(b'e');
        info.extend_from_slice(b"4:name8:test.bin");
        info.extend_from_slice(b"12:piece lengthi");
        info.extend_from_slice(data.len().to_string().as_bytes());
        info.push(b'e');
        info.extend_from_slice(b"6:pieces20:");
        info.extend_from_slice(&digest);
        info.push(b'e');
        let mut out = b"d4:info".to_vec();
        out.extend_from_slice(&info);
        out.push(b'e');
        out
    }

    #[tokio::test]
    async fn adopt_validates_paths_and_requires_an_absolute_torrent() {
        let state = AppState::new();
        assert!(validate_adopt_paths(&state, "test.torrent", None)
            .await
            .is_err());
        assert!(validate_adopt_paths(&state, "/missing/test.torrent", None)
            .await
            .is_err());
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.bin");
        std::fs::write(&path, b"x").unwrap();
        assert!(validate_adopt_paths(&state, path.to_str().unwrap(), None)
            .await
            .is_err());
    }

    #[tokio::test]
    async fn adopt_endpoint_verifies_and_adds_a_single_file_download() {
        let dir = tempfile::tempdir().unwrap();
        let download = dir.path().join("downloads");
        std::fs::create_dir_all(&download).unwrap();
        let data = b"good";
        std::fs::write(download.join("test.bin"), data).unwrap();
        let bytes = single_file_torrent_bytes(data);
        let metainfo = Metainfo::from_bytes(&bytes).unwrap();
        let torrent_path = dir.path().join("test.torrent");
        std::fs::write(&torrent_path, &bytes).unwrap();

        let mut state = AppState::new();
        state.torrent_state_path = Some(dir.path().join("torrents.json"));
        let state = Arc::new(state);
        let address = "VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k";
        *state.wallet_change_address.write().await = Some(address.into());
        *state.wallet_wif.write().await = Some(zeroize::Zeroizing::new(
            "WKDp3QTHd1wVakAcMe3MgHo4zz791x3x34awrvUpY5ojoqPWdFfS".into(),
        ));
        *state.wallet_unlock_expiry.write().await = Some(0);

        let response = adopt_torrent(
            State(Arc::clone(&state)),
            Json(AdoptTorrentRequest {
                torrent_path: torrent_path.to_string_lossy().into_owned(),
                download_dir: Some(download.to_string_lossy().into_owned()),
                wallet_address: Some(address.into()),
            }),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(response.adopted_pieces, 1);
        assert_eq!(response.info_hash, hex::encode(metainfo.info_hash));
        assert!(state
            .torrent_sessions
            .read()
            .await
            .get_session(&response.session_id)
            .is_ok());
        assert!(download
            .join(format!(".vtorrent-torrent-{}", response.info_hash))
            .is_file());
        assert!(dir
            .path()
            .join("torrents")
            .join(format!("{}.torrent", response.info_hash))
            .is_file());
    }

    #[test]
    fn partial_progress_is_retried() {
        assert_eq!(
            engine_step(
                false,
                Some((SessionState::Stopped, 524_288)),
                4_194_304,
                false,
                1
            ),
            EngineStep::Retry(2)
        );
    }

    #[test]
    fn progress_resets_the_retry_budget() {
        assert_eq!(
            engine_step(
                false,
                Some((SessionState::Stopped, 1_024)),
                4_096,
                true,
                MAX_ENGINE_ATTEMPTS
            ),
            EngineStep::Retry(2)
        );
    }

    #[test]
    fn a_complete_or_cancelled_session_stops() {
        assert_eq!(
            engine_step(false, Some((SessionState::Seeding, 4_096)), 4_096, false, 1),
            EngineStep::Done
        );
        assert_eq!(
            engine_step(true, Some((SessionState::Stopped, 1_024)), 4_096, false, 1),
            EngineStep::Done
        );
        assert_eq!(
            engine_step(false, Some((SessionState::Paused, 1_024)), 4_096, false, 1),
            EngineStep::Done
        );
        assert_eq!(engine_step(false, None, 4_096, false, 1), EngineStep::Done);
    }

    #[test]
    fn retry_delays_are_jittered_within_bounds() {
        let mut seen = std::collections::HashSet::new();
        for attempt in 1..=10 {
            let base = engine_retry_delay(attempt);
            let delay = engine_retry_delay_with_jitter(base, "session-a", attempt);
            let span = base / 5;
            assert!(
                (base - span..=base + span).contains(&delay),
                "{delay} vs {base}"
            );
            seen.insert(delay);
        }
        assert!(seen.len() > 1, "retries must not all use the same delay");
    }

    #[test]
    fn a_stalled_session_fails_after_the_budget() {
        assert_eq!(
            engine_step(
                false,
                Some((SessionState::Stopped, 0)),
                4_096,
                false,
                MAX_ENGINE_ATTEMPTS
            ),
            EngineStep::Fail
        );
    }
}
