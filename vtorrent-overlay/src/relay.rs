/// Peer relay fallback for strict symmetric NAT.
///
/// When direct UDP hole punching fails (rare, typically <5% of nodes),
/// we relay traffic through a third node that both peers can already reach.
///
/// This is fully peer-to-peer — no central relay server. Any connected peer
/// can act as a relay. The relay node sees only encrypted ciphertext and
/// cannot read the content.
///
/// Protocol:
///   RELAY_REQUEST  [0x10 | target_node_id(32) | payload]
///   RELAY_FORWARD  [0x11 | source_node_id(32) | payload]
///   RELAY_DECLINE  [0x12 | target_node_id(32)]
///
/// The relay node simply forwards RELAY_REQUEST packets to the target as
/// RELAY_FORWARD packets. If it cannot reach the target, it sends RELAY_DECLINE.
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::net::UdpSocket;
use tokio::sync::{mpsc, RwLock};

use crate::error::{OverlayError, Result};
use crate::overlay::OverlayEvent;

pub const TAG_RELAY_REQUEST: u8 = 0x10;
pub const TAG_RELAY_FORWARD: u8 = 0x11;
pub const TAG_RELAY_DECLINE: u8 = 0x12;

pub const TAG_CHAT_RELAY_REQUEST: u8 = 0x13;
pub const TAG_CHAT_RELAY_FORWARD: u8 = 0x14;
pub const TAG_CHAT_RELAY_DECLINE: u8 = 0x15;
pub const MAX_CHAT_RELAY_FRAME: usize = 1_131;
pub const MAX_CHAT_RELAY_PACKET: usize = 1 + 32 + MAX_CHAT_RELAY_FRAME; // 1_164
pub const CHAT_RELAY_MAX_CANDIDATES: usize = 3;
pub const CHAT_RELAY_ROUTE_TTL_SECS: u64 = 600;
pub const CHAT_RELAY_MAX_ROUTES: usize = 1_024;
pub const CHAT_RELAY_FRAMES_PER_PEER_PER_MINUTE: u32 = 2_000;
pub const CHAT_RELAY_BYTES_PER_PEER_PER_MINUTE: u64 = 4 * 1024 * 1024;
pub const CHAT_RELAY_FRAMES_GLOBAL_PER_MINUTE: u32 = 8_000;
pub const CHAT_RELAY_BYTES_GLOBAL_PER_MINUTE: u64 = 16 * 1024 * 1024;

const CHAT_RELAY_QUOTA_WINDOW: Duration = Duration::from_secs(60);
const CHAT_RELAY_MAX_QUOTA_PEERS: usize = 1_024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChatRelayOutcome {
    Sent,
    Unavailable,
}

/// A relay session — traffic for `target_node_id` is forwarded to `target_addr`.
#[derive(Debug, Clone)]
pub struct RelaySession {
    pub target_node_id: String,
    pub target_addr: SocketAddr,
    pub requester_addr: SocketAddr,
    /// When this session was created (for TTL eviction).
    pub created_at: std::time::Instant,
}

/// The relay engine — handles forwarding for peers that cannot hole-punch.
pub struct RelayEngine {
    socket: Arc<UdpSocket>,
    /// Sessions this node is currently relaying.
    sessions: Arc<RwLock<Vec<RelaySession>>>,
    /// Max number of relay sessions this node will accept.
    max_sessions: usize,
    /// Per-requester relay requests in the current window, and the window
    /// start. Keyed by **IP**, not `SocketAddr`: UDP source ports are
    /// attacker-chosen, so keying by the full address let a requester rotate
    /// ports for a fresh quota each time.
    request_counts: Arc<RwLock<HashMap<std::net::IpAddr, (u32, std::time::Instant)>>>,
}

/// Maximum relay requests accepted from one requester per window.
const RELAY_PER_REQUESTER_QUOTA: u32 = 60;
/// Window over which the per-requester quota applies.
const RELAY_QUOTA_WINDOW: std::time::Duration = std::time::Duration::from_secs(60);

impl RelayEngine {
    pub fn new(socket: Arc<UdpSocket>, max_sessions: usize) -> Self {
        Self {
            socket,
            sessions: Arc::new(RwLock::new(Vec::new())),
            max_sessions,
            request_counts: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    /// Whether `from` may issue another relay request right now.
    async fn within_quota(&self, from: SocketAddr) -> bool {
        let now = std::time::Instant::now();
        let ip = from.ip();
        let mut counts = self.request_counts.write().await;
        let entry = counts.entry(ip).or_insert((0, now));
        if now.duration_since(entry.1) >= RELAY_QUOTA_WINDOW {
            *entry = (0, now);
        }
        entry.0 += 1;
        let within = entry.0 <= RELAY_PER_REQUESTER_QUOTA;
        // Bound the map by *count*: `retain(age < WINDOW)` kept the freshest
        // entries, which is exactly what a flood produces.
        if counts.len() > 10_000 {
            let mut entries: Vec<(std::net::IpAddr, std::time::Instant)> = counts
                .iter()
                .map(|(addr, (_, start))| (*addr, *start))
                .collect();
            entries.sort_by_key(|(_, start)| *start);
            let excess = entries.len() - 7_500;
            for (addr, _) in entries.into_iter().take(excess) {
                counts.remove(&addr);
            }
        }
        within
    }

    /// Handle an incoming RELAY_REQUEST packet.
    ///
    /// If we know the target, forward the payload to them as RELAY_FORWARD.
    /// If we don't know the target or are at capacity, send RELAY_DECLINE.
    ///
    /// `source_node_id` is the requester's node ID (hex), resolved by the
    /// caller from the endpoint registry. When the requester is unknown, the
    /// source field falls back to zeros (the target will reject unauthored
    /// payloads anyway).
    pub async fn handle_relay_request(
        &self,
        from: SocketAddr,
        source_node_id: Option<&str>,
        data: &[u8],
        known_peers: &HashMap<String, SocketAddr>,
    ) -> Result<()> {
        if data.len() < 33 || data[0] != TAG_RELAY_REQUEST {
            return Err(OverlayError::HolePunch("invalid RELAY_REQUEST".into()));
        }

        // Per-requester quota: relay requests are unauthenticated at this
        // layer, so without a limit one host can consume the relay's bandwidth
        // and session slots.
        if !self.within_quota(from).await {
            let decline = build_relay_decline(&data[1..33]);
            self.socket
                .send_to(&decline, from)
                .await
                .map_err(OverlayError::Io)?;
            return Ok(());
        }

        let target_id = hex::encode(&data[1..33]);
        let payload = &data[33..];

        // Purge stale sessions BEFORE the capacity check: otherwise a full
        // table of already-expired sessions wedges relaying until the next
        // maintenance tick. Also deduplicates by requester so one requester
        // cannot monopolize all relay slots.
        {
            let mut sessions = self.sessions.write().await;
            let ttl = std::time::Duration::from_secs(300);
            sessions.retain(|s| s.created_at.elapsed() < ttl && s.requester_addr != from);
        }

        // Check capacity
        if self.sessions.read().await.len() >= self.max_sessions {
            let decline = build_relay_decline(&data[1..33]);
            self.socket
                .send_to(&decline, from)
                .await
                .map_err(OverlayError::Io)?;
            return Ok(());
        }

        // Look up target
        match known_peers.get(&target_id) {
            Some(&target_addr) => {
                // Forward the payload, carrying the requester's node ID so the
                // target knows (and can authenticate) who sent it.
                let mut fwd = Vec::with_capacity(33 + payload.len());
                fwd.push(TAG_RELAY_FORWARD);
                let src = source_node_id
                    .and_then(|id| hex::decode(id).ok())
                    .filter(|b| b.len() == 32)
                    .unwrap_or_else(|| vec![0u8; 32]);
                fwd.extend_from_slice(&src);
                fwd.extend_from_slice(payload);
                self.socket
                    .send_to(&fwd, target_addr)
                    .await
                    .map_err(OverlayError::Io)?;

                // Record the session, deduplicating by requester so a single
                // requester cannot monopolize all relay slots (amplification
                // bound). One session per requester.
                let session = RelaySession {
                    target_node_id: target_id,
                    target_addr,
                    requester_addr: from,
                    created_at: std::time::Instant::now(),
                };
                let mut sessions = self.sessions.write().await;
                // Evict stale sessions (older than 5 minutes) and deduplicate
                // by requester so a single requester cannot monopolize all
                // relay slots.
                let ttl = std::time::Duration::from_secs(300);
                sessions.retain(|s| s.created_at.elapsed() < ttl && s.requester_addr != from);
                sessions.push(session);
                tracing::debug!(
                    "Relaying {} bytes from {} to {}",
                    payload.len(),
                    from,
                    target_addr
                );
            }
            None => {
                let decline = build_relay_decline(&data[1..33]);
                self.socket
                    .send_to(&decline, from)
                    .await
                    .map_err(OverlayError::Io)?;
            }
        }

        Ok(())
    }

    /// Number of active relay sessions.
    pub async fn session_count(&self) -> usize {
        self.sessions.read().await.len()
    }

    /// Clear all relay sessions (called periodically to free resources).
    pub async fn clear_sessions(&self) {
        self.sessions.write().await.clear();
    }
}

fn build_relay_decline(target_id_bytes: &[u8]) -> Vec<u8> {
    let mut pkt = Vec::with_capacity(33);
    pkt.push(TAG_RELAY_DECLINE);
    pkt.extend_from_slice(&target_id_bytes[..32.min(target_id_bytes.len())]);
    pkt
}

// ─── Chat relay ─────────────────────────────────────────────────────────────

fn parse_node_id_hex(id: &str) -> Option<[u8; 32]> {
    if id.len() != 64 || !id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return None;
    }
    let bytes = hex::decode(id).ok()?;
    let out: [u8; 32] = bytes.try_into().ok()?;
    if out == [0u8; 32] {
        return None;
    }
    Some(out)
}

fn validate_chat_relay_frame(frame: &[u8]) -> Result<()> {
    if frame.is_empty() || frame.len() > MAX_CHAT_RELAY_FRAME {
        return Err(OverlayError::HolePunch(
            "invalid chat relay frame length".into(),
        ));
    }
    Ok(())
}

fn validate_chat_relay_id(id: &[u8; 32]) -> Result<()> {
    if *id == [0u8; 32] {
        return Err(OverlayError::HolePunch("invalid chat relay node id".into()));
    }
    Ok(())
}

fn build_chat_relay_request(target: &[u8; 32], frame: &[u8]) -> Result<Vec<u8>> {
    validate_chat_relay_id(target)?;
    validate_chat_relay_frame(frame)?;
    let mut pkt = Vec::with_capacity(1 + 32 + frame.len());
    pkt.push(TAG_CHAT_RELAY_REQUEST);
    pkt.extend_from_slice(target);
    pkt.extend_from_slice(frame);
    Ok(pkt)
}

fn build_chat_relay_forward(source: &[u8; 32], frame: &[u8]) -> Result<Vec<u8>> {
    validate_chat_relay_id(source)?;
    validate_chat_relay_frame(frame)?;
    let mut pkt = Vec::with_capacity(1 + 32 + frame.len());
    pkt.push(TAG_CHAT_RELAY_FORWARD);
    pkt.extend_from_slice(source);
    pkt.extend_from_slice(frame);
    Ok(pkt)
}

fn build_chat_relay_decline(target: &[u8; 32]) -> Result<Vec<u8>> {
    validate_chat_relay_id(target)?;
    let mut pkt = Vec::with_capacity(33);
    pkt.push(TAG_CHAT_RELAY_DECLINE);
    pkt.extend_from_slice(target);
    Ok(pkt)
}

fn parse_chat_relay_request_wire(data: &[u8]) -> Result<([u8; 32], &[u8])> {
    if data.len() <= 33 || data.len() > MAX_CHAT_RELAY_PACKET || data[0] != TAG_CHAT_RELAY_REQUEST {
        return Err(OverlayError::HolePunch(
            "invalid CHAT_RELAY_REQUEST packet".into(),
        ));
    }
    let target: [u8; 32] = data[1..33].try_into().unwrap();
    validate_chat_relay_id(&target)?;
    let frame = &data[33..];
    validate_chat_relay_frame(frame)?;
    Ok((target, frame))
}

#[cfg(test)]
fn parse_chat_relay_request<'a>(
    data: &'a [u8],
    self_id: &[u8; 32],
) -> Result<([u8; 32], &'a [u8])> {
    let (target, frame) = parse_chat_relay_request_wire(data)?;
    if &target == self_id {
        return Err(OverlayError::HolePunch("chat relay target is self".into()));
    }
    Ok((target, frame))
}

