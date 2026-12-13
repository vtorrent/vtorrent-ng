//! Self-contained HTTP BitTorrent tracker (`/announce` and `/scrape`).
//!
//! State is in-memory only: peers are keyed by `info_hash` + `peer_id`,
//! expired after a configurable timeout, and every collection is bounded so an
//! untrusted swarm cannot grow the tracker without limit.

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::{ConnectInfo, RawQuery, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use serde_bencode::value::Value;
use tokio::net::TcpListener;

/// Default re-announce interval advertised to peers, in seconds.
pub const DEFAULT_INTERVAL: u64 = 1_800;
/// Default minimum re-announce interval, in seconds.
pub const DEFAULT_MIN_INTERVAL: u64 = 900;
/// Default time after which a silent peer is forgotten.
pub const DEFAULT_PEER_TIMEOUT: Duration = Duration::from_secs(1_800);
/// Default cap on peers retained per swarm.
pub const DEFAULT_MAX_PEERS_PER_SWARM: usize = 2_000;
/// Default cap on tracked swarms.
pub const DEFAULT_MAX_SWARMS: usize = 10_000;
/// Default cap on distinct client addresses tracked by the rate limiter.
pub const DEFAULT_MAX_RATE_LIMIT_ENTRIES: usize = 65_536;
/// Maximum peers returned in one announce response.
pub const MAX_PEERS_PER_RESPONSE: usize = 200;
/// Maximum hashes accepted in one scrape request.
pub const MAX_SCRAPE_HASHES: usize = 64;
/// Maximum hashes returned by a full scrape.
pub const MAX_FULL_SCRAPE: usize = 1_024;
/// Maximum raw query-string length.
const MAX_QUERY_BYTES: usize = 8 * 1024;
/// Maximum number of query parameters.
const MAX_QUERY_PARAMS: usize = 64;
/// Maximum decoded length of a single parameter value.
const MAX_PARAM_VALUE: usize = 1_024;
/// Header carrying the shared tracker token.
const TOKEN_HEADER: &str = "x-tracker-token";
/// Header carrying the original client address when behind a trusted proxy.
const FORWARDED_FOR_HEADER: &str = "x-forwarded-for";

/// Tracker errors.
#[derive(Debug, thiserror::Error)]
pub enum TrackerError {
    #[error("{0}")]
    BadRequest(String),
    #[error("invalid tracker configuration: {0}")]
    InvalidConfig(String),
    #[error("invalid or missing tracker token")]
    Forbidden,
    #[error("rate limit exceeded")]
    RateLimited(Duration),
    #[error("tracker I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// Per-IP request limit for announce and scrape.
#[derive(Debug, Clone)]
pub struct RateLimitConfig {
    /// Requests allowed per address within `window`.
    pub requests_per_minute: u32,
    /// Window over which requests are counted (normally 60 seconds).
    pub window: Duration,
    /// Maximum distinct client addresses tracked. Expired buckets are pruned.
    pub max_entries: usize,
}

impl RateLimitConfig {
    /// A limit of `requests_per_minute` requests per fixed 60-second window.
    pub fn per_minute(requests_per_minute: u32) -> Self {
        Self {
            requests_per_minute,
            window: Duration::from_secs(60),
            max_entries: DEFAULT_MAX_RATE_LIMIT_ENTRIES,
        }
    }
}

/// Tracker configuration.
#[derive(Debug, Clone)]
pub struct TrackerConfig {
    /// Announce interval advertised to peers, in seconds.
    pub interval: u64,
    /// Minimum announce interval advertised to peers, in seconds.
    pub min_interval: u64,
    /// Peers that have not announced for this long are dropped.
    pub peer_timeout: Duration,
    /// Maximum peers retained per info hash.
    pub max_peers_per_swarm: usize,
    /// Maximum distinct info hashes retained.
    pub max_swarms: usize,
    /// Background expiry cadence. `None` derives a value from `peer_timeout`.
    pub sweep_interval: Option<Duration>,
    /// Labelled tokens accepted on announce and scrape. Empty disables auth.
    /// A label identifies the client in logs and allows one client to be
    /// rotated without changing every other token.
    pub auth_tokens: Vec<(String, String)>,
    /// Per-IP request limit for announce and scrape. `None` disables limiting.
    pub rate_limit: Option<RateLimitConfig>,
    /// Per-token request limit for announce and scrape. Requires labelled
    /// tokens; unauthenticated requests are not counted here. `None` disables.
    pub token_rate_limit: Option<RateLimitConfig>,
    /// Trust the first `X-Forwarded-For` address for rate limits and peer addresses.
    pub trust_proxy: bool,
    /// Optional JSON snapshot file. When set, swarms are loaded at startup and
    /// written periodically so a tracker restart does not drop the swarm.
    pub state_file: Option<PathBuf>,
    /// Snapshot cadence. `None` uses 60 seconds.
    pub persist_interval: Option<Duration>,
}

impl Default for TrackerConfig {
    fn default() -> Self {
        Self {
            interval: DEFAULT_INTERVAL,
            min_interval: DEFAULT_MIN_INTERVAL,
            peer_timeout: DEFAULT_PEER_TIMEOUT,
            max_peers_per_swarm: DEFAULT_MAX_PEERS_PER_SWARM,
            max_swarms: DEFAULT_MAX_SWARMS,
            sweep_interval: None,
            auth_tokens: Vec::new(),
            rate_limit: None,
            token_rate_limit: None,
            trust_proxy: false,
            state_file: None,
            persist_interval: None,
        }
    }
}

#[derive(Debug, Clone)]
struct PeerEntry {
    ip: IpAddr,
    port: u16,
    left: u64,
    last_seen: Instant,
    completed: bool,
}

#[derive(Debug, Default)]
struct Swarm {
    peers: HashMap<[u8; 20], PeerEntry>,
    /// Number of `completed` events observed for this swarm.
    downloaded: u64,
}

impl Swarm {
    fn counts(&self) -> (u32, u32) {
        let complete = self.peers.values().filter(|peer| peer.left == 0).count() as u32;
        let incomplete = self.peers.len() as u32 - complete;
        (complete, incomplete)
    }
}

struct Inner {
    swarms: HashMap<[u8; 20], Swarm>,
    peer_timeout: Duration,
    max_peers_per_swarm: usize,
    max_swarms: usize,
}

struct RateLimiter<K> {
    buckets: HashMap<K, RateBucket>,
    last_prune: Instant,
}

struct RateBucket {
    window_started: Instant,
    count: u32,
}

impl<K: std::cmp::Eq + std::hash::Hash + Clone> RateLimiter<K> {
    fn new(now: Instant) -> Self {
        Self {
            buckets: HashMap::new(),
            last_prune: now,
        }
    }

    fn check(&mut self, key: K, config: &RateLimitConfig, now: Instant) -> Result<(), Duration> {
        self.prune_if_due(config.window, now);
        if !self.buckets.contains_key(&key) && self.buckets.len() >= config.max_entries {
            self.prune(now, config.window);
            if self.buckets.len() >= config.max_entries {
                return Err(config.window);
            }
        }
        let bucket = self.buckets.entry(key).or_insert(RateBucket {
            window_started: now,
            count: 0,
        });
        let elapsed = now.saturating_duration_since(bucket.window_started);
        if elapsed >= config.window {
            bucket.window_started = now;
            bucket.count = 0;
        }
        if bucket.count >= config.requests_per_minute {
            return Err(config
                .window
                .saturating_sub(elapsed)
                .max(Duration::from_secs(1)));
        }
        bucket.count += 1;
        Ok(())
    }

    fn prune_if_due(&mut self, window: Duration, now: Instant) {
        if now.saturating_duration_since(self.last_prune) >= window {
            self.prune(now, window);
            self.last_prune = now;
        }
    }

    fn prune(&mut self, now: Instant, window: Duration) {
        self.buckets
            .retain(|_, bucket| now.saturating_duration_since(bucket.window_started) < window);
    }
}

#[derive(Debug, Clone)]
struct AuthToken {
    label: String,
    token: Vec<u8>,
}

struct AppState {
    inner: Arc<Mutex<Inner>>,
    interval: u64,
    min_interval: u64,
    auth_tokens: Vec<AuthToken>,
    rate_limit: Option<RateLimitConfig>,
    token_rate_limit: Option<RateLimitConfig>,
    trust_proxy: bool,
    rate_limiter: Mutex<RateLimiter<IpAddr>>,
    token_rate_limiter: Mutex<RateLimiter<String>>,
}

/// Cloneable handle for inspecting a running tracker (tests, monitoring).
#[derive(Clone)]
pub struct TrackerHandle {
    state: Arc<AppState>,
}

impl TrackerHandle {
    /// Number of (seeders, leechers) currently stored for an info hash.
    pub fn peer_counts(&self, info_hash: &[u8; 20]) -> (u32, u32) {
        let inner = self.state.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner
            .swarms
            .get(info_hash)
            .map(Swarm::counts)
            .unwrap_or((0, 0))
    }

    /// Number of tracked swarms.
    pub fn swarm_count(&self) -> usize {
        self.state
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .swarms
            .len()
    }

    /// Peer endpoints stored for an info hash, sorted by address and port.
    pub fn peer_endpoints(&self, info_hash: &[u8; 20]) -> Vec<(IpAddr, u16)> {
        let inner = self.state.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut endpoints: Vec<(IpAddr, u16)> = inner
            .swarms
            .get(info_hash)
            .map(|swarm| {
                swarm
                    .peers
                    .values()
                    .map(|peer| (peer.ip, peer.port))
                    .collect()
            })
            .unwrap_or_default();
        endpoints.sort();
        endpoints
    }
}

/// An HTTP tracker server.
pub struct Tracker {
    state: Arc<AppState>,
    sweep_interval: Duration,
    peer_timeout: Duration,
    state_file: Option<PathBuf>,
    persist_interval: Duration,
}

impl Tracker {
    /// Build a tracker after validating the configuration.
    pub fn new(config: TrackerConfig) -> Result<Self, TrackerError> {
        if config.interval == 0 || config.interval > i64::MAX as u64 {
            return Err(TrackerError::InvalidConfig(
                "interval must be between 1 and i64::MAX".into(),
            ));
        }
        if config.min_interval > config.interval {
            return Err(TrackerError::InvalidConfig(
                "min_interval must not exceed interval".into(),
            ));
        }
        if config.peer_timeout.is_zero() {
            return Err(TrackerError::InvalidConfig(
                "peer_timeout must be greater than zero".into(),
            ));
        }
        if config.max_peers_per_swarm == 0 {
            return Err(TrackerError::InvalidConfig(
                "max_peers_per_swarm must be greater than zero".into(),
            ));
        }
        if config.max_swarms == 0 {
            return Err(TrackerError::InvalidConfig(
                "max_swarms must be greater than zero".into(),
            ));
        }
        if config.sweep_interval.is_some_and(|value| value.is_zero()) {
            return Err(TrackerError::InvalidConfig(
                "sweep_interval must be greater than zero".into(),
            ));
        }
        if config.persist_interval.is_some_and(|value| value.is_zero()) {
            return Err(TrackerError::InvalidConfig(
                "persist_interval must be greater than zero".into(),
            ));
        }
        let mut labels = HashSet::new();
        let mut tokens = HashSet::new();
        for (label, token) in &config.auth_tokens {
            if label.trim().is_empty() {
                return Err(TrackerError::InvalidConfig(
                    "token labels must not be empty".into(),
                ));
            }
            if token.is_empty() {
                return Err(TrackerError::InvalidConfig(format!(
                    "token {label:?} must not be empty"
                )));
            }
            if !labels.insert(label.clone()) {
                return Err(TrackerError::InvalidConfig(format!(
                    "duplicate token label {label:?}"
                )));
            }
            if !tokens.insert(token.clone()) {
                return Err(TrackerError::InvalidConfig(
                    "duplicate token values are not allowed".into(),
                ));
            }
        }
        for (name, limit) in [
            ("rate_limit", config.rate_limit.as_ref()),
            ("token_rate_limit", config.token_rate_limit.as_ref()),
        ] {
            if let Some(limit) = limit {
                if limit.requests_per_minute == 0 {
                    return Err(TrackerError::InvalidConfig(format!(
                        "{name} requests_per_minute must be greater than zero"
                    )));
                }
                if limit.window.is_zero() {
                    return Err(TrackerError::InvalidConfig(format!(
                        "{name} window must be greater than zero"
                    )));
                }
                if limit.max_entries == 0 {
                    return Err(TrackerError::InvalidConfig(format!(
                        "{name} max_entries must be greater than zero"
                    )));
                }
            }
        }

        let sweep_interval = config.sweep_interval.unwrap_or_else(|| {
            (config.peer_timeout / 2).clamp(Duration::from_millis(50), Duration::from_secs(60))
        });
        let persist_interval = config
            .persist_interval
            .unwrap_or_else(|| Duration::from_secs(60));
        let swarms = config
            .state_file
            .as_ref()
            .and_then(|path| {
                load_snapshot(
                    path,
                    config.peer_timeout,
                    config.max_swarms,
                    config.max_peers_per_swarm,
                )
            })
            .unwrap_or_default();
        let state = Arc::new(AppState {
            inner: Arc::new(Mutex::new(Inner {
                swarms,
                peer_timeout: config.peer_timeout,
                max_peers_per_swarm: config.max_peers_per_swarm,
                max_swarms: config.max_swarms,
            })),
            interval: config.interval,
            min_interval: config.min_interval,
            auth_tokens: config
                .auth_tokens
                .iter()
                .map(|(label, token)| AuthToken {
                    label: label.clone(),
                    token: token.as_bytes().to_vec(),
                })
                .collect(),
            rate_limit: config.rate_limit,
            token_rate_limit: config.token_rate_limit,
            trust_proxy: config.trust_proxy,
            rate_limiter: Mutex::new(RateLimiter::new(Instant::now())),
            token_rate_limiter: Mutex::new(RateLimiter::new(Instant::now())),
        });
        Ok(Self {
            state,
            sweep_interval,
            peer_timeout: config.peer_timeout,
            state_file: config.state_file,
            persist_interval,
        })
    }

    /// A handle that can observe live tracker state.
    pub fn handle(&self) -> TrackerHandle {
        TrackerHandle {
            state: Arc::clone(&self.state),
        }
    }

    fn router(&self) -> Router {
        Router::new()
            .route("/announce", get(announce_handler))
            .route("/scrape", get(scrape_handler))
            .with_state(Arc::clone(&self.state))
    }

    /// Serve plain HTTP until the listener fails or the future is dropped.
    pub async fn serve(self, listener: TcpListener) -> Result<(), TrackerError> {
        let app = self.router();
        let sweep = sweep_loop(
            Arc::clone(&self.state),
            self.sweep_interval,
            self.peer_timeout,
        );
        let persist = persist_task(
            Arc::clone(&self.state),
            self.state_file.clone(),
            self.persist_interval,
        );
        tokio::select! {
            result = axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            ) => result.map_err(TrackerError::from),
            _ = sweep => Ok(()),
            _ = persist => Ok(()),
        }
    }

    /// Serve HTTPS with a PEM certificate chain and private key. The caller
    /// provides the bound listener so a port-0 deployment can report the
    /// actual address before serving.
    pub async fn serve_tls(
        self,
        listener: std::net::TcpListener,
        cert_path: &std::path::Path,
        key_path: &std::path::Path,
    ) -> Result<(), TrackerError> {
        use axum_server::tls_rustls::RustlsConfig;

        // axum-server's no-provider feature requires the process provider.
        // Ring is chosen explicitly; the deprecation only notes that ring does
        // not implement post-quantum key exchange yet.
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
        let config = RustlsConfig::from_pem_file(cert_path, key_path)
            .await
            .map_err(|error| {
                TrackerError::InvalidConfig(format!("invalid TLS certificate or key: {error}"))
            })?;
        let app = self
            .router()
            .into_make_service_with_connect_info::<SocketAddr>();
        let sweep = sweep_loop(
            Arc::clone(&self.state),
            self.sweep_interval,
            self.peer_timeout,
        );
        let reload = reload_tls_on_hangup(
            config.clone(),
            cert_path.to_path_buf(),
            key_path.to_path_buf(),
        );
        let persist = persist_task(
            Arc::clone(&self.state),
            self.state_file.clone(),
            self.persist_interval,
        );
        let server = axum_server::from_tcp_rustls(listener, config).map_err(TrackerError::Io)?;
        tokio::select! {
            result = server.serve(app) => result.map_err(TrackerError::Io),
            _ = sweep => Ok(()),
            _ = reload => Ok(()),
            _ = persist => Ok(()),
        }
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct TrackerSnapshot {
    version: u8,
    #[serde(default)]
    saved_at: u64,
    swarms: Vec<SwarmSnapshot>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct SwarmSnapshot {
    info_hash: String,
    downloaded: u64,
    peers: Vec<PeerSnapshot>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct PeerSnapshot {
    peer_id: String,
    ip: String,
    port: u16,
    left: u64,
    completed: bool,
    last_seen_secs_ago: u64,
}

fn load_snapshot(
    path: &Path,
    peer_timeout: Duration,
    max_swarms: usize,
    max_peers: usize,
) -> Option<HashMap<[u8; 20], Swarm>> {
    let data = std::fs::read(path).ok()?;
    if data.len() > 64 * 1024 * 1024 {
        tracing::warn!(path = %path.display(), "Tracker snapshot exceeds 64 MiB; ignoring it");
        return None;
    }
    let snapshot: TrackerSnapshot = serde_json::from_slice(&data).ok()?;
    if snapshot.version != 1 {
        return None;
    }
    let now = Instant::now();
    let now_epoch = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let elapsed_since_save = if snapshot.saved_at == 0 {
        0
    } else {
        now_epoch.saturating_sub(snapshot.saved_at)
    };
    let mut swarms = HashMap::new();
    for swarm in snapshot.swarms.into_iter().take(max_swarms) {
        let Ok(info_hash) = hex::decode(&swarm.info_hash) else {
            continue;
        };
        let Ok(info_hash) = <[u8; 20]>::try_from(info_hash.as_slice()) else {
            continue;
        };
        let mut peers = HashMap::new();
        for peer in swarm.peers.into_iter().take(max_peers) {
            let Ok(peer_id) = hex::decode(&peer.peer_id) else {
                continue;
            };
            let Ok(peer_id) = <[u8; 20]>::try_from(peer_id.as_slice()) else {
                continue;
            };
            let Ok(ip) = peer.ip.parse::<IpAddr>() else {
                continue;
            };
            let age = elapsed_since_save.saturating_add(peer.last_seen_secs_ago);
            if Duration::from_secs(age) >= peer_timeout {
                continue;
            }
            let last_seen = now.checked_sub(Duration::from_secs(age)).unwrap_or(now);
            peers.insert(
                peer_id,
                PeerEntry {
                    ip,
                    port: peer.port,
                    left: peer.left,
                    last_seen,
                    completed: peer.completed,
                },
            );
        }
        if !peers.is_empty() {
            swarms.insert(
                info_hash,
                Swarm {
                    peers,
                    downloaded: swarm.downloaded,
                },
            );
        }
    }
    tracing::info!(
        path = %path.display(),
        swarms = swarms.len(),
        "Loaded tracker snapshot"
    );
    Some(swarms)
}

async fn write_snapshot(state: &AppState, path: &Path) -> std::io::Result<()> {
    let snapshot = {
        let inner = state
            .inner
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let now = Instant::now();
        TrackerSnapshot {
            version: 1,
            saved_at: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs(),
            swarms: inner
                .swarms
                .iter()
                .map(|(info_hash, swarm)| SwarmSnapshot {
                    info_hash: hex::encode(info_hash),
                    downloaded: swarm.downloaded,
                    peers: swarm
                        .peers
                        .iter()
                        .map(|(peer_id, peer)| PeerSnapshot {
                            peer_id: hex::encode(peer_id),
                            ip: peer.ip.to_string(),
                            port: peer.port,
                            left: peer.left,
                            completed: peer.completed,
                            last_seen_secs_ago: now
                                .saturating_duration_since(peer.last_seen)
                                .as_secs(),
                        })
                        .collect(),
                })
                .collect(),
        }
    };
    let bytes = serde_json::to_vec(&snapshot).map_err(std::io::Error::other)?;
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
    let mut options = tokio::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    let mut file = options.open(&tmp).await?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        tokio::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600)).await?;
    }
    use tokio::io::AsyncWriteExt;
    file.write_all(&bytes).await?;
    file.sync_all().await?;
    tokio::fs::rename(&tmp, path).await?;
    Ok(())
}

async fn persist_task(state: Arc<AppState>, path: Option<PathBuf>, interval: Duration) {
    let Some(path) = path else {
        std::future::pending::<()>().await;
        return;
    };
    let mut ticker = tokio::time::interval(interval.max(Duration::from_millis(50)));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        ticker.tick().await;
        if let Err(error) = write_snapshot(&state, &path).await {
            tracing::warn!(path = %path.display(), "Could not persist tracker snapshot: {error}");
        }
    }
}

#[cfg(unix)]
async fn reload_tls_on_hangup(
    config: axum_server::tls_rustls::RustlsConfig,
    cert_path: std::path::PathBuf,
    key_path: std::path::PathBuf,
) {
    use tokio::signal::unix::{signal, SignalKind};
    let mut hangup = match signal(SignalKind::hangup()) {
        Ok(signal) => signal,
        Err(error) => {
            tracing::warn!("Could not install the TLS reload SIGHUP handler: {error}");
            return;
        }
    };
    while hangup.recv().await.is_some() {
        match config.reload_from_pem_file(&cert_path, &key_path).await {
            Ok(()) => tracing::info!("Reloaded the tracker TLS certificate and key"),
            Err(error) => tracing::warn!("Could not reload the tracker TLS certificate: {error}"),
        }
    }
}

#[cfg(not(unix))]
async fn reload_tls_on_hangup(
    _: axum_server::tls_rustls::RustlsConfig,
    _: std::path::PathBuf,
    _: std::path::PathBuf,
) {
    std::future::pending::<()>().await;
}

async fn sweep_loop(state: Arc<AppState>, sweep_interval: Duration, peer_timeout: Duration) {
    let mut ticker = tokio::time::interval(sweep_interval.max(Duration::from_millis(10)));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        ticker.tick().await;
        let now = Instant::now();
        {
            let mut inner = state
                .inner
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            expire_peers(&mut inner, peer_timeout, now);
        }
        if let Some(config) = state.rate_limit.as_ref() {
            state
                .rate_limiter
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .prune_if_due(config.window, now);
        }
        if let Some(config) = state.token_rate_limit.as_ref() {
            state
                .token_rate_limiter
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .prune_if_due(config.window, now);
        }
    }
}

