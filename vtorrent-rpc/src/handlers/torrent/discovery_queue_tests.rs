use super::*;

const ADDRESS: &str = "VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUT";
const URI: &str = "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567";

async fn unlock(state: &AppState) {
    let wif = vtorrent_core::keys::PrivateKey::from_bytes([4; 32], true)
        .unwrap()
        .to_wif(198);
    *state.wallet_change_address.write().await = Some(ADDRESS.into());
    *state.wallet_wif.write().await = Some(zeroize::Zeroizing::new(wif));
    *state.wallet_unlock_expiry.write().await = Some(0);
}

fn listing() -> crate::discovery::Listing {
    crate::discovery::Listing {
        network: "testnet".into(),
        block_hash: "ab".repeat(32),
        txid: "cd".repeat(32),
        info_hash: URI.split(':').next_back().unwrap().into(),
    }
}

#[tokio::test]
async fn discovery_queue_no_generic_promotion_or_partial_admission() {
    use crate::discovery::Action;
    let dir = tempfile::tempdir().unwrap();
    let (state, id) = restored(dir.path(), false).await;
    unlock(&state).await;
    let err = discovery_action(
        &state,
        Action::Retry {
            listing: listing(),
            session_id: id,
        },
    )
    .await
    .unwrap_err();
    assert!(err.contains("Discover"), "{err}");
    let add = |listing| Action::Add {
        listing,
        wallet_address: ADDRESS.into(),
        download_dir: None,
    };
    let err = discovery_action(&state, add(listing())).await.unwrap_err();
    assert!(err.contains("already added"), "{err}");
    let mut other = listing();
    other.info_hash = "ff".repeat(20);
    assert!(discovery_action(&state, add(other)).await.is_err());
    assert!(discovery_sessions(&state).await.is_empty());
    assert_eq!(state.torrent_sessions.read().await.len(), 1);
    assert_eq!(state.torrent_sources.read().await.len(), 1);
    assert!(state.torrent_queue.lock().await.is_empty());
}

#[tokio::test]
async fn discovery_queue_tracker_override_keeps_progress_and_clears_marker() {
    let dir = tempfile::tempdir().unwrap();
    let (state, id) = restored(dir.path(), true).await;
    unlock(&state).await;
    let tracker = |url: &str| crate::discovery::Action::Tracker {
        session_id: id.clone(),
        tracker: url.into(),
    };
    assert!(discovery_action(&state, tracker("file:///tmp/rejected"))
        .await
        .is_err());
    assert_eq!(discovery_sessions(&state).await.len(), 1);
    {
        let mut sessions = state.torrent_sessions.write().await;
        sessions
            .add_session(TorrentSession::new(
                super::tests::test_metainfo(),
                ADDRESS.into(),
            ))
            .unwrap();
        sessions.get_session_mut(&id).unwrap().bytes_downloaded = 123;
    }
    let url = "https://tracker.invalid/announce";
    discovery_action(&state, tracker(url)).await.unwrap();
    assert!(discovery_sessions(&state).await.is_empty());
    let sessions = state.torrent_sessions.read().await;
    assert_eq!(sessions.len(), 2);
    let session = sessions.get_session(&id).unwrap();
    assert_eq!(session.state, SessionState::Waiting);
    assert_eq!(session.bytes_downloaded, 123);
    assert_eq!(session.metainfo.all_trackers(), [url]);
    let source = &state.torrent_sources.read().await[&id].source;
    assert_eq!(
        vtorrent_torrent::metainfo::MagnetLink::parse(source)
            .unwrap()
            .trackers,
        [url]
    );
    assert_eq!(state.torrent_queue.lock().await.len(), 1);
}

async fn restored(dir: &std::path::Path, discover: bool) -> (Arc<AppState>, String) {
    let mut state = AppState::new();
    state.max_active_downloads = 1;
    let path = dir.join("torrents.json");
    let mut entry =
        json!({"source_type":"magnet", "source":URI, "wallet_address":ADDRESS, "paused":true});
    if discover {
        entry["discover_origin"] = json!(true);
    }
    std::fs::write(
        &path,
        json!({"download_dir":dir, "sessions":[entry]}).to_string(),
    )
    .unwrap();
    state.torrent_state_path = Some(path);
    load_torrent_state(&state).await.unwrap();
    let id = state.torrent_sessions.read().await.list_sessions()[0]
        .id
        .clone();
    (Arc::new(state), id)
}

