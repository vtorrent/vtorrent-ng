/// Top-level Overlay — the public API for the NAT traversal layer.
///
/// Usage:
/// ```rust,no_run
/// use vtorrent_overlay::{Overlay, OverlayConfig};
///
/// #[tokio::main]
/// async fn main() {
///     let config = OverlayConfig::default();
///     let (overlay, mut events) = Overlay::start(config).await.unwrap();
///
///     // The overlay publishes our endpoint to the DHT and begins
///     // accepting hole-punch requests. Events are delivered via the channel.
///     while let Some(event) = events.recv().await {
///         match event {
///             vtorrent_overlay::OverlayEvent::PeerConnected(ep, _) => {
///                 println!("Connected to {}", ep);
///             }
///             _ => {}
///         }
///     }
/// }
/// ```
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tokio::net::UdpSocket;
use tokio::sync::{mpsc, watch};
use tokio::time::interval;

use crate::crypto::NodeKeypair;
use crate::endpoint::Endpoint;
use crate::error::{OverlayError, Result};
use crate::holepunch::{ConnectionId, Dial, HolePuncher, MAX_EARLY_PACKETS};
use crate::relay::{ChatRelayOutcome, ChatRelayState, RelayEngine};
use crate::rendezvous::{EndpointRegistry, EndpointSource};
use crate::stun;

/// Configuration for the overlay.
#[derive(Debug, Clone)]
pub struct OverlayConfig {
    /// UDP port to listen on for overlay traffic. 0 = OS-assigned.
    pub listen_port: u16,
    /// Advertised external address. When set, STUN is skipped; this is the
    /// address peers should use (LAN/container/operator-pinned).
    pub advertised_addr: Option<SocketAddr>,
    /// Path to persist the node keypair (so the node ID is stable across restarts).
    pub key_file: Option<PathBuf>,
    /// Maximum number of relay sessions to accept (limits bandwidth used for others).
    pub max_relay_sessions: usize,
    /// How often to re-announce our endpoint to the DHT (seconds).
    pub announce_interval: u64,
    /// How often to evict stale endpoints from the registry (seconds).
    pub evict_interval: u64,
    /// Maximum age of an endpoint entry before it is evicted (seconds).
    pub max_endpoint_age: u64,
}

impl Default for OverlayConfig {
    fn default() -> Self {
        Self {
            listen_port: 22526,
            advertised_addr: None,
            key_file: None,
            max_relay_sessions: 20,
            announce_interval: 600, // 10 minutes
            evict_interval: 300,    // 5 minutes
            max_endpoint_age: 3600, // 1 hour
        }
    }
}

/// Events emitted by the overlay to the application layer.
#[derive(Debug, Clone)]
pub enum OverlayEvent {
    /// A new peer successfully hole-punched and is now reachable.
    PeerConnected(Endpoint, ConnectionId),
    /// A peer's session was lost (timeout or explicit disconnect).
    PeerDisconnected(String, ConnectionId),
    /// Our external address was discovered via STUN.
    ExternalAddrDiscovered(SocketAddr),
    /// An authenticated and decrypted application packet was received from a peer.
    DataReceived {
        from_node_id: String,
        connection: ConnectionId,
        payload: Vec<u8>,
    },
    /// An opaque chat frame forwarded by a connected relay peer.
    RelayedChat {
        from_node_id: String,
        payload: Vec<u8>,
    },
}

/// The overlay network manager.
#[derive(Clone)]
pub struct Overlay {
    pub keypair: NodeKeypair,
    pub external_addr: Option<SocketAddr>,
    pub local_addr: SocketAddr,
    pub registry: EndpointRegistry,
    max_endpoint_age: u64,
    shutdown_tx: watch::Sender<bool>,
    tasks: Arc<std::sync::Mutex<Vec<tokio::task::JoinHandle<()>>>>,
    puncher: Arc<HolePuncher>,
    chat_relay: Arc<ChatRelayState>,
    event_tx: mpsc::Sender<OverlayEvent>,
}

impl Overlay {
    /// Start the overlay network.
    ///
    /// Returns the `Overlay` handle and a channel receiver for events.
    pub async fn start(config: OverlayConfig) -> Result<(Self, mpsc::Receiver<OverlayEvent>)> {
        // Load or generate keypair
        let keypair = load_or_generate_keypair(&config.key_file)?;
        tracing::info!("Overlay node ID: {}", keypair.node_id());

        // Bind the overlay UDP socket
        let bind_addr = format!("0.0.0.0:{}", config.listen_port);
        let socket = Arc::new(
            UdpSocket::bind(&bind_addr)
                .await
                .map_err(OverlayError::Io)?,
        );
        Self::start_bound(config, keypair, socket).await
    }

