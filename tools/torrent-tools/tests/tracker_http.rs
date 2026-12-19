//! HTTP tracker integration tests: real announce/scrape flow through the
//! shared `HttpTracker` client, malformed-query rejection, and peer expiry.

use std::net::SocketAddr;
use std::path::Path;
use std::time::Duration;

use reqwest::StatusCode;
use serde_bencode::value::Value;
use vtorrent_torrent::tracker::{
    set_allow_private_tracker_targets, AnnounceEvent, AnnounceRequest, HttpTracker,
};
use vtorrent_torrent_tools::tracker::{Tracker, TrackerConfig, TrackerHandle};

async fn start_tracker(
    config: TrackerConfig,
) -> (TrackerHandle, SocketAddr, tokio::task::JoinHandle<()>) {
    let tracker = Tracker::new(config).expect("valid tracker configuration");
    let handle = tracker.handle();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind tracker");
    let address = listener.local_addr().expect("local address");
    let task = tokio::spawn(async move {
        let _ = tracker.serve(listener).await;
    });
    (handle, address, task)
}

fn announce_request(
    address: SocketAddr,
    info_hash: [u8; 20],
    peer_id: [u8; 20],
    port: u16,
    left: u64,
    event: AnnounceEvent,
    num_want: i32,
) -> AnnounceRequest {
    AnnounceRequest {
        tracker_url: format!("http://{address}/announce"),
        info_hash,
        peer_id,
        port,
        uploaded: 0,
        downloaded: 0,
        left,
        event,
        num_want,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn announce_flow_tracks_seeders_and_leechers() {
    set_allow_private_tracker_targets(true);
    let (handle, address, task) = start_tracker(TrackerConfig::default()).await;
    let client = HttpTracker::new().unwrap();
    let info_hash = [0x21; 20];
    let seed_one = [0x01; 20];
    let seed_two = [0x02; 20];
    let leecher = [0x03; 20];

    let first = client
        .announce(&announce_request(
            address,
            info_hash,
            seed_one,
            7001,
            0,
            AnnounceEvent::Started,
            50,
        ))
        .await
        .expect("seeder one announce");
    assert_eq!(first.complete, 1);
    assert_eq!(first.incomplete, 0);
    assert!(first.peers.is_empty());
    assert_eq!(first.interval, 1_800);

    let second = client
        .announce(&announce_request(
            address,
            info_hash,
            seed_two,
            7002,
            0,
            AnnounceEvent::Started,
            50,
        ))
        .await
        .expect("seeder two announce");
    assert_eq!(second.complete, 2);
    assert_eq!(second.incomplete, 0);
    assert_eq!(peer_ports(&second), vec![7001]);

    let leeching = client
        .announce(&announce_request(
            address,
            info_hash,
            leecher,
            7003,
            1_000,
            AnnounceEvent::Started,
            50,
        ))
        .await
        .expect("leecher announce");
    assert_eq!(leeching.complete, 2);
    assert_eq!(leeching.incomplete, 1);
    assert_eq!(peer_ports(&leeching), vec![7001, 7002]);

    let seeder_view = client
        .announce(&announce_request(
            address,
            info_hash,
            seed_one,
            7001,
            0,
            AnnounceEvent::None,
            50,
        ))
        .await
        .expect("seeder re-announce");
    assert_eq!(seeder_view.complete, 2);
    assert_eq!(seeder_view.incomplete, 1);
    assert_eq!(peer_ports(&seeder_view), vec![7002, 7003]);

    let completed = client
        .announce(&announce_request(
            address,
            info_hash,
            leecher,
            7003,
            0,
            AnnounceEvent::Completed,
            50,
        ))
        .await
        .expect("leecher completed");
    assert_eq!(completed.complete, 3);
    assert_eq!(completed.incomplete, 0);

    let stopped = client
        .announce(&announce_request(
            address,
            info_hash,
            leecher,
            7003,
            0,
            AnnounceEvent::Stopped,
            50,
        ))
        .await
        .expect("leecher stopped");
    assert_eq!(stopped.complete, 2);
    assert_eq!(stopped.incomplete, 0);
    assert!(stopped.peers.is_empty(), "stopped peers are not handed out");

    let none = client
        .announce(&announce_request(
            address,
            info_hash,
            seed_one,
            7001,
            0,
            AnnounceEvent::None,
            0,
        ))
        .await
        .expect("numwant zero");
    assert!(none.peers.is_empty());

    let limited = client
        .announce(&announce_request(
            address,
            info_hash,
            seed_one,
            7001,
            0,
            AnnounceEvent::None,
            1,
        ))
        .await
        .expect("numwant one");
    assert_eq!(limited.peers.len(), 1);
    assert_eq!(limited.peers[0].port, 7002);

    let unlimited = client
        .announce(&announce_request(
            address,
            info_hash,
            seed_one,
            7001,
            0,
            AnnounceEvent::None,
            -1,
        ))
        .await
        .expect("numwant -1");
    assert_eq!(unlimited.peers.len(), 1);
    assert_eq!(unlimited.peers[0].port, 7002, "requester is never returned");

    assert_eq!(handle.peer_counts(&info_hash), (2, 0));
    assert_eq!(
        handle.peer_endpoints(&info_hash),
        vec![
            ("127.0.0.1".parse().unwrap(), 7001),
            ("127.0.0.1".parse().unwrap(), 7002),
        ]
    );

    let other_hash = [0x99; 20];
    let other = client
        .announce(&announce_request(
            address,
            other_hash,
            [0x44; 20],
            7004,
            42,
            AnnounceEvent::Started,
            50,
        ))
        .await
        .expect("second swarm announce");
    assert_eq!(other.complete, 0);
    assert_eq!(other.incomplete, 1);
    assert_eq!(handle.swarm_count(), 2);

    task.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn scrape_reports_complete_incomplete_and_downloaded() {
    set_allow_private_tracker_targets(true);
    let (_handle, address, task) = start_tracker(TrackerConfig::default()).await;
    let client = HttpTracker::new().unwrap();
    let info_hash = [0x31; 20];

    for (peer, port) in [([0x11; 20], 7101u16), ([0x12; 20], 7102u16)] {
        client
            .announce(&announce_request(
                address,
                info_hash,
                peer,
                port,
                0,
                AnnounceEvent::Started,
                50,
            ))
            .await
            .expect("seeder announce");
    }
    client
        .announce(&announce_request(
            address,
            info_hash,
            [0x13; 20],
            7103,
            500,
            AnnounceEvent::Started,
            50,
        ))
        .await
        .expect("leecher announce");
    client
        .announce(&announce_request(
            address,
            info_hash,
            [0x13; 20],
            7103,
            0,
            AnnounceEvent::Completed,
            50,
        ))
        .await
        .expect("leecher completion");

    let response = reqwest::get(format!(
        "http://{address}/scrape?info_hash={}",
        percent_encode(&info_hash)
    ))
    .await
    .expect("scrape request");
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let body = response.bytes().await.expect("scrape body");
    let value: Value = serde_bencode::from_bytes(&body).expect("bencoded scrape response");
    let files = dict(&value, b"files");
    let entry = dict(files, &info_hash);
    assert_eq!(integer(entry, b"complete"), 3);
    assert_eq!(integer(entry, b"incomplete"), 0);
    assert_eq!(integer(entry, b"downloaded"), 1);

    // A full scrape (no info_hash) lists every live swarm.
    let response = reqwest::get(format!("http://{address}/scrape"))
        .await
        .expect("full scrape request");
    let body = response.bytes().await.expect("full scrape body");
    let value: Value = serde_bencode::from_bytes(&body).expect("bencoded full scrape");
    let files = dict(&value, b"files");
    match files {
        Value::Dict(map) => assert!(map.contains_key(&info_hash.to_vec())),
        other => panic!("expected files dict, got {other:?}"),
    }

    // An unknown hash reports zero counts rather than failing the whole scrape.
    let unknown = [0xEE; 20];
    let response = reqwest::get(format!(
        "http://{address}/scrape?info_hash={}",
        percent_encode(&unknown)
    ))
    .await
    .expect("unknown scrape request");
    let body = response.bytes().await.expect("unknown scrape body");
    let value: Value = serde_bencode::from_bytes(&body).expect("bencoded unknown scrape");
    let entry = dict(dict(&value, b"files"), &unknown);
    assert_eq!(integer(entry, b"complete"), 0);
    assert_eq!(integer(entry, b"incomplete"), 0);

    task.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn malformed_announce_and_scrape_queries_are_rejected() {
    set_allow_private_tracker_targets(true);
    let (_handle, address, task) = start_tracker(TrackerConfig::default()).await;
    let info_hash = [0x51; 20];
    let peer_id = [0x52; 20];
    let valid = format!(
        "info_hash={}&peer_id={}&port=6881&uploaded=0&downloaded=0&left=0",
        percent_encode(&info_hash),
        percent_encode(&peer_id)
    );

    // Baseline proves the harness: a complete announce is accepted.
    assert_eq!(status(address, &format!("/announce?{valid}")).await, 200);

    let cases = [
        // Missing required parameters.
        format!(
            "peer_id={}&port=6881&uploaded=0&downloaded=0&left=0",
            percent_encode(&peer_id)
        ),
        format!(
            "info_hash={}&port=6881&uploaded=0&downloaded=0&left=0",
            percent_encode(&info_hash)
        ),
        // Wrong hash lengths.
        format!(
            "info_hash={}&peer_id={}&port=6881&uploaded=0&downloaded=0&left=0",
            percent_encode(&[0x51; 19]),
            percent_encode(&peer_id)
        ),
        format!(
            "info_hash={}&peer_id={}&port=6881&uploaded=0&downloaded=0&left=0",
            percent_encode(&info_hash),
            percent_encode(&[0x52; 21])
        ),
        // Port bounds.
        valid.replace("port=6881", "port=65536"),
        valid.replace("port=6881", "port=abc"),
        // Numeric bounds.
        valid.replace("uploaded=0", "uploaded=-1"),
        valid.replace("left=0", "left=99999999999999999999999"),
        // Enum/semantic validation.
        format!("{valid}&event=bogus"),
        format!("{valid}&compact=2"),
        format!("{valid}&event=started&event=stopped"),
        // Duplicate hash.
        format!("{valid}&info_hash={}", percent_encode(&info_hash)),
        // Oversized query.
        format!("{valid}&pad={}", "x".repeat(9_000)),
    ];

    for case in cases {
        assert_eq!(
            status(address, &format!("/announce?{case}")).await,
            400,
            "query must be rejected: {case}"
        );
    }

    for query in [
        "info_hash=short".to_string(),
        format!("info_hash={}", percent_encode(&[0u8; 19])),
        "info_hash=%zz".to_string(),
        "limit=1&ambiguous=2&".repeat(64),
    ] {
        assert_eq!(
            status(address, &format!("/scrape?{query}")).await,
            400,
            "scrape query must be rejected: {query}"
        );
    }

    assert_eq!(status(address, "/nope").await, 404);
    task.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn peer_cap_evicts_the_oldest_peer() {
    set_allow_private_tracker_targets(true);
    let (handle, address, task) = start_tracker(TrackerConfig {
        max_peers_per_swarm: 1,
        ..TrackerConfig::default()
    })
    .await;
    let client = HttpTracker::new().unwrap();
    let info_hash = [0x81; 20];

    client
        .announce(&announce_request(
            address,
            info_hash,
            [0x82; 20],
            7301,
            0,
            AnnounceEvent::Started,
            50,
        ))
        .await
        .expect("first peer");
    tokio::time::sleep(Duration::from_millis(5)).await;
    let second = client
        .announce(&announce_request(
            address,
            info_hash,
            [0x83; 20],
            7302,
            0,
            AnnounceEvent::Started,
            50,
        ))
        .await
        .expect("second peer");
    assert_eq!(second.complete, 1, "the cap retains exactly one peer");
    assert_eq!(handle.peer_counts(&info_hash), (1, 0));
    assert_eq!(
        handle.peer_endpoints(&info_hash),
        vec![("127.0.0.1".parse().unwrap(), 7302)],
        "the oldest peer is evicted"
    );

    task.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stale_peers_expire_and_swarms_are_dropped() {
    set_allow_private_tracker_targets(true);
    let (handle, address, task) = start_tracker(TrackerConfig {
        peer_timeout: Duration::from_millis(100),
        sweep_interval: Some(Duration::from_millis(25)),
        ..TrackerConfig::default()
    })
    .await;
    let client = HttpTracker::new().unwrap();
    let info_hash = [0x61; 20];

    let seeded = client
        .announce(&announce_request(
            address,
            info_hash,
            [0x71; 20],
            7201,
            0,
            AnnounceEvent::Started,
            50,
        ))
        .await
        .expect("seeder announce");
    assert_eq!(seeded.complete, 1);
    assert_eq!(handle.peer_counts(&info_hash), (1, 0));

    tokio::time::sleep(Duration::from_millis(200)).await;

    let leeching = client
        .announce(&announce_request(
            address,
            info_hash,
            [0x72; 20],
            7202,
            10,
            AnnounceEvent::Started,
            50,
        ))
        .await
        .expect("leecher announce after expiry");
    assert_eq!(leeching.complete, 0, "stale seeder must be expired");
    assert_eq!(leeching.incomplete, 1);
    assert!(leeching.peers.is_empty());
    assert_eq!(handle.peer_counts(&info_hash), (0, 1));

    // The background sweeper removes the last peer and then the empty swarm.
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(status(address, "/scrape").await, 200);
    assert_eq!(handle.swarm_count(), 0);

    task.abort();
}

fn peer_ports(response: &vtorrent_torrent::tracker::AnnounceResponse) -> Vec<u16> {
    let mut ports: Vec<u16> = response.peers.iter().map(|peer| peer.port).collect();
    ports.sort_unstable();
    ports
}

async fn status(address: SocketAddr, path_and_query: &str) -> u16 {
    let response = reqwest::get(format!("http://{address}{path_and_query}"))
        .await
        .expect("HTTP request");
    assert_ne!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    response.status().as_u16()
}

fn percent_encode(bytes: &[u8]) -> String {
    let mut encoded = String::with_capacity(bytes.len() * 3);
    for &byte in bytes {
        encoded.push_str(&format!("%{byte:02X}"));
    }
    encoded
}

fn dict<'a>(value: &'a Value, key: &[u8]) -> &'a Value {
    match value {
        Value::Dict(map) => map
            .get(key)
            .unwrap_or_else(|| panic!("missing key {:?}", String::from_utf8_lossy(key))),
        other => panic!(
            "expected dict for {:?}, got {other:?}",
            String::from_utf8_lossy(key)
        ),
    }
}

fn integer(value: &Value, key: &[u8]) -> i64 {
    match dict(value, key) {
        Value::Int(number) => *number,
        other => panic!(
            "expected integer for {:?}, got {other:?}",
            String::from_utf8_lossy(key)
        ),
    }
}

async fn stop_after_seed_snapshot(
    task: tokio::task::JoinHandle<()>,
    path: &Path,
    info_hash: &[u8; 20],
) {
    // The first snapshot can be empty if the persistence timer fires before the announce.
    let config = TrackerConfig {
        state_file: Some(path.to_owned()),
        peer_timeout: Duration::from_secs(60),
        ..TrackerConfig::default()
    };
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let snapshot = Tracker::new(config.clone()).unwrap();
        let counts = snapshot.handle().peer_counts(info_hash);
        if counts == (1, 0) {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "snapshot did not contain the announced seeder: {counts:?}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn snapshot_persists_and_reloads_swarm_state() {
    set_allow_private_tracker_targets(true);
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("tracker-state.json");
    let (_, address, task) = start_tracker(TrackerConfig {
        state_file: Some(path.clone()),
        persist_interval: Some(Duration::from_millis(50)),
        peer_timeout: Duration::from_secs(60),
        ..TrackerConfig::default()
    })
    .await;
    let client = HttpTracker::new().unwrap();
    let info_hash = [0x51; 20];
    client
        .announce(&announce_request(
            address,
            info_hash,
            [0x52; 20],
            7051,
            0,
            AnnounceEvent::Started,
            50,
        ))
        .await
        .expect("announce");
    stop_after_seed_snapshot(task, &path, &info_hash).await;
    assert!(path.is_file(), "snapshot file was not written");

    let reloaded = Tracker::new(TrackerConfig {
        state_file: Some(path),
        peer_timeout: Duration::from_secs(60),
        ..TrackerConfig::default()
    })
    .unwrap();
    assert_eq!(reloaded.handle().peer_counts(&info_hash), (1, 0));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn snapshot_drops_peers_older_than_the_timeout() {
    set_allow_private_tracker_targets(true);
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("tracker-state.json");
    let (_, address, task) = start_tracker(TrackerConfig {
        state_file: Some(path.clone()),
        persist_interval: Some(Duration::from_millis(50)),
        peer_timeout: Duration::from_secs(60),
        ..TrackerConfig::default()
    })
    .await;
    let client = HttpTracker::new().unwrap();
    let info_hash = [0x61; 20];
    client
        .announce(&announce_request(
            address,
            info_hash,
            [0x62; 20],
            7061,
            0,
            AnnounceEvent::Started,
            50,
        ))
        .await
        .expect("announce");
    stop_after_seed_snapshot(task, &path, &info_hash).await;
    // Snapshot ages are stored in whole seconds; wait past a full second so
    // the reload deterministically sees an expired peer.
    tokio::time::sleep(Duration::from_millis(2200)).await;

    let reloaded = Tracker::new(TrackerConfig {
        state_file: Some(path),
        peer_timeout: Duration::from_secs(1),
        ..TrackerConfig::default()
    })
    .unwrap();
    assert_eq!(reloaded.handle().peer_counts(&info_hash), (0, 0));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_non_listening_peer_is_tracked_but_not_served() {
    set_allow_private_tracker_targets(true);
    let (_handle, address, task) = start_tracker(TrackerConfig::default()).await;
    let client = HttpTracker::new().unwrap();
    let info_hash = [0x31; 20];

    let quiet = client
        .announce(&announce_request(
            address,
            info_hash,
            [0x04; 20],
            0,
            1_000,
            AnnounceEvent::Started,
            50,
        ))
        .await
        .expect("port 0 announce");
    assert_eq!(quiet.incomplete, 1);
    assert!(quiet.peers.is_empty());

    let visible = client
        .announce(&announce_request(
            address,
            info_hash,
            [0x05; 20],
            7_101,
            1_000,
            AnnounceEvent::Started,
            50,
        ))
        .await
        .expect("listening announce");
    assert_eq!(visible.incomplete, 2);
    assert!(
        peer_ports(&visible).is_empty(),
        "the port-0 peer is not served"
    );

    let third = client
        .announce(&announce_request(
            address,
            info_hash,
            [0x06; 20],
            7_102,
            1_000,
            AnnounceEvent::Started,
            50,
        ))
        .await
        .expect("second listening announce");
    assert_eq!(peer_ports(&third), vec![7_101]);

    task.abort();
}
