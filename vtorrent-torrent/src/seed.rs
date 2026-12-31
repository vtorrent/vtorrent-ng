//! Inbound BitTorrent seeding.
//!
//! [`crate::engine`] drives outbound downloads: it dials peers, requests
//! pieces, and pays them. This module is the other half. It accepts inbound
//! peer connections, serves verified pieces for torrents we hold, and signs
//! bandwidth receipts so the downloading peer can settle and pay us.
//!
//! Serving is deliberately conservative:
//! - only torrents registered in the [`SeederRegistry`] are answered, so an
//!   arbitrary info-hash handshake cannot make us read the disk;
//! - every piece is re-hashed against the metainfo before its first block is
//!   sent, so a corrupted or truncated file is never served as valid;
//! - requests are bounded by connection count, canonical block geometry,
//!   duplicate suppression, the shared upload limiter, and the session's
//!   seed-ratio target;
//! - the listener is opt-in and must be enabled explicitly by the operator.

use crate::engine::{send_bandwidth_receipt, PeerConnection};
use crate::engine_disk::{piece_length, read_block_from_disk, read_piece_from_disk};
use crate::error::{Result, TorrentError};
use crate::incentive::now_secs;
use crate::limits::TorrentRateLimiter;
use crate::metadata::{
    self, build_seeder_handshake, build_ut_vtr_address, OUR_RECEIPT_ID, OUR_UT_METADATA_ID,
    OUR_UT_VTR_ID,
};
use crate::metainfo::Metainfo;
use crate::peer_wire::{valid_block_request, PeerMessage};
use crate::portmap::PortMappingStatus;
use crate::session::SessionManager;
use crate::tracker::{
    tracker_target_allowed_with, AnnounceEvent, AnnounceRequest, HttpTracker, SEED_TRACKER_ATTEMPTS,
};
use serde_bencode::value::Value;
use sha1::{Digest, Sha1};
use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;
use tokio::net::TcpStream;
use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;
use vtorrent_core::keys::PrivateKey;

/// How often we re-announce to trackers while seeding.
const ANNOUNCE_INTERVAL: Duration = Duration::from_secs(1_800);
/// Bounded retry delay after a failed tracker announcement or port change.
const ANNOUNCE_RETRY: Duration = Duration::from_secs(60);
/// How often the announce task looks for newly registered torrents.
const ANNOUNCE_SCAN: Duration = Duration::from_secs(5);
/// Retry cadence for a receipt that a peer has not yet observed.
const RECEIPT_RETRY: Duration = Duration::from_secs(1);
/// An idle connection is dropped after this long.
const CONNECTION_IDLE_TIMEOUT: Duration = Duration::from_secs(300);

/// Receipts from one peer are verified at most this often, across reconnects.
const PEER_RECEIPT_INTERVAL: Duration = Duration::from_secs(25);
/// Concurrent connections one source IP may hold.
const MAX_CONNECTIONS_PER_IP: usize = 8;

/// A torrent this node can serve.
struct SeedTorrent {
    session_id: String,
    metainfo: Metainfo,
    download_dir: PathBuf,
    /// Exact raw `info` dict from the original `.torrent` (or fetched BEP-9
    /// metadata), served via `ut_metadata` without re-encoding.
    info_dict: Option<Arc<Vec<u8>>>,
    /// When this entry was registered. Used to avoid pruning an entry whose
    /// session was added after the announce loop took its liveness snapshot.
    registered_at: std::time::Instant,
    /// Pieces already verified against the metainfo, so repeated block
    /// requests for the same piece hash it once.
    verified: StdMutex<HashSet<u32>>,
    /// Pieces that failed verification, with a retry deadline. Without this a
    /// corrupt piece re-read the whole piece on every distinct block request.
    failed: StdMutex<HashMap<u32, std::time::Instant>>,
    /// Bound concurrent whole-piece verification reads. Each permit can hold
    /// one piece-sized buffer, so this is the real memory bound on the
    /// first-request path.
    verify_limit: tokio::sync::Semaphore,
    /// Cancelled when the torrent is unregistered, so an in-flight connection
    /// stops serving immediately instead of holding an `Arc` forever.
    cancel: CancellationToken,
}

impl SeedTorrent {
    fn new(
        session_id: String,
        metainfo: Metainfo,
        download_dir: PathBuf,
        info_dict: Option<Vec<u8>>,
        verified: HashSet<u32>,
    ) -> Self {
        Self {
            session_id,
            metainfo,
            download_dir,
            info_dict: info_dict.map(Arc::new),
            registered_at: std::time::Instant::now(),
            verified: StdMutex::new(verified),
            failed: StdMutex::new(HashMap::new()),
            verify_limit: tokio::sync::Semaphore::new(4),
            cancel: CancellationToken::new(),
        }
    }

    /// Whether the piece on disk matches its metainfo hash, caching success
    /// and briefly caching failure so a corrupt piece cannot force a full read
    /// and hash on every block request.
    async fn verified_piece(&self, index: u32) -> bool {
        {
            let verified = self
                .verified
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if verified.contains(&index) {
                return true;
            }
        }
        let now = std::time::Instant::now();
        {
            let failed = self
                .failed
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if failed.get(&index).is_some_and(|until| *until > now) {
                return false;
            }
        }
        // At most four pieces are read and hashed at once. Waiters re-check
        // the cache after acquiring the permit, so concurrent first requests
        // for the same piece hash it once.
        let Ok(_permit) = self.verify_limit.acquire().await else {
            return false;
        };
        {
            let verified = self
                .verified
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if verified.contains(&index) {
                return true;
            }
        }
        let Some(expected) = self.metainfo.pieces.get(index as usize) else {
            return false;
        };
        let Some(data) = read_piece_from_disk(&self.metainfo, &self.download_dir, index).await
        else {
            self.note_failure(index);
            return false;
        };
        if data.len() != piece_length(&self.metainfo, index) as usize {
            self.note_failure(index);
            return false;
        }
        if Sha1::digest(&data).as_slice() != expected.as_slice() {
            tracing::warn!(
                piece = index,
                "Refusing to seed a piece whose bytes do not match the metainfo"
            );
            self.note_failure(index);
            return false;
        }
        self.failed
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(&index);
        self.verified
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(index);
        true
    }

    fn note_failure(&self, index: u32) {
        self.failed
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(index, std::time::Instant::now() + Duration::from_secs(60));
    }

    /// Read one requested block, verifying the whole piece first.
    ///
    /// Verification reads and hashes the whole piece once; after that, only the
    /// requested byte range is read. Re-reading the entire piece for every
    /// 16 KiB block would let one peer multiply disk I/O by the piece size.
    async fn block(&self, index: u32, begin: u32, length: u32) -> Option<Vec<u8>> {
        if length == 0 {
            return None;
        }
        let piece_len = piece_length(&self.metainfo, index);
        if begin as u64 + length as u64 > piece_len {
            return None;
        }
        if !self.verified_piece(index).await {
            return None;
        }
        read_block_from_disk(&self.metainfo, &self.download_dir, index, begin, length).await
    }
}

/// Torrents this node will serve to inbound peers.
#[derive(Default)]
pub struct SeederRegistry {
    #[cfg(feature = "test-util")]
    pub accepts: std::sync::atomic::AtomicUsize,
    entries: RwLock<HashMap<[u8; 20], Arc<SeedTorrent>>>,
    port_mapping: Arc<RwLock<PortMappingStatus>>,
}

impl SeederRegistry {
    #[cfg(feature = "discovery-lab")]
    pub async fn discovery_metadata(
        &self,
        hash: &[u8; 20],
    ) -> Option<(String, Vec<u8>, CancellationToken)> {
        let entry = self.get(hash).await?;
        let raw = entry.info_dict.as_ref()?;
        if entry.cancel.is_cancelled()
            || entry.metainfo.is_private
            || raw.len() > 65536
            || !entry.metainfo.all_trackers().is_empty()
        {
            return None;
        }
        Some((
            entry.session_id.clone(),
            raw.to_vec(),
            entry.cancel.child_token(),
        ))
    }
    #[cfg(feature = "test-util")]
    pub async fn public_metadata_session(&self, hash: &[u8; 20]) -> Option<String> {
        let entry = self.get(hash).await?;
        let info = entry.info_dict.as_ref()?;
        if entry.cancel.is_cancelled()
            || entry.metainfo.is_private
            || info.is_empty()
            || info.len() > 64 * 1024 * 1024
        {
            return None;
        }
        let bytes = [b"d4:info".as_slice(), info.as_slice(), b"e"].concat();
        let parsed = Metainfo::from_bytes(&bytes).ok()?;
        (!parsed.is_private && parsed.info_hash == *hash).then(|| entry.session_id.clone())
    }

