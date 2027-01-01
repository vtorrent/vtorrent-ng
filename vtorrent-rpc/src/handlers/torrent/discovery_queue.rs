use super::*;
use crate::discovery::{Action, Listing, Session};
use std::collections::HashMap;
use tokio::sync::Mutex;
use vtorrent_torrent::metainfo::{MagnetLink, Metainfo};
use vtorrent_torrent::session::{SessionManager, MAX_TORRENT_SESSIONS};

#[derive(Default)]
pub struct DiscoverySessions {
    pub(super) dispatch: Mutex<()>,
    pub(super) save: Mutex<()>,
    origins: std::sync::Mutex<HashMap<String, Phase>>,
}

enum Phase {
    Paused,
    Waiting,
    Running {
        done: CancellationToken,
        finding: bool,
    },
}

#[cfg(target_os = "linux")]
struct Introduction<'a>(&'a DiscoverySessions, &'a str);

#[cfg(target_os = "linux")]
impl Drop for Introduction<'_> {
    fn drop(&mut self) {
        if let Some(Phase::Running { finding, .. }) = self.0.origins().get_mut(self.1) {
            *finding = false;
        }
    }
}

impl DiscoverySessions {
    #[cfg(target_os = "linux")]
    pub(crate) fn introducing<'a>(&'a self, id: &'a str) -> Result<impl Drop + 'a, String> {
        let mut origins = self.origins();
        let Some(Phase::Running { finding, .. }) = origins.get_mut(id) else {
            return Err("Discovery cancelled".into());
        };
        *finding = true;
        Ok(Introduction(self, id))
    }

    fn origins(&self) -> std::sync::MutexGuard<'_, HashMap<String, Phase>> {
        self.origins.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(super) fn contains(&self, id: &str) -> bool {
        self.origins().contains_key(id)
    }