    /// Start a test peer on the supplied socket and advertise its bound address.
    #[cfg(any(test, feature = "test-util"))]
    pub async fn start_loopback_for_test(
        socket: UdpSocket,
        key_file: PathBuf,
    ) -> Result<(Self, mpsc::Receiver<OverlayEvent>)> {
        let addr = socket.local_addr()?;
        if !addr.ip().is_loopback() || addr.port() == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("expected a bound loopback socket, got {addr}"),
            )
            .into());
        }
        let config = OverlayConfig {
            listen_port: addr.port(),
            advertised_addr: Some(addr),
            key_file: Some(key_file),
            ..OverlayConfig::default()
        };
        let keypair = load_or_generate_keypair(&config.key_file)?;
        Self::start_bound(config, keypair, Arc::new(socket)).await
    }

    #[cfg(all(feature = "test-util", target_os = "linux"))]
    pub async fn start_namespace_for_test(
        socket: UdpSocket,
        key_file: PathBuf,
    ) -> Result<(Self, mpsc::Receiver<OverlayEvent>)> {
        let addr = socket.local_addr()?;
        let devices = std::fs::read_to_string("/proc/net/dev")?;
        let routes = std::fs::read_to_string("/proc/net/route")?;
        if !devices
            .lines()
            .skip(2)
            .map(|line| line.split(':').next().unwrap_or_default().trim())
            .eq(["lo"])
            || routes
                .lines()
                .skip(1)
                .any(|line| line.split_whitespace().nth(7) == Some("00000000"))
            || addr.port() == 0
            || !matches!(addr.ip(),std::net::IpAddr::V4(ip) if ip.octets()==[9,9,9,9])
        {
            return Err(std::io::Error::other("expected namespace fixture socket").into());
        }
        let config = OverlayConfig {
            advertised_addr: Some(addr),
            listen_port: addr.port(),
            key_file: Some(key_file),
            ..Default::default()
        };
        let keypair = load_or_generate_keypair(&config.key_file)?;
        Self::start_bound(config, keypair, Arc::new(socket)).await
    }

    #[cfg(feature = "test-util")]
    pub fn observed_for_test(&self, node_id: &str, connection: ConnectionId) -> Option<SocketAddr> {
        if *self.shutdown_tx.borrow() {
            return None;
        }
        self.puncher.observed(node_id, connection)
    }

    async fn start_bound(
        config: OverlayConfig,
        keypair: NodeKeypair,
        socket: Arc<UdpSocket>,
    ) -> Result<(Self, mpsc::Receiver<OverlayEvent>)> {
        let local_addr = socket.local_addr().map_err(OverlayError::Io)?;
        tracing::info!("Overlay listening on UDP {}", local_addr);

        // Discover external address via STUN, using the overlay's own socket so
        // the reflected address is the NAT mapping for the socket that actually
        // carries overlay traffic.
        let external_addr = if let Some(addr) = config.advertised_addr {
            tracing::info!("Overlay advertised address: {}", addr);
            Some(addr)
        } else {
            match stun::discover_external_addr(&socket).await {
                Ok(addr) => {
                    tracing::info!("Overlay external address: {}", addr);
                    Some(addr)
                }
                Err(e) => {
                    tracing::warn!(
                        "STUN discovery failed: {} — operating without external address",
                        e
                    );
                    None
                }
            }
        };

        let (event_tx, event_rx) = mpsc::channel(256);
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let tasks = Arc::new(std::sync::Mutex::new(Vec::new()));

        // Build our own endpoint and register it
        let registry = EndpointRegistry::new();
        if let Some(ext) = external_addr {
            let our_endpoint = Endpoint::new(keypair.node_id(), ext).with_lan(local_addr);
            registry.upsert(our_endpoint, EndpointSource::Manual).await;
        }

        let puncher = Arc::new(HolePuncher::new(socket.clone(), keypair.clone()));
        let relay = Arc::new(RelayEngine::new(socket.clone(), config.max_relay_sessions));
        let chat_relay = Arc::new(ChatRelayState::new(socket.clone()));

        // Spawn the receive loop
        {
            let puncher = puncher.clone();
            let relay = relay.clone();
            let chat_relay = chat_relay.clone();
            let registry = registry.clone();
            let event_tx = event_tx.clone();
            let keypair_pub = *keypair.public.as_bytes();
            let shutdown = shutdown_rx.clone();
            tokio::spawn(async move {
                receive_loop(
                    puncher,
                    relay,
                    chat_relay,
                    registry,
                    event_tx,
                    keypair_pub,
                    shutdown,
                )
                .await;
            });
        }

        // Evict idle or capacity-evicted overlay sessions and tell the node.
        {
            let puncher = puncher.clone();
            let event_tx = event_tx.clone();
            let mut shutdown = shutdown_rx.clone();
            let handle = tokio::spawn(async move {
                loop {
                    tokio::select! {
                        _ = shutdown.changed() => {
                            if *shutdown.borrow() {
                                break;
                            }
                        }
                        _ = tokio::time::sleep(Duration::from_secs(30)) => (),
                        _ = puncher.retired.notified() => (),
                    }
                    for (node_id, id) in puncher.drain_retired() {
                        let _ = event_tx
                            .send(OverlayEvent::PeerDisconnected(node_id, id))
                            .await;
                    }
                }
            });
            tasks.lock().unwrap().push(handle);
        }

        // Spawn the maintenance loop
        {
            let registry = registry.clone();
            let evict_interval = config.evict_interval;
            let max_age = config.max_endpoint_age;
            let relay = relay.clone();
            let chat_relay = chat_relay.clone();
            let shutdown = shutdown_rx.clone();
            let handle = tokio::spawn(async move {
                maintenance_loop(
                    registry,
                    relay,
                    chat_relay,
                    evict_interval,
                    max_age,
                    shutdown,
                )
                .await;
            });
            tasks.lock().unwrap().push(handle);
        }

        // Emit external addr event
        if let Some(addr) = external_addr {
            let _ = event_tx
                .send(OverlayEvent::ExternalAddrDiscovered(addr))
                .await;
        }

        let overlay = Self {
            keypair,
            external_addr,
            local_addr,
            registry,
            max_endpoint_age: config.max_endpoint_age,
            shutdown_tx,
            tasks,
            puncher,
            chat_relay,
            event_tx,
        };

        Ok((overlay, event_rx))
    }

    /// Attempt to connect to a remote node by its endpoint.
    pub async fn connect(&self, endpoint: &Endpoint) -> Result<()> {
        self.connect_with_source(endpoint, EndpointSource::Manual)
            .await
    }

    /// Connect to a known endpoint and record its real provenance only after
    /// the authenticated punch succeeds.
    pub async fn connect_with_source(
        &self,
        endpoint: &Endpoint,
        source: EndpointSource,
    ) -> Result<()> {
        let dial = self.puncher.dial(endpoint).await?;
        self.publish_connection(endpoint, source, dial).await
    }

    /// Attempt to connect to an address whose node ID is unknown (DHT
    /// candidate). The ACK's static key is learned and verified.
    pub async fn connect_candidate(&self, addr: std::net::SocketAddr) -> Result<Endpoint> {
        self.connect_candidate_with_source(addr, EndpointSource::Dht)
            .await
    }

    pub async fn connect_candidate_with_source(
        &self,
        addr: std::net::SocketAddr,
        source: EndpointSource,
    ) -> Result<Endpoint> {
        let (endpoint, dial) = self.puncher.dial_candidate(addr).await?;
        self.publish_connection(&endpoint, source, dial).await?;
        Ok(endpoint)
    }

    async fn publish_connection(
        &self,
        endpoint: &Endpoint,
        source: EndpointSource,
        dial: Dial<'_>,
    ) -> Result<()> {
        let mut permits = self
            .event_tx
            .reserve_many(1 + MAX_EARLY_PACKETS)
            .await
            .map_err(|_| OverlayError::HolePunch("overlay event channel closed".into()))?;
        dial.activate(|connection, early| {
            permits
                .next()
                .unwrap()
                .send(OverlayEvent::PeerConnected(endpoint.clone(), connection));
            for (permit, payload) in permits.zip(early) {
                permit.send(OverlayEvent::DataReceived {
                    from_node_id: endpoint.node_id.clone(),
                    connection,
                    payload,
                });
            }
        })
        .await?;
        self.registry.upsert(endpoint.clone(), source).await;
        Ok(())
    }

    pub fn current_connection(&self, node_id: &str) -> Option<ConnectionId> {
        self.puncher.current(node_id)
    }

    pub async fn send_on(&self, node_id: &str, id: ConnectionId, payload: &[u8]) -> Result<()> {
        self.puncher.send_on(node_id, Some(id), payload).await
    }

    pub async fn disconnect_if_current(&self, node_id: &str, id: ConnectionId) -> bool {
        self.puncher.disconnect_if_current(node_id, id)
    }

    /// Whether an authenticated session already exists for this node ID.
    pub async fn is_connected(&self, node_id: &str) -> bool {
        self.puncher.is_connected(node_id).await
    }

    /// Whether an authenticated session already exists to this address.
    pub async fn is_connected_addr(&self, addr: std::net::SocketAddr) -> bool {
        self.puncher.is_connected_addr(addr).await
    }

    /// Fresh known endpoints for PEX sharing.
    pub async fn known_endpoints(&self) -> Vec<Endpoint> {
        self.registry.fresh(self.max_endpoint_age).await
    }

    /// Stop the overlay's background tasks and release its UDP socket.
    pub fn shutdown(&self) {
        let _ = self.shutdown_tx.send(true);
        if let Ok(mut tasks) = self.tasks.lock() {
            for handle in tasks.drain(..) {
                handle.abort();
            }
        }
    }

    #[cfg(feature = "test-util")]
    pub async fn shutdown_and_join_for_test(&self) {
        self.shutdown_tx.send_replace(true);
        let tasks = std::mem::take(&mut *self.tasks.lock().unwrap());
        for task in tasks {
            task.abort();
            let _ = task.await;
        }
        self.shutdown_tx.closed().await;
    }

    /// Send data to a connected peer.
    pub async fn send(&self, node_id: &str, payload: &[u8]) -> Result<()> {
        self.puncher.send_data(node_id, payload).await
    }

    /// Send an opaque chat frame through connected relay candidates.
    pub async fn send_chat_relay(
        &self,
        target_node_id: &str,
        chat_frame: &[u8],
    ) -> Result<ChatRelayOutcome> {
        let sessions = self.puncher.session_snapshot().await;
        self.chat_relay
            .send(
                &sessions,
                &self.keypair.node_id(),
                target_node_id,
                chat_frame,
            )
            .await
    }

    /// Learned chat relay route for a target node ID, if any.
    #[doc(hidden)]
    pub fn learned_chat_relay(&self, target_node_id: &str) -> Option<String> {
        self.chat_relay
            .lookup_route(target_node_id, std::time::Instant::now())
    }

    /// Ordered chat relay candidates `send_chat_relay` would use for a target
    /// right now, without sending or advancing the round-robin counter.
    #[doc(hidden)]
    pub async fn chat_relay_candidates(&self, target_node_id: &str) -> Vec<String> {
        let sessions = self.puncher.session_snapshot().await;
        self.chat_relay
            .preview_candidates(&sessions, &self.keypair.node_id(), target_node_id)
            .unwrap_or_default()
    }

    /// Returns the number of active peer sessions.
    pub async fn peer_count(&self) -> usize {
        self.puncher.session_count().await
    }

    /// Returns our overlay endpoint (for publishing to DHT/PEX).
    pub fn our_endpoint(&self) -> Option<Endpoint> {
        self.external_addr.map(|addr| {
            let mut endpoint = Endpoint::new(self.keypair.node_id(), addr);
            if !self.local_addr.ip().is_unspecified() && !self.local_addr.ip().is_loopback() {
                endpoint = endpoint.with_lan(self.local_addr);
            }
            endpoint
        })
    }
}