fn expire_peers(inner: &mut Inner, timeout: Duration, now: Instant) {
    let max_swarms = inner.max_swarms;
    inner.swarms.retain(|_, swarm| {
        swarm
            .peers
            .retain(|_, peer| now.duration_since(peer.last_seen) < timeout);
        !swarm.peers.is_empty()
    });
    // Defensive: the cap is enforced on insert, but never let a bug or a
    // configuration race leave an unbounded map.
    if inner.swarms.len() > max_swarms {
        inner.swarms.clear();
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Event {
    None,
    Started,
    Stopped,
    Completed,
}

struct ParsedQuery {
    pairs: Vec<(Vec<u8>, Vec<u8>)>,
}

impl ParsedQuery {
    fn parse(raw: Option<&str>) -> Result<Self, TrackerError> {
        let raw = raw.unwrap_or("");
        if raw.len() > MAX_QUERY_BYTES {
            return Err(bad_request("query string is too long"));
        }
        if raw.is_empty() {
            return Ok(Self { pairs: Vec::new() });
        }
        let mut pairs = Vec::new();
        for part in raw.split('&') {
            if part.is_empty() {
                continue;
            }
            if pairs.len() >= MAX_QUERY_PARAMS {
                return Err(bad_request("too many query parameters"));
            }
            let (key, value) = part.split_once('=').unwrap_or((part, ""));
            let key = percent_decode(key)?;
            if key.is_empty() {
                return Err(bad_request("empty query parameter name"));
            }
            let value = percent_decode(value)?;
            if value.len() > MAX_PARAM_VALUE {
                return Err(bad_request("query parameter value is too long"));
            }
            pairs.push((key, value));
        }
        Ok(Self { pairs })
    }

    fn unique(&self, name: &[u8]) -> Result<Option<&[u8]>, TrackerError> {
        let mut found = self
            .pairs
            .iter()
            .filter(|(key, _)| key.as_slice() == name)
            .map(|(_, value)| value.as_slice());
        let first = found.next();
        if found.next().is_some() {
            return Err(bad_request(format!(
                "duplicate {} parameter",
                String::from_utf8_lossy(name)
            )));
        }
        Ok(first)
    }

    fn required(&self, name: &str) -> Result<&[u8], TrackerError> {
        self.unique(name.as_bytes())?
            .ok_or_else(|| bad_request(format!("missing {name} parameter")))
    }

    fn all<'a>(&'a self, name: &'a [u8]) -> impl Iterator<Item = &'a [u8]> + 'a {
        self.pairs
            .iter()
            .filter(move |(key, _)| key.as_slice() == name)
            .map(|(_, value)| value.as_slice())
    }
}

async fn announce_handler(
    State(state): State<Arc<AppState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    RawQuery(raw): RawQuery,
) -> Response {
    let client = client_ip(remote, &headers, state.trust_proxy);
    let result = preflight(&state, client, &headers, raw.as_deref())
        .and_then(|params| handle_announce(&state, client, &params));
    match result {
        Ok(value) => bencoded(StatusCode::OK, &value),
        Err(error) => tracker_error_response(error),
    }
}

async fn scrape_handler(
    State(state): State<Arc<AppState>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    RawQuery(raw): RawQuery,
) -> Response {
    let client = client_ip(remote, &headers, state.trust_proxy);
    let result = preflight(&state, client, &headers, raw.as_deref())
        .and_then(|params| handle_scrape(&state, &params));
    match result {
        Ok(value) => bencoded(StatusCode::OK, &value),
        Err(error) => tracker_error_response(error),
    }
}

fn preflight(
    state: &AppState,
    client: IpAddr,
    headers: &HeaderMap,
    raw: Option<&str>,
) -> Result<ParsedQuery, TrackerError> {
    check_rate_limit(state, client)?;
    let params = ParsedQuery::parse(raw)?;
    if let Some(label) = check_token(state, headers, &params)? {
        check_token_rate_limit(state, label)?;
        tracing::debug!(client = label, "Authenticated tracker request");
    }
    Ok(params)
}

fn check_token<'a>(
    state: &'a AppState,
    headers: &HeaderMap,
    params: &ParsedQuery,
) -> Result<Option<&'a str>, TrackerError> {
    if state.auth_tokens.is_empty() {
        return Ok(None);
    }
    let supplied_header = headers.get(TOKEN_HEADER).map(|value| value.as_bytes());
    let supplied_query = params.unique(b"token")?;
    let mut matched = None;
    for candidate in &state.auth_tokens {
        let header_match =
            supplied_header.is_some_and(|value| constant_time_eq(&candidate.token, value));
        let query_match =
            supplied_query.is_some_and(|value| constant_time_eq(&candidate.token, value));
        if header_match || query_match {
            matched = Some(candidate.label.as_str());
        }
    }
    matched.map(Some).ok_or(TrackerError::Forbidden)
}