    pub(super) fn paused(&self, id: &str) -> bool {
        matches!(self.origins().get(id), Some(Phase::Paused))
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn active(&self, id: &str) -> bool {
        matches!(self.origins().get(id), Some(Phase::Running { .. }))
    }

    pub(super) fn restore(&self, id: &str) {
        self.origins().insert(id.into(), Phase::Paused);
    }

    #[cfg(test)]
    pub(crate) fn running_for_test(&self, id: &str) {
        self.origins().insert(
            id.into(),
            Phase::Running {
                done: CancellationToken::new(),
                finding: false,
            },
        );
    }

    pub(super) fn begin(&self, id: &str) -> Result<Option<tokio_util::sync::DropGuard>, ()> {
        let mut origins = self.origins();
        let Some(phase) = origins.get_mut(id) else {
            return Ok(None);
        };
        if !matches!(phase, Phase::Waiting) {
            return Err(());
        }
        let done = CancellationToken::new();
        *phase = Phase::Running {
            done: done.clone(),
            finding: false,
        };
        Ok(Some(done.drop_guard()))
    }
}

pub(super) async fn expire_waiting(state: &AppState) {
    if state.discovery_sessions.origins().is_empty() {
        return;
    }
    let waiting: Vec<_> = state
        .torrent_queue
        .lock()
        .await
        .iter()
        .filter(|id| state.discovery_sessions.contains(id))
        .cloned()
        .collect();
    if waiting.is_empty() {
        return;
    }
    let eligible = state.is_wallet_unlocked().await
        && crate::handlers::wallet::require_vtr_holding(state, "Downloading a torrent")
            .await
            .is_ok();
    let mut queue = state.torrent_queue.lock().await;
    let mut sessions = state.torrent_sessions.write().await;
    queue.retain(|id| {
        if !waiting.contains(id) || (eligible && state.discovery.pending(id)) {
            return true;
        }
        state.discovery.cancel(id);
        if let Ok(s) = sessions.get_session_mut(id) {
            if s.state == SessionState::Waiting {
                state.discovery_sessions.restore(id);
                s.state = SessionState::Paused;
                s.error = Some("Discovery authorization expired".into());
            }
        }
        false
    });
}

#[cfg(all(test, target_os = "linux"))]
#[tokio::test]
async fn discovery_status_tracks_only_the_live_introduction() {
    let state = AppState::new();
    let session = TorrentSession::new(super::tests::test_metainfo(), String::new());
    let id = session.id.clone();
    state
        .torrent_sessions
        .write()
        .await
        .add_session(session)
        .unwrap();
    let sessions = &state.discovery_sessions;
    sessions.origins().insert(id.clone(), Phase::Waiting);
    assert!(!sessions.active(&id));
    let _run = sessions.begin(&id).unwrap().unwrap();
    assert!(sessions.active(&id));
    assert_eq!(discovery_sessions(&state).await[0].status, "queued");
    let active = sessions.introducing(&id).unwrap();
    assert_eq!(discovery_sessions(&state).await[0].status, "Finding a seed");
    drop(active);
    assert_eq!(discovery_sessions(&state).await[0].status, "queued");
    sessions.restore(&id);
    assert!(!sessions.active(&id));
    assert!(sessions.introducing(&id).is_err());
}

pub(super) async fn prune_removed(state: &AppState) {
    let sessions = state.torrent_sessions.read().await;
    state.discovery_sessions.origins().retain(|id, _| {
        if sessions.get_session(id).is_ok() {
            return true;
        }
        state.discovery.cancel(id);
        false
    });
}

pub async fn discovery_sessions(state: &AppState) -> Vec<Session> {
    let sessions = state.torrent_sessions.read().await;
    let origins = state.discovery_sessions.origins();
    sessions
        .list_sessions()
        .iter()
        .filter_map(|s| {
            let phase = origins.get(&s.id)?;
            let status = match phase {
                Phase::Running { finding: true, .. } => "Finding a seed".into(),
                Phase::Waiting => "queued".into(),
                _ => s
                    .error
                    .clone()
                    .unwrap_or_else(|| s.state.to_string().to_lowercase()),
            };
            Some(Session {
                session_id: s.id.clone(),
                info_hash: hex::encode(s.metainfo.info_hash),
                status,
            })
        })
        .collect()
}

pub(super) async fn lookup(
    state: &AppState,
    id: &str,
    cancel: &CancellationToken,
) -> Result<vtorrent_torrent::engine::DiscoveryPeer, String> {
    let address = {
        let sessions = state.torrent_sessions.read().await;
        let session = sessions
            .get_session(id)
            .map_err(|_| "Missing Discover session")?;
        if session.state != SessionState::Queued
            || session.metainfo.is_private
            || !session.metainfo.all_trackers().is_empty()
        {
            return Err("Ineligible Discover session".into());
        }
        session.wallet_address.clone()
    };
    torrent_signer(state, &address)
        .await
        .map_err(|_| "Wallet locked or holding unavailable")?;
    tokio::select! {
        biased;
        _=cancel.cancelled()=>Err("Discovery cancelled".into()),
        result=state.discovery.lookup(state,id)=>result,
    }
}

pub(super) async fn finish(state: &AppState, id: &str, reason: Option<String>) {
    state.discovery.cancel(id);
    {
        let mut sessions = state.torrent_sessions.write().await;
        let Ok(s) = sessions.get_session_mut(id) else {
            return;
        };
        let mut origins = state.discovery_sessions.origins();
        if !matches!(origins.get(id), Some(Phase::Running { .. })) {
            return;
        }
        if s.can_seed() {
            origins.remove(id);
        } else {
            s.state = SessionState::Paused;
            s.download_speed = 0;
            s.upload_speed = 0;
            s.error = Some(reason.unwrap_or_else(|| "Discover transfer incomplete".into()));
            origins.insert(id.into(), Phase::Paused);
        }
    }
    if let Err(error) = save_torrent_state(state).await {
        tracing::warn!("Could not persist Discover result: {error}")
    }
}

pub(super) async fn accepted_sidecar(state: &AppState, id: &str, path: &std::path::Path) -> bool {
    let Some(info) = std::fs::read(path)
        .ok()
        .and_then(|raw| Metainfo::from_bytes(&raw).ok())
    else {
        return false;
    };
    !info.is_private
        && info.all_trackers().is_empty()
        && state
            .torrent_sessions
            .read()
            .await
            .get_session(id)
            .is_ok_and(|s| s.metainfo.info_hash == info.info_hash && !s.metainfo.pieces.is_empty())
}

fn check_capacity(sessions: &SessionManager, hash: [u8; 20]) -> Result<(), String> {
    let live = sessions.list_sessions();
    if live.iter().any(|s| s.metainfo.info_hash == hash) {
        return Err("Torrent is already added".into());
    }
    if live.iter().filter(|s| !s.state.is_terminal()).count() >= MAX_TORRENT_SESSIONS {
        return Err("Too many active torrent sessions".into());
    }
    Ok(())
}

fn destination(path: PathBuf) -> Result<PathBuf, String> {
    if path.as_os_str().is_empty() || path.is_symlink() {
        return Err("Invalid download directory".into());
    }
    std::fs::create_dir_all(&path).map_err(|_| "Cannot create download directory")?;
    path.canonicalize()
        .map_err(|_| "Cannot resolve download directory".into())
}

struct Reservation<'a> {
    state: &'a AppState,
    id: &'a str,
    committed: bool,
}
impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        if !self.committed {
            self.state.discovery.cancel(self.id)
        }
    }
}

