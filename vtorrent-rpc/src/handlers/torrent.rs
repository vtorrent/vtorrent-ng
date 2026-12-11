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
use vtorrent_torrent::session::SessionState;

pub async fn list_torrent_sessions(
    State(state): State<Arc<AppState>>,
) -> RpcResult<Json<Vec<TorrentSessionResponse>>> {
    let sessions = state.torrent_sessions.read().await;
    let result: Vec<TorrentSessionResponse> = sessions
        .list_sessions()
        .iter()
        .map(|s| {
            let summary = s.incentive_summary();
            TorrentSessionResponse {
                id: s.id.clone(),
                name: s.metainfo.name.clone(),
                info_hash: hex::encode(s.metainfo.info_hash),
                state: s.state.to_string(),
                progress: s.progress(),
                size_bytes: s.metainfo.total_size,
                downloaded_bytes: s.bytes_downloaded,
                uploaded_bytes: s.bytes_uploaded,
                download_speed: s.download_speed,
                upload_speed: s.upload_speed,
                peer_count: s.peers.len(),
                vtr_earned_satoshis: summary.total_earned_satoshis,
                vtr_paid_satoshis: summary.total_paid_satoshis,
                vtr_pending_earned_satoshis: summary.pending_earned_satoshis,
                vtr_pending_owed_satoshis: summary.pending_owed_satoshis,
                vtr_settled_earned_satoshis: summary.total_earned_satoshis,
                vtr_settled_paid_satoshis: summary.total_paid_satoshis,
            }
        })
        .collect();

    Ok(Json(result))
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
    }))
}