fn check_rate_limit(state: &AppState, ip: IpAddr) -> Result<(), TrackerError> {
    let Some(config) = state.rate_limit.as_ref() else {
        return Ok(());
    };
    state
        .rate_limiter
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .check(ip, config, Instant::now())
        .map_err(TrackerError::RateLimited)
}

fn check_token_rate_limit(state: &AppState, label: &str) -> Result<(), TrackerError> {
    let Some(config) = state.token_rate_limit.as_ref() else {
        return Ok(());
    };
    state
        .token_rate_limiter
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .check(label.to_string(), config, Instant::now())
        .map_err(TrackerError::RateLimited)
}

fn client_ip(remote: SocketAddr, headers: &HeaderMap, trust_proxy: bool) -> IpAddr {
    if trust_proxy {
        if let Some(ip) = headers
            .get(FORWARDED_FOR_HEADER)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(',').next())
            .and_then(|value| value.trim().parse::<IpAddr>().ok())
        {
            return normalize_ip(ip);
        }
    }
    normalize_ip(remote.ip())
}

fn normalize_ip(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6
            .to_ipv4_mapped()
            .map(IpAddr::V4)
            .unwrap_or(IpAddr::V6(v6)),
        ip => ip,
    }
}

fn constant_time_eq(expected: &[u8], supplied: &[u8]) -> bool {
    if expected.len() != supplied.len() {
        return false;
    }
    let mut difference = 0u8;
    for (left, right) in expected.iter().zip(supplied) {
        difference |= left ^ right;
    }
    difference == 0
}