/// The main UDP receive loop.
///
/// This is the ONLY place that reads the socket: every datagram is fanned out
/// to the puncher's ingest channel so concurrent punch attempts observe their
/// replies without racing this loop (tokio delivers each datagram to exactly
/// one recv()).
/// Per-source-IP token-bucket rate limiter for unauthenticated handshake
/// packets.
///
/// Entries are pruned by TTL on a timer and evicted oldest-first when the map
/// hits its cap. Eviction uses an insertion-order queue so it is O(1) amortized
/// per packet; a full-map `min_by_key` scan was O(100k) per packet (T10).
struct PunchRateLimiter {
    tokens: HashMap<std::net::IpAddr, (f64, std::time::Instant)>,
    order: std::collections::VecDeque<std::net::IpAddr>,
    last_prune: std::time::Instant,
}

impl PunchRateLimiter {
    const BURST: u32 = 20;
    const RATE: u32 = 10; // tokens per second
    const PRUNE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(300);
    const ENTRY_TTL: std::time::Duration = std::time::Duration::from_secs(600);
    const MAX_ENTRIES: usize = 100_000;

    fn new() -> Self {
        Self {
            tokens: HashMap::new(),
            order: std::collections::VecDeque::new(),
            last_prune: std::time::Instant::now(),
        }
    }

