//! End-to-end live swarm test.
//!
//! A real seeder listener serves a completed torrent; a local HTTP tracker
//! advertises it; the download engine announces, connects over TCP, fetches
//! every piece, verifies it, and writes the reassembled file. This exercises
//! the tracker client, peer wire, scheduler, disk path, and seeder half
//! together rather than mocking any of them.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use sha1::{Digest, Sha1};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;

use vtorrent_torrent::engine::run_engine;
use vtorrent_torrent::limits::TorrentRateLimiter;
use vtorrent_torrent::metainfo::{info_dict_bytes, MagnetLink, Metainfo, TorrentFile};
use vtorrent_torrent::portmap::PortMappingStatus;
use vtorrent_torrent::seed::{bind_seeder, run_seeder, SeederConfig, SeederRegistry, SeederState};
use vtorrent_torrent::session::{SessionManager, SessionState, TorrentSession};

const PIECE_LEN: usize = 16 * 1024;
const TOTAL_SIZE: usize = 50_000;
const INFO_HASH: [u8; 20] = [0x5A; 20];
const WALLET: &str = "VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUT";

fn payload() -> Vec<u8> {
    (0..TOTAL_SIZE).map(|i| (i % 251) as u8).collect()
}

fn metainfo(tracker_url: String, data: &[u8]) -> Metainfo {
    let pieces: Vec<[u8; 20]> = data
        .chunks(PIECE_LEN)
        .map(|chunk| {
            let digest = Sha1::digest(chunk);
            let mut piece = [0u8; 20];
            piece.copy_from_slice(&digest);
            piece
        })
        .collect();
    Metainfo {
        info_hash: INFO_HASH,
        name: "live-swarm".into(),
        total_size: data.len() as u64,
        piece_length: PIECE_LEN as u64,
        piece_count: pieces.len() as u32,
        pieces,
        announce: Some(tracker_url),
        announce_list: Vec::new(),
        files: vec![TorrentFile {
            path: vec!["payload.bin".into()],
            length: data.len() as u64,
            md5sum: None,
        }],
        created_at: None,
        comment: Some("vtorrent live swarm test".into()),
        single_file: false,
        is_private: false,
    }
}

/// Minimal HTTP tracker: answers every announce with the seeder's compact
/// address. The engine's client is the real `HttpTracker`.
async fn spawn_tracker(seeder: SocketAddr) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let mut request = [0u8; 4096];
                let _ = stream.read(&mut request).await;
                let ip = match seeder.ip() {
                    std::net::IpAddr::V4(v4) => v4.octets(),
                    _ => [127, 0, 0, 1],
                };
                let mut peers = Vec::with_capacity(6);
                peers.extend_from_slice(&ip);
                peers.extend_from_slice(&seeder.port().to_be_bytes());
                let mut body = Vec::new();
                body.extend_from_slice(b"d8:intervali1800e8:completei1e10:incompletei0e5:peers");
                body.extend_from_slice(format!("{}:", peers.len()).as_bytes());
                body.extend_from_slice(&peers);
                body.push(b'e');
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(header.as_bytes()).await;
                let _ = stream.write_all(&body).await;
                let _ = stream.shutdown().await;
            });
        }
    });
    addr
}