fn handle_announce(
    state: &AppState,
    peer_ip: IpAddr,
    params: &ParsedQuery,
) -> Result<Value, TrackerError> {
    let info_hash = parse_info_hash(params.required("info_hash")?)?;
    let peer_id = parse_peer_id(params.required("peer_id")?)?;
    // BEP-3: port 0 means the client is not listening. Keep the swarm entry
    // (it still counts) but never hand the endpoint to other peers.
    let port = parse_u64("port", params.required("port")?, u16::MAX as u64)? as u16;
    let _uploaded = parse_u64("uploaded", params.required("uploaded")?, i64::MAX as u64)?;
    let _downloaded = parse_u64(
        "downloaded",
        params.required("downloaded")?,
        i64::MAX as u64,
    )?;
    let left = parse_u64("left", params.required("left")?, i64::MAX as u64)?;
    let event = parse_event(params.unique(b"event")?)?;
    if let Some(compact) = params.unique(b"compact")? {
        if compact != b"0" && compact != b"1" {
            return Err(bad_request("compact must be 0 or 1"));
        }
    }
    let numwant = match params.unique(b"numwant")? {
        None => 50,
        Some(b"-1") => 50,
        Some(bytes) => {
            parse_u64("numwant", bytes, u64::MAX)?.min(MAX_PEERS_PER_RESPONSE as u64) as usize
        }
    }
    .min(MAX_PEERS_PER_RESPONSE);

    let now = Instant::now();
    let mut inner = state
        .inner
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let peer_timeout = inner.peer_timeout;
    expire_peers(&mut inner, peer_timeout, now);

    if event == Event::Stopped {
        let counts = match inner.swarms.get_mut(&info_hash) {
            Some(swarm) => {
                swarm.peers.remove(&peer_id);
                let counts = swarm.counts();
                if swarm.peers.is_empty() {
                    inner.swarms.remove(&info_hash);
                }
                counts
            }
            None => (0, 0),
        };
        return Ok(announce_value(
            state,
            counts.0,
            counts.1,
            Vec::new(),
            Vec::new(),
        ));
    }

    if !inner.swarms.contains_key(&info_hash) {
        if inner.swarms.len() >= inner.max_swarms {
            return Err(TrackerError::BadRequest(
                "tracker is at swarm capacity".into(),
            ));
        }
        inner.swarms.insert(info_hash, Swarm::default());
    }

    let max_peers_per_swarm = inner.max_peers_per_swarm;

    let swarm = inner
        .swarms
        .get_mut(&info_hash)
        .expect("swarm inserted above");
    if !swarm.peers.contains_key(&peer_id) && swarm.peers.len() >= max_peers_per_swarm {
        if let Some(oldest) = swarm
            .peers
            .iter()
            .min_by_key(|(_, peer)| peer.last_seen)
            .map(|(id, _)| *id)
        {
            swarm.peers.remove(&oldest);
        }
    }
    if !swarm.peers.contains_key(&peer_id) && swarm.peers.len() >= max_peers_per_swarm {
        return Err(TrackerError::BadRequest("swarm is at peer capacity".into()));
    }

    let completed_now = {
        let peer = swarm.peers.entry(peer_id).or_insert_with(|| PeerEntry {
            ip: peer_ip,
            port,
            left,
            last_seen: now,
            completed: false,
        });
        peer.ip = peer_ip;
        peer.port = port;
        peer.last_seen = now;
        if event == Event::Completed {
            peer.left = 0;
        } else {
            peer.left = left;
        }
        let completed_now = event == Event::Completed && !peer.completed;
        if completed_now {
            peer.completed = true;
        }
        completed_now
    };
    if completed_now {
        swarm.downloaded = swarm.downloaded.saturating_add(1);
    }

    let (complete, incomplete) = swarm.counts();
    // Exclude the requester by peer id and by its announced endpoint: a node
    // that also runs the inbound seeder announces the same IP and port under a
    // different peer id, and handing it back would make it dial itself.
    let (peers, peers6) = compact_peers(swarm, &peer_id, Some((peer_ip, port)), numwant);
    Ok(announce_value(state, complete, incomplete, peers, peers6))
}

