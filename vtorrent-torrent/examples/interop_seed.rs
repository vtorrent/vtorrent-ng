//! Manual interoperability harness: seed a torrent with the real seeder.
//!
//! Usage:
//!   cargo run -p vtorrent-torrent --example interop_seed -- <torrent> <dir> [port]
//!
//! The torrent must carry an HTTP tracker. The seeder announces to it and waits
//! for an external client. Receipts are not signed because no wallet key is
//! supplied; the test is about wire compatibility, not settlement.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;

use vtorrent_torrent::limits::TorrentRateLimiter;
use vtorrent_torrent::metainfo::Metainfo;
use vtorrent_torrent::peer_wire::random_peer_id;
use vtorrent_torrent::seed::{bind_seeder, run_seeder, SeederConfig, SeederRegistry, SeederState};
use vtorrent_torrent::session::{SessionManager, SessionState, TorrentSession};

const WALLET: &str = "VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUT";

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::DEBUG)
        .with_target(false)
        .init();

    let mut args = std::env::args().skip(1);
    let torrent_path = args
        .next()
        .ok_or("usage: interop_seed <torrent> <dir> [port] [bind]")?;
    let download_dir = PathBuf::from(
        args.next()
            .ok_or("usage: interop_seed <torrent> <dir> [port] [bind]")?,
    );
    let port: u16 = args
        .next()
        .unwrap_or_else(|| "26906".into())
        .parse()
        .map_err(|_| "port must be a number")?;
    let bind_ip = args.next().unwrap_or_else(|| "127.0.0.1".into());

    let bytes = std::fs::read(&torrent_path)?;
    let metainfo = Metainfo::from_bytes(&bytes)?;
    vtorrent_torrent::mse::set_mode(vtorrent_torrent::mse::MseMode::Prefer);
    vtorrent_torrent::tracker::set_allow_private_tracker_targets(true);

    let listen_addr = format!("{bind_ip}:{port}").parse()?;
    let listener = bind_seeder(listen_addr).await?;
    let bound = listener.local_addr()?;

    let sessions = Arc::new(RwLock::new(SessionManager::new()));
    let mut session = TorrentSession::new(metainfo.clone(), WALLET.into());
    session.id = "interop-seeder".into();
    session.state = SessionState::Seeding;
    session.selected_bytes_done = session.selected_bytes_total;
    sessions.write().await.add_session(session);

    let registry = Arc::new(SeederRegistry::new());
    registry
        .register("interop-seeder".into(), metainfo, download_dir, None)
        .await;

    let cancel = CancellationToken::new();
    let state = SeederState {
        registry,
        sessions,
        limits: Arc::new(TorrentRateLimiter::new(0, 0)),
        seed_ratio_target: Arc::new(RwLock::new(0.0)),
        wallet_wif: Arc::new(RwLock::new(None)),
        wallet_key_resolver: None,
        our_peer_id: random_peer_id(),
        receipt_throttle: Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
        cancel: cancel.clone(),
    };

    println!("SEEDER_LISTENING {bound}");
    // Give the script a moment to see the marker before the announce loop runs.
    tokio::time::sleep(Duration::from_millis(100)).await;
    run_seeder(
        listener,
        SeederConfig {
            listen_addr: bound,
            advertised_port: Some(bound.port()),
            max_connections: 8,
        },
        state,
    )
    .await?;
    cancel.cancel();
    Ok(())
}