async fn reserve<'a>(
    state: &'a AppState,
    id: &'a str,
    listing: &Listing,
) -> Result<Reservation<'a>, String> {
    let reservation = Reservation {
        state,
        id,
        committed: false,
    };
    state.discovery.reserve(state, listing, id).await?;
    Ok(reservation)
}

async fn add(
    state: &AppState,
    listing: Listing,
    address: String,
    dir: Option<String>,
) -> Result<(), String> {
    let mut hash = [0; 20];
    hex::decode_to_slice(&listing.info_hash, &mut hash).map_err(|_| "Invalid info hash")?;
    let address = torrent_signer(state, &address)
        .await
        .map_err(|e| e.to_string())?;
    let download_dir = destination(match dir {
        Some(path) if PathBuf::from(&path).is_absolute() => PathBuf::from(path),
        Some(_) => return Err("download_dir must be absolute".into()),
        None => state.download_dir.read().await.clone(),
    })?;
    {
        let sessions = state.torrent_sessions.read().await;
        check_capacity(&sessions, hash)?;
    }
    let source = format!("magnet:?xt=urn:btih:{}", hex::encode(hash));
    let magnet = MagnetLink::parse(&source).map_err(|e| e.to_string())?;
    let mut session = TorrentSession::new(Metainfo::from_magnet_link(&magnet), address);
    session.state = SessionState::Waiting;
    let id = session.id.clone();
    let mut reservation = reserve(state, &id, &listing).await?;
    let mut queue = state.torrent_queue.lock().await;
    let mut sessions = state.torrent_sessions.write().await;
    let mut sources = state.torrent_sources.write().await;
    check_capacity(&sessions, hash)?;
    sessions
        .add_session(session)
        .ok_or("Too many torrent sessions")?;
    sources.insert(
        id.clone(),
        TorrentSource {
            source_type: "magnet".into(),
            source,
            download_dir: Some(download_dir),
        },
    );
    state
        .discovery_sessions
        .origins()
        .insert(id.clone(), Phase::Waiting);
    queue.push_back(id.clone());
    reservation.committed = true;
    Ok(())
}

pub(super) async fn stop(state: &AppState, id: &str) {
    let done = {
        let mut origins = state.discovery_sessions.origins();
        let Some(phase) = origins.get_mut(id) else {
            return;
        };
        match std::mem::replace(phase, Phase::Paused) {
            Phase::Running { done, .. } => Some(done),
            _ => None,
        }
    };
    state.discovery.cancel(id);
    if let Some(cancel) = state.torrent_cancels.write().await.remove(id) {
        cancel.cancel()
    }
    if let Some(done) = done {
        done.cancelled().await
    }
    if let Ok(session) = state.torrent_sessions.write().await.get_session_mut(id) {
        session.state = SessionState::Paused;
        session.download_speed = 0;
        session.upload_speed = 0;
    }
}

