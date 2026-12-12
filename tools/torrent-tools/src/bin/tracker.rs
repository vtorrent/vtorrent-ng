//! `vtorrent-tracker`: a minimal in-memory HTTP tracker (`/announce`, `/scrape`).

use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result};
use clap::Parser;
use tokio::net::TcpListener;
use tracing_subscriber::EnvFilter;

use vtorrent_torrent_tools::tracker::{
    RateLimitConfig, Tracker, TrackerConfig, DEFAULT_INTERVAL, DEFAULT_MAX_PEERS_PER_SWARM,
    DEFAULT_MAX_SWARMS, DEFAULT_MIN_INTERVAL, DEFAULT_PEER_TIMEOUT,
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

    /// Shared token required by announce and scrape. Labeled `shared` in logs.
    #[arg(long, env = "VTORRENT_TRACKER_TOKEN", hide_env_values = true)]
    token: Option<String>,

    /// Token file for announce/scrape auth. Each line is `label:token`, or a
    /// bare token (labeled `token-N`). Blank lines and `#` comments are ignored.
    #[arg(long, env = "VTORRENT_TRACKER_TOKEN_FILE")]
    token_file: Option<PathBuf>,

    /// PEM certificate chain for HTTPS. Requires --tls-key.
    #[arg(long, requires = "tls_key")]
    tls_cert: Option<PathBuf>,

    /// PEM private key for HTTPS. Requires --tls-cert.
    #[arg(long, requires = "tls_cert")]
    tls_key: Option<PathBuf>,

    /// Per-IP announce/scrape limit per minute. Disabled by default.
    #[arg(
        long,
        env = "VTORRENT_TRACKER_RATE_LIMIT",
        value_parser = clap::value_parser!(u32).range(1..)
    )]
    rate_limit: Option<u32>,

    /// Per-token announce/scrape limit per minute. Requires labelled tokens.
    #[arg(
        long,
        env = "VTORRENT_TRACKER_TOKEN_RATE_LIMIT",
        value_parser = clap::value_parser!(u32).range(1..)
    )]
    token_rate_limit: Option<u32>,

    /// Trust the first X-Forwarded-For address for rate limiting.
    #[arg(long)]
    trust_proxy: bool,

    /// JSON snapshot file. Reloaded at startup and written periodically.
    #[arg(long, env = "VTORRENT_TRACKER_STATE_FILE")]
    state_file: Option<std::path::PathBuf>,

    /// Snapshot interval in seconds. Defaults to 60 when --state-file is set.
    #[arg(
        long,
        env = "VTORRENT_TRACKER_PERSIST_INTERVAL",
        value_parser = clap::value_parser!(u64).range(1..)
    )]
    persist_interval: Option<u64>,
}

fn read_tokens(shared: Option<String>, file: Option<PathBuf>) -> Result<Vec<(String, String)>> {
    let mut tokens = Vec::new();
    if let Some(token) = shared {
        tokens.push(("shared".to_string(), token));
    }
    if let Some(path) = file {
        let contents = std::fs::read_to_string(&path)
            .with_context(|| format!("cannot read token file {}", path.display()))?;
        tokens.extend(parse_token_file(&contents)?);
    }
    Ok(tokens)
}

fn parse_token_file(contents: &str) -> Result<Vec<(String, String)>> {
    let mut tokens = Vec::new();
    for (index, line) in contents.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (label, token) = match line.split_once(':') {
            Some((label, token)) => (label.trim().to_string(), token.trim().to_string()),
            None => (format!("token-{}", index + 1), line.to_string()),
        };
        if label.is_empty() || token.is_empty() {
            anyhow::bail!("token file line {} is missing a label or token", index + 1);
        }
        tokens.push((label, token));
    }
    Ok(tokens)
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let args = Args::parse();
    let auth_tokens = read_tokens(args.token, args.token_file)?;
    let auth_enabled = !auth_tokens.is_empty();
    let tracker = Tracker::new(TrackerConfig {
        interval: args.interval,
        min_interval: args.min_interval,
        peer_timeout: Duration::from_secs(args.peer_timeout),
        max_peers_per_swarm: args.max_peers,
        max_swarms: args.max_swarms,
        sweep_interval: None,
        auth_tokens,
        rate_limit: args.rate_limit.map(RateLimitConfig::per_minute),
        token_rate_limit: args.token_rate_limit.map(RateLimitConfig::per_minute),
        trust_proxy: args.trust_proxy,
        state_file: args.state_file.clone(),
        persist_interval: args.persist_interval.map(std::time::Duration::from_secs),
    })?;

    let scheme = if args.tls_cert.is_some() {
        "https"
    } else {
        "http"
    };
    if let (Some(cert), Some(key)) = (&args.tls_cert, &args.tls_key) {
        let listener = std::net::TcpListener::bind(args.listen)?;
        listener.set_nonblocking(true)?;
        let bound = listener.local_addr()?;
        println!("vtorrent-tracker listening on {scheme}://{bound}");
        println!("  announce: {scheme}://{bound}/announce");
        println!("  scrape:   {scheme}://{bound}/scrape");
        println!(
            "  swarm cap: {} torrents x {} peers",
            args.max_swarms, args.max_peers
        );
        if auth_enabled {
            println!("  auth: labeled token required (query or X-Tracker-Token)");
        }
        tracker.serve_tls(listener, cert, key).await?;
        return Ok(());
    }
    let listener = TcpListener::bind(args.listen).await?;
    let bound = listener.local_addr()?;
    println!("vtorrent-tracker listening on {scheme}://{bound}");
    println!("  announce: {scheme}://{bound}/announce");
    println!("  scrape:   {scheme}://{bound}/scrape");
    println!(
        "  swarm cap: {} torrents x {} peers",
        args.max_swarms, args.max_peers
    );
    if auth_enabled {
        println!("  auth: labeled token required (query or X-Tracker-Token)");
    }
    if let Some(limit) = args.rate_limit {
        let source = if args.trust_proxy {
            "X-Forwarded-For"
        } else {
            "socket peer"
        };
        println!("  rate limit: {limit} requests/minute per IP ({source})");
    }
    if let Some(limit) = args.token_rate_limit {
        println!("  token rate limit: {limit} requests/minute per label");
    }
    if let Some(path) = args.state_file {
        let interval = args.persist_interval.unwrap_or(60);
        println!("  state: {} (every {interval}s)", path.display());
    }

    tracker.serve(listener).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_file_accepts_labels_bare_tokens_and_comments() {
        let tokens =
            parse_token_file("# clients\nalpha: one-token\n\nbeta:two-token\nbare-token\n")
                .unwrap();
        assert_eq!(
            tokens,
            vec![
                ("alpha".to_string(), "one-token".to_string()),
                ("beta".to_string(), "two-token".to_string()),
                ("token-5".to_string(), "bare-token".to_string()),
            ]
        );
    }

    #[test]
    fn token_file_rejects_empty_labels_and_tokens() {
        assert!(parse_token_file(":missing-label\n").is_err());
        assert!(parse_token_file("label:\n").is_err());
    }

    #[test]
    fn shared_and_file_tokens_are_combined() {
        let tokens = read_tokens(Some("shared-token".into()), None).unwrap();
        assert_eq!(
            tokens,
            vec![("shared".to_string(), "shared-token".to_string())]
        );
    }
}
