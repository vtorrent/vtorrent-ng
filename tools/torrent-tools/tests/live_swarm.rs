//! Live multi-peer smoke test: two real seeders and one real download engine
//! exchange a torrent through the tracker server from this crate.
//!
//! Test-only: it wires the shipping seeder/engine APIs together without
//! changing them.

use std::collections::HashMap;
use std::fs;
use std::sync::Arc;
use std::time::Duration;

use tokio::net::TcpListener;
use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;

use vtorrent_torrent::engine::run_engine;
use vtorrent_torrent::limits::TorrentRateLimiter;
use vtorrent_torrent::metainfo::Metainfo;
use vtorrent_torrent::seed::{bind_seeder, run_seeder, SeederConfig, SeederRegistry, SeederState};
use vtorrent_torrent::session::{SessionManager, SessionState, TorrentSession};
use vtorrent_torrent::tracker::set_allow_private_tracker_targets;
use vtorrent_torrent_tools::creator::{create_torrent, CreateOptions};
use vtorrent_torrent_tools::tracker::{Tracker, TrackerConfig};

const WALLET: &str = "VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUT";
const PIECE_LEN: u64 = 16 * 1024;

fn pattern(length: usize, seed: u8) -> Vec<u8> {
    (0..length)
        .map(|index| ((index as u64 * 37 + u64::from(seed)) % 251) as u8)
        .collect()
}