fn tracker_source(
    state: &AppState,
    session: &TorrentSession,
    tracker: &str,
) -> Result<(String, String), String> {
    let hash = &session.metainfo.info_hash;
    if session.metainfo.pieces.is_empty() {
        return Ok((
            "magnet".into(),
            format!("magnet:?xt=urn:btih:{}&tr={tracker}", hex::encode(hash)),
        ));
    }
    let path = state
        .torrent_state_path
        .as_ref()
        .and_then(|p| p.parent())
        .ok_or("Missing torrent state")?
        .join("torrents")
        .join(format!("{}.torrent", hex::encode(hash)));
    let raw = std::fs::read(path).map_err(|_| "Missing torrent metadata")?;
    let info =
        vtorrent_torrent::metainfo::info_dict_bytes(&raw).ok_or("Invalid torrent metadata")?;
    let mut bytes = format!("d8:announce{}:{tracker}4:info", tracker.len()).into_bytes();
    bytes.extend_from_slice(info);
    bytes.push(b'e');
    let parsed = Metainfo::from_bytes(&bytes).map_err(|_| "Invalid torrent metadata")?;
    if parsed.info_hash != *hash || parsed.is_private {
        return Err("Mismatched torrent metadata".into());
    }
    let path =
        write_torrent_sidecar(state, hash, &bytes).ok_or("Cannot persist tracker override")?;
    Ok(("file".into(), path))
}

enum Restart {
    Retry(Listing),
    Tracker(String),
}

async fn restart(state: &AppState, id: &str, action: Restart) -> Result<(), String> {
    if !state.discovery_sessions.contains(id) {
        return Err("Not a Discover session".into());
    }
    let address = {
        let sessions = state.torrent_sessions.read().await;
        let s = sessions
            .get_session(id)
            .map_err(|_| "Missing Discover session")?;
        if s.is_complete() || s.metainfo.is_private || !s.metainfo.all_trackers().is_empty() {
            return Err("Ineligible Discover session".into());
        }
        if let Restart::Retry(listing) = &action {
            if s.state != SessionState::Paused
                || hex::encode(s.metainfo.info_hash) != listing.info_hash
            {
                return Err("Select the matching paused Discover session".into());
            }
        }
        s.wallet_address.clone()
    };
    torrent_signer(state, &address)
        .await
        .map_err(|e| e.to_string())?;
    destination(session_download_dir(state, id).await)?;
    let mut reservation = match &action {
        Restart::Retry(listing) => Some(reserve(state, id, listing).await?),
        Restart::Tracker(_) => {
            stop(state, id).await;
            None
        }
    };
    let mut queue = state.torrent_queue.lock().await;
    let mut sessions = state.torrent_sessions.write().await;
    let s = sessions
        .get_session_mut(id)
        .map_err(|_| "Missing Discover session")?;
    if s.state != SessionState::Paused || s.is_complete() {
        return Err("Discover session changed".into());
    }
    let mut sources = state.torrent_sources.write().await;
    let source = sources.get_mut(id).ok_or("Missing torrent source")?;
    if let Restart::Tracker(tracker) = action {
        (source.source_type, source.source) = tracker_source(state, s, &tracker)?;
        s.metainfo.announce = Some(tracker);
        state.discovery_sessions.origins().remove(id);
    } else if let Some(r) = &mut reservation {
        state
            .discovery_sessions
            .origins()
            .insert(id.into(), Phase::Waiting);
        r.committed = true;
    }
    s.state = SessionState::Waiting;
    s.error = None;
    if !queue.iter().any(|queued| queued == id) {
        queue.push_back(id.into())
    }
    Ok(())
}

pub async fn discovery_action(state: &Arc<AppState>, action: Action) -> Result<(), String> {
    let dispatch = state.discovery_sessions.dispatch.lock().await;
    if state.torrent_tasks.is_closed() {
        return Err("Torrent service stopped".into());
    }
    match action {
        Action::Add {
            listing,
            wallet_address,
            download_dir,
        } => add(state, listing, wallet_address, download_dir).await?,
        Action::Retry {
            listing,
            session_id,
        } => restart(state, &session_id, Restart::Retry(listing)).await?,
        Action::Tracker {
            session_id,
            tracker,
        } => {
            let tracker = tracker.trim();
            if !vtorrent_torrent::tracker::is_plain_tracker_url(tracker)
                || vtorrent_torrent::tracker::validate_tracker_url(tracker).is_err()
            {
                return Err("Invalid tracker URL".into());
            }
            restart(state, &session_id, Restart::Tracker(tracker.into())).await?;
        }
        _ => return Err("Expected a Discover download action".into()),
    }
    if let Err(error) = save_torrent_state(state).await {
        tracing::warn!("Could not persist Discover session: {error}")
    }
    drop(dispatch);
    pump_torrent_queue(state).await;
    Ok(())
}