    fn prune_if_due(&mut self, now: std::time::Instant) {
        if now.duration_since(self.last_prune) < Self::PRUNE_INTERVAL {
            return;
        }
        self.tokens
            .retain(|_, (_, seen)| now.duration_since(*seen) < Self::ENTRY_TTL);
        self.order.retain(|ip| self.tokens.contains_key(ip));
        self.last_prune = now;
    }

    /// Consume one token for `ip`. Returns false when the bucket is empty.
    fn allow(&mut self, ip: std::net::IpAddr, now: std::time::Instant) -> bool {
        self.prune_if_due(now);
        if !self.tokens.contains_key(&ip) {
            // New source: evict oldest entries until there is room.
            while self.tokens.len() >= Self::MAX_ENTRIES {
                match self.order.pop_front() {
                    Some(oldest) => {
                        self.tokens.remove(&oldest);
                    }
                    None => break,
                }
            }
            self.order.push_back(ip);
        }
        let entry = self.tokens.entry(ip).or_insert((Self::BURST as f64, now));
        let elapsed = now.duration_since(entry.1).as_secs_f64();
        entry.0 = (entry.0 + elapsed * Self::RATE as f64).min(Self::BURST as f64);
        entry.1 = now;
        if entry.0 < 1.0 {
            return false;
        }
        entry.0 -= 1.0;
        true
    }
}

async fn receive_loop(
    puncher: Arc<HolePuncher>,
    relay: Arc<RelayEngine>,
    chat_relay: Arc<ChatRelayState>,
    registry: EndpointRegistry,
    event_tx: mpsc::Sender<OverlayEvent>,
    our_pubkey: [u8; 32],
    mut shutdown: watch::Receiver<bool>,
) {
    let socket = puncher.socket();
    let mut buf = [0u8; 65536];
    let mut punch_limiter = PunchRateLimiter::new();
    let self_id = hex::encode(our_pubkey);

    loop {
        let (n, from) = tokio::select! {
            _ = shutdown.changed() => {
                if *shutdown.borrow() {
                    break;
                }
                continue;
            }
            result = socket.recv_from(&mut buf) => match result {
                Ok(r) => r,
                Err(e) => {
                    tracing::error!("Overlay recv error: {}", e);
                    continue;
                }
            },
        };

        if n == 0 {
            continue;
        }

        let tag = buf[0];
        let data = &buf[..n];

        // ACK and CONFIRM_ACK are consumed by the in-flight `punch_addr`
        // waiter via the ingest channel. They are small replies to a punch we
        // initiated and must reach `ingest` or hole punching never completes.
        if tag == crate::holepunch::TAG_PUNCH_ACK_V2 {
            if data.len() == 1281 {
                puncher.ingest(data, from);
            }
            continue;
        }
        if tag == crate::holepunch::TAG_CONFIRM_ACK {
            if data.len() == 1 {
                puncher.ingest(data, from);
            }
            continue;
        }
        if tag == crate::holepunch::TAG_COOKIE_V2 {
            if data.len() == 1 + 16 {
                puncher.ingest(data, from);
            }
            continue;
        }

        if matches!(
            tag,
            crate::relay::TAG_CHAT_RELAY_REQUEST
                | crate::relay::TAG_CHAT_RELAY_FORWARD
                | crate::relay::TAG_CHAT_RELAY_DECLINE
        ) && !puncher.is_connected_addr(from).await
        {
            tracing::debug!("Dropping chat relay packet from unknown session");
            continue;
        }

        match tag {
            crate::holepunch::TAG_PUNCH_V2
            | crate::holepunch::TAG_PUNCH_COOKIE_V2
            | crate::holepunch::TAG_PUNCH_CONFIRM_V2 => {
                // Rate-limit unauthenticated handshake traffic per source IP
                // BEFORE `puncher.ingest`: ingest allocates keypairs and
                // registry entries, so doing it first would let a flood do
                // that work for packets that are immediately dropped.
                if !punch_limiter.allow(from.ip(), std::time::Instant::now()) {
                    tracing::debug!("Dropping handshake packet from {} (rate limited)", from);
                    continue;
                }

                // Fan out to punch attempts only after the rate-limit check.
                puncher.ingest(data, from);

                if matches!(
                    tag,
                    crate::holepunch::TAG_PUNCH_V2 | crate::holepunch::TAG_PUNCH_COOKIE_V2
                ) {
                    if let Err(e) = puncher.handle_punch(from, data).await {
                        tracing::debug!("PUNCH handling error from {}: {}", from, e);
                    }
                } else {
                    // CONFIRM completes mutual authentication — only now is a
                    // session (and PeerConnected event) established.
                    match puncher.handle_punch_confirm(from, data).await {
                        Ok((node_id, connection)) => {
                            let ep = Endpoint::new(node_id.clone(), from);
                            registry.upsert(ep.clone(), EndpointSource::HolePunch).await;
                            if event_tx
                                .send(OverlayEvent::PeerConnected(ep, connection))
                                .await
                                .is_err()
                            {
                                puncher.disconnect_if_current(&node_id, connection);
                            }
                        }
                        Err(e) => {
                            tracing::debug!("PUNCH_CONFIRM error from {}: {}", from, e);
                        }
                    }
                }
            }
            crate::relay::TAG_CHAT_RELAY_REQUEST => {
                let sessions = puncher.session_snapshot().await;
                if let Err(e) = chat_relay
                    .handle_request(&sessions, &self_id, from, data)
                    .await
                {
                    tracing::debug!("CHAT_RELAY_REQUEST dropped: {}", e);
                }
            }
            crate::relay::TAG_CHAT_RELAY_FORWARD => {
                let sessions = puncher.session_snapshot().await;
                if let Err(e) = chat_relay
                    .handle_forward(&sessions, &self_id, from, data, &event_tx)
                    .await
                {
                    tracing::debug!("CHAT_RELAY_FORWARD dropped: {}", e);
                }
            }
            crate::relay::TAG_CHAT_RELAY_DECLINE => {
                let sessions = puncher.session_snapshot().await;
                if let Err(e) = chat_relay.handle_decline(&sessions, from, data).await {
                    tracing::debug!("CHAT_RELAY_DECLINE dropped: {}", e);
                }
            }
            crate::relay::TAG_RELAY_REQUEST => {
                // Build a real peer map from the live EndpointRegistry so the relay
                // engine can look up target peers by node-id and forward onion-routed
                // messages to the correct socket address. Also resolve the
                // requester's node ID from their socket address so the forwarded
                // packet carries the real source ID (not a zero placeholder).
                let all_endpoints = registry.all().await;
                let peers: std::collections::HashMap<String, std::net::SocketAddr> = all_endpoints
                    .iter()
                    .map(|ep| (ep.node_id.clone(), ep.addr))
                    .collect();
                let requester_id = all_endpoints
                    .iter()
                    .find(|ep| ep.addr == from)
                    .map(|ep| ep.node_id.clone());
                if let Err(e) = relay
                    .handle_relay_request(from, requester_id.as_deref(), data, &peers)
                    .await
                {
                    tracing::debug!("RELAY_REQUEST error from {}: {}", from, e);
                }
            }
            crate::relay::TAG_RELAY_FORWARD => {
                // A relay forwarded a packet to us. The wire format is
                // [tag | source node ID (32 bytes) | encrypted payload]; decrypt
                // it with the source's session key, mirroring the TAG_DATA path.
                if data.len() > 33 {
                    let node_id = hex::encode(&data[1..33]);
                    match puncher.receive_data(&node_id, &data[33..]).await {
                        Ok(None) => (),
                        Ok(Some((connection, payload))) => {
                            let _ = event_tx
                                .send(OverlayEvent::DataReceived {
                                    from_node_id: node_id,
                                    connection,
                                    payload,
                                })
                                .await;
                        }
                        Err(e) => {
                            tracing::debug!(
                                peer = %node_id,
                                "Discarding unauthenticated relayed data: {}",
                                e
                            );
                        }
                    }
                }
            }
            crate::relay::TAG_RELAY_DECLINE => {
                // The relay could not reach the target we asked it to forward to.
                tracing::debug!("Relay declined our request (target unreachable)");
            }
            crate::holepunch::TAG_DATA => {
                // Wire format: [tag | sender node ID (32 bytes) | encrypted payload].
                // Only emit plaintext after the established session authenticates it.
                if data.len() > 33 {
                    let node_id = hex::encode(&data[1..33]);
                    match puncher.receive_data(&node_id, &data[33..]).await {
                        Ok(None) => (),
                        Ok(Some((connection, payload))) => {
                            let _ = event_tx
                                .send(OverlayEvent::DataReceived {
                                    from_node_id: node_id,
                                    connection,
                                    payload,
                                })
                                .await;
                        }
                        Err(e) => {
                            tracing::debug!(
                                peer = %node_id,
                                "Discarding unauthenticated overlay data: {}",
                                e
                            );
                        }
                    }
                }
            }
            _ => {
                tracing::trace!("Unknown overlay packet tag 0x{:02x} from {}", tag, from);
            }
        }
    }
}