fn handle_scrape(state: &AppState, params: &ParsedQuery) -> Result<Value, TrackerError> {
    let requested: Vec<[u8; 20]> = params
        .all(b"info_hash")
        .map(parse_info_hash)
        .collect::<Result<_, _>>()?;
    if requested.len() > MAX_SCRAPE_HASHES {
        return Err(bad_request("too many info_hash parameters"));
    }

    let now = Instant::now();
    let mut inner = state
        .inner
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let peer_timeout = inner.peer_timeout;
    expire_peers(&mut inner, peer_timeout, now);

    let mut files: HashMap<Vec<u8>, Value> = HashMap::new();
    if requested.is_empty() {
        for (hash, swarm) in inner.swarms.iter().take(MAX_FULL_SCRAPE) {
            files.insert(hash.to_vec(), scrape_entry(swarm));
        }
    } else {
        for hash in requested {
            let value = inner
                .swarms
                .get(&hash)
                .map(scrape_entry)
                .unwrap_or_else(|| scrape_entry(&Swarm::default()));
            files.insert(hash.to_vec(), value);
        }
    }
    let mut root = HashMap::new();
    root.insert(b"files".to_vec(), Value::Dict(files));
    Ok(Value::Dict(root))
}

fn scrape_entry(swarm: &Swarm) -> Value {
    let (complete, incomplete) = swarm.counts();
    let mut entry = HashMap::new();
    entry.insert(b"complete".to_vec(), Value::Int(i64::from(complete)));
    entry.insert(b"incomplete".to_vec(), Value::Int(i64::from(incomplete)));
    entry.insert(
        b"downloaded".to_vec(),
        Value::Int(swarm.downloaded.min(i64::MAX as u64) as i64),
    );
    Value::Dict(entry)
}

