use super::*;
use crate::{metadata, metainfo::MagnetLink, session::TorrentSession};
use tokio::net::TcpListener;

const INFO: &[u8] = b"d6:lengthi1e4:name1:x12:piece lengthi16384e6:pieces20:abcdefghijklmnopqrste";

#[tokio::test]
async fn discovery_rechecks_eligibility_for_each_dial() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let count = AtomicUsize::new(0);
    let peer = DiscoveryPeer::new(
        "session".into(),
        [1; 20],
        addr,
        CancellationToken::new(),
        |_| true,
        |_| true,
    )
    .with_eligibility(move || std::future::ready(count.fetch_add(1, Ordering::SeqCst) == 0));
    let source = PeerSource::Discovery(Arc::new(peer));
    assert!(source.dial(addr, [1; 20]).await.is_ok());
    assert!(source.dial(addr, [1; 20]).await.is_err());
}

#[tokio::test]
async fn discovery_checks_raw_metadata_before_persistence_and_live_guard_in_payload_task() {
    for (valid, payload) in [(false, false), (true, false), (true, true)] {
        let hash = Sha1::digest(INFO).into();
        let mut manager = SessionManager::new();
        let magnet = Metainfo::from_magnet_link(&MagnetLink {
            info_hash: hash,
            display_name: None,
            trackers: vec![],
            size_hint: None,
        });
        let id = manager
            .add_session(TorrentSession::new(magnet, "local".into()))
            .unwrap();
        let sessions = Arc::new(RwLock::new(manager));
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("metadata.torrent");
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let checks = Arc::new(AtomicUsize::new(0));
        let calls = checks.clone();
        let source = DiscoveryPeer::new(
            id.clone(),
            hash,
            addr,
            CancellationToken::new(),
            move |target| {
                assert_eq!(target, addr);
                calls.fetch_add(1, Ordering::SeqCst) == 0 || payload
            },
            move |raw| {
                assert_eq!(raw, INFO);
                valid
            },
        );
        let server = async {
            let (socket, _) = listener.accept().await.unwrap();
            let (_, _, mut conn) = PeerConnection::accept(socket, &[hash]).await.unwrap();
            conn.accept_reply(hash, [9; 20]).await.unwrap();
            for (id, payload) in [
                (0, metadata::build_extension_handshake(1, INFO.len() as u64)),
                (1, metadata::build_data(0, INFO.len() as u64, INFO)),
            ] {
                conn.recv().await.unwrap();
                conn.send(&PeerMessage::Extended { id, payload })
                    .await
                    .unwrap();
            }
            drop(conn);
            if payload {
                let (socket, _) = listener.accept().await.unwrap();
                let (_, _, mut conn) = PeerConnection::accept(socket, &[hash]).await.unwrap();
                conn.accept_reply(hash, [9; 20]).await.unwrap();
                conn.recv().await.unwrap();
                conn.recv().await.unwrap();
                let PeerMessage::Extended { id: 0, payload } = conn.recv().await.unwrap() else {
                    panic!("expected extension handshake")
                };
                assert!(!payload.windows(6).any(|s| s == b"ut_pex"));
            }
        };
        let engine = run_engine_with_discovery(
            id.clone(),
            sessions.clone(),
            dir.path().into(),
            0,
            Arc::new(crate::limits::TorrentRateLimiter::new(0, 0)),
            Default::default(),
            CancellationToken::new(),
            None,
            Some(path.clone()),
            source,
        );
        tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(server, engine)
        })
        .await
        .unwrap();
        assert_eq!(checks.load(Ordering::SeqCst), 1 + usize::from(valid));
        assert_eq!(path.exists(), valid);
        let guard = sessions.read().await;
        let session = guard.get_session(&id).unwrap();
        assert!(session.peers.is_empty());
        assert_eq!(session.metainfo.pieces.is_empty(), !valid);
        assert_eq!(session.state, SessionState::Stopped);
    }
}

#[tokio::test]
async fn discovery_withdrawal_interrupts_stalled_metadata() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let token = CancellationToken::new();
    let magnet = Metainfo::from_magnet_link(&MagnetLink {
        info_hash: [1; 20],
        display_name: None,
        trackers: vec![],
        size_hint: None,
    });
    let mut manager = SessionManager::new();
    let id = manager
        .add_session(TorrentSession::new(magnet, "local".into()))
        .unwrap();
    let sessions = Arc::new(RwLock::new(manager));
    let dir = tempfile::tempdir().unwrap();
    let peer = DiscoveryPeer::new(
        id.clone(),
        [1; 20],
        listener.local_addr().unwrap(),
        token.clone(),
        |_| true,
        |_| true,
    );
    let server = async {
        let (socket, _) = listener.accept().await.unwrap();
        let (_, _, mut conn) = PeerConnection::accept(socket, &[[1; 20]]).await.unwrap();
        conn.accept_reply([1; 20], [9; 20]).await.unwrap();
        conn.recv().await.unwrap();
        token.cancel();
        assert!(conn.recv().await.is_err());
    };
    let engine = run_engine_with_discovery(
        id.clone(),
        sessions.clone(),
        dir.path().into(),
        0,
        Arc::new(crate::limits::TorrentRateLimiter::new(0, 0)),
        Default::default(),
        CancellationToken::new(),
        None,
        None,
        peer,
    );
    tokio::time::timeout(Duration::from_secs(2), async {
        tokio::join!(server, engine)
    })
    .await
    .unwrap();
    assert_eq!(
        sessions.read().await.get_session(&id).unwrap().state,
        SessionState::Stopped
    );
}

#[tokio::test]
async fn discovery_cancellation_blocks_plaintext_fallback_and_initial_dial() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let token = CancellationToken::new();
    let peer = DiscoveryPeer::new("s".into(), [1; 20], addr, token.clone(), |_| true, |_| true);
    let source = PeerSource::Discovery(Arc::new(peer));
    let dial = || {
        PeerConnection::connect_from(addr, [1; 20], [2; 20], crate::mse::MseMode::Prefer, &source)
    };
    let server = async {
        let (stream, _) = listener.accept().await.unwrap();
        token.cancel();
        drop(stream);
    };
    let (_, result) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(server, dial())
    })
    .await
    .unwrap();
    assert!(result.is_err());
    assert!(tokio::time::timeout(Duration::from_secs(1), dial())
        .await
        .unwrap()
        .is_err());
    assert!(
        tokio::time::timeout(Duration::from_millis(50), listener.accept())
            .await
            .is_err()
    );
}