/// Periodic maintenance: evict stale endpoints and clear old relay sessions.
async fn maintenance_loop(
    registry: EndpointRegistry,
    relay: Arc<RelayEngine>,
    chat_relay: Arc<ChatRelayState>,
    evict_interval: u64,
    max_age: u64,
    mut shutdown: watch::Receiver<bool>,
) {
    let mut ticker = interval(Duration::from_secs(evict_interval));
    loop {
        tokio::select! {
            _ = shutdown.changed() => {
                if *shutdown.borrow() {
                    break;
                }
            }
            _ = ticker.tick() => {
                registry.evict_stale(max_age).await;
                relay.clear_sessions().await;
                chat_relay.prune();
                tracing::debug!(
                    "Overlay maintenance: {} endpoints in registry",
                    registry.len().await
                );
            }
        }
    }
}

/// Load the node keypair from disk, or generate and save a new one.
fn load_or_generate_keypair(key_file: &Option<PathBuf>) -> Result<NodeKeypair> {
    match key_file {
        None => Ok(NodeKeypair::generate()),
        Some(path) => {
            if path.exists() {
                let bytes =
                    std::fs::read(path).map_err(|e| OverlayError::KeyFile(e.to_string()))?;
                if bytes.len() != 32 {
                    return Err(OverlayError::KeyFile("invalid key file length".into()));
                }
                let arr: [u8; 32] = bytes.try_into().unwrap();
                tracing::info!("Loaded overlay keypair from {}", path.display());
                Ok(NodeKeypair::from_bytes(arr))
            } else {
                let kp = NodeKeypair::generate();
                if let Some(parent) = path.parent() {
                    std::fs::create_dir_all(parent)
                        .map_err(|e| OverlayError::KeyFile(e.to_string()))?;
                }
                // Restrict to owner-only before writing any key material:
                // the node identity secret must not be world-readable.
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
                }
                std::fs::write(path, kp.secret_bytes())
                    .map_err(|e| OverlayError::KeyFile(e.to_string()))?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
                }
                tracing::info!("Generated new overlay keypair, saved to {}", path.display());
                Ok(kp)
            }
        }
    }
}