    pub fn new() -> Self {
        Self::default()
    }

    /// Share the listener's live mapping with the tracker announcer.
    pub fn with_port_mapping(port_mapping: Arc<RwLock<PortMappingStatus>>) -> Self {
        Self {
            port_mapping,
            ..Self::default()
        }
    }

    /// Info hashes this seeder can serve, used to match an inbound MSE handshake.
    pub async fn info_hashes(&self) -> Vec<[u8; 20]> {
        self.entries.read().await.keys().copied().collect()
    }

    /// Register a torrent we hold.
    ///
    /// Replaces a stale entry for the same info-hash (for example one left by
    /// a session that was evicted and then re-added) so the new session's
    /// completion is not a no-op against the old session id.
    pub async fn register(
        &self,
        session_id: String,
        metainfo: Metainfo,
        download_dir: PathBuf,
        info_dict: Option<Vec<u8>>,
    ) {
        let info_hash = metainfo.info_hash;
        // Resume bits are untrusted input here: they can be stale, corrupt, or
        // belong to a different download. Start empty and hash every piece on
        // its first request instead of serving unverified bytes.
        let new = Arc::new(SeedTorrent::new(
            session_id,
            metainfo,
            download_dir,
            info_dict,
            HashSet::new(),
        ));
        let mut entries = self.entries.write().await;
        if let Some(old) = entries.insert(info_hash, new) {
            old.cancel.cancel();
        }
    }

    /// Check for pauses and removals under the registry lock so a late
    /// completion cannot undo an unregister or replace a newer live seed.
    pub async fn register_if_live(
        &self,
        session_id: String,
        metainfo: Metainfo,
        download_dir: PathBuf,
        info_dict: Option<Vec<u8>>,
        sessions: &RwLock<SessionManager>,
    ) -> bool {
        let info_hash = metainfo.info_hash;
        let new = Arc::new(SeedTorrent::new(
            session_id.clone(),
            metainfo,
            download_dir,
            info_dict,
            HashSet::new(),
        ));
        let mut entries = self.entries.write().await;
        let sessions = sessions.read().await;
        if !sessions
            .get_session(&session_id)
            .is_ok_and(|session| session.metainfo.info_hash == info_hash && session.can_seed())
        {
            return false;
        }
        if let Some(existing) = entries.get(&info_hash) {
            if existing.session_id != session_id
                && sessions.get_session(&existing.session_id).is_ok()
            {
                return false;
            }
        }
        if let Some(old) = entries.insert(info_hash, new) {
            old.cancel.cancel();
        }
        true
    }

    /// Drop entries whose session no longer exists (evicted terminal sessions).
    ///
    /// `registered_before` must be captured before the caller snapshots the
    /// live session ids. An entry registered after that point belongs to a
    /// session that was not in the snapshot and must survive this pass; the
    /// next scan (60 s later) will prune it if the session is still absent.
    pub async fn retain_sessions(
        &self,
        live: &HashSet<String>,
        registered_before: std::time::Instant,
    ) {
        let mut entries = self.entries.write().await;
        let mut removed = Vec::new();
        entries.retain(|_, torrent| {
            if live.contains(&torrent.session_id) || torrent.registered_at >= registered_before {
                true
            } else {
                removed.push(torrent.cancel.clone());
                false
            }
        });
        for token in removed {
            token.cancel();
        }
    }

    /// Stop serving a torrent, including on connections already open.
    pub async fn unregister(&self, info_hash: &[u8; 20]) {
        let mut entries = self.entries.write().await;
        if let Some(torrent) = entries.remove(info_hash) {
            torrent.cancel.cancel();
        }
    }

    /// Stop serving only if the entry still belongs to `session_id`.
    ///
    /// Removal and registration can race: an unconditional unregister would
    /// cancel a newer session that re-added the same torrent.
    pub async fn unregister_session(&self, info_hash: &[u8; 20], session_id: &str) {
        let mut entries = self.entries.write().await;
        let matches = entries
            .get(info_hash)
            .is_some_and(|torrent| torrent.session_id == session_id);
        if matches {
            if let Some(torrent) = entries.remove(info_hash) {
                torrent.cancel.cancel();
            }
        }
    }

    async fn get(&self, info_hash: &[u8; 20]) -> Option<Arc<SeedTorrent>> {
        self.entries.read().await.get(info_hash).cloned()
    }

    /// Whether the exact live session is the active registered seed.
    pub async fn is_registered_seed(
        &self,
        session_id: &str,
        info_hash: &[u8; 20],
        name: &str,
        total_size: u64,
        piece_count: u32,
        pieces: &[[u8; 20]],
    ) -> bool {
        let entries = self.entries.read().await;
        entries.get(info_hash).is_some_and(|torrent| {
            !torrent.cancel.is_cancelled()
                && torrent.session_id == session_id
                && torrent.metainfo.name == name
                && torrent.metainfo.total_size == total_size
                && torrent.metainfo.piece_count == piece_count
                && torrent.metainfo.pieces == pieces
        })
    }

    async fn snapshot(&self) -> Vec<Arc<SeedTorrent>> {
        self.entries.read().await.values().cloned().collect()
    }

    pub async fn len(&self) -> usize {
        self.entries.read().await.len()
    }

    pub async fn is_empty(&self) -> bool {
        self.len().await == 0
    }
}

/// Listener configuration.
#[derive(Debug, Clone)]
pub struct SeederConfig {
    /// Address to accept inbound peer connections on.
    pub listen_addr: SocketAddr,
    /// Port advertised to trackers. Defaults to `listen_addr.port()`; a NAT
    /// mapping may differ from the local bind port.
    pub advertised_port: Option<u16>,
    /// Maximum simultaneous inbound connections.
    pub max_connections: usize,
}

impl SeederConfig {
    pub fn port(&self) -> u16 {
        self.advertised_port
            .unwrap_or_else(|| self.listen_addr.port())
    }
}

pub type WalletKeyResolver = Arc<
    dyn Fn(
            String,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = Option<PrivateKey>> + Send + 'static>,
        > + Send
        + Sync,
>;

/// Shared state for every inbound connection.
#[derive(Clone)]
pub struct SeederState {
    pub registry: Arc<SeederRegistry>,
    pub sessions: Arc<RwLock<SessionManager>>,
    pub limits: Arc<TorrentRateLimiter>,
    pub seed_ratio_target: Arc<RwLock<f64>>,
    /// Hot-wallet WIF, read per receipt so seeding can sign once the wallet is
    /// unlocked and stops signing when it is locked again.
    pub wallet_wif: Arc<RwLock<Option<zeroize::Zeroizing<String>>>>,
    /// Optional owning-key resolver for per-session multi-address wallets.
    pub wallet_key_resolver: Option<WalletKeyResolver>,
    pub our_peer_id: [u8; 20],
    /// Last accepted receipt per peer address, shared across that peer's
    /// connections so reconnecting cannot reset the verification budget.
    pub receipt_throttle: Arc<StdMutex<HashMap<String, std::time::Instant>>>,
    pub cancel: CancellationToken,
}

/// Aggregate IPv6 sources by /64 so one host cannot rotate addresses inside
/// its own prefix to bypass the per-IP cap. IPv4-mapped addresses
/// (`::ffff:a.b.c.d`) are folded back to IPv4 before aggregation; otherwise
/// every mapped source would share the all-zero /64 bucket.
fn connection_ip_key(ip: std::net::IpAddr) -> std::net::IpAddr {
    match ip {
        std::net::IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return std::net::IpAddr::V4(v4);
            }
            let segments = v6.segments();
            std::net::IpAddr::V6(std::net::Ipv6Addr::new(
                segments[0],
                segments[1],
                segments[2],
                segments[3],
                0,
                0,
                0,
                0,
            ))
        }
        ip => ip,
    }
}

/// Releases one per-IP connection slot when a task ends, including on panic.
struct IpConnectionSlot {
    counts: Arc<StdMutex<HashMap<std::net::IpAddr, usize>>>,
    ip: std::net::IpAddr,
}