fn announce_value(
    state: &AppState,
    complete: u32,
    incomplete: u32,
    peers: Vec<u8>,
    peers6: Vec<u8>,
) -> Value {
    let mut dict = HashMap::new();
    dict.insert(
        b"interval".to_vec(),
        Value::Int(state.interval.min(i64::MAX as u64) as i64),
    );
    dict.insert(
        b"min interval".to_vec(),
        Value::Int(state.min_interval.min(i64::MAX as u64) as i64),
    );
    dict.insert(b"complete".to_vec(), Value::Int(i64::from(complete)));
    dict.insert(b"incomplete".to_vec(), Value::Int(i64::from(incomplete)));
    dict.insert(b"peers".to_vec(), Value::Bytes(peers));
    if !peers6.is_empty() {
        dict.insert(b"peers6".to_vec(), Value::Bytes(peers6));
    }
    Value::Dict(dict)
}

fn compact_peers(
    swarm: &Swarm,
    exclude: &[u8; 20],
    requester: Option<(IpAddr, u16)>,
    limit: usize,
) -> (Vec<u8>, Vec<u8>) {
    let mut candidates: Vec<&PeerEntry> = swarm
        .peers
        .iter()
        .filter(|(peer_id, peer)| {
            *peer_id != exclude && peer.port != 0 && requester != Some((peer.ip, peer.port))
        })
        .map(|(_, peer)| peer)
        .collect();
    candidates.sort_by_key(|peer| (peer.ip, peer.port));

    let mut peers = Vec::with_capacity(limit * 6);
    let mut peers6 = Vec::new();
    for peer in candidates.into_iter().take(limit) {
        match peer.ip {
            IpAddr::V4(v4) => {
                peers.extend_from_slice(&v4.octets());
                peers.extend_from_slice(&peer.port.to_be_bytes());
            }
            IpAddr::V6(_) => match peer.ip {
                IpAddr::V6(v6) => {
                    peers6.extend_from_slice(&v6.octets());
                    peers6.extend_from_slice(&peer.port.to_be_bytes());
                }
                IpAddr::V4(_) => unreachable!(),
            },
        }
    }
    (peers, peers6)
}

