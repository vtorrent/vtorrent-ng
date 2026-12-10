//! `vtorrent-tracker`: a minimal in-memory HTTP tracker (`/announce`, `/scrape`).

use std::net::SocketAddr;
use std::time::Duration;

use anyhow::Result;
use clap::Parser;
use tokio::net::TcpListener;
use tracing_subscriber::EnvFilter;

use vtorrent_torrent_tools::tracker::{
    Tracker, TrackerConfig, DEFAULT_INTERVAL, DEFAULT_MAX_PEERS_PER_SWARM, DEFAULT_MAX_SWARMS,
    DEFAULT_MIN_INTERVAL, DEFAULT_PEER_TIMEOUT,
};

#[derive(Debug, Parser)]
#[command(
    name = "vtorrent-tracker",
    version,
    about = "Self-contained HTTP BitTorrent tracker"
)]
struct Args {
    /// Address to listen on. Port 0 picks a free port.
    #[arg(long, default_value = "127.0.0.1:0")]
    listen: SocketAddr,

    /// Announce interval, in seconds.
    #[arg(long, default_value_t = DEFAULT_INTERVAL)]
    interval: u64,

    /// Minimum announce interval, in seconds.
    #[arg(long, default_value_t = DEFAULT_MIN_INTERVAL)]
    min_interval: u64,

    /// Drop peers that have been silent for this many seconds.
    #[arg(long, default_value_t = DEFAULT_PEER_TIMEOUT.as_secs())]
    peer_timeout: u64,

    /// Maximum peers retained per torrent.
    #[arg(long, default_value_t = DEFAULT_MAX_PEERS_PER_SWARM)]
    max_peers: usize,

    /// Maximum distinct torrents retained.
    #[arg(long, default_value_t = DEFAULT_MAX_SWARMS)]
    max_swarms: usize,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let args = Args::parse();
    let tracker = Tracker::new(TrackerConfig {
        interval: args.interval,
        min_interval: args.min_interval,
        peer_timeout: Duration::from_secs(args.peer_timeout),
        max_peers_per_swarm: args.max_peers,
        max_swarms: args.max_swarms,
        sweep_interval: None,
    })?;

    let listener = TcpListener::bind(args.listen).await?;
    let bound = listener.local_addr()?;
    println!("vtorrent-tracker listening on http://{bound}");
    println!("  announce: http://{bound}/announce");
    println!("  scrape:   http://{bound}/scrape");
    println!(
        "  swarm cap: {} torrents x {} peers",
        args.max_swarms, args.max_peers
    );

    tracker.serve(listener).await?;
    Ok(())
}
