//! Manual interoperability harness: download a torrent with the real engine.
//!
//! Usage:
//!   cargo run -p vtorrent-torrent --example interop_download -- <torrent> <dir>
//!
//! The torrent must carry an HTTP tracker. The engine uses the same code as the
//! daemon; only the wallet-derived receipt key is absent, because this harness
//! is for wire compatibility, not incentive settlement.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;

use vtorrent_torrent::engine::run_engine;
use vtorrent_torrent::limits::TorrentRateLimiter;
use vtorrent_torrent::metainfo::Metainfo;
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
        .ok_or("usage: interop_download <torrent> <dir>")?;
    let download_dir = args
        .next()
        .ok_or("usage: interop_download <torrent> <dir>")?;
    let bytes = std::fs::read(&torrent_path)?;
    let metainfo = Metainfo::from_bytes(&bytes)?;
    vtorrent_torrent::mse::set_mode(vtorrent_torrent::mse::MseMode::Prefer);

    // The tracker and peers are loopback in this harness.
    vtorrent_torrent::tracker::set_allow_private_tracker_targets(true);

    if let Some(tracker_url) = metainfo.announce.clone() {
        let tracker = vtorrent_torrent::tracker::HttpTracker::new()?;
        match tracker.scrape(&tracker_url, &metainfo.info_hash).await {
            Ok((seeders, leechers)) => {
                println!("tracker scrape: seeders={seeders} leechers={leechers}")
            }
            Err(error) => eprintln!("tracker scrape failed: {error}"),
        }
    }

    let sessions = Arc::new(RwLock::new(SessionManager::new()));
    let session = TorrentSession::new(metainfo, WALLET.into());
    let id = session.id.clone();
    sessions.write().await.add_session(session);

    let cancel = CancellationToken::new();
    let engine = tokio::spawn(run_engine(
        id.clone(),
        Arc::clone(&sessions),
        PathBuf::from(&download_dir),
        6881,
        Arc::new(TorrentRateLimiter::new(0, 0)),
        Arc::new(RwLock::new(0.0)),
        cancel.clone(),
        None,
        None,
    ));

    let deadline = tokio::time::Instant::now() + Duration::from_secs(240);
    let result = loop {
        let report = {
            let guard = sessions.read().await;
            guard.get_session(&id).map(|session| {
                (
                    session.state,
                    session.bytes_downloaded,
                    session.metainfo.total_size,
                    session.peers.len(),
                )
            })
        };
        match report {
            Ok((SessionState::Seeding, downloaded, total, _)) => {
                println!("complete: {downloaded}/{total} bytes");
                break Ok(());
            }
            Ok((
                state @ (SessionState::Error | SessionState::Stopped),
                downloaded,
                total,
                peers,
            )) => {
                let error = sessions
                    .read()
                    .await
                    .get_session(&id)
                    .ok()
                    .and_then(|session| session.error.clone());
                break Err(format!(
                    "engine stopped in {state:?} at {downloaded}/{total} bytes with {peers} peers: {}",
                    error.unwrap_or_default()
                ));
            }
            Ok(_) => {}
            Err(error) => break Err(format!("session disappeared: {error}")),
        }
        if tokio::time::Instant::now() >= deadline {
            break Err("download timed out after 240 seconds".into());
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    };

    cancel.cancel();
    engine.abort();
    match result {
        Ok(()) => Ok(()),
        Err(error) => Err(error.into()),
    }
}
