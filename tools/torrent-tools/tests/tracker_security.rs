//! Tracker access-control tests: shared-token auth, per-IP rate limiting, and
//! the disabled-by-default behavior of both.

use std::net::SocketAddr;
use std::time::Duration;

use reqwest::header::RETRY_AFTER;
use reqwest::StatusCode;
use serde_bencode::value::Value;
use vtorrent_torrent::tracker::set_allow_private_tracker_targets;
use vtorrent_torrent_tools::tracker::{RateLimitConfig, Tracker, TrackerConfig};

const TOKEN: &str = "test-shared-token";

async fn start_tracker(config: TrackerConfig) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let tracker = Tracker::new(config).expect("valid tracker configuration");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind tracker");
    let address = listener.local_addr().expect("local address");
    let task = tokio::spawn(async move {
        let _ = tracker.serve(listener).await;
    });
    (address, task)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn token_is_accepted_via_query_and_header() {
    set_allow_private_tracker_targets(true);
    let (address, task) = start_tracker(TrackerConfig {
        auth_tokens: vec![("test".into(), TOKEN.into())],
        ..TrackerConfig::default()
    })
    .await;
    let client = reqwest::Client::new();
    let announce = announce_query([0x41; 20], [0x42; 20], 7401);

    let response = client
        .get(format!("http://{address}/announce?{announce}"))
        .send()
        .await
        .expect("announce without token");
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let body = response.bytes().await.expect("failure body");
    assert!(
        !String::from_utf8_lossy(&body).contains(TOKEN),
        "the expected token must never appear in the response"
    );
    assert!(failure_reason(&body).contains("token"));

    let response = client
        .get(format!("http://{address}/announce?token=wrong&{announce}"))
        .send()
        .await
        .expect("announce with wrong token");
    assert_eq!(response.status(), StatusCode::FORBIDDEN);

    let response = client
        .get(format!("http://{address}/announce?{announce}"))
        .header("X-Tracker-Token", "wrong")
        .send()
        .await
        .expect("announce with wrong header token");
    assert_eq!(response.status(), StatusCode::FORBIDDEN);

    let response = client
        .get(format!(
            "http://{address}/announce?token={TOKEN}&{announce}"
        ))
        .send()
        .await
        .expect("announce with query token");
    assert_eq!(response.status(), StatusCode::OK);
    assert_announce_ok(&response.bytes().await.expect("announce body"));

    let response = client
        .get(format!("http://{address}/announce?{announce}"))
        .header("X-Tracker-Token", TOKEN)
        .send()
        .await
        .expect("announce with header token");
    assert_eq!(response.status(), StatusCode::OK);

    let response = client
        .get(format!("http://{address}/scrape"))
        .send()
        .await
        .expect("scrape without token");
    assert_eq!(response.status(), StatusCode::FORBIDDEN);

    let response = client
        .get(format!("http://{address}/scrape?token={TOKEN}"))
        .send()
        .await
        .expect("scrape with query token");
    assert_eq!(response.status(), StatusCode::OK);

    let response = client
        .get(format!("http://{address}/scrape"))
        .header("X-Tracker-Token", TOKEN)
        .send()
        .await
        .expect("scrape with header token");
    assert_eq!(response.status(), StatusCode::OK);

    task.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rate_limit_returns_429_and_recovers() {
    set_allow_private_tracker_targets(true);
    let (address, task) = start_tracker(TrackerConfig {
        rate_limit: Some(RateLimitConfig {
            requests_per_minute: 2,
            window: Duration::from_millis(300),
            max_entries: 32,
        }),
        ..TrackerConfig::default()
    })
    .await;
    let client = reqwest::Client::new();
    let url = format!("http://{address}/scrape");

    for expected in [StatusCode::OK, StatusCode::OK] {
        let response = client.get(&url).send().await.expect("allowed request");
        assert_eq!(response.status(), expected);
    }

    let response = client.get(&url).send().await.expect("limited request");
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    let retry_after: u64 = response
        .headers()
        .get(RETRY_AFTER)
        .expect("Retry-After header")
        .to_str()
        .expect("ASCII Retry-After")
        .parse()
        .expect("numeric Retry-After");
    assert!(retry_after >= 1);
    assert!(failure_reason(&response.bytes().await.expect("limit body")).contains("rate"));

    tokio::time::sleep(Duration::from_millis(400)).await;

    let response = client
        .get(format!(
            "http://{address}/announce?{}",
            announce_query([0x51; 20], [0x52; 20], 7402)
        ))
        .send()
        .await
        .expect("request after the window");
    assert_eq!(response.status(), StatusCode::OK);

    task.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn forwarded_for_is_used_only_with_trust_proxy() {
    set_allow_private_tracker_targets(true);
    let client = reqwest::Client::new();
    let config = TrackerConfig {
        rate_limit: Some(RateLimitConfig {
            requests_per_minute: 1,
            window: Duration::from_secs(60),
            max_entries: 32,
        }),
        ..TrackerConfig::default()
    };

    let (address, task) = start_tracker(TrackerConfig {
        trust_proxy: true,
        ..config.clone()
    })
    .await;
    for (forwarded, expected) in [
        ("198.51.100.7", StatusCode::OK),
        ("198.51.100.7", StatusCode::TOO_MANY_REQUESTS),
        ("198.51.100.8", StatusCode::OK),
    ] {
        let response = client
            .get(format!("http://{address}/scrape"))
            .header("X-Forwarded-For", forwarded)
            .send()
            .await
            .expect("proxied scrape");
        assert_eq!(response.status(), expected, "forwarded address {forwarded}");
    }

    let response = client
        .get(format!(
            "http://{address}/announce?{}",
            announce_query([0x71; 20], [0x72; 20], 7501)
        ))
        .header("X-Forwarded-For", "198.51.100.9")
        .send()
        .await
        .expect("proxied announce");
    assert_eq!(response.status(), StatusCode::OK);

    let response = client
        .get(format!(
            "http://{address}/announce?{}",
            announce_query([0x71; 20], [0x73; 20], 7502)
        ))
        .header("X-Forwarded-For", "198.51.100.10")
        .send()
        .await
        .expect("second proxied announce");
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        compact_peers(&response.bytes().await.expect("announce body")),
        vec![198, 51, 100, 9, 0x1D, 0x4D],
        "the forwarded address is advertised to other peers"
    );
    task.abort();

    let (address, task) = start_tracker(config).await;
    for (forwarded, expected) in [
        ("198.51.100.7", StatusCode::OK),
        ("198.51.100.8", StatusCode::TOO_MANY_REQUESTS),
    ] {
        let response = client
            .get(format!("http://{address}/scrape"))
            .header("X-Forwarded-For", forwarded)
            .send()
            .await
            .expect("untrusted proxy scrape");
        assert_eq!(
            response.status(),
            expected,
            "without --trust-proxy the socket peer is used"
        );
    }
    task.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn disabled_token_and_rate_limit_keep_existing_behavior() {
    set_allow_private_tracker_targets(true);
    let (address, task) = start_tracker(TrackerConfig::default()).await;
    let client = reqwest::Client::new();

    for port in 7410..7415u16 {
        let response = client
            .get(format!(
                "http://{address}/announce?{}",
                announce_query([0x61; 20], [port as u8; 20], port)
            ))
            .header("X-Tracker-Token", "arbitrary")
            .send()
            .await
            .expect("open announce");
        assert_eq!(response.status(), StatusCode::OK);
        assert!(response.headers().get(RETRY_AFTER).is_none());
    }

    let response = client
        .get(format!("http://{address}/scrape?token=arbitrary"))
        .send()
        .await
        .expect("open scrape");
    assert_eq!(response.status(), StatusCode::OK);

    task.abort();
}

fn announce_query(info_hash: [u8; 20], peer_id: [u8; 20], port: u16) -> String {
    format!(
        "info_hash={}&peer_id={}&port={port}&uploaded=0&downloaded=0&left=0",
        percent_encode(&info_hash),
        percent_encode(&peer_id)
    )
}

fn percent_encode(bytes: &[u8]) -> String {
    let mut encoded = String::with_capacity(bytes.len() * 3);
    for &byte in bytes {
        encoded.push_str(&format!("%{byte:02X}"));
    }
    encoded
}

fn bencoded(body: &[u8]) -> Value {
    serde_bencode::from_bytes(body).expect("bencoded tracker response")
}

fn assert_announce_ok(body: &[u8]) {
    let value = bencoded(body);
    let Value::Dict(dict) = value else {
        panic!("announce response must be a dict");
    };
    assert!(!dict.contains_key(b"failure reason".as_slice()));
    assert!(dict.contains_key(b"interval".as_slice()));
}

fn failure_reason(body: &[u8]) -> String {
    let value = bencoded(body);
    let Value::Dict(dict) = value else {
        panic!("failure response must be a dict");
    };
    match dict.get(b"failure reason".as_slice()) {
        Some(Value::Bytes(message)) => String::from_utf8_lossy(message).into_owned(),
        other => panic!("missing failure reason: {other:?}"),
    }
}

fn compact_peers(body: &[u8]) -> Vec<u8> {
    let value = bencoded(body);
    let Value::Dict(dict) = value else {
        panic!("announce response must be a dict");
    };
    match dict.get(b"peers".as_slice()) {
        Some(Value::Bytes(peers)) => peers.clone(),
        other => panic!("missing peers: {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn token_rate_limit_is_per_label() {
    set_allow_private_tracker_targets(true);
    let (address, task) = start_tracker(TrackerConfig {
        auth_tokens: vec![
            ("client-a".into(), "token-a".into()),
            ("client-b".into(), "token-b".into()),
        ],
        token_rate_limit: Some(RateLimitConfig {
            requests_per_minute: 2,
            window: Duration::from_secs(60),
            max_entries: 32,
        }),
        ..TrackerConfig::default()
    })
    .await;
    let client = reqwest::Client::new();
    for _ in 0..2 {
        let response = client
            .get(format!("http://{address}/scrape?token=token-a"))
            .send()
            .await
            .expect("authenticated scrape");
        assert_eq!(response.status(), StatusCode::OK);
    }
    let response = client
        .get(format!("http://{address}/scrape?token=token-a"))
        .send()
        .await
        .expect("rate-limited scrape");
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    assert!(response.headers().get(RETRY_AFTER).is_some());

    let response = client
        .get(format!("http://{address}/scrape?token=token-b"))
        .send()
        .await
        .expect("second label is unaffected");
    assert_eq!(response.status(), StatusCode::OK);

    task.abort();
}