impl Drop for IpConnectionSlot {
    fn drop(&mut self) {
        let mut counts = self.counts.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(count) = counts.get_mut(&self.ip) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                counts.remove(&self.ip);
            }
        }
    }
}

/// Bind the inbound listener.
///
/// The daemon calls this before publishing the seeder registry, so a bind
/// failure is a startup error instead of a node that reports `seeding: true`
/// while accepting nothing.
pub async fn bind_seeder(addr: SocketAddr) -> Result<tokio::net::TcpListener> {
    tokio::net::TcpListener::bind(addr)
        .await
        .map_err(|error| TorrentError::Io(format!("torrent seed listener: {error}")))
}

/// Bind the seeder for both address families when the configured address is
/// unspecified. An IPv4 wildcard becomes a dual-stack IPv6 listener, falling
/// back to IPv4 if the host has IPv6 disabled. Specific addresses keep an
/// exact bind.
pub async fn bind_seeder_auto(addr: SocketAddr) -> Result<tokio::net::TcpListener> {
    if addr.ip().is_unspecified() {
        if let Some(listener) = bind_dual_stack(addr.port()) {
            return Ok(listener);
        }
        if addr.is_ipv6() {
            return bind_seeder(addr).await;
        }
    }
    bind_seeder(addr).await
}

fn bind_dual_stack(port: u16) -> Option<tokio::net::TcpListener> {
    use socket2::{Domain, Protocol, Socket, Type};

    let socket = Socket::new(Domain::IPV6, Type::STREAM, Some(Protocol::TCP)).ok()?;
    socket.set_only_v6(false).ok()?;
    let bind: SocketAddr = (std::net::Ipv6Addr::UNSPECIFIED, port).into();
    socket.bind(&bind.into()).ok()?;
    socket.listen(1024).ok()?;
    socket.set_nonblocking(true).ok()?;
    let listener: std::net::TcpListener = socket.into();
    tokio::net::TcpListener::from_std(listener).ok()
}

/// Fold IPv4-mapped IPv6 sources back to IPv4 so account keys, receipts, and
/// diagnostics match the address the IPv4 peer actually uses.
fn normalize_peer_addr(addr: SocketAddr) -> SocketAddr {
    match addr {
        SocketAddr::V6(v6) => v6
            .ip()
            .to_ipv4_mapped()
            .map(|v4| SocketAddr::from((v4, v6.port())))
            .unwrap_or(addr),
        _ => addr,
    }
}

