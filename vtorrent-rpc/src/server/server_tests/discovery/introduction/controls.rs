use super::*;
use std::sync::atomic::AtomicUsize;
use vtorrent_torrent::{
    lab::{scope, Attempt},
    metainfo::{info_dict_bytes, MagnetLink},
};

pub(super) async fn stale_payload(
    b: &AppState,
    lab: &Lab,
    mut attempt: Attempt,
    id: &str,
    registry: &SeederRegistry,
    path: &Path,
) {
    let before = registry.accepts.load(Ordering::Relaxed);
    let checks = Arc::new(AtomicUsize::new(0));
    let calls = checks.clone();
    let overlay = lab.downloader();
    let current = attempt.current;
    attempt.current = Arc::new(move || {
        if calls.fetch_add(1, Ordering::SeqCst) == 1 {
            overlay.shutdown();
        }
        current()
    });
    let sidecar = path.join("public.torrent");
    let run = vtorrent_torrent::engine::run_engine(
        id.to_owned(),
        b.torrent_sessions.clone(),
        path.join("public"),
        22630,
        b.torrent_limits.clone(),
        b.seed_ratio_target.clone(),
        attempt.cancel.clone(),
        None,
        Some(sidecar.clone()),
    );
    timeout(Duration::from_secs(15), scope(Some(attempt), run))
        .await
        .unwrap();
    assert!(sidecar.exists());
    assert_eq!(checks.load(Ordering::SeqCst), 2);
    assert_eq!(registry.accepts.load(Ordering::Relaxed), before + 1);
    assert_eq!(
        b.torrent_sessions
            .read()
            .await
            .get_session(id)
            .unwrap()
            .bytes_downloaded,
        0
    );
}

pub(super) async fn hostile_metadata(
    seed: &AppState,
    b: &AppState,
    endpoint: std::net::SocketAddr,
    original: &[u8],
    target: &tempfile::TempDir,
) {
    let mut raw = info_dict_bytes(original).unwrap().to_vec();
    assert_eq!(raw.pop(), Some(b'e'));
    raw.extend_from_slice(b"7:privatei1ee");
    let wrapped = [b"d4:info".as_slice(), &raw, b"e"].concat();
    let meta = Metainfo::from_bytes(&wrapped).unwrap();
    assert!(meta.is_private);
    let hash = meta.info_hash;
    let name = meta.info_hash_hex();
    let listing = json!({"txid":"00".repeat(32),"info_hash":name,"tracker":null});
    assert!(Ticket::verify(&wrapped, &listing).is_none());
    let registry = seed.torrent_seeder.read().await.clone().unwrap();
    let address = seed.wallet_change_address.read().await.clone().unwrap();
    let mut session = TorrentSession::new(meta.clone(), address);
    session.state = SessionState::Seeding;
    session.bytes_downloaded = SIZE as u64;
    session.selected_bytes_done = SIZE as u64;
    let id = seed
        .torrent_sessions
        .write()
        .await
        .add_session(session)
        .unwrap();
    let dir = seed.download_dir.read().await.clone();
    registry.register(id, meta, dir, Some(raw)).await;
    assert!(registry.public_metadata_session(&hash).await.is_none());
    let magnet = MagnetLink::parse(&format!("magnet:?xt=urn:btih:{name}&dn=sample")).unwrap();
    let address = b.wallet_change_address.read().await.clone().unwrap();
    let id = b
        .torrent_sessions
        .write()
        .await
        .add_session(TorrentSession::new(
            Metainfo::from_magnet_link(&magnet),
            address,
        ))
        .unwrap();
    let sidecar = target.path().join("hostile.torrent");
    let dir = target.path().join("hostile");
    for live in [false, true] {
        let cancel = CancellationToken::new();
        let attempt = Attempt {
            hash,
            endpoint,
            current: Arc::new(move || live),
            cancel: cancel.clone(),
        };
        let run = vtorrent_torrent::engine::run_engine(
            id.clone(),
            b.torrent_sessions.clone(),
            dir.clone(),
            22630,
            b.torrent_limits.clone(),
            b.seed_ratio_target.clone(),
            cancel,
            None,
            Some(sidecar.clone()),
        );
        timeout(Duration::from_secs(10), scope(Some(attempt), run))
            .await
            .unwrap();
        assert_eq!(registry.accepts.load(Ordering::Relaxed), usize::from(live));
        assert!(!sidecar.exists() && !dir.join("sample").exists());
        let sessions = b.torrent_sessions.read().await;
        let session = sessions.get_session(&id).unwrap();
        assert_eq!(session.state, SessionState::Stopped);
        assert!(session.peers.is_empty());
        assert!(session.metainfo.pieces.is_empty());
    }
}