fn parse_info_hash(bytes: &[u8]) -> Result<[u8; 20], TrackerError> {
    if bytes.len() != 20 {
        return Err(bad_request("info_hash must be exactly 20 bytes"));
    }
    let mut hash = [0u8; 20];
    hash.copy_from_slice(bytes);
    Ok(hash)
}

fn parse_peer_id(bytes: &[u8]) -> Result<[u8; 20], TrackerError> {
    if bytes.len() != 20 {
        return Err(bad_request("peer_id must be exactly 20 bytes"));
    }
    let mut peer_id = [0u8; 20];
    peer_id.copy_from_slice(bytes);
    Ok(peer_id)
}

fn parse_event(bytes: Option<&[u8]>) -> Result<Event, TrackerError> {
    let Some(bytes) = bytes else {
        return Ok(Event::None);
    };
    if bytes.is_empty() {
        return Ok(Event::None);
    }
    if bytes == b"started" {
        return Ok(Event::Started);
    }
    if bytes == b"stopped" {
        return Ok(Event::Stopped);
    }
    if bytes == b"completed" {
        return Ok(Event::Completed);
    }
    Err(bad_request(format!(
        "unknown event {:?}",
        String::from_utf8_lossy(bytes)
    )))
}

fn parse_u64(name: &str, bytes: &[u8], maximum: u64) -> Result<u64, TrackerError> {
    if bytes.is_empty() {
        return Err(bad_request(format!(
            "{name} must be a non-negative integer"
        )));
    }
    if bytes.len() > 20 {
        return Err(bad_request(format!("{name} is out of range")));
    }
    let mut value: u64 = 0;
    for &byte in bytes {
        if !byte.is_ascii_digit() {
            return Err(bad_request(format!(
                "{name} must be a non-negative integer"
            )));
        }
        value = value
            .checked_mul(10)
            .and_then(|value| value.checked_add(u64::from(byte - b'0')))
            .ok_or_else(|| bad_request(format!("{name} is out of range")))?;
    }
    if value > maximum {
        return Err(bad_request(format!("{name} is out of range")));
    }
    Ok(value)
}

fn percent_decode(input: &str) -> Result<Vec<u8>, TrackerError> {
    let bytes = input.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'%' => {
                if index + 2 >= bytes.len() {
                    return Err(bad_request("truncated percent escape"));
                }
                let high = hex_nibble(bytes[index + 1])
                    .ok_or_else(|| bad_request("invalid percent escape"))?;
                let low = hex_nibble(bytes[index + 2])
                    .ok_or_else(|| bad_request("invalid percent escape"))?;
                decoded.push((high << 4) | low);
                index += 3;
            }
            b'+' => {
                decoded.push(b' ');
                index += 1;
            }
            byte => {
                decoded.push(byte);
                index += 1;
            }
        }
    }
    Ok(decoded)
}

fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn bad_request(message: impl Into<String>) -> TrackerError {
    TrackerError::BadRequest(message.into())
}

fn tracker_error_response(error: TrackerError) -> Response {
    match error {
        TrackerError::BadRequest(message) => {
            bencoded(StatusCode::BAD_REQUEST, &failure_value(&message))
        }
        TrackerError::InvalidConfig(message) => {
            bencoded(StatusCode::INTERNAL_SERVER_ERROR, &failure_value(&message))
        }
        TrackerError::Forbidden => bencoded(
            StatusCode::FORBIDDEN,
            &failure_value("invalid or missing token"),
        ),
        TrackerError::RateLimited(retry_after) => rate_limited_response(retry_after),
        TrackerError::Io(error) => bencoded(
            StatusCode::INTERNAL_SERVER_ERROR,
            &failure_value(&error.to_string()),
        ),
    }
}

fn rate_limited_response(retry_after: Duration) -> Response {
    let seconds = retry_after.as_secs().max(1);
    let mut response = bencoded(
        StatusCode::TOO_MANY_REQUESTS,
        &failure_value("rate limit exceeded"),
    );
    if let Ok(value) = HeaderValue::from_str(&seconds.to_string()) {
        response.headers_mut().insert(header::RETRY_AFTER, value);
    }
    response
}

fn failure_value(message: &str) -> Value {
    let mut dict = HashMap::new();
    dict.insert(
        b"failure reason".to_vec(),
        Value::Bytes(message.as_bytes().to_vec()),
    );
    Value::Dict(dict)
}