fn parse_chat_relay_forward<'a>(
    data: &'a [u8],
    self_id: &[u8; 32],
) -> Result<([u8; 32], &'a [u8])> {
    if data.len() <= 33 || data.len() > MAX_CHAT_RELAY_PACKET || data[0] != TAG_CHAT_RELAY_FORWARD {
        return Err(OverlayError::HolePunch(
            "invalid CHAT_RELAY_FORWARD packet".into(),
        ));
    }
    let source: [u8; 32] = data[1..33].try_into().unwrap();
    validate_chat_relay_id(&source)?;
    if &source == self_id {
        return Err(OverlayError::HolePunch("chat relay source is self".into()));
    }
    let frame = &data[33..];
    validate_chat_relay_frame(frame)?;
    Ok((source, frame))
}

fn parse_chat_relay_decline(data: &[u8]) -> Result<[u8; 32]> {
    if data.len() != 33 || data[0] != TAG_CHAT_RELAY_DECLINE {
        return Err(OverlayError::HolePunch(
            "invalid CHAT_RELAY_DECLINE packet".into(),
        ));
    }
    let target: [u8; 32] = data[1..33].try_into().unwrap();
    validate_chat_relay_id(&target)?;
    Ok(target)
}

#[derive(Debug, Clone, Copy)]
struct QuotaLimits {
    frames_per_peer: u32,
    bytes_per_peer: u64,
    frames_global: u32,
    bytes_global: u64,
}