#[tokio::test]
async fn tracker_follows_a_changed_or_lost_tcp_mapping() {
    vtorrent_torrent::tracker::set_allow_private_tracker_targets(true);
    let tracker = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let listener = bind_seeder("127.0.0.1:0".parse().unwrap()).await.unwrap();
    let listen_addr = listener.local_addr().unwrap();
    let mut info = metainfo(
        format!("http://{}/announce", tracker.local_addr().unwrap()),
        b"seed",
    );
    info.is_private = true;
    let sessions = Arc::new(RwLock::new(SessionManager::new()));
    let session = TorrentSession::new(info.clone(), WALLET.into());
    let id = sessions.write().await.add_session(session).unwrap();
    let mapping = Arc::new(RwLock::new(PortMappingStatus {
        enabled: true,
        internal_port: listen_addr.port(),
        ..Default::default()
    }));
    let registry = Arc::new(SeederRegistry::with_port_mapping(mapping.clone()));
    let dir = tempfile::tempdir().unwrap();
    registry
        .register(id, info, dir.path().to_owned(), None)
        .await;
    let cancel = CancellationToken::new();
    let seeder = tokio::spawn(run_seeder(
        listener,
        SeederConfig {
            listen_addr,
            advertised_port: None,
            max_connections: 1,
        },
        SeederState {
            registry,
            sessions,
            limits: Arc::new(TorrentRateLimiter::new(0, 0)),
            seed_ratio_target: Default::default(),
            wallet_wif: Default::default(),
            wallet_key_resolver: None,
            our_peer_id: [7; 20],
            receipt_throttle: Default::default(),
            cancel: cancel.clone(),
        },
    ));

    let mut ports = (32022..=32024).filter(|&port| port != listen_addr.port());
    let assignments = [None, ports.next(), ports.next(), None];
    for (i, external) in assignments.into_iter().enumerate() {
        {
            let mut status = mapping.write().await;
            status.mapped = external.is_some();
            status.external_port = external.unwrap_or(listen_addr.port());
            status.external_address = external.map(|_| "203.0.113.5".to_owned());
        }
        let (stream, _) = tokio::time::timeout(Duration::from_secs(9), tracker.accept())
            .await
            .expect("announce before the normal 30-minute interval")
            .unwrap();
        let mut request = String::new();
        let mut stream = tokio::io::BufReader::new(stream);
        tokio::io::AsyncBufReadExt::read_line(&mut stream, &mut request)
            .await
            .unwrap();
        let expected = external.unwrap_or(listen_addr.port());
        assert!(request.contains(&format!("&port={expected}&")), "{request}");
        assert_eq!(
            request.contains("&event=started"),
            i == 0,
            "announce {i} on port {expected}"
        );
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\nd8:intervali1800e5:peers0:e")
            .await
            .unwrap();
    }
    cancel.cancel();
    seeder.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn live_swarm_downloads_and_verifies() {
    run_swarm(0).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn throttled_download_leaves_session_commands_responsive() {
    run_swarm(1).await;
}

async fn run_swarm(download_rate: u64) {
    vtorrent_torrent::dht::set_dht_enabled(false);
    // Both ends are this client. Require MSE so the live path cannot silently
    // fall back to plaintext.
    vtorrent_torrent::mse::set_mode(vtorrent_torrent::mse::MseMode::Require);
    // The tracker and peers are loopback; the production policy rejects them
    // unless a test/local deployment explicitly opts in.
    vtorrent_torrent::tracker::set_allow_private_tracker_targets(true);

    let seeder_dir = tempfile::tempdir().unwrap();
    let leecher_dir = tempfile::tempdir().unwrap();
    let data = payload();
    let seeder_torrent_dir = seeder_dir.path().join("live-swarm");
    std::fs::create_dir_all(&seeder_torrent_dir).unwrap();
    std::fs::write(seeder_torrent_dir.join("payload.bin"), &data).unwrap();

    // Bind first so the tracker can advertise the real port.
    let listener = bind_seeder("127.0.0.1:0".parse().unwrap()).await.unwrap();
    let seeder_addr = listener.local_addr().unwrap();
    let tracker_addr = spawn_tracker(seeder_addr).await;
    let tracker_url = format!("http://127.0.0.1:{}/announce", tracker_addr.port());
    let metainfo = metainfo(tracker_url, &data);

    // Seeder: a live session plus a registered torrent.
    let seeder_sessions = Arc::new(RwLock::new(SessionManager::new()));
    let mut seeder_session = TorrentSession::new(metainfo.clone(), WALLET.into());
    seeder_session.id = "live-swarm-seeder".into();
    seeder_sessions.write().await.add_session(seeder_session);
    let registry = Arc::new(SeederRegistry::new());
    registry
        .register(
            "live-swarm-seeder".into(),
            metainfo.clone(),
            seeder_dir.path().to_path_buf(),
            None,
        )
        .await;
    let seeder_cancel = CancellationToken::new();
    let seeder_state = SeederState {
        registry,
        sessions: Arc::clone(&seeder_sessions),
        limits: Arc::new(TorrentRateLimiter::new(0, 0)),
        seed_ratio_target: Arc::new(RwLock::new(0.0)),
        wallet_wif: Arc::new(RwLock::new(None)),
        wallet_key_resolver: None,
        our_peer_id: [0xAB; 20],
        receipt_throttle: Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
        cancel: seeder_cancel.clone(),
    };
    let seeder_task = tokio::spawn(run_seeder(
        listener,
        SeederConfig {
            listen_addr: seeder_addr,
            advertised_port: None,
            max_connections: 8,
        },
        seeder_state,
    ));

    // Leecher: the real download engine against the local tracker.
    let leecher_sessions = Arc::new(RwLock::new(SessionManager::new()));
    let leecher_session = TorrentSession::new(metainfo, WALLET.into());
    let leecher_id = leecher_session.id.clone();
    leecher_sessions.write().await.add_session(leecher_session);
    let cancel = CancellationToken::new();
    let engine = tokio::spawn(run_engine(
        leecher_id.clone(),
        Arc::clone(&leecher_sessions),
        leecher_dir.path().to_path_buf(),
        6881,
        Arc::new(TorrentRateLimiter::new(download_rate, 0)),
        Arc::new(RwLock::new(0.0)),
        cancel.clone(),
        None,
        None,
    ));

    if download_rate > 0 {
        let first_piece = tokio::time::timeout(Duration::from_secs(12), async {
            loop {
                let sessions = leecher_sessions.read().await;
                let downloaded = sessions.get_session(&leecher_id).unwrap().bytes_downloaded;
                if downloaded > 0 {
                    break downloaded;
                }
                drop(sessions);
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        cancel.cancel();
        seeder_cancel.cancel();
        tokio::time::timeout(Duration::from_secs(5), engine)
            .await
            .unwrap()
            .unwrap();
        seeder_task.await.unwrap().unwrap();
        assert!(first_piece.expect("session reads blocked by the rate limit") < TOTAL_SIZE as u64);
        return;
    }

    let completed = tokio::time::timeout(Duration::from_secs(50), async {
        loop {
            let state = leecher_sessions
                .read()
                .await
                .get_session(&leecher_id)
                .map(|session| session.state)
                .unwrap_or(SessionState::Error);
            if state == SessionState::Seeding {
                return true;
            }
            if state == SessionState::Stopped || state == SessionState::Error {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;

    let downloaded = leecher_dir.path().join("live-swarm").join("payload.bin");
    let result = std::fs::read(&downloaded).ok();
    let session_report = {
        let guard = leecher_sessions.read().await;
        guard
            .get_session(&leecher_id)
            .map(|session| {
                format!(
                    "state={:?} downloaded={} uploaded={} peers={} error={:?}",
                    session.state,
                    session.bytes_downloaded,
                    session.bytes_uploaded,
                    session.peers.len(),
                    session.error
                )
            })
            .unwrap_or_else(|error| format!("session missing: {error}"))
    };

    engine.abort();
    cancel.cancel();
    seeder_task.abort();
    seeder_cancel.cancel();

    assert_eq!(
        completed,
        Ok(true),
        "leecher did not reach Seeding; {session_report}"
    );
    assert_eq!(
        result.as_deref(),
        Some(data.as_slice()),
        "downloaded file bytes differ; {session_report}"
    );
}

fn single_file_info(data: &[u8]) -> Vec<u8> {
    let mut raw = format!(
        "d4:name15:single-file.bin6:lengthi{}e12:piece lengthi{PIECE_LEN}e6:pieces{}:",
        data.len(),
        data.len().div_ceil(PIECE_LEN) * 20
    )
    .into_bytes();
    for piece in data.chunks(PIECE_LEN) {
        raw.extend_from_slice(&Sha1::digest(piece));
    }
    raw.extend_from_slice(b"7:privatei1ee");
    raw
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn live_swarm_downloads_a_single_file_at_the_download_root_and_keeps_magnet_trackers() {
    vtorrent_torrent::dht::set_dht_enabled(false);
    vtorrent_torrent::mse::set_mode(vtorrent_torrent::mse::MseMode::Require);
    vtorrent_torrent::tracker::set_allow_private_tracker_targets(true);

    let seeder_dir = tempfile::tempdir().unwrap();
    let leecher_dir = tempfile::tempdir().unwrap();
    let data = payload();
    std::fs::write(seeder_dir.path().join("single-file.bin"), &data).unwrap();

    let listener = bind_seeder("127.0.0.1:0".parse().unwrap()).await.unwrap();
    let seeder_addr = listener.local_addr().unwrap();
    let tracker_addr = spawn_tracker(seeder_addr).await;
    let tracker_url = format!("http://127.0.0.1:{}/announce", tracker_addr.port());
    let raw_info = single_file_info(&data);
    let metainfo =
        Metainfo::from_bytes(&[b"d4:info".as_slice(), &raw_info, b"e"].concat()).unwrap();
    let backup = format!("http://{tracker_addr}/backup?x=1&y=2");
    let magnet = MagnetLink::parse(&format!(
        "magnet:?xt=urn:btih:{}&dn=single-file.bin&tr={}&tr={}",
        hex::encode(metainfo.info_hash),
        urlencoding::encode(&tracker_url),
        urlencoding::encode(&backup),
    ))
    .unwrap();
    let sidecar = leecher_dir.path().join("fetched.torrent");

    let seeder_sessions = Arc::new(RwLock::new(SessionManager::new()));
    let mut seeder_session = TorrentSession::new(metainfo.clone(), WALLET.into());
    seeder_session.id = "single-file-seeder".into();
    seeder_sessions.write().await.add_session(seeder_session);
    let registry = Arc::new(SeederRegistry::new());
    registry
        .register(
            "single-file-seeder".into(),
            metainfo.clone(),
            seeder_dir.path().to_path_buf(),
            Some(raw_info.clone()),
        )
        .await;
    let seeder_cancel = CancellationToken::new();
    let seeder_state = SeederState {
        registry,
        sessions: Arc::clone(&seeder_sessions),
        limits: Arc::new(TorrentRateLimiter::new(0, 0)),
        seed_ratio_target: Arc::new(RwLock::new(0.0)),
        wallet_wif: Arc::new(RwLock::new(None)),
        wallet_key_resolver: None,
        our_peer_id: [0xAC; 20],
        receipt_throttle: Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
        cancel: seeder_cancel.clone(),
    };
    let seeder_task = tokio::spawn(run_seeder(
        listener,
        SeederConfig {
            listen_addr: seeder_addr,
            advertised_port: None,
            max_connections: 8,
        },
        seeder_state,
    ));

    // A fresh Discover magnet has no other peer source when DHT is disabled.
    let trackerless = MagnetLink::parse(&format!(
        "magnet:?xt=urn:btih:{}&dn=single-file.bin",
        hex::encode(metainfo.info_hash)
    ))
    .unwrap();
    assert_eq!(trackerless.info_hash, magnet.info_hash);
    let cold_sessions = Arc::new(RwLock::new(SessionManager::new()));
    let cold = TorrentSession::new(Metainfo::from_magnet_link(&trackerless), WALLET.into());
    let cold_id = cold.id.clone();
    cold_sessions.write().await.add_session(cold).unwrap();
    tokio::time::timeout(
        Duration::from_secs(5),
        run_engine(
            cold_id.clone(),
            Arc::clone(&cold_sessions),
            leecher_dir.path().to_owned(),
            6881,
            Arc::new(TorrentRateLimiter::new(0, 0)),
            Arc::new(RwLock::new(0.0)),
            CancellationToken::new(),
            None,
            Some(sidecar.clone()),
        ),
    )
    .await
    .expect("engine did not finish the discovery attempt");
    {
        let sessions = cold_sessions.read().await;
        let session = sessions.get_session(&cold_id).unwrap();
        assert_eq!(session.state, SessionState::Stopped);
        assert!(session.peers.is_empty());
        assert!(session.metainfo.pieces.is_empty());
        assert!(!sidecar.exists());
        assert!(!leecher_dir.path().join("single-file.bin").exists());
    }
    let leecher_sessions = Arc::new(RwLock::new(SessionManager::new()));
    let leecher_session = TorrentSession::new(Metainfo::from_magnet_link(&magnet), WALLET.into());
    let leecher_id = leecher_session.id.clone();
    leecher_sessions.write().await.add_session(leecher_session);
    let cancel = CancellationToken::new();
    let engine = tokio::spawn(run_engine(
        leecher_id.clone(),
        Arc::clone(&leecher_sessions),
        leecher_dir.path().to_path_buf(),
        6881,
        Arc::new(TorrentRateLimiter::new(0, 0)),
        Arc::new(RwLock::new(0.0)),
        cancel.clone(),
        None,
        Some(sidecar.clone()),
    ));

    let completed = tokio::time::timeout(Duration::from_secs(50), async {
        loop {
            let state = leecher_sessions
                .read()
                .await
                .get_session(&leecher_id)
                .map(|session| session.state)
                .unwrap_or(SessionState::Error);
            if state == SessionState::Seeding {
                return true;
            }
            if state == SessionState::Stopped || state == SessionState::Error {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;

    let downloaded = leecher_dir.path().join("single-file.bin");
    let result = std::fs::read(&downloaded).ok();
    let nested = leecher_dir
        .path()
        .join("single-file.bin")
        .join("single-file.bin")
        .exists();
    let session_report = {
        let guard = leecher_sessions.read().await;
        guard
            .get_session(&leecher_id)
            .map(|session| {
                format!(
                    "state={:?} downloaded={} uploaded={} peers={} error={:?}",
                    session.state,
                    session.bytes_downloaded,
                    session.bytes_uploaded,
                    session.peers.len(),
                    session.error
                )
            })
            .unwrap_or_else(|error| format!("session missing: {error}"))
    };

    engine.abort();
    cancel.cancel();
    seeder_task.abort();
    seeder_cancel.cancel();

    assert_eq!(
        completed,
        Ok(true),
        "leecher did not reach Seeding; {session_report}"
    );
    assert!(
        !nested,
        "single-file torrent must not create a name/name path"
    );
    let saved = std::fs::read(sidecar).unwrap();
    assert_eq!(info_dict_bytes(&saved).unwrap(), raw_info);
    let restored = Metainfo::from_bytes(&saved).unwrap();
    assert_eq!(restored.info_hash, magnet.info_hash);
    assert!(restored.is_private);
    assert_eq!(restored.all_trackers(), [tracker_url, backup]);
    assert_eq!(
        result.as_deref(),
        Some(data.as_slice()),
        "downloaded file bytes differ; {session_report}"
    );
}