#[tokio::test]
async fn discovery_queue_persists_waiting_as_paused_without_authority() {
    let dir = tempfile::tempdir().unwrap();
    let (state, id) = restored(dir.path(), true).await;
    state
        .torrent_sessions
        .write()
        .await
        .get_session_mut(&id)
        .unwrap()
        .state = SessionState::Waiting;
    save_torrent_state(&state).await.unwrap();
    let path = state.torrent_state_path.clone().unwrap();
    let saved: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let entry = &saved["sessions"][0];
    assert_eq!(entry["paused"], true);
    assert_eq!(entry["waiting"], false);
    assert_eq!(entry["discover_origin"], true);
    assert_eq!(entry["source"], URI);
    let mut restarted = AppState::new();
    restarted.torrent_state_path = Some(path);
    load_torrent_state(&restarted).await.unwrap();
    assert!(restarted.torrent_resume_on_unlock.read().await.is_empty());
    assert!(restarted.torrent_queue.lock().await.is_empty());
    let id = restarted.torrent_sessions.read().await.list_sessions()[0]
        .id
        .clone();
    assert!(resume_torrent_session(&restarted, &id).await.is_err());
}

#[tokio::test]
async fn discovery_queue_revoked_while_slots_full() {
    let dir = tempfile::tempdir().unwrap();
    let (mut state, id) = restored(dir.path(), true).await;
    Arc::get_mut(&mut state).unwrap().max_active_downloads = 1;
    let mut sessions = state.torrent_sessions.write().await;
    let mut active = vtorrent_torrent::session::TorrentSession::new(
        super::tests::test_metainfo(),
        ADDRESS.into(),
    );
    active.state = SessionState::Downloading;
    sessions.add_session(active).unwrap();
    sessions.get_session_mut(&id).unwrap().state = SessionState::Waiting;
    drop(sessions);
    state.torrent_queue.lock().await.push_back(id.clone());
    pump_torrent_queue(&state).await;
    assert!(state.torrent_queue.lock().await.is_empty());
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
async fn discovery_queue_stale_entry_cannot_start_an_ordinary_engine_or_hold_a_slot() {
    let dir = tempfile::tempdir().unwrap();
    let (state, id) = restored(dir.path(), true).await;
    state
        .torrent_sessions
        .write()
        .await
        .get_session_mut(&id)
        .unwrap()
        .state = SessionState::Waiting;
    state.torrent_queue.lock().await.push_back(id.clone());
    pump_torrent_queue(&state).await;
    assert_eq!(active_download_count(&state, None).await, 0);
    assert!(state.torrent_cancels.read().await.is_empty());
    assert!(state.torrent_tasks.is_empty());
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
async fn discovery_queue_retry_checks_ownership_hash_and_current_evidence() {
    let dir = tempfile::tempdir().unwrap();
    let (state, id) = restored(dir.path(), true).await;
    let retry = |listing| crate::discovery::Action::Retry {
        listing,
        session_id: id.clone(),
    };
    let mut wrong = listing();
    wrong.info_hash = "cd".repeat(20);
    assert!(discovery_action(&state, retry(wrong))
        .await
        .unwrap_err()
        .contains("matching"));
    assert!(discovery_action(&state, retry(listing()))
        .await
        .unwrap_err()
        .contains("locked"));
    unlock(&state).await;
    assert!(discovery_action(&state, retry(listing()))
        .await
        .unwrap_err()
        .contains("unavailable"));
    assert_eq!(discovery_sessions(&state).await[0].status, "paused");
    assert!(state.torrent_queue.lock().await.is_empty());
    assert!(state.torrent_cancels.read().await.is_empty());
}

#[tokio::test]
async fn discovery_queue_tracker_override_preserves_info_dictionary_on_disk() {
    use vtorrent_torrent::metainfo::{info_dict_bytes, Metainfo};
    let dir = tempfile::tempdir().unwrap();
    let (state, id) = restored(dir.path(), true).await;
    unlock(&state).await;
    let raw = super::tests::single_file_torrent_bytes(b"payload");
    let info = Metainfo::from_bytes(&raw).unwrap();
    let path = write_torrent_sidecar(&state, &info.info_hash, &raw).unwrap();
    {
        let mut sessions = state.torrent_sessions.write().await;
        sessions
            .add_session(TorrentSession::new(
                super::tests::test_metainfo(),
                ADDRESS.into(),
            ))
            .unwrap();
        let session = sessions.get_session_mut(&id).unwrap();
        session.metainfo = info;
        session.selected_bytes_total = 7;
        let mut sources = state.torrent_sources.write().await;
        let source = sources.get_mut(&id).unwrap();
        source.source_type = "file".into();
        source.source = path.clone();
    }
    let tracker = "https://tracker.invalid/announce";
    discovery_action(
        &state,
        crate::discovery::Action::Tracker {
            session_id: id,
            tracker: tracker.into(),
        },
    )
    .await
    .unwrap();
    let saved = std::fs::read(path).unwrap();
    assert_eq!(info_dict_bytes(&saved), info_dict_bytes(&raw));
    assert_eq!(
        Metainfo::from_bytes(&saved).unwrap().all_trackers(),
        [tracker]
    );
    let json = std::fs::read_to_string(state.torrent_state_path.as_ref().unwrap()).unwrap();
    assert!(!json.contains("discover_origin"));
}
