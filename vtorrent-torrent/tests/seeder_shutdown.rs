use std::sync::Arc;
use std::time::Duration;
use tokio::net::{TcpListener, TcpStream};
use tokio::time::timeout;
use vtorrent_torrent::seed::{run_seeder, SeederConfig, SeederState};

#[tokio::test]
async fn shutdown_releases_a_full_listener_and_stalled_handshake() {
    vtorrent_torrent::tracker::set_allow_private_tracker_targets(true);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let config = SeederConfig {
        listen_addr: addr,
        advertised_port: None,
        max_connections: 1,
    };
    let state = SeederState {
        registry: Default::default(),
        sessions: Default::default(),
        limits: Arc::new(vtorrent_torrent::limits::TorrentRateLimiter::new(0, 0)),
        seed_ratio_target: Default::default(),
        wallet_wif: Default::default(),
        wallet_key_resolver: None,
        our_peer_id: [0x61; 20],
        receipt_throttle: Default::default(),
        cancel: Default::default(),
    };
    let stop = state.cancel.clone();
    let wallet = Arc::downgrade(&state.wallet_wif);
    let task = tokio::spawn(run_seeder(listener, config, state));
    let _peer = TcpStream::connect(addr).await.unwrap();
    timeout(Duration::from_secs(2), async {
        while wallet.strong_count() < 2 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("seeder never accepted the connection");
    stop.cancel();
    timeout(Duration::from_secs(3), task)
        .await
        .expect("seeder blocked waiting for a slot")
        .unwrap()
        .unwrap();
    assert!(
        wallet.upgrade().is_none(),
        "the connection retained the old wallet"
    );
    TcpListener::bind(addr).await.unwrap();
}