// ─── Tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_overlay_config_defaults() {
        let cfg = OverlayConfig::default();
        assert_eq!(cfg.listen_port, 22526);
        assert_eq!(cfg.max_relay_sessions, 20);
    }

    async fn local_peer(
        key_file: Option<PathBuf>,
    ) -> (Overlay, Endpoint, mpsc::Receiver<OverlayEvent>) {
        let config = OverlayConfig {
            listen_port: 0,
            advertised_addr: Some("127.0.0.1:22526".parse().unwrap()),
            key_file,
            ..Default::default()
        };
        let (overlay, mut rx) = Overlay::start(config).await.unwrap();
        assert!(matches!(
            rx.recv().await,
            Some(OverlayEvent::ExternalAddrDiscovered(_))
        ));
        let endpoint = Endpoint::new(
            overlay.keypair.node_id(),
            ([127, 0, 0, 1], overlay.local_addr.port()).into(),
        );
        (overlay, endpoint, rx)
    }

    #[tokio::test]
    async fn only_four_authenticated_packets_follow_publication() {
        let (a, ea, mut ra) = local_peer(None).await;
        let (b, eb, _rb) = local_peer(None).await;
        let (c, ec, _rc) = local_peer(None).await;
        tokio::time::timeout(Duration::from_secs(5),async {
            let dial=a.puncher.dial(&eb).await.unwrap();
            for i in 0..6 { b.send(&ea.node_id,&[i]).await.unwrap(); }
            c.connect(&ea).await.unwrap();
            assert!(matches!(ra.recv().await,Some(OverlayEvent::PeerConnected(ep,_)) if ep==ec));
            assert!(!a.is_connected(&eb.node_id).await && ra.try_recv().is_err());
            a.publish_connection(&eb,EndpointSource::Manual,dial).await.unwrap();
            b.send(&ea.node_id,&[6]).await.unwrap();
            let Some(OverlayEvent::PeerConnected(ep,id))=ra.recv().await else {panic!("registration missing")};
            assert_eq!(ep,eb);
            for expected in [0,1,2,3,6] {
                assert!(matches!(ra.recv().await,Some(OverlayEvent::DataReceived{connection,payload,..}) if connection==id && payload==[expected]));
            }
            assert!(ra.try_recv().is_err());
        }).await.unwrap();
    }

    #[tokio::test]
    async fn cancellation_before_confirmation_or_on_another_socket_preserves_old_route() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("peer.key");
        let (a, ea, mut ra) = local_peer(None).await;
        let (b, eb, mut rb) = local_peer(Some(file.clone())).await;
        let (_other, replacement, _rx) = local_peer(Some(file)).await;
        assert_eq!(eb.node_id, replacement.node_id);
        assert_ne!(eb.addr, replacement.addr);
        tokio::time::timeout(Duration::from_secs(5),async {
            a.connect(&eb).await.unwrap();
            for rx in [&mut ra,&mut rb] {assert!(matches!(rx.recv().await,Some(OverlayEvent::PeerConnected(..))));}
            tokio::select! {
                biased;
                _=a.connect(&eb)=>panic!("dial completed on first poll"),
                _=std::future::ready(())=>(),
            }
            drop(a.puncher.dial(&replacement).await.unwrap());
            assert!(a.is_connected_addr(eb.addr).await && !a.is_connected_addr(replacement.addr).await);
            a.send(&eb.node_id,b"ok").await.unwrap();
            b.send(&ea.node_id,b"ok").await.unwrap();
            for rx in [&mut ra,&mut rb] {assert!(matches!(rx.recv().await,Some(OverlayEvent::DataReceived{payload,..}) if payload==b"ok"));}
        }).await.unwrap();
    }

    #[tokio::test]
    async fn cancelled_live_replacement_disconnects_and_recovers() {
        let (a, ea, mut ra) = local_peer(None).await;
        let (b, eb, mut rb) = local_peer(None).await;
        tokio::time::timeout(std::time::Duration::from_secs(6), async {
            for blocked in [false,true] {
                a.connect(&eb).await.unwrap();
                for rx in [&mut ra, &mut rb] {
                    assert!(matches!(rx.recv().await, Some(OverlayEvent::PeerConnected(..))));
                }
                a.send(&eb.node_id,b"left").await.unwrap();
                b.send(&ea.node_id,b"right").await.unwrap();
                assert!(matches!(ra.recv().await, Some(OverlayEvent::DataReceived {payload,..}) if payload == b"right"));
                assert!(matches!(rb.recv().await, Some(OverlayEvent::DataReceived {payload,..}) if payload == b"left"));
                if blocked {
                    let reserved = a.event_tx.reserve_many(a.event_tx.max_capacity()).await.unwrap();
                    let dial = a.puncher.dial(&eb).await.unwrap();
                    assert!(matches!(rb.recv().await, Some(OverlayEvent::PeerConnected(..))));
                    assert!(tokio::time::timeout(std::time::Duration::from_millis(20),a.publish_connection(&eb,EndpointSource::Manual,dial)).await.is_err());
                    drop(reserved);
                } else {
                    tokio::select! {
                        _ = a.connect_candidate(eb.addr) => panic!("expected cancellation before dial completion"),
                        event = rb.recv() => assert!(matches!(event,Some(OverlayEvent::PeerConnected(..)))),
                    }
                }
                assert!(!a.is_connected(&eb.node_id).await);
                assert!(!a.is_connected_addr(eb.addr).await);
                assert!(a.send(&eb.node_id,b"withdrawn").await.is_err());
                assert!(a.puncher.session_snapshot().await.is_empty());
                assert!(matches!(ra.recv().await, Some(OverlayEvent::PeerDisconnected(id,_)) if id == eb.node_id));
            }
        }).await.unwrap();
        a.shutdown();
        b.shutdown();
    }

    #[tokio::test]
    async fn simultaneous_reconnects_keep_one_working_session_in_both_directions() {
        let config = OverlayConfig {
            listen_port: 0,
            advertised_addr: Some("127.0.0.1:22526".parse().unwrap()),
            ..Default::default()
        };
        let (a, mut a_events) = Overlay::start(config.clone()).await.unwrap();
        let (b, mut b_events) = Overlay::start(config).await.unwrap();
        let endpoint = |o: &Overlay| {
            Endpoint::new(
                o.keypair.node_id(),
                ([127, 0, 0, 1], o.local_addr.port()).into(),
            )
        };
        let (ea, eb) = (endpoint(&a), endpoint(&b));
        a.connect(&eb).await.unwrap();
        let (left, right) = tokio::join!(a.connect(&eb), b.connect(&ea));
        assert!(left.is_ok() || right.is_ok());
        assert_eq!((a.peer_count().await, b.peer_count().await), (1, 1));
        a.send(&eb.node_id, b"from a").await.unwrap();
        b.send(&ea.node_id, b"from b").await.unwrap();
        async fn receive(rx: &mut mpsc::Receiver<OverlayEvent>) -> Vec<u8> {
            loop {
                if let OverlayEvent::DataReceived { payload, .. } = rx.recv().await.unwrap() {
                    return payload;
                }
            }
        }
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            assert_eq!(receive(&mut a_events).await, b"from b");
            assert_eq!(receive(&mut b_events).await, b"from a");
        })
        .await
        .expect("concurrent dials must agree on the active session");
        a.shutdown();
        b.shutdown();
    }

    #[tokio::test]
    async fn cancelled_dial_does_not_publish_a_session_or_early_data() {
        let config = OverlayConfig {
            listen_port: 0,
            advertised_addr: Some("127.0.0.1:22526".parse().unwrap()),
            ..Default::default()
        };
        let (a, mut a_events) = Overlay::start(config.clone()).await.unwrap();
        let (b, mut b_events) = Overlay::start(config).await.unwrap();
        let addr = ([127, 0, 0, 1], b.local_addr.port()).into();
        let peer = Endpoint::new(b.keypair.node_id(), addr);
        assert!(matches!(
            a_events.recv().await,
            Some(OverlayEvent::ExternalAddrDiscovered(_))
        ));
        assert!(matches!(
            b_events.recv().await,
            Some(OverlayEvent::ExternalAddrDiscovered(_))
        ));
        tokio::select! {
            result = a.connect(&peer) => panic!("unexpected dial completion: {result:?}"),
            event = b_events.recv() => assert!(matches!(event, Some(OverlayEvent::PeerConnected(..)))),
        }
        assert!(!a.is_connected(&peer.node_id).await);
        b.send(&a.keypair.node_id(), b"cancelled").await.unwrap();
        let responder = async {
            assert!(matches!(
                b_events.recv().await,
                Some(OverlayEvent::PeerConnected(..))
            ));
            b.send(&a.keypair.node_id(), b"fresh").await.unwrap();
        };
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            let (dial, ()) = tokio::join!(a.connect_candidate(addr), responder);
            assert_eq!(dial.unwrap().node_id, peer.node_id);
            assert!(matches!(
                a_events.recv().await,
                Some(OverlayEvent::PeerConnected(ep,_)) if ep.node_id == peer.node_id
            ));
            assert!(matches!(
                a_events.recv().await,
                Some(OverlayEvent::DataReceived {payload, ..}) if payload == b"fresh"
            ));
        })
        .await
        .unwrap();
        a.shutdown();
        b.shutdown();
    }

    #[tokio::test]
    async fn loopback_overlay_keeps_the_socket() {
        let dir = tempfile::tempdir().unwrap();
        let socket = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        socket.set_nonblocking(true).unwrap();
        let addr = socket.local_addr().unwrap();
        let held = socket.try_clone().unwrap();
        let socket = UdpSocket::from_std(socket).unwrap();
        let (overlay, mut events) =
            Overlay::start_loopback_for_test(socket, dir.path().join("overlay.key"))
                .await
                .unwrap();
        drop(held);

        assert_eq!(overlay.local_addr, addr);
        let endpoint = overlay.our_endpoint().unwrap();
        assert_eq!(endpoint.addr, addr);
        let registered = overlay.registry.get(&endpoint.node_id).await.unwrap();
        assert_eq!(registered.addr, addr);
        assert!(matches!(
            events.try_recv(),
            Ok(OverlayEvent::ExternalAddrDiscovered(actual)) if actual == addr
        ));
        assert_eq!(
            std::net::UdpSocket::bind(addr).unwrap_err().kind(),
            std::io::ErrorKind::AddrInUse
        );
        overlay.shutdown();
    }

    #[tokio::test]
    async fn loopback_overlay_rejects_wildcard() {
        let dir = tempfile::tempdir().unwrap();
        let socket = UdpSocket::bind("0.0.0.0:0").await.unwrap();
        let key = dir.path().join("overlay.key");
        assert!(matches!(
            Overlay::start_loopback_for_test(socket, key.clone()).await,
            Err(OverlayError::Io(e)) if e.kind() == std::io::ErrorKind::InvalidInput
        ));
        assert!(!key.exists());
    }

    #[tokio::test]
    async fn advertised_addr_bypasses_stun() {
        let advertised: SocketAddr = "127.0.0.1:22526".parse().unwrap();
        let config = OverlayConfig {
            listen_port: 0,
            advertised_addr: Some(advertised),
            ..Default::default()
        };
        let (overlay, _events) = Overlay::start(config).await.unwrap();
        assert_eq!(overlay.our_endpoint().unwrap().addr, advertised);
        overlay.shutdown();
    }

    #[test]
    fn test_load_or_generate_keypair_no_file() {
        let kp = load_or_generate_keypair(&None).unwrap();
        assert_eq!(kp.node_id().len(), 64);
    }

    #[test]
    fn test_load_or_generate_keypair_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("overlay.key");
        let kp1 = load_or_generate_keypair(&Some(path.clone())).unwrap();
        let kp2 = load_or_generate_keypair(&Some(path)).unwrap();
        assert_eq!(kp1.node_id(), kp2.node_id());
    }

    #[test]
    fn test_punch_rate_limiter_burst_then_throttle() {
        use std::net::{IpAddr, Ipv4Addr};
        let mut limiter = PunchRateLimiter::new();
        let ip = IpAddr::V4(Ipv4Addr::new(203, 0, 113, 5));
        let now = std::time::Instant::now();
        // The first BURST packets pass.
        for _ in 0..PunchRateLimiter::BURST {
            assert!(limiter.allow(ip, now), "burst packet must be allowed");
        }
        // The next one is throttled (no time has passed to refill).
        assert!(
            !limiter.allow(ip, now),
            "over-burst packet must be throttled"
        );
        // After a second, RATE tokens have refilled.
        let later = now + std::time::Duration::from_secs(1);
        assert!(limiter.allow(ip, later), "refilled token must be allowed");
    }

    #[test]
    fn test_punch_rate_limiter_evicts_oldest_at_cap() {
        use std::net::{IpAddr, Ipv4Addr};
        let mut limiter = PunchRateLimiter::new();
        let now = std::time::Instant::now();
        // Fill to the cap with distinct sources.
        for i in 0..PunchRateLimiter::MAX_ENTRIES {
            let ip = IpAddr::V4(Ipv4Addr::from((i as u32).to_be_bytes()));
            assert!(limiter.allow(ip, now));
        }
        assert_eq!(limiter.tokens.len(), PunchRateLimiter::MAX_ENTRIES);
        // A new source evicts exactly one (the oldest) and keeps the cap.
        let new_ip = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1));
        assert!(limiter.allow(new_ip, now));
        assert_eq!(
            limiter.tokens.len(),
            PunchRateLimiter::MAX_ENTRIES,
            "cap must hold after eviction"
        );
        // The first-inserted source was evicted.
        let oldest = IpAddr::V4(Ipv4Addr::from(0u32.to_be_bytes()));
        assert!(!limiter.tokens.contains_key(&oldest));
        assert!(limiter.tokens.contains_key(&new_ip));
        // The insertion order stayed consistent with the map.
        assert_eq!(limiter.order.len(), limiter.tokens.len());
    }

    #[tokio::test]
    async fn send_chat_relay_validates_input_and_is_unavailable_without_sessions() {
        let advertised: SocketAddr = "127.0.0.1:40000".parse().unwrap();
        let config = OverlayConfig {
            listen_port: 0,
            advertised_addr: Some(advertised),
            ..Default::default()
        };
        let (overlay, _events) = Overlay::start(config).await.unwrap();
        let target = hex::encode([0x22u8; 32]);
        assert_eq!(
            overlay
                .send_chat_relay(&target, b"raw-frame")
                .await
                .unwrap(),
            crate::relay::ChatRelayOutcome::Unavailable
        );
        assert!(overlay.send_chat_relay("bad", b"frame").await.is_err());
        assert!(overlay
            .send_chat_relay(&hex::encode([0xabu8; 32]).to_uppercase(), b"frame")
            .await
            .is_err());
        assert!(overlay
            .send_chat_relay("0".repeat(64).as_str(), b"frame")
            .await
            .is_err());
        assert!(overlay
            .send_chat_relay(&overlay.keypair.node_id(), b"frame")
            .await
            .is_err());
        assert!(overlay.send_chat_relay(&target, &[]).await.is_err());
        assert!(overlay
            .send_chat_relay(&target, &vec![0u8; crate::relay::MAX_CHAT_RELAY_FRAME + 1])
            .await
            .is_err());
        let event = OverlayEvent::RelayedChat {
            from_node_id: target,
            payload: vec![1, 2, 3],
        };
        assert!(matches!(event, OverlayEvent::RelayedChat { .. }));
        overlay.shutdown();
    }

    #[tokio::test]
    async fn chat_relay_datagrams_from_unknown_sessions_are_dropped() {
        let advertised: SocketAddr = "127.0.0.1:40001".parse().unwrap();
        let config = OverlayConfig {
            listen_port: 0,
            advertised_addr: Some(advertised),
            ..Default::default()
        };
        let (overlay, mut events) = Overlay::start(config).await.unwrap();
        assert!(matches!(
            events.recv().await,
            Some(OverlayEvent::ExternalAddrDiscovered(_))
        ));
        let send_sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let target = SocketAddr::new(
            std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
            overlay.local_addr.port(),
        );

        let mut request = vec![crate::relay::TAG_CHAT_RELAY_REQUEST];
        request.extend_from_slice(&[0x22u8; 32]);
        request.extend_from_slice(b"opaque");
        let mut forward = vec![crate::relay::TAG_CHAT_RELAY_FORWARD];
        forward.extend_from_slice(&[0x11u8; 32]);
        forward.extend_from_slice(b"opaque");
        let mut decline = vec![crate::relay::TAG_CHAT_RELAY_DECLINE];
        decline.extend_from_slice(&[0x22u8; 32]);

        for packet in [&request, &forward, &decline] {
            send_sock.send_to(packet, target).await.unwrap();
        }
        assert!(
            tokio::time::timeout(Duration::from_millis(100), events.recv())
                .await
                .is_err(),
            "unknown-source chat relay datagrams must not emit events"
        );
        let mut buf = [0u8; 64];
        assert!(
            send_sock.try_recv_from(&mut buf).is_err(),
            "unknown-source chat relay datagrams must not draw a reply"
        );
        overlay.shutdown();
    }

    #[test]
    fn test_punch_rate_limiter_prunes_stale_entries() {
        use std::net::{IpAddr, Ipv4Addr};
        let mut limiter = PunchRateLimiter::new();
        let now = std::time::Instant::now();
        let ip = IpAddr::V4(Ipv4Addr::new(203, 0, 113, 9));
        assert!(limiter.allow(ip, now));
        assert_eq!(limiter.tokens.len(), 1);
        // Advance past the prune interval and TTL; the entry is dropped.
        let later = now + PunchRateLimiter::PRUNE_INTERVAL + PunchRateLimiter::ENTRY_TTL;
        assert!(limiter.allow(IpAddr::V4(Ipv4Addr::new(203, 0, 113, 10)), later));
        assert!(
            !limiter.tokens.contains_key(&ip),
            "stale entry must be pruned"
        );
        assert_eq!(limiter.order.len(), limiter.tokens.len());
    }
}