pub async fn set_torrent_settings(
    State(state): State<Arc<AppState>>,
    Json(req): Json<TorrentSettingsRequest>,
) -> RpcResult<Json<TorrentSettingsResponse>> {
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
    *state.seed_ratio_target.write().await = req.seed_ratio_target.clamp(0.0, 100.0);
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
fn resolve_torrent_wallet_address(requested: &str, hot: Option<&str>) -> Result<String, String> {
    let requested = requested.trim();
    if requested.is_empty() {
        return hot.map(str::to_owned).ok_or_else(|| {
            "wallet is locked or no wallet is imported; unlock/import a wallet before adding a torrent"
                .to_string()
        });
    }
    match hot {
        Some(hot) if requested == hot => Ok(requested.to_owned()),
        Some(_) => Err(
            "wallet_address must match the unlocked hot wallet; unlock that wallet or omit wallet_address"
                .to_string(),
        ),
        None => Err(
            "wallet is locked or no wallet is imported; unlock/import the wallet that owns wallet_address so receipts can be signed"
                .to_string(),
        ),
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
    source_type: String,
    source: String,
    wallet_address: String,
    #[serde(default)]
    download_dir: String,
    #[serde(default)]
    paused: bool,
    #[serde(default)]
    created_at: u64,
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
            sessions.push(PersistedTorrentSession {
                source_type: source.source_type.clone(),
                source: source.source.clone(),
                wallet_address: session.wallet_address.clone(),
                download_dir: source
                    .download_dir
                    .as_ref()
                    .map(|dir| dir.to_string_lossy().to_string())
                    .unwrap_or_default(),
                paused: matches!(
                    session.state,
                    SessionState::Paused | SessionState::Stopped | SessionState::Error
                ),
                created_at: session.created_at,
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
        let wait_for_unlock = !unlocked && !entry.paused;
        let mut session = TorrentSession::new(metainfo.clone(), entry.wallet_address);
        if entry.created_at > 0 {
            session.created_at = entry.created_at;
        }
        if entry.paused || wait_for_unlock {
            session.state = SessionState::Paused;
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
        if wait_for_unlock {
            state
                .torrent_resume_on_unlock
                .write()
                .await
                .insert(session_id.clone());
        } else if !entry.paused {
            let cancel = CancellationToken::new();
            state
                .torrent_cancels
                .write()
                .await
                .insert(session_id.clone(), cancel.clone());
            spawn_torrent_engine(state.clone(), session_id.clone(), download_dir, cancel).await;
        }
        tracing::info!(
            session = %session_id,
            info_hash = %hex::encode(info_hash),
            paused = entry.paused || wait_for_unlock,
            "Restored torrent session"
        );
    }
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

/// Spawn the download/seed engine for a session and register it with the
/// inbound seeder when it completes. Shared by the daemon RPC and the desktop
/// Tauri commands so pause/resume/add all use the same completion path.
pub async fn spawn_torrent_engine(
    state: AppState,
    session_id: String,
    download_dir: PathBuf,
    cancel: CancellationToken,
) {
    let sessions = Arc::clone(&state.torrent_sessions);
    // If inbound seeding is enabled, publish this torrent as soon as the
    // engine completes. The engine flips the session to `Seeding` and returns,
    // so registration has to happen outside it. Read the seeder after the
    // engine finishes so toggling seeding on mid-download still registers.
    let seeder_slot = Arc::clone(&state.torrent_seeder);
    let seeder_session_id = session_id.clone();
    let seeder_download_dir = download_dir.clone();
    let limits = Arc::clone(&state.torrent_limits);
    let seed_ratio_target = Arc::clone(&state.seed_ratio_target);
    let local_wif = state.wallet_wif.read().await.clone();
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
    tokio::spawn(async move {
        // Adoption is best effort and runs in the engine task so adding a
        // torrent returns without hashing a large existing download.
        let adopt_metainfo = {
            let guard = engine_sessions.read().await;
            guard
                .get_session(&sid)
                .ok()
                .map(|session| session.metainfo.clone())
        };
        if let Some(metainfo) = adopt_metainfo.as_ref() {
            if !metainfo.name.is_empty() {
                match vtorrent_torrent::engine_disk::adopt_existing_torrent(metainfo, &download_dir)
                    .await
                {
                    Ok(()) => tracing::info!(
                        info_hash = %hex::encode(metainfo.info_hash),
                        "Adopted existing torrent data"
                    ),
                    Err(error) if error.kind() == std::io::ErrorKind::InvalidData => {
                        match vtorrent_torrent::engine_disk::adopt_partial_torrent(
                            metainfo,
                            &download_dir,
                        )
                        .await
                        {
                            Ok(0) => {}
                            Ok(verified) => tracing::info!(
                                info_hash = %hex::encode(metainfo.info_hash),
                                verified,
                                "Adopted verified pieces from a partial torrent"
                            ),
                            Err(error) => tracing::debug!(
                                info_hash = %hex::encode(metainfo.info_hash),
                                "Partial torrent data was not adopted: {error}"
                            ),
                        }
                    }
                    Err(error) => tracing::debug!(
                        info_hash = %hex::encode(metainfo.info_hash),
                        "Existing torrent data was not adopted: {error}"
                    ),
                }
            }
        }

        // A torrent added immediately after node start can race the engine's
        // tracker/listener setup, and a tracker can briefly return no peers.
        // Retry a zero-progress session with backoff before surfacing a
        // terminal error; otherwise it could sit silently `Stopped`.
        const MAX_ATTEMPTS: u32 = 6;
        let mut attempt = 0;
        loop {
            attempt += 1;
            vtorrent_torrent::engine::run_engine(
                sid.clone(),
                engine_sessions.clone(),
                download_dir.clone(),
                Arc::clone(&limits),
                Arc::clone(&seed_ratio_target),
                cancel.clone(),
                local_wif.clone(),
                metadata_path.clone(),
            )
            .await;
            // A magnet that fetched BEP-9 metadata now has a raw `.torrent`
            // sidecar; switch the persisted source to it so a restart does not
            // re-fetch the metadata.
            if let Some(path) = metadata_path.as_ref() {
                if path.exists() {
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
            let state_now = {
                let guard = engine_sessions.read().await;
                guard
                    .get_session(&sid)
                    .ok()
                    .map(|session| (session.state, session.bytes_downloaded))
            };
            let retry = attempt < MAX_ATTEMPTS
                && !cancel.is_cancelled()
                && matches!(
                    state_now,
                    Some((SessionState::Queued | SessionState::Stopped, 0))
                );
            if !retry {
                if !cancel.is_cancelled()
                    && matches!(
                        state_now,
                        Some((SessionState::Queued | SessionState::Stopped, _))
                    )
                {
                    let mut guard = engine_sessions.write().await;
                    if let Ok(session) = guard.get_session_mut(&sid) {
                        session.state = SessionState::Error;
                        session.error = Some(
                            "torrent engine stopped before starting; resume or re-add the torrent"
                                .into(),
                        );
                    }
                }
                break;
            }
            let delay = match attempt {
                1 => 2,
                2 => 5,
                3 => 10,
                4 => 20,
                _ => 30,
            };
            tracing::warn!(
                session = %sid,
                attempt,
                delay_secs = delay,
                "Torrent engine returned before making progress; retrying"
            );
            tokio::time::sleep(std::time::Duration::from_secs(delay)).await;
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
            // Registering the captured stub would report a seed that serves
            // nothing (and a failed magnet has total_size 0, which would make
            // `is_complete` trivially true).
            let completed = {
                let guard = engine_sessions.read().await;
                guard
                    .get_session(&seeder_session_id)
                    .ok()
                    .and_then(|session| {
                        let metainfo = &session.metainfo;
                        let usable = session.is_complete()
                            && metainfo.total_size > 0
                            && metainfo.piece_count > 0
                            && metainfo.pieces.len() == metainfo.piece_count as usize;
                        usable.then(|| metainfo.clone())
                    })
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
                    // A DELETE can land between the completeness check and the
                    // registration. Undo the entry if the session is already gone.
                    if engine_sessions
                        .read()
                        .await
                        .get_session(&seeder_session_id)
                        .is_ok()
                    {
                        tracing::info!(
                            info_hash = %hex::encode(info_hash),
                            "Torrent complete; now serving it to inbound peers"
                        );
                    } else {
                        seeder
                            .unregister_session(&info_hash, &seeder_session_id)
                            .await;
                    }
                } else {
                    tracing::debug!(
                        info_hash = %hex::encode(info_hash),
                        "A newer session is already serving this torrent"
                    );
                }
            }
        }
    });
}

/// Pause a live torrent session. Cancelling the engine preserves the resume
/// bitfield; the engine's final state update must not overwrite `Paused`.
pub async fn pause_torrent_session(state: &AppState, id: &str) -> Result<(), String> {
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
    if let Some(seeder) = state.torrent_seeder.read().await.clone() {
        seeder.unregister_session(&info_hash, id).await;
    }
    if let Some(cancel) = state.torrent_cancels.write().await.remove(id) {
        cancel.cancel();
    }
    if let Err(error) = save_torrent_state(state).await {
        tracing::warn!("Could not persist paused torrent state: {error}");
    }
    Ok(())
}

/// Resume a paused session from its persisted resume bitfield.
pub async fn resume_torrent_session(state: &AppState, id: &str) -> Result<(), String> {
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
        let mut sessions = state.torrent_sessions.write().await;
        let session = sessions
            .get_session_mut(id)
            .map_err(|_| format!("Session {id} not found"))?;
        if session.state != SessionState::Paused {
            return Err("Torrent is not paused".into());
        }
        session.state = SessionState::Queued;
        session.error = None;
    }
    let cancel = CancellationToken::new();
    state
        .torrent_cancels
        .write()
        .await
        .insert(id.to_string(), cancel.clone());
    spawn_torrent_engine(state.clone(), id.to_string(), download_dir, cancel).await;
    if let Err(error) = save_torrent_state(state).await {
        tracing::warn!("Could not persist resumed torrent state: {error}");
    }
    Ok(())
}

pub async fn add_torrent(
    State(state): State<Arc<AppState>>,
    Json(req): Json<AddTorrentRequest>,
) -> RpcResult<Json<AddTorrentResponse>> {
    use base64::Engine as _;
    use vtorrent_torrent::metainfo::{MagnetLink, Metainfo};
    use vtorrent_torrent::session::TorrentSession;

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

    let info_hash = hex::encode(metainfo.info_hash);
    let name = metainfo.name.clone();
    // Receipts are signed with this wallet and addressed back to it. A locked
    // hot wallet has an address but no signing key; accepting the address would
    // produce receipts the engine can never sign. Require the live key here.
    if !state.is_wallet_unlocked().await {
        return Err(RpcError::BadRequest(
            "wallet is locked or no wallet is imported; unlock the wallet before adding a torrent"
                .into(),
        ));
    }
    let requested_address = req.wallet_address.trim();
    let hot_address = state.wallet_change_address.read().await.clone();
    let wallet_address = resolve_torrent_wallet_address(requested_address, hot_address.as_deref())
        .map_err(RpcError::BadRequest)?;
    vtorrent_core::address::validate_p2pkh(&wallet_address)
        .map_err(|error| RpcError::BadRequest(format!("invalid wallet_address: {error}")))?;
    let live_wif = state.wallet_wif.read().await.clone();
    if live_wif.is_none() {
        return Err(RpcError::BadRequest(
            "wallet signing key is not loaded; unlock the wallet before adding a torrent".into(),
        ));
    }
    let session = TorrentSession::new(metainfo.clone(), wallet_address);
    let session_id = {
        let mut sessions = state.torrent_sessions.write().await;
        // The seeder registry is keyed by info-hash; two sessions for the same
        // torrent would alias one registry entry and make deletion ambiguous.
        let duplicate = sessions
            .list_sessions()
            .iter()
            .any(|existing| existing.metainfo.info_hash == metainfo.info_hash);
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
            source_type: req.source_type.clone(),
            source: persisted_source,
            download_dir: Some(download_dir.clone()),
        },
    );
    if let Err(error) = save_torrent_state(&state).await {
        tracing::warn!("Could not persist torrent state: {error}");
    }

    // Spawn the download engine for this session.
    let cancel = CancellationToken::new();
    state
        .torrent_cancels
        .write()
        .await
        .insert(session_id.clone(), cancel.clone());
    spawn_torrent_engine((*state).clone(), session_id.clone(), download_dir, cancel).await;

    Ok(Json(AddTorrentResponse {
        session_id,
        info_hash,
        name,
    }))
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
        .clone();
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
    drop(sessions);
    if let Some(cancel) = state.torrent_cancels.write().await.remove(id) {
        cancel.cancel();
    }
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

    fn test_metainfo() -> Metainfo {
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

    #[test]
    fn torrent_wallet_address_must_match_the_unlocked_hot_wallet() {
        let hot = "VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUT";
        let other = "VH6w62jDRYpYHjR2eJjFzJxRC4MQvvs93a6";
        assert_eq!(resolve_torrent_wallet_address("", Some(hot)).unwrap(), hot);
        assert_eq!(resolve_torrent_wallet_address(hot, Some(hot)).unwrap(), hot);
        assert!(
            resolve_torrent_wallet_address(other, Some(hot)).is_err(),
            "a foreign address would produce receipts the hot key cannot sign"
        );
        assert!(
            resolve_torrent_wallet_address(other, None).is_err(),
            "ownership cannot be checked while the wallet is locked"
        );
        assert!(resolve_torrent_wallet_address("", None).is_err());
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

        let (restored_id, restored_hash, restored_state) = {
            let sessions = restored.torrent_sessions.read().await;
            let list = sessions.list_sessions();
            assert_eq!(list.len(), 1);
            (
                list[0].id.clone(),
                list[0].metainfo.info_hash,
                list[0].state,
            )
        };
        assert_eq!(restored_hash, info_hash);
        assert_eq!(restored_state, SessionState::Paused);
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
}