/// Run the inbound seeder until `cancel` fires.
pub async fn run_seeder(
    listener: tokio::net::TcpListener,
    config: SeederConfig,
    state: SeederState,
) -> Result<()> {
    let bound = listener
        .local_addr()
        .map_err(|error| TorrentError::Io(error.to_string()))?;
    // An ephemeral listen port (`...:0`) must advertise the port the OS chose,
    // not the configured zero.
    let advertised_port = config.advertised_port.unwrap_or_else(|| bound.port());
    let registered = state.registry.len().await;
    tracing::info!(
        listen = %bound,
        advertised_port,
        torrents = registered,
        max_connections = config.max_connections,
        "Torrent seeder listening for inbound peers"
    );

    let mut tasks = tokio::task::JoinSet::new();
    spawn_tracker_announces(
        &mut tasks,
        advertised_port,
        state.our_peer_id,
        Arc::clone(&state.registry),
        Arc::clone(&state.sessions),
        state.cancel.clone(),
    );

    let slots = Arc::new(tokio::sync::Semaphore::new(config.max_connections.max(1)));
    let per_ip: Arc<StdMutex<HashMap<std::net::IpAddr, usize>>> =
        Arc::new(StdMutex::new(HashMap::new()));
    loop {
        while tasks.try_join_next().is_some() {}
        let permit = match tokio::select! {
            _ = state.cancel.cancelled() => break,
            result = slots.clone().acquire_owned() => result,
        } {
            Ok(permit) => permit,
            Err(_) => break,
        };
        let accepted = tokio::select! {
            biased;
            _ = state.cancel.cancelled() => break,
            accepted = listener.accept() => accepted,
        };
        let (stream, addr) = match accepted {
            Ok((stream, addr)) => (stream, normalize_peer_addr(addr)),
            Err(error) => {
                tracing::debug!("Torrent seed accept failed: {}", error);
                drop(permit);
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        #[cfg(feature = "test-util")]
        state
            .registry
            .accepts
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if !tracker_target_allowed_with(addr.ip(), crate::tracker::private_targets_allowed()) {
            tracing::debug!(peer = %addr, "Refusing inbound torrent peer by address policy");
            drop(permit);
            continue;
        }
        let ip = connection_ip_key(addr.ip());
        {
            let mut counts = per_ip.lock().unwrap_or_else(|e| e.into_inner());
            let count = counts.entry(ip).or_insert(0);
            if *count >= MAX_CONNECTIONS_PER_IP {
                tracing::debug!(peer = %addr, "Refusing torrent peer: per-IP connection cap");
                drop(permit);
                continue;
            }
            *count += 1;
        }
        let ip_slot = IpConnectionSlot {
            counts: Arc::clone(&per_ip),
            ip,
        };
        let state = state.clone();
        tasks.spawn(async move {
            let _ip_slot = ip_slot;
            if let Err(error) = serve_connection(stream, addr, state).await {
                tracing::debug!(peer = %addr, "Inbound torrent peer ended: {}", error);
            }
            drop(permit);
        });
    }

    drop(listener);
    let drain = async { while tasks.join_next().await.is_some() {} };
    if tokio::time::timeout(Duration::from_secs(2), drain)
        .await
        .is_err()
    {
        tasks.shutdown().await;
    }
    tracing::info!("Torrent seeder stopped");
    Ok(())
}

#[derive(Debug, Default)]
struct TrackerAnnounceState {
    started: bool,
    announced_port: Option<u16>,
    last_success: Option<tokio::time::Instant>,
    retry_at: Option<tokio::time::Instant>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AnnounceOutcome {
    Delivered,
    Failed,
    NoTrackers,
}

impl TrackerAnnounceState {
    fn due_event(&self, port: u16, now: tokio::time::Instant) -> Option<AnnounceEvent> {
        if self.retry_at.is_some_and(|retry| now < retry) {
            return None;
        }
        let port_changed = self.announced_port != Some(port);
        let regular_due = self
            .last_success
            .is_none_or(|last| now >= last + ANNOUNCE_INTERVAL);
        if !port_changed && !regular_due {
            return None;
        }
        Some(if self.started {
            AnnounceEvent::None
        } else {
            AnnounceEvent::Started
        })
    }

    fn record(&mut self, port: u16, finished: tokio::time::Instant, outcome: AnnounceOutcome) {
        match outcome {
            AnnounceOutcome::Delivered | AnnounceOutcome::NoTrackers => {
                self.started = true;
                self.announced_port = Some(port);
                self.last_success = Some(finished);
                self.retry_at = None;
            }
            AnnounceOutcome::Failed => {
                self.retry_at = Some(finished + ANNOUNCE_RETRY);
            }
        }
    }
}

async fn announce_if_due<F, Fut>(
    state: &mut TrackerAnnounceState,
    port: u16,
    now: tokio::time::Instant,
    announce: F,
) -> Option<(AnnounceEvent, AnnounceOutcome)>
where
    F: FnOnce(AnnounceEvent) -> Fut,
    Fut: std::future::Future<Output = AnnounceOutcome>,
{
    let event = state.due_event(port, now)?;
    let outcome = announce(event).await;
    state.record(port, tokio::time::Instant::now(), outcome);
    Some((event, outcome))
}

/// Announce every registered torrent promptly, then keep re-announcing.
///
/// A short scan means a torrent registered after the seeder started is
/// discoverable immediately instead of waiting for the next 30-minute tick.
/// The first announce for a torrent is `started`, later ones carry no event.
fn spawn_tracker_announces(
    tasks: &mut tokio::task::JoinSet<()>,
    fallback_port: u16,
    peer_id: [u8; 20],
    registry: Arc<SeederRegistry>,
    sessions: Arc<RwLock<SessionManager>>,
    cancel: CancellationToken,
) {
    tasks.spawn(async move {
        let mut states: HashMap<[u8; 20], TrackerAnnounceState> = HashMap::new();
        loop {
            // Evicted sessions must not be announced forever. Prune the
            // registry before taking the announce snapshot. Capture the cutoff
            // before reading sessions: an entry registered after this instant
            // belongs to a session that could not have been in the snapshot.
            let prune_cutoff = std::time::Instant::now();
            let live_sessions: HashSet<String> = {
                let guard = sessions.read().await;
                guard
                    .list_sessions()
                    .iter()
                    .map(|session| session.id.clone())
                    .collect()
            };
            registry.retain_sessions(&live_sessions, prune_cutoff).await;
            let torrents = registry.snapshot().await;
            let port = registry
                .port_mapping
                .read()
                .await
                .announce_port(fallback_port);
            for torrent in &torrents {
                let state = states.entry(torrent.metainfo.info_hash).or_default();
                let due = announce_if_due(state, port, tokio::time::Instant::now(), |event| {
                    announce_to_trackers(&torrent.metainfo, port, peer_id, event)
                })
                .await;
                if due.is_none() {
                    continue;
                }
                // The tracker path is optional for small swarms. Advertise
                // the seeder in the public DHT too, so peers can find it
                // when every tracker is down or the magnet has no tracker.
                // Private torrents stay off the public DHT, and a node with
                // --no-dht or --isolated must stay off it too.
                if torrent.metainfo.may_use_dht() && crate::dht::dht_enabled() {
                    let dht = crate::dht::DhtClient::with_default_bootstrap_async().await;
                    if let Err(error) = dht.announce_peer(&torrent.metainfo.info_hash, port).await {
                        tracing::debug!(
                            info_hash = %hex::encode(torrent.metainfo.info_hash),
                            "DHT announce failed: {}",
                            error
                        );
                    }
                }
            }
            // Forget torrents that were unregistered so a re-added torrent
            // announces `started` again.
            let live: HashSet<[u8; 20]> = torrents
                .iter()
                .map(|torrent| torrent.metainfo.info_hash)
                .collect();
            states.retain(|info_hash, _| live.contains(info_hash));

            tokio::select! {
                _ = tokio::time::sleep(ANNOUNCE_SCAN) => {}
                _ = cancel.cancelled() => return,
            }
        }
    });
}

/// Announce that we are serving `metainfo` on `port`.
async fn announce_to_trackers(
    metainfo: &Metainfo,
    port: u16,
    peer_id: [u8; 20],
    event: AnnounceEvent,
) -> AnnounceOutcome {
    let urls: Vec<String> = metainfo
        .all_trackers()
        .into_iter()
        .take(SEED_TRACKER_ATTEMPTS)
        .filter(|url| url.starts_with("http://") || url.starts_with("https://"))
        .collect();
    if urls.is_empty() {
        return AnnounceOutcome::NoTrackers;
    }
    let tracker = match HttpTracker::new() {
        Ok(tracker) => tracker,
        Err(error) => {
            tracing::debug!("Could not create the tracker client: {}", error);
            return AnnounceOutcome::Failed;
        }
    };
    let mut delivered = false;
    for url in urls {
        let request = AnnounceRequest {
            tracker_url: url.clone(),
            info_hash: metainfo.info_hash,
            peer_id,
            port,
            uploaded: 0,
            downloaded: 0,
            left: 0,
            event,
            num_want: 50,
        };
        match tracker.announce(&request).await {
            Ok(_) => delivered = true,
            Err(error) => tracing::debug!(tracker = %url, "Seed announce failed: {}", error),
        }
    }
    if delivered {
        AnnounceOutcome::Delivered
    } else {
        AnnounceOutcome::Failed
    }
}

/// Serve one inbound peer connection.
async fn serve_connection(stream: TcpStream, addr: SocketAddr, state: SeederState) -> Result<()> {
    let known = state.registry.info_hashes().await;
    let Some(handshake) = state
        .cancel
        .run_until_cancelled(PeerConnection::accept(stream, &known))
        .await
    else {
        return Ok(());
    };
    let (info_hash, _, mut conn) = handshake?;
    tracing::debug!(
        peer = %addr,
        encrypted = conn.is_encrypted(),
        "inbound torrent peer connected"
    );
    let Some(torrent) = state.registry.get(&info_hash).await else {
        return Err(TorrentError::PeerWireError("unknown info-hash".into()));
    };
    if torrent.cancel.is_cancelled() {
        return Err(TorrentError::PeerWireError(
            "torrent is no longer registered".into(),
        ));
    }
    conn.accept_reply(info_hash, state.our_peer_id).await?;
    // This connection only ever serves. Requests are 17 bytes and the largest
    // legitimate inbound payload is a bitfield or extension message, so cap
    // inbound buffering independently of the torrent's piece size.
    conn.set_max_message_len(crate::peer_wire::MAX_INBOUND_FRAME);

    // Registration only happens for a complete session, so every piece was
    // verified when the download finished. Advertise all of them. Each piece
    // is still re-hashed before its first block, so a file corrupted after
    // registration is refused rather than served. Deriving the bitfield from a
    // missing resume file would advertise nothing and hide the whole torrent.
    let piece_count = torrent.metainfo.piece_count as usize;
    let mut bits = vec![0u8; piece_count.div_ceil(8)];
    for index in 0..piece_count {
        bits[index / 8] |= 0x80 >> (index % 8);
    }
    conn.send(&PeerMessage::Bitfield { bits }).await?;
    conn.send(&PeerMessage::Unchoke).await?;
    let metadata_size = torrent
        .info_dict
        .as_ref()
        .map_or(0, |info| info.len() as u64);
    conn.send(&PeerMessage::Extended {
        id: 0,
        payload: build_seeder_handshake(OUR_UT_METADATA_ID, OUR_UT_VTR_ID, metadata_size),
    })
    .await?;

    let our_address = {
        let guard = state.sessions.read().await;
        guard
            .get_session(&torrent.session_id)
            .map(|session| session.wallet_address.clone())
            .unwrap_or_default()
    };
    let mut peer_address: Option<String> = None;
    let mut anonymous_bytes = 0u64;
    let mut last_peer_receipt_at: Option<std::time::Instant> = None;
    let mut peer_ut_vtr_id: Option<u8> = None;
    let mut peer_receipt_id: Option<u8> = None;
    let mut address_sent = false;
    let mut last_receipt_at: Option<std::time::Instant> = None;
    // Recently served requests. A re-request inside the window is dropped
    // instead of being counted and re-read, so a peer cannot inflate the
    // receipt with duplicates by replaying the same Request. Bounded per
    // connection: entries expire, and a flood clears the map.
    let served_requests: StdMutex<HashMap<(u32, u32, u32), std::time::Instant>> =
        StdMutex::new(HashMap::new());
    // Only the send schedule belongs to the connection. The peer account
    // owns both cumulative counters and their epoch across reconnects.
    let mut next_receipt = tokio::time::Instant::now() + RECEIPT_RETRY;
    let mut receipt_pending = false;
    let mut idle_deadline = tokio::time::Instant::now() + CONNECTION_IDLE_TIMEOUT;

    loop {
        if state.cancel.is_cancelled() {
            return Ok(());
        }
        if tokio::time::Instant::now() >= next_receipt {
            next_receipt = tokio::time::Instant::now() + RECEIPT_RETRY;
            if receipt_pending
                && peer_receipt_id.is_some()
                && last_receipt_at.is_none_or(|last| last.elapsed() >= Duration::from_secs(30))
            {
                let receipt_key = if let Some(resolver) = state.wallet_key_resolver.as_ref() {
                    resolver(our_address.clone()).await
                } else {
                    state
                        .wallet_wif
                        .read()
                        .await
                        .as_deref()
                        .and_then(|wif| PrivateKey::from_wif(wif).ok())
                };
                if send_bandwidth_receipt(
                    &mut conn,
                    info_hash,
                    receipt_key.as_ref(),
                    peer_receipt_id,
                    peer_address.as_deref(),
                    &our_address,
                    &torrent.session_id,
                    &state.sessions,
                )
                .await
                {
                    last_receipt_at = Some(std::time::Instant::now());
                    receipt_pending = false;
                }
            }
        }

        let message = tokio::select! {
            _ = torrent.cancel.cancelled() => return Ok(()),
            _ = state.cancel.cancelled() => return Ok(()),
            _ = tokio::time::sleep_until(idle_deadline) => return Ok(()),
            _ = tokio::time::sleep_until(next_receipt) => continue,
            result = conn.recv() => result?,
        };
        idle_deadline = tokio::time::Instant::now() + CONNECTION_IDLE_TIMEOUT;
        match message {
            PeerMessage::Extended { id: 0, payload } => {
                if let Some(Ok(Value::Dict(dict))) =
                    crate::bencode_guard::parse_untrusted::<Value>(&payload)
                {
                    if let Some(Value::Dict(map)) = dict.get(b"m".as_slice()) {
                        if let Some(Value::Int(id)) = map.get(b"ut_vtr".as_slice()) {
                            if (1..=u8::MAX as i64).contains(id) {
                                peer_ut_vtr_id = Some(*id as u8);
                            }
                        }
                        if let Some(Value::Int(id)) = map.get(b"ut_vtr_receipt".as_slice()) {
                            if (1..=u8::MAX as i64).contains(id) {
                                peer_receipt_id = Some(*id as u8);
                            }
                        }
                    }
                }
                // Send our address on the id the PEER advertised for receiving
                // it, now that we know it.
                if !address_sent {
                    if let Some(id) = peer_ut_vtr_id {
                        if conn
                            .send(&PeerMessage::Extended {
                                id,
                                payload: build_ut_vtr_address(&our_address),
                            })
                            .await
                            .is_ok()
                        {
                            address_sent = true;
                        }
                    }
                }
            }
            PeerMessage::Extended { id, payload } => {
                // A peer requests ut_metadata pieces on the id WE advertised.
                if id == OUR_UT_METADATA_ID {
                    if let Some(info) = torrent.info_dict.as_ref() {
                        if let Ok((0, piece)) = metadata::parse_request(&payload) {
                            let piece_len = 16 * 1024usize;
                            let start = piece as usize * piece_len;
                            if start < info.len() {
                                let end = (start + piece_len).min(info.len());
                                let response = metadata::build_data(
                                    piece,
                                    info.len() as u64,
                                    &info[start..end],
                                );
                                let _ = conn
                                    .send(&PeerMessage::Extended {
                                        id: OUR_UT_METADATA_ID,
                                        payload: response,
                                    })
                                    .await;
                            }
                        }
                    }
                    continue;
                }
                // A peer sends receipts to us on the id WE advertised, not on
                // the id it advertised for receiving.
                if id == OUR_RECEIPT_ID {
                    let Some(peer) = peer_address.as_deref() else {
                        continue;
                    };
                    // Bound verification both per connection and per address.
                    // A peer that rotates its self-asserted address on one
                    // connection must not get a fresh ECDSA/fsync budget.
                    let now = std::time::Instant::now();
                    if last_peer_receipt_at
                        .is_some_and(|last| now.duration_since(last) < PEER_RECEIPT_INTERVAL)
                    {
                        continue;
                    }
                    {
                        let mut seen = state
                            .receipt_throttle
                            .lock()
                            .unwrap_or_else(|error| error.into_inner());
                        seen.retain(|_, at| now.duration_since(*at) < PEER_RECEIPT_INTERVAL);
                        if seen
                            .get(peer)
                            .is_some_and(|at| now.duration_since(*at) < PEER_RECEIPT_INTERVAL)
                        {
                            continue;
                        }
                        if seen.len() >= 10_000 {
                            if let Some(oldest) = seen
                                .iter()
                                .min_by_key(|(_, at)| **at)
                                .map(|(address, _)| address.clone())
                            {
                                seen.remove(&oldest);
                            }
                        }
                        seen.insert(peer.to_string(), now);
                    }
                    last_peer_receipt_at = Some(now);
                    record_peer_receipt(
                        &state,
                        &torrent.session_id,
                        &info_hash,
                        peer_address.as_deref(),
                        &our_address,
                        &payload,
                    )
                    .await;
                } else if id == OUR_UT_VTR_ID && peer_address.is_none() {
                    let Ok(address) = metadata::parse_ut_vtr_address(&payload) else {
                        continue;
                    };
                    if anonymous_bytes != 0 {
                        let mut sessions = state.sessions.write().await;
                        let session = sessions.get_session_mut(&torrent.session_id)?;
                        receipt_pending = session.attribute_upload(&address, anonymous_bytes);
                        anonymous_bytes = 0;
                    }
                    peer_address = Some(address);
                    next_receipt = tokio::time::Instant::now() + RECEIPT_RETRY;
                }
            }
            PeerMessage::Request {
                index,
                begin,
                length,
            } => {
                if !valid_block_request(&torrent.metainfo, index, begin, length) {
                    continue;
                }
                {
                    let now = std::time::Instant::now();
                    let mut served = served_requests
                        .lock()
                        .unwrap_or_else(|error| error.into_inner());
                    served.retain(|_, deadline| *deadline > now);
                    if served.len() > 4096 {
                        // Pathological distinct-request flood: forget the
                        // window rather than grow without bound.
                        served.clear();
                    }
                    if served.contains_key(&(index, begin, length)) {
                        continue;
                    }
                }
                if seeding_ratio_reached(&state, &torrent.session_id).await {
                    continue;
                }
                // The session may have been removed or evicted after this
                // connection was accepted. Never serve content the operator
                // can no longer see or delete.
                if state
                    .sessions
                    .read()
                    .await
                    .get_session(&torrent.session_id)
                    .is_err()
                {
                    return Ok(());
                }
                let block_result = torrent.block(index, begin, length).await;
                // A torrent removed while its piece was being read must not
                // send that piece.
                if torrent.cancel.is_cancelled() {
                    return Ok(());
                }
                if let Some(block) = block_result {
                    let bytes = block.len() as u64;
                    if conn
                        .send(&PeerMessage::Piece {
                            index,
                            begin,
                            data: block,
                        })
                        .await
                        .is_ok()
                    {
                        served_requests
                            .lock()
                            .unwrap_or_else(|error| error.into_inner())
                            .insert(
                                (index, begin, length),
                                std::time::Instant::now() + Duration::from_secs(10),
                            );
                        {
                            let mut sessions = state.sessions.write().await;
                            let session = sessions.get_session_mut(&torrent.session_id)?;
                            session.bytes_uploaded = session.bytes_uploaded.saturating_add(bytes);
                            if let Some(address) = peer_address.as_deref() {
                                receipt_pending |= session.attribute_upload(address, bytes);
                            } else {
                                anonymous_bytes = anonymous_bytes.saturating_add(bytes);
                            }
                        }
                        state.limits.consume_upload(bytes, &state.cancel).await;
                    }
                }
            }
            PeerMessage::KeepAlive
            | PeerMessage::Interested
            | PeerMessage::NotInterested
            | PeerMessage::Choke
            | PeerMessage::Unchoke
            | PeerMessage::Cancel { .. }
            | PeerMessage::Have { .. }
            | PeerMessage::Bitfield { .. }
            | PeerMessage::Handshake { .. }
            | PeerMessage::Port { .. } => {}
            PeerMessage::Piece { .. } => {
                // We never request from an inbound peer; ignore unsolicited
                // piece data instead of buffering it.
            }
        }
    }
}

/// Stop serving once the session's seed-ratio target is reached.
async fn seeding_ratio_reached(state: &SeederState, session_id: &str) -> bool {
    let target = *state.seed_ratio_target.read().await;
    if target <= 0.0 {
        return false;
    }
    let guard = state.sessions.read().await;
    guard
        .get_session(session_id)
        .map(|session| session.seed_ratio_reached(target))
        .unwrap_or(false)
}

/// Verify and record a signed receipt from the peer we are uploading to.
///
/// The peer signs its cumulative `downloaded_by_me` counter and names us in `peer`.
async fn record_peer_receipt(
    state: &SeederState,
    session_id: &str,
    info_hash: &[u8; 20],
    peer_address: Option<&str>,
    our_address: &str,
    payload: &[u8],
) {
    let Some(peer_address) = peer_address else {
        return;
    };
    let Ok(envelope) = metadata::decode_receipt(payload) else {
        return;
    };
    let receipt = &envelope.receipt;
    // A zero-value receipt proves nothing and must not pin the session as
    // "outstanding incentives"; a remote peer can mint these for free.
    if receipt.uploaded_by_me == 0 && receipt.downloaded_by_me == 0 {
        return;
    }
    // A receipt is bound to one torrent's transfer. Accepting one signed for a
    // different info-hash would corrupt this account's baselines and journal
    // the state under the wrong key.
    if receipt.info_hash != *info_hash {
        return;
    }
    let now = now_secs();
    if receipt.window_start > receipt.window_end
        || receipt.window_end > now.saturating_add(600)
        || receipt.settlement_id > now.saturating_add(600)
    {
        return;
    }
    // From the peer's point of view: it uploaded nothing to us, it downloaded
    // from us, it addresses our wallet, and it signs as itself.
    if receipt.peer != our_address || receipt.signer != peer_address {
        return;
    }
    let (already, downloaded_from_peer) = {
        let guard = state.sessions.read().await;
        guard
            .get_session(session_id)
            .ok()
            .and_then(|session| session.incentive_accounts.get(peer_address))
            .map(|account| {
                (
                    account.peer_epoch == Some(receipt.epoch)
                        && receipt.settlement_id <= account.last_receipt_id,
                    account.total_bytes_downloaded,
                )
            })
            .unwrap_or((false, 0))
    };
    if already {
        return;
    }
    if !envelope.verify().unwrap_or(false) {
        return;
    }
    // This connection uploaded to the peer; ignore an implausible claim about
    // our own debt without discarding the peer's signed acknowledgment of our
    // uploads.
    let mut verified = receipt.clone();
    if verified.uploaded_by_me > downloaded_from_peer {
        verified.uploaded_by_me = 0;
    }
    crate::acknowledgments::record_verified_receipt(
        &state.sessions,
        session_id,
        verified,
        crate::acknowledgments::ReceiptSource::Seeding,
    )
    .await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn metainfo(info_hash: [u8; 20], data: &[u8]) -> Metainfo {
        let pieces: Vec<[u8; 20]> = data.chunks(64).map(|c| Sha1::digest(c).into()).collect();
        Metainfo {
            info_hash,
            name: "seed-test".into(),
            total_size: data.len() as u64,
            piece_length: 64,
            piece_count: pieces.len() as u32,
            pieces,
            announce: None,
            announce_list: Vec::new(),
            files: vec![crate::metainfo::TorrentFile {
                path: vec!["seed-test".into()],
                length: data.len() as u64,
                md5sum: None,
            }],
            created_at: None,
            comment: None,
            single_file: false,
            is_private: false,
        }
    }

    async fn test_seed(info: &Metainfo, dir: &std::path::Path, signer: String) -> SeederState {
        let state = SeederState {
            registry: Default::default(),
            sessions: Default::default(),
            limits: Arc::new(TorrentRateLimiter::new(0, 0)),
            seed_ratio_target: Default::default(),
            wallet_wif: Default::default(),
            wallet_key_resolver: None,
            our_peer_id: [1; 20],
            receipt_throttle: Default::default(),
            cancel: CancellationToken::new(),
        };
        let session = crate::session::TorrentSession::new(info.clone(), signer);
        let id = state.sessions.write().await.add_session(session).unwrap();
        state
            .registry
            .register(id, info.clone(), dir.into(), None)
            .await;
        state
    }

    async fn connect_to_seed(
        listener: Arc<tokio::net::TcpListener>,
        state: SeederState,
        info_hash: [u8; 20],
    ) -> (PeerConnection, tokio::task::JoinHandle<Result<()>>) {
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (stream, addr) = listener.accept().await.unwrap();
            serve_connection(stream, addr, state).await
        });
        let conn = PeerConnection::connect_with_mode(
            address,
            info_hash,
            [2; 20],
            crate::mse::MseMode::Off,
        )
        .await
        .unwrap();
        (conn, server)
    }

    #[tokio::test]
    async fn tracker_announce_state_retries_failed_changes_and_lease_loss() {
        let start = tokio::time::Instant::now();
        let mut state = TrackerAnnounceState::default();
        assert_eq!(state.due_event(40_000, start), Some(AnnounceEvent::Started));
        state.record(40_000, start, AnnounceOutcome::Delivered);
        assert_eq!(
            state.due_event(50_000, start + Duration::from_secs(100)),
            Some(AnnounceEvent::None)
        );
        assert_eq!(
            state.due_event(40_000, start + Duration::from_secs(1_799)),
            None
        );
        assert_eq!(
            state.due_event(40_000, start + Duration::from_secs(1_800)),
            Some(AnnounceEvent::None)
        );
        let remap = start + Duration::from_secs(1_801);
        assert_eq!(state.due_event(50_000, remap), Some(AnnounceEvent::None));
        state.record(50_000, remap, AnnounceOutcome::Failed);
        assert_eq!(
            state.due_event(50_000, start + Duration::from_secs(1_860)),
            None
        );
        let retry = start + Duration::from_secs(1_861);
        assert_eq!(state.due_event(50_000, retry), Some(AnnounceEvent::None));
        state.record(50_000, retry, AnnounceOutcome::Delivered);
        assert_eq!(
            state.due_event(50_000, start + Duration::from_secs(1_862)),
            None
        );
        let lease_loss = start + Duration::from_secs(1_862);
        assert_eq!(
            state.due_event(40_000, lease_loss),
            Some(AnnounceEvent::None)
        );
        state.record(40_000, lease_loss, AnnounceOutcome::Failed);
        assert_eq!(
            state.due_event(40_000, start + Duration::from_secs(1_900)),
            None
        );
        let recovered = start + Duration::from_secs(1_922);
        assert_eq!(
            state.due_event(40_000, recovered),
            Some(AnnounceEvent::None)
        );
        state.record(40_000, recovered, AnnounceOutcome::Delivered);
        assert_eq!(
            state.due_event(40_000, start + Duration::from_secs(3_000)),
            None
        );
        assert_eq!(
            state.due_event(40_000, start + Duration::from_secs(3_722)),
            Some(AnnounceEvent::None)
        );
    }

    #[tokio::test]
    async fn trackerless_torrents_keep_the_normal_announce_interval() {
        let start = tokio::time::Instant::now();
        let mut state = TrackerAnnounceState::default();
        assert_eq!(state.due_event(40_000, start), Some(AnnounceEvent::Started));
        state.record(40_000, start, AnnounceOutcome::NoTrackers);
        assert_eq!(
            state.due_event(40_000, start + Duration::from_secs(60)),
            None
        );
        assert_eq!(
            state.due_event(40_000, start + Duration::from_secs(1_800)),
            Some(AnnounceEvent::None)
        );
    }

    #[tokio::test]
    async fn slow_announce_attempts_measure_retry_and_interval_from_completion() {
        tokio::time::pause();
        let start = tokio::time::Instant::now();
        let mut state = TrackerAnnounceState::default();
        let failed = announce_if_due(&mut state, 40_000, start, |event| async move {
            assert_eq!(event, AnnounceEvent::Started);
            tokio::time::sleep(Duration::from_secs(90)).await;
            AnnounceOutcome::Failed
        })
        .await;
        assert_eq!(
            failed,
            Some((AnnounceEvent::Started, AnnounceOutcome::Failed))
        );
        let retry = state
            .retry_at
            .expect("failed attempt must schedule a retry");
        assert!(retry >= start + Duration::from_secs(150));
        assert_eq!(
            state.due_event(40_000, start + Duration::from_secs(149)),
            None
        );
        tokio::time::advance(Duration::from_secs(61)).await;
        let retry_now = tokio::time::Instant::now();
        assert!(retry_now >= retry);
        assert_eq!(
            state.due_event(40_000, retry_now),
            Some(AnnounceEvent::Started)
        );
        let delivered = announce_if_due(&mut state, 40_000, retry_now, |event| async move {
            assert_eq!(event, AnnounceEvent::Started);
            tokio::time::sleep(Duration::from_secs(90)).await;
            AnnounceOutcome::Delivered
        })
        .await;
        assert_eq!(
            delivered,
            Some((AnnounceEvent::Started, AnnounceOutcome::Delivered))
        );
        let finished = state
            .last_success
            .expect("successful attempt must record completion");
        assert!(finished >= start + Duration::from_secs(240));
        assert_eq!(
            state.due_event(40_000, finished + Duration::from_secs(1_799)),
            None
        );
        assert_eq!(
            state.due_event(40_000, finished + Duration::from_secs(1_800)),
            Some(AnnounceEvent::None)
        );
    }

    #[tokio::test]
    async fn tracker_announcements_distinguish_missing_and_failed_trackers() {
        let info = metainfo([8; 20], &[42; 8]);
        assert_eq!(
            announce_to_trackers(&info, 40_000, [1; 20], AnnounceEvent::Started).await,
            AnnounceOutcome::NoTrackers
        );
        let mut local = info;
        local.announce = Some("http://127.0.0.1:9/announce".into());
        assert_eq!(
            announce_to_trackers(&local, 40_000, [1; 20], AnnounceEvent::None).await,
            AnnounceOutcome::Failed
        );
    }

    #[tokio::test]
    async fn receipt_ticks_do_not_keep_an_idle_connection_open() {
        let dir = tempfile::tempdir().unwrap();
        let info = metainfo([3; 20], &[42; 64]);
        let state = test_seed(&info, dir.path(), String::new()).await;
        let listener = Arc::new(bind_seeder("127.0.0.1:0".parse().unwrap()).await.unwrap());
        let (mut conn, mut server) = connect_to_seed(listener, state, info.info_hash).await;
        while !matches!(
            conn.recv().await.unwrap(),
            PeerMessage::Extended { id: 0, .. }
        ) {}

        tokio::time::pause();
        assert!(tokio::time::timeout(Duration::from_secs(299), &mut server)
            .await
            .is_err());
        tokio::time::timeout(Duration::from_secs(3), server)
            .await
            .expect("receipt timer kept an idle connection open past 300 seconds")
            .unwrap()
            .unwrap();
        assert!(conn.recv().await.is_err());
    }

    #[tokio::test]
    async fn reconnecting_receives_cumulative_signed_uploads_in_the_same_epoch() {
        use vtorrent_core::{address::Address, network::mainnet};

        let key = PrivateKey::from_bytes(rand::random(), true).unwrap();
        let signer = Address::from_pubkey(
            &key.public_key().unwrap(),
            true,
            mainnet::PUBKEY_ADDRESS_PREFIX,
        )
        .to_string();
        let peer = "VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUT";
        let dir = tempfile::tempdir().unwrap();
        let info = metainfo([3; 20], &[42; 128]);
        for index in 0..2 {
            assert!(
                crate::engine_disk::write_piece_to_disk(&info, dir.path(), index, &[42; 64]).await
            );
        }
        let state = test_seed(&info, dir.path(), signer.clone()).await;
        *state.wallet_wif.write().await = Some(zeroize::Zeroizing::new(
            key.to_wif(mainnet::SECRET_KEY_PREFIX),
        ));
        let listener = Arc::new(bind_seeder("127.0.0.1:0".parse().unwrap()).await.unwrap());
        let mut first_epoch = None;
        for index in 0..2 {
            let (mut conn, server) =
                connect_to_seed(listener.clone(), state.clone(), info.info_hash).await;
            for message in [
                PeerMessage::Extended {
                    id: 0,
                    payload: metadata::build_ut_vtr_handshake(OUR_UT_VTR_ID),
                },
                PeerMessage::Extended {
                    id: OUR_UT_VTR_ID,
                    payload: build_ut_vtr_address(peer),
                },
                PeerMessage::Request {
                    index,
                    begin: 0,
                    length: 64,
                },
            ] {
                conn.send(&message).await.unwrap();
            }
            let signed = tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    if let PeerMessage::Extended {
                        id: OUR_RECEIPT_ID,
                        payload,
                    } = conn.recv().await.unwrap()
                    {
                        break metadata::decode_receipt(&payload).unwrap();
                    }
                }
            })
            .await
            .unwrap();
            drop(conn);
            server.await.unwrap().ok();
            assert!(signed.verify().unwrap());
            let receipt = signed.receipt;
            assert_eq!(receipt.peer, peer);
            assert_eq!(receipt.signer, signer);
            assert_eq!(receipt.info_hash, info.info_hash);
            assert_eq!(receipt.uploaded_by_me, u64::from(index + 1) * 64);
            assert_eq!(receipt.epoch, *first_epoch.get_or_insert(receipt.epoch));
        }
    }

    async fn check_late_address(after_last: bool) {
        use vtorrent_core::{address::Address, network::mainnet};

        let key = PrivateKey::from_bytes(rand::random(), true).unwrap();
        let signer = Address::from_pubkey(
            &key.public_key().unwrap(),
            true,
            mainnet::PUBKEY_ADDRESS_PREFIX,
        )
        .to_string();
        let peer = "VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUT";
        let dir = tempfile::tempdir().unwrap();
        let info = metainfo([7; 20], &[42; 128]);
        for index in 0..2 {
            assert!(
                crate::engine_disk::write_piece_to_disk(&info, dir.path(), index, &[42; 64]).await
            );
        }
        let state = test_seed(&info, dir.path(), signer.clone()).await;
        *state.wallet_wif.write().await = Some(zeroize::Zeroizing::new(
            key.to_wif(mainnet::SECRET_KEY_PREFIX),
        ));
        let listener = Arc::new(bind_seeder("127.0.0.1:0".parse().unwrap()).await.unwrap());
        let request = |index| PeerMessage::Request {
            index,
            begin: 0,
            length: 64,
        };
        if after_last {
            let (mut other, server) =
                connect_to_seed(listener.clone(), state.clone(), info.info_hash).await;
            other.send(&request(0)).await.unwrap();
            while !matches!(
                other.recv().await.unwrap(),
                PeerMessage::Piece { index: 0, .. }
            ) {}
            drop(other);
            server.await.unwrap().ok();
        }
        let (mut conn, server) = connect_to_seed(listener, state.clone(), info.info_hash).await;
        conn.send(&PeerMessage::Extended {
            id: 0,
            payload: metadata::build_ut_vtr_handshake(OUR_UT_VTR_ID),
        })
        .await
        .unwrap();
        conn.send(&request(0)).await.unwrap();
        while !matches!(
            conn.recv().await.unwrap(),
            PeerMessage::Piece { index: 0, .. }
        ) {}
        conn.send(&request(0)).await.unwrap();
        if after_last {
            conn.send(&request(1)).await.unwrap();
            assert!(matches!(
                conn.recv().await.unwrap(),
                PeerMessage::Piece { index: 1, .. }
            ));
        }
        let announce = |id, addr| PeerMessage::Extended {
            id,
            payload: build_ut_vtr_address(addr),
        };
        conn.send(&announce(OUR_UT_VTR_ID, "invalid"))
            .await
            .unwrap();
        if after_last {
            conn.send(&announce(9, &signer)).await.unwrap();
        }
        for address in [peer, peer, &signer] {
            conn.send(&announce(OUR_UT_VTR_ID, address)).await.unwrap();
        }
        if !after_last {
            conn.send(&request(1)).await.unwrap();
            assert!(matches!(
                conn.recv().await.unwrap(),
                PeerMessage::Piece { index: 1, .. }
            ));
        }
        let message = tokio::time::timeout(Duration::from_secs(4), conn.recv())
            .await
            .expect("missing receipt after identification")
            .unwrap();
        let PeerMessage::Extended {
            id: OUR_RECEIPT_ID,
            payload,
        } = message
        else {
            panic!("expected receipt")
        };
        let signed = metadata::decode_receipt(&payload).unwrap();
        assert!(signed.verify().unwrap());
        let receipt = signed.receipt;
        assert_eq!(receipt.signer, signer);
        assert_eq!(receipt.peer, peer);
        assert_eq!(receipt.info_hash, info.info_hash);
        assert_eq!(receipt.uploaded_by_me, 128);
        let mut guard = state.sessions.write().await;
        let id = guard.list_sessions()[0].id.clone();
        let session = guard.get_session_mut(&id).unwrap();
        assert_eq!(session.bytes_uploaded, if after_last { 192 } else { 128 });
        assert_eq!(session.incentive_accounts.len(), 1);
        assert_eq!(session.incentive_accounts[peer].total_earned_satoshis, 0);
        session.bytes_downloaded = 128;
        drop(guard);
        *state.seed_ratio_target.write().await = 1.0;
        assert!(seeding_ratio_reached(&state, &id).await);
        state.cancel.cancel();
        server.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn late_address_signs_only_this_connections_uploads() {
        check_late_address(false).await;
    }

    #[tokio::test]
    async fn address_after_last_block_schedules_a_receipt() {
        check_late_address(true).await;
    }

    #[tokio::test]
    async fn an_unknown_torrent_is_not_registered() {
        let registry = SeederRegistry::new();
        let dir = tempfile::tempdir().unwrap();
        registry
            .register(
                "session".into(),
                metainfo([1u8; 20], b"abcdef"),
                dir.path().into(),
                None,
            )
            .await;
        assert!(registry.get(&[1u8; 20]).await.is_some());
        assert!(registry.get(&[2u8; 20]).await.is_none());
        registry.unregister(&[1u8; 20]).await;
        assert!(registry.is_empty().await);
    }

    #[tokio::test]
    async fn re_registration_replaces_a_stale_session_and_unregister_is_session_keyed() {
        let registry = SeederRegistry::new();
        let dir = tempfile::tempdir().unwrap();
        let meta = metainfo([5u8; 20], b"abcdef");
        registry
            .register("old".into(), meta.clone(), dir.path().into(), None)
            .await;
        registry
            .register("new".into(), meta.clone(), dir.path().into(), None)
            .await;
        let entry = registry.get(&[5u8; 20]).await.unwrap();
        assert_eq!(entry.session_id, "new");

        registry.unregister_session(&[5u8; 20], "old").await;
        assert!(
            registry.get(&[5u8; 20]).await.is_some(),
            "a stale session must not remove the newer entry"
        );
        registry.unregister_session(&[5u8; 20], "new").await;
        assert!(registry.get(&[5u8; 20]).await.is_none());
    }

    #[tokio::test]
    async fn retain_sessions_does_not_prune_entries_registered_after_the_snapshot() {
        let registry = SeederRegistry::new();
        let dir = tempfile::tempdir().unwrap();
        let cutoff = std::time::Instant::now();
        registry
            .register(
                "new".into(),
                metainfo([6u8; 20], b"abcdef"),
                dir.path().into(),
                None,
            )
            .await;
        registry.retain_sessions(&HashSet::new(), cutoff).await;
        assert!(
            registry.get(&[6u8; 20]).await.is_some(),
            "an entry registered after the liveness snapshot must survive"
        );
        registry
            .retain_sessions(&HashSet::new(), std::time::Instant::now())
            .await;
        assert!(registry.is_empty().await);
    }

    #[test]
    fn ipv4_mapped_sources_use_their_ipv4_key() {
        let mapped: std::net::IpAddr = "::ffff:203.0.113.7".parse().unwrap();
        assert_eq!(
            connection_ip_key(mapped),
            "203.0.113.7".parse::<std::net::IpAddr>().unwrap()
        );
        let first = connection_ip_key("::ffff:203.0.113.7".parse().unwrap());
        let second = connection_ip_key("::ffff:203.0.113.8".parse().unwrap());
        assert_ne!(first, second, "mapped IPv4 peers must not share a bucket");
        let v6 = connection_ip_key("2001:db8:1:2:3:4:5:6".parse().unwrap());
        let same_prefix = connection_ip_key("2001:db8:1:2:ffff::1".parse().unwrap());
        assert_eq!(v6, same_prefix, "native IPv6 still aggregates by /64");
    }

    #[tokio::test]
    async fn resume_bits_do_not_mark_unverified_pieces_as_have() {
        let dir = tempfile::tempdir().unwrap();
        let info_hash = [7u8; 20];
        let data = b"the real content of this torrent";
        // A stale or malicious resume file claims every piece is present, but
        // the data directory is empty. The seeder must hash on first request
        // instead of trusting the bitfield.
        std::fs::write(
            crate::engine_disk::resume_file_path(dir.path(), &info_hash),
            [0xffu8; 8],
        )
        .unwrap();
        let registry = SeederRegistry::new();
        registry
            .register(
                "session".into(),
                metainfo(info_hash, data),
                dir.path().into(),
                None,
            )
            .await;
        let entry = registry.get(&info_hash).await.unwrap();
        assert!(
            !entry.verified_piece(0).await,
            "a resume bit without matching data must not be served"
        );
        assert!(entry.block(0, 0, 8).await.is_none());
    }

    #[tokio::test]
    async fn serving_refuses_a_piece_that_does_not_match_the_metainfo() {
        let dir = tempfile::tempdir().unwrap();
        let data = b"the real content of this torrent";
        let torrent = Arc::new(SeedTorrent::new(
            "session".into(),
            metainfo([3u8; 20], data),
            dir.path().into(),
            None,
            HashSet::new(),
        ));
        let base = dir.path().join("seed-test");
        std::fs::create_dir_all(&base).unwrap();
        std::fs::write(
            base.join(".vtorrent-torrent"),
            format!("v1:{}\n", hex::encode([3u8; 20])),
        )
        .unwrap();
        std::fs::write(base.join("seed-test"), data).unwrap();
        assert!(
            torrent.verified_piece(0).await,
            "valid data must be servable"
        );
        assert_eq!(torrent.block(0, 0, 8).await.unwrap(), &data[..8]);

        // One flipped byte must make the piece unservable rather than sent.
        let mut corrupt = data.to_vec();
        corrupt[0] ^= 0xff;
        std::fs::write(base.join("seed-test"), &corrupt).unwrap();
        let fresh = Arc::new(SeedTorrent::new(
            "session".into(),
            metainfo([3u8; 20], data),
            dir.path().into(),
            None,
            HashSet::new(),
        ));
        assert!(
            !fresh.verified_piece(0).await,
            "a corrupted piece must never be served"
        );
        assert!(fresh.block(0, 0, 8).await.is_none());
    }

    #[tokio::test]
    async fn the_server_handshake_rejects_a_peer_without_extension_support() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            PeerConnection::accept(stream, &[[9u8; 20]]).await
        });
        let mut client = tokio::net::TcpStream::connect(addr).await.unwrap();
        client
            .write_all(
                &PeerMessage::Handshake {
                    info_hash: [9u8; 20],
                    peer_id: [8u8; 20],
                    // BEP-10 bit deliberately clear.
                    reserved: [0u8; 8],
                }
                .encode(),
            )
            .await
            .unwrap();
        assert!(
            server.await.unwrap().is_err(),
            "a peer without the extension protocol can only consume uploads unpaid"
        );
    }

    #[tokio::test]
    async fn the_server_handshake_returns_the_requested_torrent() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (hash, peer, mut conn) =
                PeerConnection::accept(stream, &[[4u8; 20]]).await.unwrap();
            conn.accept_reply(hash, [0x2du8; 20]).await.unwrap();
            (hash, peer)
        });
        let mut client = tokio::net::TcpStream::connect(addr).await.unwrap();
        client
            .write_all(
                &PeerMessage::Handshake {
                    info_hash: [4u8; 20],
                    peer_id: [5u8; 20],
                    reserved: [0, 0, 0, 0, 0, 0x10, 0, 0],
                }
                .encode(),
            )
            .await
            .unwrap();
        let mut reply = [0u8; 68];
        client.read_exact(&mut reply).await.unwrap();
        let (hash, peer) = server.await.unwrap();
        assert_eq!(hash, [4u8; 20]);
        assert_eq!(peer, [5u8; 20]);
        match PeerMessage::decode_handshake(&reply).unwrap().unwrap().0 {
            PeerMessage::Handshake {
                info_hash: echoed,
                peer_id: ours,
                ..
            } => {
                assert_eq!(echoed, [4u8; 20], "the server must echo the torrent");
                assert_eq!(ours, [0x2du8; 20]);
            }
            other => panic!("expected a handshake, got {other:?}"),
        }
    }

    #[test]
    fn mapped_ipv4_peer_addresses_are_normalized() {
        let mapped: SocketAddr = "[::ffff:127.0.0.1]:6881".parse().unwrap();
        assert_eq!(normalize_peer_addr(mapped).to_string(), "127.0.0.1:6881");
        let native: SocketAddr = "[2001:db8::1]:6881".parse().unwrap();
        assert_eq!(normalize_peer_addr(native), native);
    }

    #[tokio::test]
    async fn auto_bind_accepts_ipv4_and_ipv6_when_dual_stack_is_available() {
        let listener = bind_seeder_auto("0.0.0.0:0".parse().unwrap())
            .await
            .unwrap();
        let bound = listener.local_addr().unwrap();
        let client = tokio::net::TcpStream::connect(("127.0.0.1", bound.port()))
            .await
            .unwrap();
        let client_port = client.local_addr().unwrap().port();
        let accepted = tokio::time::timeout(Duration::from_secs(2), listener.accept())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            normalize_peer_addr(accepted.1).to_string(),
            format!("127.0.0.1:{client_port}")
        );

        if bound.is_ipv6() {
            if let Ok(client_v6) = tokio::net::TcpStream::connect(("::1", bound.port())).await {
                let accepted_v6 = tokio::time::timeout(Duration::from_secs(2), listener.accept())
                    .await
                    .unwrap()
                    .unwrap();
                assert!(accepted_v6.1.is_ipv6());
                drop(client_v6);
            }
        }
        drop(client);
    }
}
