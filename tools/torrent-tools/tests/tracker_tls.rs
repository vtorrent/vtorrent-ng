//! The tracker can serve HTTPS directly with a PEM certificate and key.

use std::net::SocketAddr;
use std::time::Duration;

use rcgen::{generate_simple_self_signed, CertifiedKey};
use serde_bencode::value::Value;
use vtorrent_torrent_tools::tracker::{Tracker, TrackerConfig};

const TOKEN: &str = "tls-client-token";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tls_tracker_serves_an_authenticated_scrape() {
    let directory = tempfile::tempdir().unwrap();
    let CertifiedKey { cert, key_pair } =
        generate_simple_self_signed(vec!["localhost".to_string()]).unwrap();
    let cert_path = directory.path().join("cert.pem");
    let key_path = directory.path().join("key.pem");
    std::fs::write(&cert_path, cert.pem()).unwrap();
    std::fs::write(&key_path, key_pair.serialize_pem()).unwrap();

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address: SocketAddr = listener.local_addr().unwrap();
    let tracker = Tracker::new(TrackerConfig {
        auth_tokens: vec![("tls-test".into(), TOKEN.into())],
        ..TrackerConfig::default()
    })
    .unwrap();
    let task = tokio::spawn(async move {
        let _ = tracker.serve_tls(listener, &cert_path, &key_path).await;
    });

    let client = reqwest::Client::builder()
        .danger_accept_invalid_certs(true)
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    let response = client
        .get(format!("https://{address}/scrape?token={TOKEN}"))
        .send()
        .await
        .expect("HTTPS scrape");
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let body = response.bytes().await.unwrap();
    let value: Value = serde_bencode::from_bytes(&body).expect("bencoded scrape");
    assert!(matches!(value, Value::Dict(_)));

    let unauthorized = client
        .get(format!("https://{address}/scrape?token=wrong"))
        .send()
        .await
        .expect("HTTPS scrape without a token");
    assert_eq!(unauthorized.status(), reqwest::StatusCode::FORBIDDEN);

    task.abort();
}