fn bencoded(status: StatusCode, value: &Value) -> Response {
    match serde_bencode::to_bytes(value) {
        Ok(body) => (
            status,
            [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
            body,
        )
            .into_response(),
        Err(error) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
            format!("bencode error: {error}"),
        )
            .into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_validates_numeric_parameters() {
        assert_eq!(parse_u64("port", b"6881", u16::MAX as u64).unwrap(), 6881);
        assert!(parse_u64("port", b"", u16::MAX as u64).is_err());
        assert!(parse_u64("port", b"-1", u16::MAX as u64).is_err());
        assert!(parse_u64("port", b"65536", u16::MAX as u64).is_err());
        assert!(parse_u64("left", b"abc", u64::MAX).is_err());
        assert!(parse_u64("left", b"999999999999999999999", u64::MAX).is_err());
    }

    #[test]
    fn percent_decoding_preserves_binary_hashes() {
        assert_eq!(
            percent_decode("%00%FF%2b+").unwrap(),
            vec![0x00, 0xFF, b'+', b' ']
        );
        assert!(percent_decode("%0").is_err());
        assert!(percent_decode("%zz").is_err());
    }

    #[test]
    fn query_parser_rejects_duplicates_and_junk() {
        let query = ParsedQuery::parse(Some("info_hash=%01&info_hash=%02")).unwrap();
        assert!(query.unique(b"info_hash").is_err());
        assert!(ParsedQuery::parse(Some("&&info_hash=%01&")).is_ok());
        assert!(ParsedQuery::parse(Some(&"a".repeat(MAX_QUERY_BYTES + 1))).is_err());
    }

    #[test]
    fn compact_peer_encoding_is_big_endian() {
        let mut swarm = Swarm::default();
        let peer_id = [0x11; 20];
        swarm.peers.insert(
            peer_id,
            PeerEntry {
                ip: "127.0.0.1".parse().unwrap(),
                port: 6881,
                left: 0,
                last_seen: Instant::now(),
                completed: true,
            },
        );
        let (compact, peers6) = compact_peers(&swarm, &[0x22; 20], None, 50);
        assert!(peers6.is_empty());
        assert_eq!(compact, vec![127, 0, 0, 1, 0x1A, 0xE1]);

        let requester = Some(("127.0.0.1".parse().unwrap(), 6881));
        let (compact, _) = compact_peers(&swarm, &[0x22; 20], requester, 50);
        assert!(
            compact.is_empty(),
            "the requester's own endpoint is excluded"
        );
    }

    #[test]
    fn rate_limiter_bounds_state_and_recovers() {
        let now = Instant::now();
        let config = RateLimitConfig {
            requests_per_minute: 2,
            window: Duration::from_millis(100),
            max_entries: 2,
        };
        let mut limiter = RateLimiter::new(now);
        let first: IpAddr = "192.0.2.1".parse().unwrap();
        let second: IpAddr = "192.0.2.2".parse().unwrap();
        let third: IpAddr = "192.0.2.3".parse().unwrap();

        assert!(limiter.check(first, &config, now).is_ok());
        assert!(limiter.check(first, &config, now).is_ok());
        assert_eq!(
            limiter.check(first, &config, now),
            Err(Duration::from_secs(1))
        );
        assert!(limiter.check(second, &config, now).is_ok());
        assert!(
            limiter.check(third, &config, now).is_err(),
            "new addresses are refused once the capped map is full"
        );
        assert_eq!(limiter.buckets.len(), 2);

        let later = now + Duration::from_millis(150);
        assert!(limiter.check(third, &config, later).is_ok());
        assert_eq!(limiter.buckets.len(), 1, "expired buckets are pruned");
    }

    #[test]
    fn duplicate_or_empty_token_configuration_is_rejected() {
        let duplicate_label = TrackerConfig {
            auth_tokens: vec![
                ("client-a".into(), "token-a".into()),
                ("client-a".into(), "token-b".into()),
            ],
            ..TrackerConfig::default()
        };
        assert!(Tracker::new(duplicate_label).is_err());

        let duplicate_token = TrackerConfig {
            auth_tokens: vec![
                ("client-a".into(), "same-token".into()),
                ("client-b".into(), "same-token".into()),
            ],
            ..TrackerConfig::default()
        };
        assert!(Tracker::new(duplicate_token).is_err());

        for (label, token) in [("", "token"), ("client", "")] {
            let config = TrackerConfig {
                auth_tokens: vec![(label.into(), token.into())],
                ..TrackerConfig::default()
            };
            assert!(
                Tracker::new(config).is_err(),
                "empty label/token must be rejected"
            );
        }
    }

    #[test]
    fn token_comparison_requires_an_exact_match() {
        assert!(constant_time_eq(b"secret", b"secret"));
        assert!(!constant_time_eq(b"secret", b"secre"));
        assert!(!constant_time_eq(b"secret", b"secreu"));
        assert!(!constant_time_eq(b"secret", b""));
    }

    #[test]
    fn forwarded_for_is_only_used_when_trusted() {
        let mut headers = HeaderMap::new();
        headers.insert(
            FORWARDED_FOR_HEADER,
            HeaderValue::from_static("203.0.113.9, 10.0.0.1"),
        );
        let remote: SocketAddr = "127.0.0.1:5000".parse().unwrap();
        assert_eq!(
            client_ip(remote, &headers, false),
            "127.0.0.1".parse::<IpAddr>().unwrap()
        );
        assert_eq!(
            client_ip(remote, &headers, true),
            "203.0.113.9".parse::<IpAddr>().unwrap()
        );
    }

    #[test]
    fn compact_peers_omits_non_listening_entries() {
        let mut swarm = Swarm::default();
        swarm.peers.insert(
            [0x33; 20],
            PeerEntry {
                ip: "127.0.0.1".parse().unwrap(),
                port: 0,
                left: 1_000,
                last_seen: Instant::now(),
                completed: false,
            },
        );
        swarm.peers.insert(
            [0x44; 20],
            PeerEntry {
                ip: "127.0.0.1".parse().unwrap(),
                port: 7001,
                left: 0,
                last_seen: Instant::now(),
                completed: true,
            },
        );
        let (compact, _) = compact_peers(&swarm, &[0x22; 20], None, 50);
        assert_eq!(compact, vec![127, 0, 0, 1, 0x1B, 0x59]);
    }
}