async fn seeder_state(
    session_id: String,
    metainfo: Metainfo,
    peer_id: [u8; 20],
    cancel: CancellationToken,
) -> (
    SeederState,
    Arc<SeederRegistry>,
    Arc<RwLock<SessionManager>>,
) {
    let sessions = Arc::new(RwLock::new(SessionManager::new()));
    let mut session = TorrentSession::new(metainfo, WALLET.into());
    session.id = session_id;
    sessions.write().await.add_session(session);
    let registry = Arc::new(SeederRegistry::new());
    let state = SeederState {
        registry: Arc::clone(&registry),
        sessions: Arc::clone(&sessions),
        limits: Arc::new(TorrentRateLimiter::new(0, 0)),
        seed_ratio_target: Arc::new(RwLock::new(0.0)),
        wallet_wif: Arc::new(RwLock::new(None)),
        wallet_key_resolver: None,
        our_peer_id: peer_id,
        receipt_throttle: Arc::new(std::sync::Mutex::new(HashMap::new())),
        cancel,
    };
    (state, registry, sessions)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_seeders_and_one_leecher_transfer_through_the_tracker() {
    set_allow_private_tracker_targets(true);

    let root = tempfile::tempdir().unwrap();
    let seed_root = root.path().join("seeds");
    let payload_dir = seed_root.join("payload");
    fs::create_dir_all(&payload_dir).unwrap();
    let alpha = pattern(24_000, 3);
    let beta = pattern(19_000, 9);
    fs::write(payload_dir.join("alpha.bin"), &alpha).unwrap();
    fs::write(payload_dir.join("beta.bin"), &beta).unwrap();
    let download_root = root.path().join("downloads");
    fs::create_dir_all(&download_root).unwrap();

    // Tracker from this crate, serving the real HttpTracker client.
    let tracker = Tracker::new(TrackerConfig::default()).expect("tracker config");
    let tracker_handle = tracker.handle();
    let tracker_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let tracker_addr = tracker_listener.local_addr().unwrap();
    let tracker_task = tokio::spawn(async move {
        let _ = tracker.serve(tracker_listener).await;
    });
    let announce_url = format!("http://{tracker_addr}/announce");

    // Torrent created by the creator tool, parsed back through the node parser.
    let torrent_path = root.path().join("payload.torrent");
    let created = create_torrent(
        &payload_dir,
        &CreateOptions {
            announce: Some(announce_url),
            piece_length: PIECE_LEN,
            private: true,
            output: Some(torrent_path),
            ..CreateOptions::default()
        },
    )
    .expect("create torrent");
    let metainfo = Metainfo::from_bytes(&fs::read(&created.path).unwrap()).unwrap();
    assert_eq!(metainfo.info_hash, created.info_hash);
    assert_eq!(metainfo.files.len(), 2);

    // Two independent seeders with independent listeners and registries.
    let mut seeder_cancels = Vec::new();
    let mut seeder_tasks = Vec::new();
    for index in 0..2u8 {
        let listener = bind_seeder("127.0.0.1:0".parse().unwrap())
            .await
            .expect("bind seeder");
        let listen_addr = listener.local_addr().unwrap();
        let cancel = CancellationToken::new();
        let (state, registry, _sessions) = seeder_state(
            format!("seeder-{index}"),
            metainfo.clone(),
            [0xA0 + index; 20],
            cancel.clone(),
        )
        .await;
        // Register before the seeder's first announce scan so both peers are
        // discoverable when the leecher starts.
        registry
            .register(
                format!("seeder-{index}"),
                metainfo.clone(),
                seed_root.clone(),
                None,
            )
            .await;
        seeder_cancels.push(cancel);
        seeder_tasks.push(tokio::spawn(run_seeder(
            listener,
            SeederConfig {
                listen_addr,
                advertised_port: None,
                max_connections: 8,
            },
            state,
        )));
    }

    // Wait until both seeders are visible in the swarm before starting the
    // leecher; otherwise its single initial announce can miss a seeder.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        let counts = tracker_handle.peer_counts(&metainfo.info_hash);
        if counts == (2, 0) {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "seeders did not announce in time: {counts:?}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let leecher_sessions = Arc::new(RwLock::new(SessionManager::new()));
    let leecher_session = TorrentSession::new(metainfo.clone(), WALLET.into());
    let leecher_id = leecher_session.id.clone();
    leecher_sessions.write().await.add_session(leecher_session);
    let leecher_cancel = CancellationToken::new();
    let engine = tokio::spawn(run_engine(
        leecher_id.clone(),
        Arc::clone(&leecher_sessions),
        download_root.clone(),
        6881,
        Arc::new(TorrentRateLimiter::new(0, 0)),
        Arc::new(RwLock::new(0.0)),
        leecher_cancel.clone(),
        None,
        None,
    ));

    let completed = tokio::time::timeout(Duration::from_secs(120), async {
        loop {
            let (state, downloaded) = {
                let guard = leecher_sessions.read().await;
                match guard.get_session(&leecher_id) {
                    Ok(session) => (session.state, session.bytes_downloaded),
                    Err(_) => (SessionState::Error, 0),
                }
            };
            if downloaded >= metainfo.total_size || state == SessionState::Seeding {
                return true;
            }
            if matches!(state, SessionState::Stopped | SessionState::Error) {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or(false);

    let downloaded_alpha = fs::read(download_root.join("payload").join("alpha.bin")).ok();
    let downloaded_beta = fs::read(download_root.join("payload").join("beta.bin")).ok();

    leecher_cancel.cancel();
    let _ = tokio::time::timeout(Duration::from_secs(10), engine).await;
    for cancel in &seeder_cancels {
        cancel.cancel();
    }
    for task in seeder_tasks {
        task.abort();
    }
    tracker_task.abort();

    if !completed {
        let snapshot = {
            let guard = leecher_sessions.read().await;
            guard.get_session(&leecher_id).ok().map(|session| {
                (
                    session.state,
                    session.bytes_downloaded,
                    session.error.clone(),
                    session.peers.len(),
                )
            })
        };
        panic!("leecher did not finish the transfer: {snapshot:?}");
    }
    assert_eq!(
        downloaded_alpha.as_deref(),
        Some(alpha.as_slice()),
        "alpha.bin bytes differ"
    );
    assert_eq!(
        downloaded_beta.as_deref(),
        Some(beta.as_slice()),
        "beta.bin bytes differ"
    );
    assert_eq!(
        tracker_handle.peer_counts(&metainfo.info_hash),
        (2, 1),
        "both seeders and the leecher should have announced"
    );
}