impl Default for QuotaLimits {
    fn default() -> Self {
        Self {
            frames_per_peer: CHAT_RELAY_FRAMES_PER_PEER_PER_MINUTE,
            bytes_per_peer: CHAT_RELAY_BYTES_PER_PEER_PER_MINUTE,
            frames_global: CHAT_RELAY_FRAMES_GLOBAL_PER_MINUTE,
            bytes_global: CHAT_RELAY_BYTES_GLOBAL_PER_MINUTE,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct QuotaWindow {
    start: Instant,
    frames: u32,
    bytes: u64,
}

impl QuotaWindow {
    fn new(start: Instant) -> Self {
        Self {
            start,
            frames: 0,
            bytes: 0,
        }
    }
}

struct QuotaTracker {
    per_peer: HashMap<String, QuotaWindow>,
    global: QuotaWindow,
    limits: QuotaLimits,
}

impl QuotaTracker {
    fn new(limits: QuotaLimits) -> Self {
        Self {
            per_peer: HashMap::new(),
            global: QuotaWindow::new(Instant::now()),
            limits,
        }
    }

    fn evict_oldest_peer(&mut self, keep: &str) {
        while self.per_peer.len() > CHAT_RELAY_MAX_QUOTA_PEERS {
            let oldest = self
                .per_peer
                .iter()
                .filter(|(peer, _)| peer.as_str() != keep)
                .min_by_key(|(_, window)| window.start)
                .map(|(peer, _)| peer.clone());
            match oldest {
                Some(peer) => {
                    self.per_peer.remove(&peer);
                }
                None => break,
            }
        }
    }

    fn try_allow(&mut self, peer: &str, bytes: usize, now: Instant) -> bool {
        let limits = self.limits;
        if now.saturating_duration_since(self.global.start) >= CHAT_RELAY_QUOTA_WINDOW {
            self.global = QuotaWindow::new(now);
        }
        let peer_window = self
            .per_peer
            .entry(peer.to_string())
            .or_insert_with(|| QuotaWindow::new(now));
        if now.saturating_duration_since(peer_window.start) >= CHAT_RELAY_QUOTA_WINDOW {
            *peer_window = QuotaWindow::new(now);
        }
        let add_bytes = bytes as u64;
        let allowed = peer_window.frames.saturating_add(1) <= limits.frames_per_peer
            && peer_window.bytes.saturating_add(add_bytes) <= limits.bytes_per_peer
            && self.global.frames.saturating_add(1) <= limits.frames_global
            && self.global.bytes.saturating_add(add_bytes) <= limits.bytes_global;
        if !allowed {
            if self.per_peer.len() > CHAT_RELAY_MAX_QUOTA_PEERS {
                self.evict_oldest_peer(peer);
            }
            return false;
        }
        peer_window.frames = peer_window.frames.saturating_add(1);
        peer_window.bytes = peer_window.bytes.saturating_add(add_bytes);
        self.global.frames = self.global.frames.saturating_add(1);
        self.global.bytes = self.global.bytes.saturating_add(add_bytes);
        self.evict_oldest_peer(peer);
        true
    }

    fn prune(&mut self, now: Instant) {
        self.per_peer.retain(|_, window| {
            now.saturating_duration_since(window.start) < CHAT_RELAY_QUOTA_WINDOW
        });
        if now.saturating_duration_since(self.global.start) >= CHAT_RELAY_QUOTA_WINDOW {
            self.global = QuotaWindow::new(now);
        }
        while self.per_peer.len() > CHAT_RELAY_MAX_QUOTA_PEERS {
            let oldest = self
                .per_peer
                .iter()
                .min_by_key(|(_, window)| window.start)
                .map(|(peer, _)| peer.clone());
            match oldest {
                Some(peer) => {
                    self.per_peer.remove(&peer);
                }
                None => break,
            }
        }
    }
}

struct RouteEntry {
    relay_id: String,
    expires_at: Instant,
}

pub(crate) struct ChatRelayState {
    socket: Arc<UdpSocket>,
    routes: Mutex<HashMap<String, RouteEntry>>,
    request_quota: Mutex<QuotaTracker>,
    forward_quota: Mutex<QuotaTracker>,
    next_candidate: AtomicUsize,
}

impl ChatRelayState {
    pub(crate) fn new(socket: Arc<UdpSocket>) -> Self {
        Self::with_limits(socket, QuotaLimits::default(), QuotaLimits::default())
    }

    fn with_limits(
        socket: Arc<UdpSocket>,
        request_limits: QuotaLimits,
        forward_limits: QuotaLimits,
    ) -> Self {
        Self {
            socket,
            routes: Mutex::new(HashMap::new()),
            request_quota: Mutex::new(QuotaTracker::new(request_limits)),
            forward_quota: Mutex::new(QuotaTracker::new(forward_limits)),
            next_candidate: AtomicUsize::new(0),
        }
    }

    #[cfg(test)]
    fn new_with_limits(
        socket: Arc<UdpSocket>,
        request_limits: QuotaLimits,
        forward_limits: QuotaLimits,
    ) -> Self {
        Self::with_limits(socket, request_limits, forward_limits)
    }

    pub(crate) fn lookup_route(&self, target_id: &str, now: Instant) -> Option<String> {
        let mut routes = self.routes.lock().unwrap_or_else(|e| e.into_inner());
        match routes.get(target_id) {
            Some(entry) if entry.expires_at > now => Some(entry.relay_id.clone()),
            Some(_) => {
                routes.remove(target_id);
                None
            }
            None => None,
        }
    }

    fn record_route(&self, target_id: String, relay_id: String, now: Instant) {
        let mut routes = self.routes.lock().unwrap_or_else(|e| e.into_inner());
        routes.retain(|_, entry| entry.expires_at > now);
        if let Some(entry) = routes.get_mut(&target_id) {
            entry.relay_id = relay_id;
            entry.expires_at = now + Duration::from_secs(CHAT_RELAY_ROUTE_TTL_SECS);
            return;
        }
        while routes.len() >= CHAT_RELAY_MAX_ROUTES {
            let oldest = routes
                .iter()
                .min_by_key(|(_, entry)| entry.expires_at)
                .map(|(target, _)| target.clone());
            match oldest {
                Some(target) => {
                    routes.remove(&target);
                }
                None => break,
            }
        }
        routes.insert(
            target_id,
            RouteEntry {
                relay_id,
                expires_at: now + Duration::from_secs(CHAT_RELAY_ROUTE_TTL_SECS),
            },
        );
    }

    fn select_candidates(
        &self,
        sessions: &HashMap<String, SocketAddr>,
        self_id: &str,
        target_id: &str,
        now: Instant,
        advance_counter: bool,
    ) -> Result<Vec<String>> {
        let self_bytes = parse_node_id_hex(self_id)
            .ok_or_else(|| OverlayError::HolePunch("invalid local node id".into()))?;
        let target_bytes = parse_node_id_hex(target_id)
            .ok_or_else(|| OverlayError::HolePunch("invalid chat relay target".into()))?;
        if target_bytes == self_bytes {
            return Err(OverlayError::HolePunch("chat relay target is self".into()));
        }

        let mut candidates: Vec<String> = Vec::with_capacity(CHAT_RELAY_MAX_CANDIDATES);
        if let Some(relay_id) = self.lookup_route(target_id, now) {
            if relay_id != target_id
                && relay_id != self_id
                && sessions.contains_key(&relay_id)
                && !candidates.contains(&relay_id)
            {
                candidates.push(relay_id);
            }
        }

        let mut peers: Vec<&String> = sessions
            .keys()
            .filter(|id| {
                id.as_str() != target_id
                    && id.as_str() != self_id
                    && !candidates.iter().any(|c| c == *id)
            })
            .collect();
        peers.sort();
        if !peers.is_empty() && candidates.len() < CHAT_RELAY_MAX_CANDIDATES {
            let counter = if advance_counter {
                self.next_candidate
                    .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |value| {
                        Some(value.wrapping_add(1))
                    })
                    .unwrap_or(0)
            } else {
                self.next_candidate.load(Ordering::Relaxed)
            };
            let start = counter % peers.len();
            for offset in 0..peers.len() {
                if candidates.len() >= CHAT_RELAY_MAX_CANDIDATES {
                    break;
                }
                let peer = peers[(start + offset) % peers.len()];
                if !candidates.iter().any(|c| c == peer) {
                    candidates.push(peer.clone());
                }
            }
        }

        Ok(candidates)
    }

    pub(crate) fn preview_candidates(
        &self,
        sessions: &HashMap<String, SocketAddr>,
        self_id: &str,
        target_id: &str,
    ) -> Result<Vec<String>> {
        self.select_candidates(sessions, self_id, target_id, Instant::now(), false)
    }

    pub(crate) async fn send(
        &self,
        sessions: &HashMap<String, SocketAddr>,
        self_id: &str,
        target_id: &str,
        frame: &[u8],
    ) -> Result<ChatRelayOutcome> {
        validate_chat_relay_frame(frame)?;
        let now = Instant::now();
        let candidates = self.select_candidates(sessions, self_id, target_id, now, true)?;

        if candidates.is_empty() {
            return Ok(ChatRelayOutcome::Unavailable);
        }

        let target_bytes = parse_node_id_hex(target_id)
            .ok_or_else(|| OverlayError::HolePunch("invalid chat relay target".into()))?;
        let request = build_chat_relay_request(&target_bytes, frame)?;
        let mut sent = false;
        for relay_id in &candidates {
            let Some(&addr) = sessions.get(relay_id) else {
                continue;
            };
            match self.socket.send_to(&request, addr).await {
                Ok(_) => sent = true,
                Err(e) => {
                    tracing::debug!("Chat relay request send failed: {}", e);
                }
            }
        }
        tracing::debug!(
            candidates = candidates.len(),
            bytes = frame.len(),
            "Chat relay send attempted"
        );
        Ok(if sent {
            ChatRelayOutcome::Sent
        } else {
            ChatRelayOutcome::Unavailable
        })
    }

    pub(crate) async fn handle_request(
        &self,
        sessions: &HashMap<String, SocketAddr>,
        self_id: &str,
        from: SocketAddr,
        data: &[u8],
    ) -> Result<()> {
        let Some(source_id) = sessions
            .iter()
            .find(|(_, addr)| **addr == from)
            .map(|(id, _)| id.clone())
        else {
            return Ok(());
        };
        let self_bytes = parse_node_id_hex(self_id)
            .ok_or_else(|| OverlayError::HolePunch("invalid local node id".into()))?;
        let Some(source_bytes) = parse_node_id_hex(&source_id) else {
            return Ok(());
        };

        // Malformed packets (including zero target IDs) are dropped silently and
        // do not consume quota. Valid requests consume quota before target
        // resolution or any decline emission.
        let (target_bytes, frame) = parse_chat_relay_request_wire(data)?;
        let target_id = hex::encode(target_bytes);

        let allowed = {
            let mut quota = self.request_quota.lock().unwrap_or_else(|e| e.into_inner());
            quota.try_allow(&source_id, frame.len(), Instant::now())
        };
        if !allowed {
            let decline = build_chat_relay_decline(&target_bytes)?;
            self.socket
                .send_to(&decline, from)
                .await
                .map_err(OverlayError::Io)?;
            tracing::debug!("Chat relay request declined by quota");
            return Ok(());
        }

        if target_bytes == self_bytes || target_bytes == source_bytes {
            let decline = build_chat_relay_decline(&target_bytes)?;
            self.socket
                .send_to(&decline, from)
                .await
                .map_err(OverlayError::Io)?;
            return Ok(());
        }
        let Some(&target_addr) = sessions.get(&target_id) else {
            let decline = build_chat_relay_decline(&target_bytes)?;
            self.socket
                .send_to(&decline, from)
                .await
                .map_err(OverlayError::Io)?;
            return Ok(());
        };

        let forward = build_chat_relay_forward(&source_bytes, frame)?;
        if let Err(e) = self.socket.send_to(&forward, target_addr).await {
            let decline = build_chat_relay_decline(&target_bytes)?;
            let _ = self.socket.send_to(&decline, from).await;
            tracing::debug!("Chat relay forward send failed");
            return Err(OverlayError::Io(e));
        }
        tracing::debug!(bytes = frame.len(), "Chat relay request forwarded");
        Ok(())
    }

    pub(crate) async fn handle_forward(
        &self,
        sessions: &HashMap<String, SocketAddr>,
        self_id: &str,
        from: SocketAddr,
        data: &[u8],
        event_tx: &mpsc::Sender<OverlayEvent>,
    ) -> Result<()> {
        let Some(relay_id) = sessions
            .iter()
            .find(|(_, addr)| **addr == from)
            .map(|(id, _)| id.clone())
        else {
            return Ok(());
        };
        let self_bytes = parse_node_id_hex(self_id)
            .ok_or_else(|| OverlayError::HolePunch("invalid local node id".into()))?;
        let (source_bytes, frame) = parse_chat_relay_forward(data, &self_bytes)?;

        let allowed = {
            let mut quota = self.forward_quota.lock().unwrap_or_else(|e| e.into_inner());
            quota.try_allow(&relay_id, frame.len(), Instant::now())
        };
        if !allowed {
            tracing::debug!("Chat relay forward dropped by quota");
            return Ok(());
        }

        let source_id = hex::encode(source_bytes);
        let event = OverlayEvent::RelayedChat {
            from_node_id: source_id.clone(),
            payload: frame.to_vec(),
        };
        match event_tx.try_send(event) {
            Ok(()) => {
                let now = Instant::now();
                self.record_route(source_id, relay_id, now);
                tracing::debug!(bytes = frame.len(), "Chat relay forward accepted");
            }
            Err(mpsc::error::TrySendError::Full(_)) => {
                tracing::debug!("Chat relay forward dropped: event queue full");
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {
                tracing::debug!("Chat relay forward dropped: event channel closed");
            }
        }
        Ok(())
    }

    pub(crate) async fn handle_decline(
        &self,
        sessions: &HashMap<String, SocketAddr>,
        from: SocketAddr,
        data: &[u8],
    ) -> Result<()> {
        let Some(relay_id) = sessions
            .iter()
            .find(|(_, addr)| **addr == from)
            .map(|(id, _)| id.clone())
        else {
            return Ok(());
        };
        let target_bytes = parse_chat_relay_decline(data)?;
        let target_id = hex::encode(target_bytes);
        let mut routes = self.routes.lock().unwrap_or_else(|e| e.into_inner());
        let matching = routes
            .get(&target_id)
            .map(|entry| entry.relay_id == relay_id)
            .unwrap_or(false);
        if matching {
            routes.remove(&target_id);
            tracing::debug!("Chat relay decline removed learned route");
        } else {
            tracing::debug!("Chat relay decline ignored");
        }
        Ok(())
    }

    pub(crate) fn prune(&self) {
        self.prune_at(Instant::now());
    }

    fn prune_at(&self, now: Instant) {
        {
            let mut routes = self.routes.lock().unwrap_or_else(|e| e.into_inner());
            routes.retain(|_, entry| entry.expires_at > now);
            while routes.len() > CHAT_RELAY_MAX_ROUTES {
                let oldest = routes
                    .iter()
                    .min_by_key(|(_, entry)| entry.expires_at)
                    .map(|(target, _)| target.clone());
                match oldest {
                    Some(target) => {
                        routes.remove(&target);
                    }
                    None => break,
                }
            }
        }
        {
            let mut quota = self.request_quota.lock().unwrap_or_else(|e| e.into_inner());
            quota.prune(now);
        }
        {
            let mut quota = self.forward_quota.lock().unwrap_or_else(|e| e.into_inner());
            quota.prune(now);
        }
    }
}

// ─── Tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_relay_engine_session_count_starts_zero() {
        let socket = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
        let engine = RelayEngine::new(socket, 10);
        assert_eq!(engine.session_count().await, 0);
    }

    #[tokio::test]
    async fn test_relay_engine_clear_sessions() {
        let socket = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
        let engine = RelayEngine::new(socket, 10);
        engine.clear_sessions().await;
        assert_eq!(engine.session_count().await, 0);
    }

    #[test]
    fn test_build_relay_decline_length() {
        let target = [0xabu8; 32];
        let pkt = build_relay_decline(&target);
        assert_eq!(pkt.len(), 33);
        assert_eq!(pkt[0], TAG_RELAY_DECLINE);
    }

    // ─── Chat relay tests ───────────────────────────────────────────────────

    use std::time::{Duration, Instant};

    use tokio::sync::mpsc;

    use crate::overlay::OverlayEvent;

    fn id_bytes(byte: u8) -> [u8; 32] {
        [byte; 32]
    }

    fn id_hex(byte: u8) -> String {
        hex::encode(id_bytes(byte))
    }

    fn id_u64(value: u64) -> String {
        let mut bytes = [0u8; 32];
        bytes[24..].copy_from_slice(&value.to_be_bytes());
        hex::encode(bytes)
    }

    async fn bind_socket() -> (Arc<UdpSocket>, SocketAddr) {
        let sock = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
        let addr = sock.local_addr().unwrap();
        (sock, addr)
    }

    async fn recv_packet(sock: &UdpSocket) -> (Vec<u8>, SocketAddr) {
        let mut buf = [0u8; 4096];
        let (n, from) = tokio::time::timeout(Duration::from_secs(1), sock.recv_from(&mut buf))
            .await
            .expect("expected datagram")
            .unwrap();
        (buf[..n].to_vec(), from)
    }

    fn assert_no_packet(sock: &UdpSocket) {
        let mut buf = [0u8; 4096];
        match sock.try_recv(&mut buf) {
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
            other => panic!("unexpected datagram: {other:?}"),
        }
    }

    fn limits(
        frames_per_peer: u32,
        bytes_per_peer: u64,
        frames_global: u32,
        bytes_global: u64,
    ) -> QuotaLimits {
        QuotaLimits {
            frames_per_peer,
            bytes_per_peer,
            frames_global,
            bytes_global,
        }
    }

    #[test]
    fn chat_relay_request_forward_decline_wire_bounds() {
        let self_id = id_bytes(0x01);
        let target = id_bytes(0x22);
        let source = id_bytes(0x33);
        let frame = [0x10, 0x20, 0x30];

        let request = build_chat_relay_request(&target, &frame).unwrap();
        assert_eq!(request[0], TAG_CHAT_RELAY_REQUEST);
        assert_eq!(&request[1..33], &target);
        assert_eq!(&request[33..], &frame);
        assert_eq!(request.len(), 1 + 32 + frame.len());
        assert_eq!(
            parse_chat_relay_request(&request, &self_id).unwrap().0,
            target
        );
        assert_eq!(
            parse_chat_relay_request(&request, &self_id).unwrap().1,
            &frame
        );

        let forward = build_chat_relay_forward(&source, &frame).unwrap();
        assert_eq!(forward[0], TAG_CHAT_RELAY_FORWARD);
        assert_eq!(&forward[1..33], &source);
        assert_eq!(&forward[33..], &frame);
        assert_eq!(
            parse_chat_relay_forward(&forward, &self_id).unwrap().0,
            source
        );
        assert_eq!(
            parse_chat_relay_forward(&forward, &self_id).unwrap().1,
            &frame
        );

        let decline = build_chat_relay_decline(&target).unwrap();
        assert_eq!(decline.len(), 33);
        assert_eq!(decline[0], TAG_CHAT_RELAY_DECLINE);
        assert_eq!(&decline[1..], &target);
        assert_eq!(parse_chat_relay_decline(&decline).unwrap(), target);
        assert!(build_chat_relay_decline(&[0u8; 32]).is_err());

        assert_eq!(MAX_CHAT_RELAY_FRAME, 1_131);
        assert_eq!(MAX_CHAT_RELAY_PACKET, 1_164);
        let max_frame = vec![0xAA; MAX_CHAT_RELAY_FRAME];
        let max_request = build_chat_relay_request(&target, &max_frame).unwrap();
        assert_eq!(max_request.len(), MAX_CHAT_RELAY_PACKET);
        let max_forward = build_chat_relay_forward(&source, &max_frame).unwrap();
        assert_eq!(max_forward.len(), MAX_CHAT_RELAY_PACKET);

        assert!(build_chat_relay_request(&target, &[]).is_err());
        assert!(build_chat_relay_request(&target, &vec![0u8; MAX_CHAT_RELAY_FRAME + 1]).is_err());
        assert!(build_chat_relay_request(&[0u8; 32], &frame).is_err());
        assert!(build_chat_relay_forward(&[0u8; 32], &frame).is_err());
        assert!(build_chat_relay_forward(&source, &[]).is_err());
        assert!(build_chat_relay_forward(&source, &vec![0u8; MAX_CHAT_RELAY_FRAME + 1]).is_err());

        // Wrong tags and short/trailing/oversize packets.
        let mut wrong_tag = request.clone();
        wrong_tag[0] = TAG_RELAY_REQUEST;
        assert!(parse_chat_relay_request(&wrong_tag, &self_id).is_err());
        assert!(parse_chat_relay_request(&request[..32], &self_id).is_err());
        assert!(parse_chat_relay_request(&request[..33], &self_id).is_err());
        let mut oversize = max_request.clone();
        oversize.extend_from_slice(&[0u8; 1]);
        assert!(parse_chat_relay_request(&oversize, &self_id).is_err());

        let mut wrong_fwd_tag = forward.clone();
        wrong_fwd_tag[0] = TAG_RELAY_FORWARD;
        assert!(parse_chat_relay_forward(&wrong_fwd_tag, &self_id).is_err());
        assert!(parse_chat_relay_forward(&forward[..33], &self_id).is_err());
        let mut oversize_fwd = max_forward.clone();
        oversize_fwd.push(0);
        assert!(parse_chat_relay_forward(&oversize_fwd, &self_id).is_err());

        // Zero and self IDs are rejected.
        let mut zero_target = request.clone();
        zero_target[1..33].fill(0);
        assert!(parse_chat_relay_request(&zero_target, &self_id).is_err());
        let mut self_target = request.clone();
        self_target[1..33].copy_from_slice(&self_id);
        assert!(parse_chat_relay_request(&self_target, &self_id).is_err());
        let mut zero_source = forward.clone();
        zero_source[1..33].fill(0);
        assert!(parse_chat_relay_forward(&zero_source, &self_id).is_err());
        let mut self_source = forward.clone();
        self_source[1..33].copy_from_slice(&self_id);
        assert!(parse_chat_relay_forward(&self_source, &self_id).is_err());

        // DECLINE is exact 33 bytes with a nonzero target.
        assert!(parse_chat_relay_decline(&decline[..32]).is_err());
        let mut trailing = decline.clone();
        trailing.push(0);
        assert!(parse_chat_relay_decline(&trailing).is_err());
        let mut wrong_decline = decline.clone();
        wrong_decline[0] = TAG_RELAY_DECLINE;
        assert!(parse_chat_relay_decline(&wrong_decline).is_err());
        let mut zero_decline = decline.clone();
        zero_decline[1..].fill(0);
        assert!(parse_chat_relay_decline(&zero_decline).is_err());
    }

    #[tokio::test]
    async fn chat_relay_forwards_only_between_active_sessions_and_requires_raw_frame() {
        let (relay_sock, _) = bind_socket().await;
        let (a_sock, a_addr) = bind_socket().await;
        let (b_sock, b_addr) = bind_socket().await;
        let (unlisted_sock, unlisted_addr) = bind_socket().await;
        let self_id = id_hex(0x01);
        let a_id = id_hex(0x11);
        let b_id = id_hex(0x22);
        let missing_id = id_hex(0x33);
        let mut sessions = HashMap::new();
        sessions.insert(a_id.clone(), a_addr);
        sessions.insert(b_id.clone(), b_addr);
        sessions.insert(missing_id.clone(), unlisted_addr);
        let state = ChatRelayState::new(relay_sock.clone());
        let frame = vec![0u8, 1, 2, 0xfe, 0xff];
        let relay_addr = relay_sock.local_addr().unwrap();
        let request = build_chat_relay_request(&id_bytes(0x22), &frame).unwrap();

        state
            .handle_request(&sessions, &self_id, a_addr, &request)
            .await
            .unwrap();
        let expected = build_chat_relay_forward(&id_bytes(0x11), &frame).unwrap();
        let (pkt, from) = recv_packet(&b_sock).await;
        assert_eq!(pkt, expected);
        assert_eq!(from, relay_addr);
        assert_no_packet(&a_sock);

        // Unknown source address: silently dropped, no forward and no decline.
        let (unknown_sock, unknown_addr) = bind_socket().await;
        state
            .handle_request(&sessions, &self_id, unknown_addr, &request)
            .await
            .unwrap();
        assert_no_packet(&b_sock);
        assert_no_packet(&unknown_sock);

        // Target not in the active session map: connected requester is declined.
        let missing_target = id_bytes(0x44);
        let missing_req = build_chat_relay_request(&missing_target, &frame).unwrap();
        sessions.remove(&missing_id);
        state
            .handle_request(&sessions, &self_id, a_addr, &missing_req)
            .await
            .unwrap();
        let (decline, from) = recv_packet(&a_sock).await;
        assert_eq!(decline, build_chat_relay_decline(&missing_target).unwrap());
        assert_eq!(from, relay_addr);
        assert_no_packet(&b_sock);
        assert_no_packet(&unlisted_sock);

        // Target equal to self: no forward.
        let self_req = build_chat_relay_request(&id_bytes(0x01), &frame).unwrap();
        let _ = state
            .handle_request(&sessions, &self_id, a_addr, &self_req)
            .await;
        assert_no_packet(&b_sock);
        let (decline, _) = recv_packet(&a_sock).await;
        assert_eq!(decline, build_chat_relay_decline(&id_bytes(0x01)).unwrap());

        // Target equal to requester (duplicate): declined, no forward.
        let dup_req = build_chat_relay_request(&id_bytes(0x11), &frame).unwrap();
        state
            .handle_request(&sessions, &self_id, a_addr, &dup_req)
            .await
            .unwrap();
        let (decline, _) = recv_packet(&a_sock).await;
        assert_eq!(decline, build_chat_relay_decline(&id_bytes(0x11)).unwrap());
        assert_no_packet(&b_sock);

        // Malformed (empty frame) from connected requester is rejected.
        let short_request = {
            let mut p = vec![TAG_CHAT_RELAY_REQUEST];
            p.extend_from_slice(&id_bytes(0x22));
            p
        };
        assert!(state
            .handle_request(&sessions, &self_id, a_addr, &short_request)
            .await
            .is_err());
        assert_no_packet(&b_sock);
        assert_no_packet(&a_sock);
    }

    #[tokio::test]
    async fn chat_relay_candidate_fanout_and_route_cache() {
        let (relay_sock, _) = bind_socket().await;
        let (target_sock, target_addr) = bind_socket().await;
        let (self_sock, self_addr) = bind_socket().await;
        let peers: Vec<(String, u8, Arc<UdpSocket>, SocketAddr)> = {
            let mut v = Vec::new();
            for byte in [0x11u8, 0x12, 0x13, 0x14, 0x15] {
                let (sock, addr) = bind_socket().await;
                v.push((id_hex(byte), byte, sock, addr));
            }
            v
        };
        let self_id = id_hex(0x01);
        let target_id = id_hex(0x20);
        let mut sessions = HashMap::new();
        sessions.insert(self_id.clone(), self_addr);
        sessions.insert(target_id.clone(), target_addr);
        for (id, _, _, addr) in &peers {
            sessions.insert(id.clone(), *addr);
        }
        let relay_addr = relay_sock.local_addr().unwrap();
        let state = ChatRelayState::new(relay_sock.clone());
        let frame = b"opaque-frame".to_vec();
        let target_bytes = id_bytes(0x20);
        let expected = build_chat_relay_request(&target_bytes, &frame).unwrap();

        // Round 0: sorted peers excluding target/self -> first three.
        assert_eq!(
            state
                .send(&sessions, &self_id, &target_id, &frame)
                .await
                .unwrap(),
            ChatRelayOutcome::Sent
        );
        for (id, byte, sock, _) in &peers {
            if matches!(*byte, 0x11..=0x13) {
                let (pkt, from) = recv_packet(sock).await;
                assert_eq!(pkt, expected, "peer {id} must receive REQUEST");
                assert_eq!(from, relay_addr);
            } else {
                assert_no_packet(sock);
            }
        }
        assert_no_packet(&target_sock);
        assert_no_packet(&self_sock);

        // Round 1: counter advances -> next window p2,p3,p4.
        assert_eq!(
            state
                .send(&sessions, &self_id, &target_id, &frame)
                .await
                .unwrap(),
            ChatRelayOutcome::Sent
        );
        for (id, byte, sock, _) in &peers {
            if matches!(*byte, 0x12..=0x14) {
                let (pkt, _) = recv_packet(sock).await;
                assert_eq!(pkt, expected, "peer {id} must receive second-round REQUEST");
            } else {
                assert_no_packet(sock);
            }
        }
        assert_no_packet(&target_sock);
        assert_no_packet(&self_sock);

        // Fresh learned route is used first and fills up to three total.
        let now = Instant::now();
        state.record_route(target_id.clone(), id_hex(0x15), now);
        assert_eq!(
            state
                .send(&sessions, &self_id, &target_id, &frame)
                .await
                .unwrap(),
            ChatRelayOutcome::Sent
        );
        // Counter is 2 -> sorted fallback starts at p3 (0x13), p4 (0x14).
        for (id, byte, sock, _) in &peers {
            if matches!(*byte, 0x13..=0x15) {
                let (pkt, _) = recv_packet(sock).await;
                assert_eq!(
                    pkt, expected,
                    "peer {id} must receive learned-route round REQUEST"
                );
            } else {
                assert_no_packet(sock);
            }
        }
        assert_no_packet(&target_sock);

        // Expired learned route is skipped: record an old route to p4 (0x14)
        // and ensure the fallback selection is unchanged and p4 is not forced.
        let (state2_sock, _) = bind_socket().await;
        let state2 = ChatRelayState::new(state2_sock);
        let old_now = Instant::now()
            .checked_sub(Duration::from_secs(CHAT_RELAY_ROUTE_TTL_SECS + 1))
            .unwrap();
        state2.record_route(target_id.clone(), id_hex(0x14), old_now);
        // record_route prunes relative to its `now`; ensure the entry is gone by prune.
        state2.prune();
        assert!(state2.lookup_route(&target_id, Instant::now()).is_none());

        // Disconnected learned route is skipped and fallback peers are used.
        state.record_route(target_id.clone(), id_hex(0x30), now);
        // Counter is 3 -> sorted fallback starts at p4 (0x14), p5 (0x15), p1 (0x11).
        assert_eq!(
            state
                .send(&sessions, &self_id, &target_id, &frame)
                .await
                .unwrap(),
            ChatRelayOutcome::Sent
        );
        for (id, byte, sock, _) in &peers {
            if matches!(byte, 0x14 | 0x15 | 0x11) {
                let (pkt, _) = recv_packet(sock).await;
                assert_eq!(
                    pkt, expected,
                    "peer {id} must receive fallback round REQUEST"
                );
            } else {
                assert_no_packet(sock);
            }
        }

        // Zero candidates -> Unavailable, no datagrams.
        let (empty_state_sock, _) = bind_socket().await;
        let empty_state = ChatRelayState::new(empty_state_sock);
        let empty_sessions = HashMap::new();
        assert_eq!(
            empty_state
                .send(&empty_sessions, &self_id, &target_id, &frame)
                .await
                .unwrap(),
            ChatRelayOutcome::Unavailable
        );
        let mut only_self = HashMap::new();
        only_self.insert(self_id.clone(), self_addr);
        only_self.insert(target_id.clone(), target_addr);
        assert_eq!(
            empty_state
                .send(&only_self, &self_id, &target_id, &frame)
                .await
                .unwrap(),
            ChatRelayOutcome::Unavailable
        );
        assert_no_packet(&target_sock);
        assert_no_packet(&self_sock);

        // Route cache TTL, cap, and oldest eviction.
        let base = Instant::now();
        let (cache_sock, _) = bind_socket().await;
        let cache_state = ChatRelayState::new(cache_sock);
        cache_state.record_route(id_hex(0x40), id_hex(0x50), base);
        assert_eq!(
            cache_state.lookup_route(&id_hex(0x40), base + Duration::from_secs(599)),
            Some(id_hex(0x50))
        );
        assert_eq!(
            cache_state.lookup_route(&id_hex(0x40), base + Duration::from_secs(600)),
            None
        );
        cache_state.record_route(id_hex(0x41), id_hex(0x51), base);
        cache_state.prune_at(base + Duration::from_secs(600));
        assert_eq!(
            cache_state.routes.lock().unwrap().len(),
            0,
            "prune must remove expired routes"
        );

        let (cap_sock, _) = bind_socket().await;
        let cap_state = ChatRelayState::new(cap_sock);
        for i in 1..=(CHAT_RELAY_MAX_ROUTES as u64) {
            cap_state.record_route(
                id_u64(i),
                id_u64(10_000 + i),
                base + Duration::from_millis(i),
            );
        }
        assert_eq!(
            cap_state.routes.lock().unwrap().len(),
            CHAT_RELAY_MAX_ROUTES
        );
        let extra_target = id_u64(9_999);
        cap_state.record_route(
            extra_target.clone(),
            id_u64(19_999),
            base + Duration::from_secs(2),
        );
        assert_eq!(
            cap_state.routes.lock().unwrap().len(),
            CHAT_RELAY_MAX_ROUTES,
            "route cache must stay capped"
        );
        assert!(
            cap_state
                .lookup_route(&id_u64(1), base + Duration::from_secs(2))
                .is_none(),
            "oldest route must be evicted"
        );
        assert_eq!(
            cap_state.lookup_route(&extra_target, base + Duration::from_secs(2)),
            Some(id_u64(19_999))
        );

        // Decline removes only a route matching both target and declining relay.
        let (relay1_sock, relay1_addr) = bind_socket().await;
        let (relay2_sock, relay2_addr) = bind_socket().await;
        let (unknown_sock, unknown_addr) = bind_socket().await;
        let mut decline_sessions = HashMap::new();
        decline_sessions.insert(id_hex(0x61), relay1_addr);
        decline_sessions.insert(id_hex(0x62), relay2_addr);
        let (decline_state_sock, _) = bind_socket().await;
        let decline_state = ChatRelayState::new(decline_state_sock);
        let decline_now = Instant::now();
        let decline_target = id_hex(0x70);
        decline_state.record_route(decline_target.clone(), id_hex(0x61), decline_now);
        let decline_pkt = build_chat_relay_decline(&id_bytes(0x70)).unwrap();

        // Non-matching relay and unknown source do not remove the route.
        decline_state
            .handle_decline(&decline_sessions, relay2_addr, &decline_pkt)
            .await
            .unwrap();
        assert_eq!(
            decline_state.lookup_route(&decline_target, Instant::now()),
            Some(id_hex(0x61))
        );
        let _ = decline_state
            .handle_decline(&decline_sessions, unknown_addr, &decline_pkt)
            .await;
        assert_eq!(
            decline_state.lookup_route(&decline_target, Instant::now()),
            Some(id_hex(0x61))
        );
        // Matching relay removes the route.
        decline_state
            .handle_decline(&decline_sessions, relay1_addr, &decline_pkt)
            .await
            .unwrap();
        assert!(decline_state
            .lookup_route(&decline_target, Instant::now())
            .is_none());
        assert_no_packet(&relay1_sock);
        assert_no_packet(&relay2_sock);
        assert_no_packet(&unknown_sock);
    }

    #[test]
    fn quota_tracker_enforces_exact_default_limits() {
        let now = Instant::now() + Duration::from_secs(1);
        let default_limits = QuotaLimits::default();

        // Per-peer frame limit: 2,000 frames, 2,001st rejected.
        let mut tracker = QuotaTracker::new(default_limits);
        for _ in 0..CHAT_RELAY_FRAMES_PER_PEER_PER_MINUTE {
            assert!(tracker.try_allow("peer", 1, now));
        }
        assert!(!tracker.try_allow("peer", 1, now));
        // Window resets after 60 seconds.
        let later = now + Duration::from_secs(60);
        for _ in 0..CHAT_RELAY_FRAMES_PER_PEER_PER_MINUTE {
            assert!(tracker.try_allow("peer", 1, later));
        }
        assert!(!tracker.try_allow("peer", 1, later));

        // Per-peer byte limit: exactly 4 MiB accepted, one more byte rejected.
        let mut tracker = QuotaTracker::new(default_limits);
        assert!(tracker.try_allow("peer", CHAT_RELAY_BYTES_PER_PEER_PER_MINUTE as usize, now));
        assert!(!tracker.try_allow("peer", 1, now));

        // Global frame limit: 4 peers * 2,000 = 8,000 accepted, next peer rejected.
        let mut tracker = QuotaTracker::new(default_limits);
        for peer in 0..4 {
            let peer_id = format!("peer-{peer}");
            for _ in 0..CHAT_RELAY_FRAMES_PER_PEER_PER_MINUTE {
                assert!(tracker.try_allow(&peer_id, 1, now));
            }
        }
        assert!(!tracker.try_allow("peer-4", 1, now));
        for peer in 0..4 {
            let peer_id = format!("peer-{peer}");
            for _ in 0..CHAT_RELAY_FRAMES_PER_PEER_PER_MINUTE {
                assert!(tracker.try_allow(&peer_id, 1, later));
            }
        }
        assert!(!tracker.try_allow("peer-5", 1, later));

        // Global byte limit: 4 peers * 4 MiB = 16 MiB accepted, next rejected.
        let mut tracker = QuotaTracker::new(default_limits);
        let four_mib = CHAT_RELAY_BYTES_PER_PEER_PER_MINUTE as usize;
        for peer in 0..4 {
            assert!(tracker.try_allow(&format!("peer-{peer}"), four_mib, now));
        }
        assert!(!tracker.try_allow("peer-4", 1, now));
        for peer in 0..4 {
            assert!(tracker.try_allow(&format!("peer-{peer}"), four_mib, later));
        }
        assert!(!tracker.try_allow("peer-5", 1, later));

        // Bounded per-peer map: many distinct peers never grow without bound.
        let mut tracker = QuotaTracker::new(default_limits);
        for peer in 0..(CHAT_RELAY_MAX_QUOTA_PEERS + 100) {
            let _ = tracker.try_allow(&format!("peer-{peer}"), 1, now);
        }
        assert!(tracker.per_peer.len() <= CHAT_RELAY_MAX_QUOTA_PEERS);
    }

    #[tokio::test]
    async fn chat_relay_quotas_and_forward_acceptance() {
        // ── Relay request quotas ─────────────────────────────────────────────
        // Per-source frame limit.
        let (relay_sock, _) = bind_socket().await;
        let (a_sock, a_addr) = bind_socket().await;
        let (b_sock, b_addr) = bind_socket().await;
        let self_id = id_hex(0x01);
        let a_id = id_hex(0x11);
        let b_id = id_hex(0x22);
        let mut sessions = HashMap::new();
        sessions.insert(a_id.clone(), a_addr);
        sessions.insert(b_id.clone(), b_addr);
        let target_bytes = id_bytes(0x22);
        let frame = vec![1u8, 2, 3, 4, 5];
        let request = build_chat_relay_request(&target_bytes, &frame).unwrap();
        let forward = build_chat_relay_forward(&id_bytes(0x11), &frame).unwrap();

        let state = ChatRelayState::new_with_limits(
            relay_sock.clone(),
            limits(2, 1_000, 100, 10_000),
            limits(100, 1_000, 100, 10_000),
        );
        for _ in 0..2 {
            state
                .handle_request(&sessions, &self_id, a_addr, &request)
                .await
                .unwrap();
            let (pkt, _) = recv_packet(&b_sock).await;
            assert_eq!(pkt, forward);
        }
        state
            .handle_request(&sessions, &self_id, a_addr, &request)
            .await
            .unwrap();
        let (decline, _) = recv_packet(&a_sock).await;
        assert_eq!(decline, build_chat_relay_decline(&target_bytes).unwrap());
        assert_no_packet(&b_sock);

        // Per-peer byte limit: exactly 10 bytes accepted, 11th rejected.
        let (relay_sock, _) = bind_socket().await;
        let state = ChatRelayState::new_with_limits(
            relay_sock.clone(),
            limits(100, 10, 100, 1_000),
            limits(100, 1_000, 100, 10_000),
        );
        for _ in 0..2 {
            state
                .handle_request(&sessions, &self_id, a_addr, &request)
                .await
                .unwrap();
            let (pkt, _) = recv_packet(&b_sock).await;
            assert_eq!(pkt, forward);
        }
        let one_byte_frame = vec![9u8];
        let one_byte_req = build_chat_relay_request(&target_bytes, &one_byte_frame).unwrap();
        state
            .handle_request(&sessions, &self_id, a_addr, &one_byte_req)
            .await
            .unwrap();
        let (decline, _) = recv_packet(&a_sock).await;
        assert_eq!(decline, build_chat_relay_decline(&target_bytes).unwrap());
        assert_no_packet(&b_sock);

        // Global frame limit across sources.
        let (relay_sock, _) = bind_socket().await;
        let (c_sock, c_addr) = bind_socket().await;
        let c_id = id_hex(0x33);
        sessions.insert(c_id, c_addr);
        let state = ChatRelayState::new_with_limits(
            relay_sock.clone(),
            limits(100, 1_000, 2, 1_000),
            limits(100, 1_000, 100, 10_000),
        );
        state
            .handle_request(&sessions, &self_id, a_addr, &request)
            .await
            .unwrap();
        let _ = recv_packet(&b_sock).await;
        state
            .handle_request(&sessions, &self_id, c_addr, &request)
            .await
            .unwrap();
        let _ = recv_packet(&b_sock).await;
        state
            .handle_request(&sessions, &self_id, c_addr, &request)
            .await
            .unwrap();
        let (decline, _) = recv_packet(&c_sock).await;
        assert_eq!(decline, build_chat_relay_decline(&target_bytes).unwrap());
        assert_no_packet(&b_sock);

        // Global byte limit across sources.
        let (relay_sock, _) = bind_socket().await;
        let state = ChatRelayState::new_with_limits(
            relay_sock.clone(),
            limits(100, 1_000, 100, 10),
            limits(100, 1_000, 100, 10_000),
        );
        state
            .handle_request(&sessions, &self_id, a_addr, &request)
            .await
            .unwrap();
        let _ = recv_packet(&b_sock).await;
        state
            .handle_request(&sessions, &self_id, c_addr, &request)
            .await
            .unwrap();
        let _ = recv_packet(&b_sock).await;
        state
            .handle_request(&sessions, &self_id, c_addr, &one_byte_req)
            .await
            .unwrap();
        let (decline, _) = recv_packet(&c_sock).await;
        assert_eq!(decline, build_chat_relay_decline(&target_bytes).unwrap());
        assert_no_packet(&b_sock);

        // ── Target-side forward acceptance quotas ────────────────────────────
        let (target_sock, _) = bind_socket().await;
        let (relay1_sock, relay1_addr) = bind_socket().await;
        let (relay2_sock, relay2_addr) = bind_socket().await;
        let relay1_id = id_hex(0x41);
        let relay2_id = id_hex(0x42);
        let mut ingress_sessions = HashMap::new();
        ingress_sessions.insert(relay1_id.clone(), relay1_addr);
        ingress_sessions.insert(relay2_id.clone(), relay2_addr);
        let source_id = id_hex(0x55);
        let source_bytes = id_bytes(0x55);
        let opaque = vec![0u8, 1, 2, 3, 0xff];
        let fwd_pkt = build_chat_relay_forward(&source_bytes, &opaque).unwrap();

        // Per-relay frame limit: 2 accepted, 3rd silently dropped.
        let state = ChatRelayState::new_with_limits(
            target_sock.clone(),
            limits(100, 1_000, 100, 10_000),
            limits(2, 1_000, 100, 10_000),
        );
        let (event_tx, mut event_rx) = mpsc::channel(8);
        for expected_accept in 0..3 {
            state
                .handle_forward(
                    &ingress_sessions,
                    &self_id,
                    relay1_addr,
                    &fwd_pkt,
                    &event_tx,
                )
                .await
                .unwrap();
            match event_rx.try_recv() {
                Ok(OverlayEvent::RelayedChat {
                    from_node_id,
                    payload,
                }) => {
                    assert!(expected_accept < 2, "only the first two are accepted");
                    assert_eq!(from_node_id, source_id);
                    assert_eq!(payload, opaque, "payload must be opaque and unchanged");
                }
                Ok(other) => panic!("unexpected event: {other:?}"),
                Err(mpsc::error::TryRecvError::Empty) => {
                    assert!(expected_accept >= 2, "expected drop after quota");
                }
                Err(e) => panic!("unexpected channel error: {e:?}"),
            }
        }
        assert_eq!(
            state.lookup_route(&source_id, Instant::now()),
            Some(relay1_id.clone()),
            "accepted forward records route"
        );
        assert_no_packet(&relay1_sock);

        // Per-relay byte limit: exactly 10 bytes accepted, next silently dropped.
        let state = ChatRelayState::new_with_limits(
            target_sock.clone(),
            limits(100, 1_000, 100, 10_000),
            limits(100, 10, 100, 10_000),
        );
        let (event_tx, mut event_rx) = mpsc::channel(8);
        for _ in 0..2 {
            state
                .handle_forward(
                    &ingress_sessions,
                    &self_id,
                    relay1_addr,
                    &fwd_pkt,
                    &event_tx,
                )
                .await
                .unwrap();
            assert!(matches!(
                event_rx.try_recv(),
                Ok(OverlayEvent::RelayedChat { .. })
            ));
        }
        state
            .handle_forward(
                &ingress_sessions,
                &self_id,
                relay1_addr,
                &fwd_pkt,
                &event_tx,
            )
            .await
            .unwrap();
        assert!(matches!(
            event_rx.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));
        let new_source = id_hex(0x56);
        let new_source_fwd = build_chat_relay_forward(&id_bytes(0x56), &[9u8]).unwrap();
        state
            .handle_forward(
                &ingress_sessions,
                &self_id,
                relay1_addr,
                &new_source_fwd,
                &event_tx,
            )
            .await
            .unwrap();
        assert!(matches!(
            event_rx.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));
        assert!(
            state.lookup_route(&new_source, Instant::now()).is_none(),
            "dropped forward must not update route cache"
        );

        // Global target ingress frame limit: two different relays accepted.
        let state = ChatRelayState::new_with_limits(
            target_sock.clone(),
            limits(100, 1_000, 100, 10_000),
            limits(100, 1_000, 2, 10_000),
        );
        let (event_tx, mut event_rx) = mpsc::channel(8);
        state
            .handle_forward(
                &ingress_sessions,
                &self_id,
                relay1_addr,
                &fwd_pkt,
                &event_tx,
            )
            .await
            .unwrap();
        assert!(matches!(
            event_rx.try_recv(),
            Ok(OverlayEvent::RelayedChat { .. })
        ));
        state
            .handle_forward(
                &ingress_sessions,
                &self_id,
                relay2_addr,
                &fwd_pkt,
                &event_tx,
            )
            .await
            .unwrap();
        assert!(matches!(
            event_rx.try_recv(),
            Ok(OverlayEvent::RelayedChat { .. })
        ));
        state
            .handle_forward(
                &ingress_sessions,
                &self_id,
                relay2_addr,
                &fwd_pkt,
                &event_tx,
            )
            .await
            .unwrap();
        assert!(matches!(
            event_rx.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));

        // Global target ingress byte limit: two 5-byte frames = 10 bytes.
        let state = ChatRelayState::new_with_limits(
            target_sock.clone(),
            limits(100, 1_000, 100, 10_000),
            limits(100, 1_000, 100, 10),
        );
        let (event_tx, mut event_rx) = mpsc::channel(8);
        state
            .handle_forward(
                &ingress_sessions,
                &self_id,
                relay1_addr,
                &fwd_pkt,
                &event_tx,
            )
            .await
            .unwrap();
        assert!(matches!(
            event_rx.try_recv(),
            Ok(OverlayEvent::RelayedChat { .. })
        ));
        state
            .handle_forward(
                &ingress_sessions,
                &self_id,
                relay2_addr,
                &fwd_pkt,
                &event_tx,
            )
            .await
            .unwrap();
        assert!(matches!(
            event_rx.try_recv(),
            Ok(OverlayEvent::RelayedChat { .. })
        ));
        state
            .handle_forward(
                &ingress_sessions,
                &self_id,
                relay2_addr,
                &fwd_pkt,
                &event_tx,
            )
            .await
            .unwrap();
        assert!(matches!(
            event_rx.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));

        // Non-active relay source dropped before event.
        let (unknown_sock, unknown_addr) = bind_socket().await;
        let state = ChatRelayState::new(target_sock.clone());
        let (event_tx, mut event_rx) = mpsc::channel(8);
        state
            .handle_forward(
                &ingress_sessions,
                &self_id,
                unknown_addr,
                &fwd_pkt,
                &event_tx,
            )
            .await
            .unwrap();
        assert!(matches!(
            event_rx.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));
        assert_no_packet(&unknown_sock);

        // Oversize/empty/self/zero forwards from an active relay are rejected.
        let empty_fwd = {
            let mut p = vec![TAG_CHAT_RELAY_FORWARD];
            p.extend_from_slice(&source_bytes);
            p
        };
        let oversize_frame = vec![0u8; MAX_CHAT_RELAY_FRAME + 1];
        let mut oversize_fwd = vec![TAG_CHAT_RELAY_FORWARD];
        oversize_fwd.extend_from_slice(&source_bytes);
        oversize_fwd.extend_from_slice(&oversize_frame);
        let self_source_fwd = {
            let mut p = vec![TAG_CHAT_RELAY_FORWARD];
            p.extend_from_slice(&id_bytes(0x01));
            p.extend_from_slice(&opaque);
            p
        };
        let zero_source_fwd = {
            let mut p = vec![TAG_CHAT_RELAY_FORWARD];
            p.extend_from_slice(&[0u8; 32]);
            p.extend_from_slice(&opaque);
            p
        };
        for bad in [
            &empty_fwd,
            &oversize_fwd,
            &self_source_fwd,
            &zero_source_fwd,
        ] {
            let _ = state
                .handle_forward(&ingress_sessions, &self_id, relay1_addr, bad, &event_tx)
                .await;
            assert!(matches!(
                event_rx.try_recv(),
                Err(mpsc::error::TryRecvError::Empty)
            ));
        }
        assert_no_packet(&relay1_sock);
        assert_no_packet(&relay2_sock);

        // Full event channel: active relay forward is dropped and does not
        // update the route cache.
        let state = ChatRelayState::new(target_sock.clone());
        let (event_tx, mut event_rx) = mpsc::channel(1);
        event_tx
            .try_send(OverlayEvent::PeerDisconnected(
                "occupant".into(),
                crate::ConnectionId::fresh(),
            ))
            .unwrap();
        let dropped_source = id_hex(0x57);
        let dropped_fwd = build_chat_relay_forward(&id_bytes(0x57), &opaque).unwrap();
        state
            .handle_forward(
                &ingress_sessions,
                &self_id,
                relay1_addr,
                &dropped_fwd,
                &event_tx,
            )
            .await
            .unwrap();
        assert!(
            state
                .lookup_route(&dropped_source, Instant::now())
                .is_none(),
            "full channel must not learn a route"
        );
        assert!(matches!(
            event_rx.try_recv(),
            Ok(OverlayEvent::PeerDisconnected(..))
        ));
        assert!(matches!(
            event_rx.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));

        // Accepted active-relay forward updates route and has opaque payload.
        let accepted_source = id_hex(0x58);
        let accepted_bytes = id_bytes(0x58);
        let accepted_frame = vec![0xde, 0xad, 0xbe, 0xef];
        let accepted_fwd = build_chat_relay_forward(&accepted_bytes, &accepted_frame).unwrap();
        state
            .handle_forward(
                &ingress_sessions,
                &self_id,
                relay2_addr,
                &accepted_fwd,
                &event_tx,
            )
            .await
            .unwrap();
        match event_rx.try_recv() {
            Ok(OverlayEvent::RelayedChat {
                from_node_id,
                payload,
            }) => {
                assert_eq!(from_node_id, accepted_source);
                assert_eq!(payload, accepted_frame);
            }
            other => panic!("unexpected event: {other:?}"),
        }
        assert_eq!(
            state.lookup_route(&accepted_source, Instant::now()),
            Some(relay2_id)
        );
    }

    #[tokio::test]
    async fn chat_relay_absent_and_self_requests_consume_quota_while_malformed_are_silent() {
        let (relay_sock, _) = bind_socket().await;
        let (a_sock, a_addr) = bind_socket().await;
        let (b_sock, b_addr) = bind_socket().await;
        let self_id = id_hex(0x01);
        let a_id = id_hex(0x11);
        let b_id = id_hex(0x22);
        let mut sessions = HashMap::new();
        sessions.insert(a_id.clone(), a_addr);
        sessions.insert(b_id.clone(), b_addr);
        let target_bytes = id_bytes(0x22);
        let frame = vec![1u8, 2, 3, 4, 5];

        // Malformed zero-target and empty-frame requests are silent and do not
        // consume quota.
        let state = ChatRelayState::new_with_limits(
            relay_sock.clone(),
            limits(2, 1_000, 100, 10_000),
            limits(100, 1_000, 100, 10_000),
        );
        let mut zero_target = build_chat_relay_request(&target_bytes, &frame).unwrap();
        zero_target[1..33].fill(0);
        assert!(state
            .handle_request(&sessions, &self_id, a_addr, &zero_target)
            .await
            .is_err());
        let empty_frame = {
            let mut packet = vec![TAG_CHAT_RELAY_REQUEST];
            packet.extend_from_slice(&target_bytes);
            packet
        };
        assert!(state
            .handle_request(&sessions, &self_id, a_addr, &empty_frame)
            .await
            .is_err());
        assert_no_packet(&a_sock);
        assert_no_packet(&b_sock);

        // Two absent-target valid requests consume the two-frame per-source
        // budget; each is declined once and bounded, with no forward.
        let absent_bytes = id_bytes(0x44);
        let absent_request = build_chat_relay_request(&absent_bytes, &frame).unwrap();
        for _ in 0..2 {
            state
                .handle_request(&sessions, &self_id, a_addr, &absent_request)
                .await
                .unwrap();
            let (decline, from) = recv_packet(&a_sock).await;
            assert_eq!(decline, build_chat_relay_decline(&absent_bytes).unwrap());
            assert_eq!(from, relay_sock.local_addr().unwrap());
        }
        let valid_request = build_chat_relay_request(&target_bytes, &frame).unwrap();
        state
            .handle_request(&sessions, &self_id, a_addr, &valid_request)
            .await
            .unwrap();
        let (decline, _) = recv_packet(&a_sock).await;
        assert_eq!(decline, build_chat_relay_decline(&target_bytes).unwrap());
        assert_no_packet(&b_sock);

        // A self-target request also consumes quota before its decline, so a
        // following valid request is declined by quota with no forward.
        let (self_relay_sock, _) = bind_socket().await;
        let self_state = ChatRelayState::new_with_limits(
            self_relay_sock.clone(),
            limits(1, 1_000, 100, 10_000),
            limits(100, 1_000, 100, 10_000),
        );
        let self_request = build_chat_relay_request(&id_bytes(0x01), &frame).unwrap();
        self_state
            .handle_request(&sessions, &self_id, a_addr, &self_request)
            .await
            .unwrap();
        let (decline, _) = recv_packet(&a_sock).await;
        assert_eq!(decline, build_chat_relay_decline(&id_bytes(0x01)).unwrap());
        self_state
            .handle_request(&sessions, &self_id, a_addr, &valid_request)
            .await
            .unwrap();
        let (decline, _) = recv_packet(&a_sock).await;
        assert_eq!(decline, build_chat_relay_decline(&target_bytes).unwrap());
        assert_no_packet(&b_sock);

        // A zero-target DECLINE from an active relay is malformed and ignored.
        let state = ChatRelayState::new(self_relay_sock);
        let route_target = id_hex(0x70);
        state.record_route(route_target.clone(), a_id.clone(), Instant::now());
        let mut zero_decline = vec![TAG_CHAT_RELAY_DECLINE];
        zero_decline.extend_from_slice(&[0u8; 32]);
        assert!(state
            .handle_decline(&sessions, a_addr, &zero_decline)
            .await
            .is_err());
        assert_eq!(
            state.lookup_route(&route_target, Instant::now()),
            Some(a_id)
        );
        assert_no_packet(&a_sock);
        assert_no_packet(&b_sock);
    }

    #[tokio::test]
    async fn chat_relay_default_on_legacy_untouched() {
        // New tags are distinct from legacy tags.
        assert_eq!(TAG_RELAY_REQUEST, 0x10);
        assert_eq!(TAG_RELAY_FORWARD, 0x11);
        assert_eq!(TAG_RELAY_DECLINE, 0x12);
        assert_eq!(TAG_CHAT_RELAY_REQUEST, 0x13);
        assert_eq!(TAG_CHAT_RELAY_FORWARD, 0x14);
        assert_eq!(TAG_CHAT_RELAY_DECLINE, 0x15);

        // ChatRelayState has no local chat-enabled input and forwards opaque
        // frames unconditionally when both peers have active sessions.
        let (relay_sock, _) = bind_socket().await;
        let (a_sock, a_addr) = bind_socket().await;
        let (b_sock, b_addr) = bind_socket().await;
        let mut sessions = HashMap::new();
        sessions.insert(id_hex(0x11), a_addr);
        sessions.insert(id_hex(0x22), b_addr);
        let state = ChatRelayState::new(relay_sock);
        let frame = b"raw-chat-frame".to_vec();
        let req = build_chat_relay_request(&id_bytes(0x22), &frame).unwrap();
        state
            .handle_request(&sessions, &id_hex(0x01), a_addr, &req)
            .await
            .unwrap();
        let (pkt, _) = recv_packet(&b_sock).await;
        assert_eq!(
            pkt,
            build_chat_relay_forward(&id_bytes(0x11), &frame).unwrap()
        );
        assert_no_packet(&a_sock);

        // Invalid send inputs return an error and emit no datagrams.
        let (sender_sock, _) = bind_socket().await;
        let state = ChatRelayState::new(sender_sock);
        let (victim_sock, victim_addr) = bind_socket().await;
        let mut victim_sessions = HashMap::new();
        victim_sessions.insert(id_hex(0x22), victim_addr);
        let self_id = id_hex(0x01);
        for bad_target in [
            "".to_string(),
            id_hex(0xab).to_uppercase(),
            id_hex(0x22)[..62].to_string(),
            "zz".repeat(32),
            "0".repeat(64),
            self_id.clone(),
            "not-a-node-id".to_string(),
        ] {
            assert!(
                state
                    .send(&victim_sessions, &self_id, &bad_target, b"frame")
                    .await
                    .is_err(),
                "target {bad_target} must be rejected"
            );
        }
        for bad_frame in [vec![], vec![0u8; MAX_CHAT_RELAY_FRAME + 1]] {
            assert!(state
                .send(&victim_sessions, &self_id, &id_hex(0x22), &bad_frame)
                .await
                .is_err());
        }
        assert_no_packet(&victim_sock);
    }
}
