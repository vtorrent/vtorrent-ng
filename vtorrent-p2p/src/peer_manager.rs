/// Peer manager — manages all active peer connections.
///
/// Handles:
/// - Accepting inbound connections
/// - Initiating outbound connections to seed nodes
/// - Tracking connected peers and their state
/// - Broadcasting messages to all peers
/// - PEX address book for decentralized peer discovery
/// - DHT bootstrap integration
/// - Peer ban management (misbehaviour scoring and IP bans)
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{
    atomic::{AtomicU32, Ordering},
    Arc,
};
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use vtorrent_onion::{OnionTransport, TransportConfig, TransportMode};

use crate::{
    ban_manager::{BanManager, Misbehaviour},
    error::{P2pError, Result},
    message::{AddrMsg, NetMessage, NETWORK_MAGIC, TESTNET_NETWORK_MAGIC},
    peer::{run_peer, Peer, PeerCommand, PeerEvent, PeerState, PeerTaskConfig},
    pex::AddrBook,
};

/// Maximum number of simultaneous peer connections.
pub const MAX_PEERS: usize = 125;

/// Maximum number of simultaneous inbound connections.
///
/// Inbound connections are not counted against the outbound connection
/// budget until the handshake completes, so a flood of unauthenticated
/// connections must be capped independently to prevent resource exhaustion.
pub const MAX_INBOUND: usize = 64;

/// How long a bulk response may wait for room in a peer's writer queue.
const BULK_SEND_TIMEOUT: Duration = Duration::from_secs(1);

/// Minimum number of outbound connections to maintain.
pub const TARGET_OUTBOUND: usize = 8;

/// vTorrent 2.0 hardcoded bootstrap peers (fallback if DHT is unavailable).
/// These are well-known long-running nodes; DNS is NOT required.
pub const BOOTSTRAP_PEERS: &[&str] = &[
    "91.98.80.38:22526", // vtr-seed1 (Falkenstein, DE)
    "2.29.8.113:22526",  // vtr-seed2 (Helsinki, FI)
    "5.161.90.55:22526", // vtr-seed3 (Ashburn, US)
];

/// DNS seed hostnames resolved at bootstrap (Cloudflare DoH + direct).
///
/// These are A records on `vtorrent.org` (IONOS) pointing at the deployed
/// seed nodes; see `docs/dns-seeds.md`.
pub const DNS_SEEDS: &[&str] = &[
    "seed1.vtorrent.org",
    "seed2.vtorrent.org",
    "seed3.vtorrent.org",
];

/// Whether `addr` (the address we dialed) or `ip` (its resolved address)
/// belongs to a configured bootstrap seed.
///
/// Seeds are exempt from escalating connection-failure bans: a transient
/// network problem or a brief seed restart must not escalate into an hour-long
/// ban of a well-known node, which would cut the node off from bootstrap.
///
/// Matching the dialed hostname as well as the literal IP list keeps the
/// exemption working when a DNS seed's A record changes (T14).
pub fn is_bootstrap_seed(addr: &str, ip: std::net::IpAddr) -> bool {
    // Literal hardcoded peers.
    if BOOTSTRAP_PEERS.iter().any(|peer| {
        peer.parse::<std::net::SocketAddr>()
            .map(|sa| sa.ip() == ip)
            .unwrap_or(false)
    }) {
        return true;
    }
    // DNS seed hostnames: strip an optional port and compare case-insensitively.
    let host = addr
        .rsplit_once(':')
        .map(|(h, _)| h)
        .unwrap_or(addr)
        .trim_start_matches('[')
        .trim_end_matches(']');
    DNS_SEEDS.iter().any(|seed| seed.eq_ignore_ascii_case(host))
}

/// Default mainnet P2P port.
pub const DEFAULT_PORT: u16 = 22526;

/// The peer manager.
pub struct PeerManager {
    /// Our best known block height.
    pub best_height: u32,
    advertised_height: Arc<AtomicU32>,
    /// Our listen address.
    pub listen_addr: String,
    bound_listener: Option<TcpListener>,
    listeners: tokio::task::JoinSet<()>,
    /// Connected peers: addr → Peer.
    peers: HashMap<SocketAddr, Peer>,
    /// Channel for receiving peer events.
    event_rx: mpsc::Receiver<PeerEvent>,
    /// Sender for peer events (cloned for each peer task).
    event_tx: mpsc::Sender<PeerEvent>,
    /// PEX address book for decentralized peer discovery.
    pub addr_book: AddrBook,
    /// Ban manager — tracks misbehaviour scores and IP bans.
    pub ban_manager: std::sync::Arc<tokio::sync::RwLock<BanManager>>,
    /// Outbound transport router for clearnet, Tor SOCKS5, and I2P SAM dialing.
    transport: OnionTransport,
    /// Number of active inbound connections (pre-handshake and post-handshake).
    inbound_count: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    /// Receiver for inbound peer registrations from the accept loop.
    inbound_rx: mpsc::Receiver<(SocketAddr, mpsc::Sender<PeerCommand>)>,
    /// Sender half — cloned into the accept loop.
    inbound_tx: mpsc::Sender<(SocketAddr, mpsc::Sender<PeerCommand>)>,
    /// Version nonces we have sent, for self-connection detection.
    sent_version_nonces: crate::peer::SentNonceRegistry,
    network_magic: [u8; 4],
    /// Connected streams from detached dial tasks, registered by the event loop.
    dial_tx: mpsc::Sender<DialOutcome>,
    dial_rx: mpsc::Receiver<DialOutcome>,
    /// Dials currently in flight, keyed by the dialed address text.
    pending_dials: HashMap<String, DialSource>,
}

struct DialOutcome {
    key: String,
    addr: Option<SocketAddr>,
    source: DialSource,
    result: std::result::Result<(tokio::net::TcpStream, TransportMode), String>,
}

/// Where a detached dial came from.
///
/// Only trusted sources may escalate a failed dial into an IP ban. PEX entries
/// are attacker-supplied, so a failure there must not ban an honest IP.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum DialSource {
    /// Peer-exchange address book entry.
    Pex,
    /// Configured seed, DNS seed, DHT, or GitHub bootstrap entry.
    Trusted,
}

struct InboundSlot(std::sync::Arc<std::sync::atomic::AtomicUsize>);

impl Drop for InboundSlot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

impl PeerManager {
    /// Number of detached dials still in flight.
    pub fn pending_dial_count(&self) -> usize {
        self.pending_dials.len()
    }
}

impl PeerManager {
    /// Create a new mainnet peer manager (private addresses rejected in PEX).
    pub fn new(best_height: u32, listen_addr: &str) -> Self {
        Self::with_testnet(best_height, listen_addr, false)
    }

    /// Create a new testnet peer manager (private/RFC1918 addresses accepted in PEX).
    ///
    /// Use this when running multiple nodes on the same LAN or localhost for testing.
    pub fn new_testnet(best_height: u32, listen_addr: &str) -> Self {
        Self::with_testnet(best_height, listen_addr, true)
    }

    /// Create a peer manager with an explicit testnet flag.
    pub fn with_testnet(best_height: u32, listen_addr: &str, testnet: bool) -> Self {
        Self::with_transport_config(
            best_height,
            listen_addr,
            testnet,
            TransportConfig::default(),
        )
    }

    /// Create a peer manager with an explicit anonymous-transport configuration.
    pub fn with_transport_config(
        best_height: u32,
        listen_addr: &str,
        testnet: bool,
        transport_config: TransportConfig,
    ) -> Self {
        let network_magic = if testnet {
            TESTNET_NETWORK_MAGIC
        } else {
            NETWORK_MAGIC
        };
        Self::with_transport_config_magic(
            best_height,
            listen_addr,
            network_magic,
            testnet,
            transport_config,
        )
    }

    /// Construct with an explicit P2P magic. `testnet` still controls the
    /// address-book private-address policy; the magic is independent so the
    /// public testnet can use VTRP while accepting public addresses.
    pub fn with_transport_config_magic(
        best_height: u32,
        listen_addr: &str,
        network_magic: [u8; 4],
        testnet: bool,
        transport_config: TransportConfig,
    ) -> Self {
        // Bounded so a flooding peer cannot pin unbounded memory: worst case
        // is `capacity × MAX_PAYLOAD_SIZE`. The per-peer read task blocks on
        // send when full, applying TCP backpressure to the offender.
        let (event_tx, event_rx) = mpsc::channel(256);
        let mut addr_book = AddrBook::with_testnet(testnet);

        // Set our own listen address so we don't connect to ourselves
        if let Ok(our_addr) = listen_addr.parse::<SocketAddr>() {
            addr_book.set_our_addr(our_addr);
        }

        let (inbound_tx, inbound_rx) = mpsc::channel(1024);
        let (dial_tx, dial_rx) = mpsc::channel(64);

        Self {
            best_height,
            advertised_height: Arc::new(AtomicU32::new(best_height)),
            listen_addr: listen_addr.to_string(),
            bound_listener: None,
            listeners: tokio::task::JoinSet::new(),
            peers: HashMap::new(),
            event_rx,
            event_tx,
            addr_book,
            ban_manager: std::sync::Arc::new(tokio::sync::RwLock::new(BanManager::new(
                100,
                Duration::from_secs(24 * 60 * 60),
            ))),
            transport: OnionTransport::new(transport_config),
            inbound_count: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            inbound_rx,
            inbound_tx,
            sent_version_nonces: std::sync::Arc::new(std::sync::Mutex::new(
                std::collections::HashSet::new(),
            )),
            network_magic,
            dial_tx,
            dial_rx,
            pending_dials: HashMap::new(),
        }
    }

    /// Reserve the listener before dependent services advertise readiness.
    pub async fn bind_listener(&mut self) -> Result<()> {
        if self.bound_listener.is_none() {
            self.bound_listener = Some(TcpListener::bind(&self.listen_addr).await?);
        }
        Ok(())
    }

    /// Start listening for inbound connections and connect to seed nodes.
    pub async fn start(&mut self) -> Result<()> {
        let listen_addr = self.listen_addr.clone();
        self.bind_listener().await?;
        let listener = self.bound_listener.take().expect("listener just bound");
        tracing::info!("P2P listener started on {}", listen_addr);

        // Spawn the accept loop
        let event_tx = self.event_tx.clone();
        let advertised_height = Arc::clone(&self.advertised_height);
        let addr_str = listen_addr.clone();
        let inbound_count = self.inbound_count.clone();
        let inbound_tx = self.inbound_tx.clone();
        let accept_bans = self.ban_manager.clone();
        let accept_nonces = self.sent_version_nonces.clone();
        let network_magic = self.network_magic;

        self.listeners.spawn(async move {
            loop {
                match listener.accept().await {
                    Ok((stream, peer_addr)) => {
                        // Ban check at the TCP boundary: banned IPs are
                        // rejected before any handshake or message processing,
                        // otherwise each reconnect buys ~10s of pre-handshake
                        // processing and burns an inbound slot.
                        if accept_bans.read().await.is_banned(peer_addr.ip()) {
                            tracing::warn!(
                                "Rejecting inbound connection from banned IP {}",
                                peer_addr
                            );
                            continue;
                        }
                        // Cap inbound connections so a flood of unauthenticated
                        // sockets cannot exhaust resources before the handshake
                        // completes (or times out).
                        let prev = inbound_count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        if prev >= MAX_INBOUND {
                            inbound_count.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
                            tracing::warn!(
                                "Rejecting inbound connection from {} (inbound cap reached)",
                                peer_addr
                            );
                            continue;
                        }
                        tracing::info!("Inbound connection from {}", peer_addr);
                        let (cmd_tx, cmd_rx) = mpsc::channel(64);
                        let tx = event_tx.clone();
                        let addr = addr_str.clone();
                        let count = inbound_count.clone();
                        let accept_nonces = accept_nonces.clone();
                        let best_height = advertised_height.load(Ordering::Relaxed);
                        // Register the inbound peer so broadcasts reach it.
                        let _ = inbound_tx.send((peer_addr, cmd_tx.clone())).await;
                        tokio::spawn(async move {
                            let _count = InboundSlot(count);
                            run_peer(
                                stream,
                                peer_addr,
                                PeerTaskConfig {
                                    our_best_height: best_height,
                                    our_addr: addr,
                                    event_tx: tx,
                                    cmd_rx,
                                    sent_nonces: accept_nonces,
                                    network_magic,
                                },
                            )
                            .await;
                            tracing::debug!("Inbound peer task finished: {}", peer_addr);
                        });
                    }
                    Err(e) => {
                        tracing::error!("Accept error: {}", e);
                    }
                }
            }
        });

        Ok(())
    }

    /// Release the listening sockets before another node binds the same ports.
    pub async fn stop_listening(&mut self) {
        self.bound_listener = None;
        self.listeners.shutdown().await;
    }

    /// Connect to a specific peer address.
    ///
    /// Returns `Err(P2pError::Banned)` if the peer's IP is currently banned.
    pub async fn connect(&mut self, addr: &str) -> Result<()> {
        if self.peers.len() >= MAX_PEERS {
            return Err(P2pError::TooManyPeers(MAX_PEERS));
        }

        // Resolve hostnames up front so dedup/ban checks apply to the actual
        // socket address — otherwise repeated dials of the same hostname seed
        // would each open a fresh connection and orphan the previous peer task.
        //
        // Anonymous addresses (.onion / .i2p) must NOT go through DNS: they are
        // resolved by the Tor/I2P transport, and `lookup_host` would fail
        // first, so the transport was never reached. Give them a deterministic
        // synthetic socket key instead.
        let is_anonymous = is_anonymous_address(addr);
        let sock_addr: SocketAddr = if is_anonymous {
            anonymous_peer_key(addr)
        } else {
            match addr.parse::<SocketAddr>() {
                Ok(sa) => sa,
                Err(_) => {
                    let mut it = tokio::net::lookup_host(addr)
                        .await
                        .map_err(|e| P2pError::Transport(format!("resolution failed: {}", e)))?;
                    it.next()
                        .ok_or_else(|| P2pError::Transport(format!("no addresses for {}", addr)))?
                }
            }
        };

        // Deduplicate: a second connection to the same address would
        // overwrite the first peer's map entry, orphaning its task and
        // leaving the newer connection unmanaged when the old one dies.
        if self.peers.contains_key(&sock_addr) {
            tracing::debug!("Already connected to {}, skipping duplicate connect", addr);
            return Err(P2pError::Transport(format!(
                "already connected to {}",
                addr
            )));
        }
        let ip = sock_addr.ip();
        if self.ban_manager.read().await.is_banned(ip) {
            tracing::debug!("Skipping banned peer {}", addr);
            return Err(P2pError::Banned(ip.to_string()));
        }
        // Record the attempt in the address book
        self.addr_book.record_attempt(sock_addr);

        let (stream, transport_mode) = match self.transport.connect(addr).await {
            Ok(result) => result,
            Err(e) => {
                // Track connection failure. Configured bootstrap seeds are
                // exempt: a transient failure must not escalate into an
                // hour-long ban of a well-known node. Anonymous peers are also
                // exempt: their synthetic key is not a real IP, so banning it
                // is meaningless and a colliding name could suppress a victim
                // (T11).
                if !is_bootstrap_seed(addr, sock_addr.ip()) && !is_anonymous {
                    self.ban_manager
                        .write()
                        .await
                        .record_connection_failure(sock_addr.ip());
                }
                return Err(P2pError::Transport(e.to_string()));
            }
        };
        self.register_connected(addr, stream, transport_mode)
    }

    /// Register an already-connected transport stream and start its peer task.
    fn register_connected(
        &mut self,
        addr: &str,
        stream: tokio::net::TcpStream,
        transport_mode: TransportMode,
    ) -> Result<()> {
        // SOCKS5 and I2P streams report their local proxy endpoint as `peer_addr`.
        // Retain a deterministic synthetic socket key for anonymous destinations so
        // the existing peer lifecycle map remains usable without leaking a proxy IP.
        let peer_addr = match transport_mode {
            TransportMode::Clearnet => stream.peer_addr()?,
            TransportMode::Tor | TransportMode::I2p => anonymous_peer_key(addr),
        };
        if self.peers.contains_key(&peer_addr) {
            return Err(P2pError::Transport(format!(
                "already connected to {}",
                peer_addr
            )));
        }
        if self.peers.len() >= MAX_PEERS {
            return Err(P2pError::Transport("peer limit reached".into()));
        }

        let (cmd_tx, cmd_rx) = mpsc::channel(64);
        let event_tx = self.event_tx.clone();
        let best_height = self.advertised_height.load(Ordering::Relaxed);
        let our_addr = self.listen_addr.clone();
        let nonces = self.sent_version_nonces.clone();
        let network_magic = self.network_magic;

        tokio::spawn(async move {
            run_peer(
                stream,
                peer_addr,
                PeerTaskConfig {
                    our_best_height: best_height,
                    our_addr,
                    event_tx,
                    cmd_rx,
                    sent_nonces: nonces,
                    network_magic,
                },
            )
            .await;
            tracing::debug!("Outbound peer task finished: {}", peer_addr);
        });

        // Register as connecting peer
        self.peers.insert(
            peer_addr,
            Peer {
                addr: peer_addr,
                state: PeerState::Connecting,
                outbound: true,
                dial_target: Some(addr.to_owned()),
                best_height: 0,
                user_agent: String::new(),
                services: 0,
                cmd_tx,
            },
        );

        tracing::info!(target = %addr, peer = %peer_addr, transport = ?transport_mode, "Connecting to peer");
        Ok(())
    }

    /// Dial up to `MAX_PEERS` candidates in parallel and register the successes.
    ///
    /// A sequential dial loop lets a poisoned PEX list stall the node event loop
    /// for minutes. Each attempt is independently bounded here.
    pub async fn connect_many(&mut self, addrs: Vec<String>) -> usize {
        const DIAL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);
        let mut dials = Vec::new();
        for addr in addrs {
            if self.peers.len() >= MAX_PEERS {
                break;
            }
            let is_anonymous = is_anonymous_address(&addr);
            let sock_addr = if is_anonymous {
                anonymous_peer_key(&addr)
            } else {
                match tokio::time::timeout(DIAL_TIMEOUT, tokio::net::lookup_host(&addr)).await {
                    Ok(Ok(mut hosts)) => match hosts.next() {
                        Some(sa) => sa,
                        None => continue,
                    },
                    _ => continue,
                }
            };
            if self.peers.contains_key(&sock_addr)
                || self.ban_manager.read().await.is_banned(sock_addr.ip())
            {
                continue;
            }
            self.addr_book.record_attempt(sock_addr);
            let transport = self.transport.clone();
            dials.push(async move {
                let result = tokio::time::timeout(DIAL_TIMEOUT, transport.connect(&addr)).await;
                (addr, sock_addr, is_anonymous, result)
            });
        }

        let mut connected = 0usize;
        for (addr, sock_addr, is_anonymous, result) in futures::future::join_all(dials).await {
            match result {
                Ok(Ok((stream, mode))) => {
                    if self.register_connected(&addr, stream, mode).is_ok() {
                        connected += 1;
                    }
                }
                _ => {
                    if !is_bootstrap_seed(&addr, sock_addr.ip()) && !is_anonymous {
                        self.ban_manager
                            .write()
                            .await
                            .record_connection_failure(sock_addr.ip());
                    }
                }
            }
        }
        connected
    }

    /// Queue a detached dial for a parsed socket address.
    ///
    /// Returns immediately. The connected stream arrives through the internal
    /// channel drained by [`process_events`], so the node event loop never waits
    /// on a TCP connect.
    pub async fn try_dial_addr(&mut self, addr: SocketAddr) -> bool {
        self.try_dial_addr_with_source(addr, DialSource::Pex).await
    }

    /// Queue a detached dial for a parsed socket address with an explicit source.
    pub async fn try_dial_addr_with_source(
        &mut self,
        addr: SocketAddr,
        source: DialSource,
    ) -> bool {
        const DIAL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);
        let key = addr.to_string();
        if !self.can_dial(&key, Some(addr)) {
            return false;
        }
        if self.ban_manager.read().await.is_banned(addr.ip()) {
            return false;
        }
        self.addr_book.record_attempt(addr);
        self.pending_dials.insert(key.clone(), source);
        let transport = self.transport.clone();
        let tx = self.dial_tx.clone();
        tokio::spawn(async move {
            let result = match tokio::time::timeout(DIAL_TIMEOUT, transport.connect(&key)).await {
                Ok(Ok((stream, mode))) => Ok((stream, mode)),
                Ok(Err(error)) => Err(error.to_string()),
                Err(_) => Err("dial timed out".into()),
            };
            let _ = tx
                .send(DialOutcome {
                    key,
                    addr: Some(addr),
                    source,
                    result,
                })
                .await;
        });
        true
    }

    /// Queue a detached dial for a hostname or anonymous address.
    ///
    /// Resolution and connection both happen in the spawned task, so a slow
    /// DNS server cannot stall the node event loop.
    pub async fn try_dial_host(&mut self, host: String) -> bool {
        const DIAL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);
        let anonymous = is_anonymous_address(&host);
        let parsed = if anonymous {
            None
        } else {
            host.parse::<SocketAddr>().ok()
        };
        if !anonymous {
            if let Some(addr) = parsed {
                return self
                    .try_dial_addr_with_source(addr, DialSource::Trusted)
                    .await;
            }
        }
        if !self.can_dial(&host, parsed) {
            return false;
        }
        if let Some(addr) = parsed {
            if self.ban_manager.read().await.is_banned(addr.ip()) {
                return false;
            }
            self.addr_book.record_attempt(addr);
        }
        self.pending_dials.insert(host.clone(), DialSource::Trusted);
        let transport = self.transport.clone();
        let tx = self.dial_tx.clone();
        tokio::spawn(async move {
            let (result, addr) = dial_host(&transport, &host, DIAL_TIMEOUT).await;
            let _ = tx
                .send(DialOutcome {
                    key: host,
                    addr,
                    source: DialSource::Trusted,
                    result,
                })
                .await;
        });
        true
    }

    fn can_dial(&self, key: &str, addr: Option<SocketAddr>) -> bool {
        if self.peers.len() + self.pending_dials.len() >= MAX_PEERS {
            return false;
        }
        if self.pending_dials.contains_key(key)
            || (addr.is_none()
                && self
                    .peers
                    .values()
                    .any(|peer| peer.dial_target.as_deref() == Some(key)))
        {
            return false;
        }
        !addr.map(|a| self.peers.contains_key(&a)).unwrap_or(false)
    }

    /// Process pending peer events (call this in the main loop).
    /// Returns events for the node to handle, and also updates the address book.
    /// Declare this node's public `ip:port` so PEX-learned addresses matching
    /// it are filtered (prevents self-dials when listening on 0.0.0.0).
    pub fn set_public_addr(&mut self, addr: SocketAddr) {
        self.addr_book.set_our_addr(addr);
    }

    pub async fn process_events(&mut self) -> Vec<PeerEvent> {
        let mut events = Vec::new();

        while let Ok(outcome) = self.dial_rx.try_recv() {
            self.pending_dials.remove(&outcome.key);
            // The dialed label, not the synthetic key: anonymous peers must
            // hash the original `.onion`/`.i2p` name for a stable peer key.
            let label = outcome.key.clone();
            match outcome.result {
                Ok((stream, mode)) => {
                    if let Some(addr) = outcome.addr {
                        if self.ban_manager.read().await.is_banned(addr.ip()) {
                            tracing::debug!("Dropping dial result from banned peer {}", addr);
                            continue;
                        }
                    }
                    if let Err(error) = self.register_connected(&label, stream, mode) {
                        tracing::debug!(
                            "Detached dial registration failed for {}: {}",
                            label,
                            error
                        );
                    }
                }
                Err(error) => {
                    tracing::debug!("Detached dial to {} failed: {}", label, error);
                    // PEX entries are attacker-supplied: a poisoned entry must
                    // not be able to ban an honest IP. Only trusted sources
                    // (seeds, DNS seeds, DHT, GitHub bootstrap) escalate.
                    if outcome.source == DialSource::Trusted {
                        if let Some(addr) = outcome.addr {
                            let ip = addr.ip();
                            if !is_bootstrap_seed(&label, ip) && !ip.is_unspecified() {
                                self.ban_manager.write().await.record_connection_failure(ip);
                            }
                        }
                    }
                }
            }
        }

        // Register inbound peers accepted by the accept loop.
        while let Ok((peer_addr, cmd_tx)) = self.inbound_rx.try_recv() {
            if self.peers.contains_key(&peer_addr) {
                // A duplicate key would orphan the existing peer: the new
                // task's channel closes immediately and its `Disconnected`
                // event removes the live entry. Reject the new stream instead.
                tracing::debug!("Rejecting duplicate inbound registration for {}", peer_addr);
                drop(cmd_tx);
                continue;
            }
            self.peers.insert(
                peer_addr,
                Peer {
                    addr: peer_addr,
                    state: PeerState::Connecting,
                    outbound: false,
                    dial_target: None,
                    best_height: 0,
                    user_agent: String::new(),
                    services: 0,
                    cmd_tx,
                },
            );
        }

        while let Ok(event) = self.event_rx.try_recv() {
            match &event {
                PeerEvent::HandshakeComplete { peer_addr, version } => {
                    // Ban check on inbound connections (outbound are checked in connect())
                    let ip = peer_addr.ip();
                    if self.ban_manager.read().await.is_banned(ip) {
                        tracing::info!(
                            "Dropping inbound connection from banned peer {}",
                            peer_addr
                        );
                        // Disconnect the peer immediately
                        if let Some(peer) = self.peers.get(peer_addr) {
                            let _ = peer.cmd_tx.try_send(PeerCommand::Disconnect);
                        }
                        // Don't forward the event to the node
                        continue;
                    }

                    // Clear consecutive failure count — the peer connected successfully
                    self.ban_manager
                        .write()
                        .await
                        .clear_consecutive_failures(ip);

                    if let Some(peer) = self.peers.get_mut(peer_addr) {
                        peer.state = PeerState::Connected;
                        peer.best_height = version.start_height;
                        peer.user_agent = version.user_agent.clone();
                        peer.services = version.services;
                        tracing::info!(
                            "Peer {} connected: {} (height {})",
                            peer_addr,
                            version.user_agent,
                            version.start_height
                        );
                    }
                    // Mark as connected in address book
                    self.addr_book.mark_connected(*peer_addr);
                }
                PeerEvent::Disconnected { peer_addr } => {
                    self.peers.remove(peer_addr);
                    self.addr_book.mark_disconnected(*peer_addr);
                    tracing::info!("Peer {} removed", peer_addr);
                }
                _ => {}
            }
            events.push(event);
        }

        events
    }

    /// Record misbehaviour for a peer and potentially ban them.
    ///
    /// Returns `true` if the peer was banned as a result.
    /// If banned, the peer is also immediately disconnected.
    pub async fn record_misbehaviour(&mut self, addr: SocketAddr, offence: Misbehaviour) -> bool {
        let ip = addr.ip();
        let banned = self
            .ban_manager
            .write()
            .await
            .record_misbehaviour(ip, offence);
        if banned {
            tracing::warn!("Peer {} banned for misbehaviour ({:?})", addr, offence);
            // Disconnect the peer if still connected
            if let Some(peer) = self.peers.get(&addr) {
                let _ = peer.cmd_tx.try_send(PeerCommand::Disconnect);
            }
        }
        banned
    }

    /// Manually ban a peer IP with a reason.
    pub async fn ban_peer(&mut self, addr: SocketAddr, reason: String) {
        let ip = addr.ip();
        self.ban_manager.write().await.ban_ip(ip, reason.clone());
        tracing::warn!("Manually banned peer {}: {}", addr, reason);
        // Disconnect if currently connected
        if let Some(peer) = self.peers.get(&addr) {
            let _ = peer.cmd_tx.try_send(PeerCommand::Disconnect);
        }
    }

    /// Ban a peer IP with a specific duration and reason.
    ///
    /// Used for immediate bans on severe protocol violations (e.g., invalid
    /// blocks for 1 hour, invalid transactions for 30 minutes).
    pub async fn ban_peer_with_duration(
        &mut self,
        addr: SocketAddr,
        duration: Duration,
        reason: String,
    ) {
        let ip = addr.ip();
        self.ban_manager
            .write()
            .await
            .ban_ip_with_duration(ip, duration, reason.clone());
        tracing::warn!(
            "Banned peer {} for {}s: {}",
            addr,
            duration.as_secs(),
            reason
        );
        // Disconnect if currently connected
        if let Some(peer) = self.peers.get(&addr) {
            let _ = peer.cmd_tx.try_send(PeerCommand::Disconnect);
        }
    }

    /// Returns `true` if the given address is currently banned.
    pub async fn is_banned(&self, addr: SocketAddr) -> bool {
        self.ban_manager.read().await.is_banned(addr.ip())
    }

    /// Prune expired bans and decay old misbehaviour scores.
    /// Should be called periodically (e.g., every hour).
    pub async fn prune_bans(&mut self) {
        self.ban_manager.write().await.prune();
    }

    /// Register an already-established non-TCP peer, such as an authenticated
    /// overlay session. Its command channel is owned by the transport bridge.
    pub fn register_virtual_peer(
        &mut self,
        addr: SocketAddr,
        user_agent: String,
        cmd_tx: mpsc::Sender<PeerCommand>,
    ) -> Result<()> {
        self.insert_virtual_peer(addr, user_agent, cmd_tx, PeerState::Connected)
    }

    pub fn register_pending_virtual_peer(
        &mut self,
        addr: SocketAddr,
        cmd_tx: mpsc::Sender<PeerCommand>,
    ) -> Result<()> {
        self.insert_virtual_peer(addr, String::new(), cmd_tx, PeerState::Connecting)
    }

    pub fn accept_virtual_peer(
        &mut self,
        addr: SocketAddr,
        version: &crate::message::VersionMsg,
    ) -> bool {
        let Some(peer) = self
            .peers
            .get_mut(&addr)
            .filter(|p| p.state == PeerState::Connecting)
        else {
            return false;
        };
        peer.state = PeerState::Connected;
        peer.best_height = version.start_height;
        peer.user_agent = version.user_agent.chars().take(128).collect();
        peer.services = version.services;
        true
    }

    fn insert_virtual_peer(
        &mut self,
        addr: SocketAddr,
        user_agent: String,
        cmd_tx: mpsc::Sender<PeerCommand>,
        state: PeerState,
    ) -> Result<()> {
        if self.peers.contains_key(&addr) {
            return Err(P2pError::Protocol(format!(
                "Peer {} already registered",
                addr
            )));
        }
        if self.peers.len() >= MAX_PEERS {
            return Err(P2pError::TooManyPeers(MAX_PEERS));
        }
        self.peers.insert(
            addr,
            Peer {
                addr,
                state,
                outbound: true,
                dial_target: None,
                best_height: 0,
                user_agent,
                services: 0,
                cmd_tx,
            },
        );
        Ok(())
    }

    /// Remove a non-TCP peer whose transport has closed.
    pub fn remove_virtual_peer(&mut self, addr: SocketAddr) {
        self.peers.remove(&addr);
        self.addr_book.mark_disconnected(addr);
    }

    /// Broadcast a message to all connected peers.
    ///
    /// Uses `try_send` so one stalled peer (full command queue because its
    /// TCP socket stopped draining) cannot head-of-line block global message
    /// propagation. Messages to a stalled peer are dropped; the peer's idle
    /// timeout will eventually evict it.
    pub async fn broadcast(&self, msg: NetMessage) {
        for peer in self.peers.values() {
            if peer.state == PeerState::Connected {
                if let Err(e) = peer.cmd_tx.try_send(PeerCommand::Send(msg.clone())) {
                    tracing::debug!("Broadcast queue full for {}, dropping: {}", peer.addr, e);
                }
            }
        }
    }

    /// Broadcast a message to all connected peers except the given address.
    ///
    /// Used when relaying a message received from a peer so it is not echoed
    /// back to the sender, which would otherwise amplify traffic.
    pub async fn broadcast_except(&self, except: SocketAddr, msg: NetMessage) {
        for peer in self.peers.values() {
            if peer.state == PeerState::Connected && peer.addr != except {
                if let Err(e) = peer.cmd_tx.try_send(PeerCommand::Send(msg.clone())) {
                    tracing::debug!("Broadcast queue full for {}, dropping: {}", peer.addr, e);
                }
            }
        }
    }

    /// Send a message to a specific peer.
    ///
    /// Does not wait for queue capacity: a stalled peer must not head-of-line
    /// block relaying. Use [`PeerManager::send_bulk_to`] for a response the
    /// peer explicitly requested.
    pub async fn send_to(&self, addr: SocketAddr, msg: NetMessage) -> bool {
        let Some(peer) = self.peers.get(&addr) else {
            return false;
        };
        if peer.state != PeerState::Connected {
            return false;
        }
        if peer.cmd_tx.try_send(PeerCommand::Send(msg)).is_err() {
            tracing::debug!("Send queue full for {}, dropping message", addr);
            return false;
        }
        true
    }

    /// Send a bulk response (for example a requested block) to a specific peer.
    ///
    /// A peer that asked for a batch must be allowed to drain its writer queue.
    /// Dropping messages at the queue bound truncated every large sync response
    /// to the channel capacity. Wait a bounded second for room so a stalled
    /// peer cannot block the caller indefinitely.
    pub async fn send_bulk_to(&self, addr: SocketAddr, msg: NetMessage) -> bool {
        let Some(peer) = self.peers.get(&addr) else {
            return false;
        };
        if peer.state != PeerState::Connected {
            return false;
        }
        match tokio::time::timeout(BULK_SEND_TIMEOUT, peer.cmd_tx.send(PeerCommand::Send(msg)))
            .await
        {
            Ok(Ok(())) => true,
            Ok(Err(_)) => false,
            Err(_) => {
                tracing::debug!("Bulk send queue full for {}, dropping message", addr);
                false
            }
        }
    }

    /// Raise a connected peer's known height. Heights never decrease, so a
    /// stale handshake value keeps ratcheting forward as headers/blocks are
    /// observed.
    pub fn note_peer_height(&mut self, addr: SocketAddr, height: u32) {
        if let Some(peer) = self.peers.get_mut(&addr) {
            if height > peer.best_height {
                peer.best_height = height;
            }
        }
    }

    /// Get the number of connected peers.
    pub fn peer_count(&self) -> usize {
        self.peers
            .values()
            .filter(|p| p.state == PeerState::Connected)
            .count()
    }

    /// Connected peers this node dialed itself.
    pub fn outbound_peer_count(&self) -> usize {
        self.peers
            .values()
            .filter(|p| p.state == PeerState::Connected && p.outbound)
            .count()
    }

    /// Get the best known block height across all peers.
    pub fn network_best_height(&self) -> u32 {
        self.peers
            .values()
            .filter(|p| p.state == PeerState::Connected)
            .map(|p| p.best_height)
            .max()
            .unwrap_or(0)
    }

    /// Update the height advertised by future inbound and outbound handshakes.
    pub fn set_best_height(&mut self, height: u32) {
        self.best_height = height;
        self.advertised_height.store(height, Ordering::Relaxed);
    }

    /// Get a list of all connected peer addresses.
    pub fn connected_peers(&self) -> Vec<SocketAddr> {
        self.peers
            .values()
            .filter(|p| p.state == PeerState::Connected)
            .map(|p| p.addr)
            .collect()
    }

    /// Connect to a SocketAddr directly (used by DHT/PEX bootstrap).
    pub async fn connect_addr(&mut self, addr: SocketAddr) -> Result<()> {
        self.connect(&addr.to_string()).await
    }

    /// Feed DHT-discovered peer addresses into the address book.
    pub fn add_dht_peers(&mut self, addrs: Vec<SocketAddr>) {
        self.addr_book.add_dht_peers(&addrs);
    }

    /// Process an incoming `addr` message from a peer.
    pub fn handle_addr_msg(&mut self, msg: &AddrMsg) {
        self.addr_book.add_from_addr_msg(msg);
    }

    /// Get candidate addresses to try connecting to (from PEX address book).
    pub fn get_peer_candidates(&self, count: usize) -> Vec<SocketAddr> {
        self.addr_book.get_candidates(count)
    }

    /// Build an `addr` message with our known peers for sharing.
    pub fn build_addr_response(&self) -> NetMessage {
        self.addr_book.build_addr_msg()
    }

    /// Build a `getaddr` message to request peers from a connected node.
    pub fn build_getaddr() -> NetMessage {
        AddrBook::build_getaddr()
    }

    /// Build a self-announcement `addr` message.
    pub fn build_self_announce(&self, services: u64) -> Option<NetMessage> {
        self.addr_book.build_self_announce(services)
    }

    /// Returns true if it's time to re-broadcast our own address.
    pub fn should_self_announce(&self) -> bool {
        self.addr_book.should_self_announce()
    }

    /// Returns true if it's time to request addresses from peers.
    pub fn should_getaddr(&self) -> bool {
        self.addr_book.should_getaddr()
    }

    /// Mark that we just sent a self-announcement.
    pub fn record_self_announce(&mut self) {
        self.addr_book.record_self_announce();
    }

    /// Mark that we just sent a `getaddr`.
    pub fn record_getaddr(&mut self) {
        self.addr_book.record_getaddr();
    }

    /// Disconnect a specific peer by sending it a `Disconnect` command.
    ///
    /// Fire-and-forget: a wedged peer task may never drain its command
    /// queue, and awaiting capacity here would wedge the caller (this froze
    /// the entire node loop mid-disconnect in production). The peer's idle
    /// timeout reaps it if the task never processes the command.
    pub async fn disconnect(&mut self, addr: SocketAddr) {
        if let Some(peer) = self.peers.get_mut(&addr) {
            let _ = peer.cmd_tx.try_send(PeerCommand::Disconnect);
            peer.state = PeerState::Disconnecting;
        }
    }
}

/// Produce a deterministic, non-routable key for an anonymous endpoint.
///
/// `PeerManager` is keyed by `SocketAddr` because TCP peers expose one naturally.
/// Tor and I2P do not, so use the benchmarking range 198.18.0.0/15 strictly as an
/// internal key; this address is never added to PEX address entries.
///
/// Whether `addr` is an anonymous-network address that must be resolved by the
/// Tor/I2P transport rather than DNS.
///
/// Delegates to `vtorrent_onion::addr::is_anon_addr`, which lowercases before
/// matching, so `ABC.ONION:22526` is recognised (T12).
fn is_anonymous_address(addr: &str) -> bool {
    vtorrent_onion::addr::is_anon_addr(addr)
}

/// Resolve and dial a hostname or anonymous address inside a detached task.
///
/// Returns the dial result and the resolved address when one is known. Both
/// resolution and connection are bounded by `timeout`.
async fn dial_host(
    transport: &OnionTransport,
    host: &str,
    timeout: std::time::Duration,
) -> (
    std::result::Result<(tokio::net::TcpStream, TransportMode), String>,
    Option<SocketAddr>,
) {
    if is_anonymous_address(host) {
        let key = anonymous_peer_key(host);
        let result = match tokio::time::timeout(timeout, transport.connect(host)).await {
            Ok(Ok(value)) => Ok(value),
            Ok(Err(error)) => Err(error.to_string()),
            Err(_) => Err("dial timed out".into()),
        };
        return (result, Some(key));
    }
    let addr = match tokio::time::timeout(timeout, tokio::net::lookup_host(host)).await {
        Ok(Ok(mut addrs)) => match addrs.next() {
            Some(addr) => addr,
            None => return (Err("no addresses resolved".into()), None),
        },
        Ok(Err(error)) => return (Err(format!("resolution failed: {}", error)), None),
        Err(_) => return (Err("resolution timed out".into()), None),
    };
    let result = match tokio::time::timeout(timeout, transport.connect(&addr.to_string())).await {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(error)) => Err(error.to_string()),
        Err(_) => Err("dial timed out".into()),
    };
    (result, Some(addr))
}

/// Whether an anonymous peer's synthetic key may feed the IP ban table.
///
/// The synthetic key is derived from the `.onion`/`.i2p` name, not a real IP,
/// so a failure ban on it is meaningless and — because the key space is finite
/// — an attacker who grinds a colliding name could suppress a victim (T11).
/// Anonymous peers are therefore never banned by synthetic IP.
fn anonymous_peer_key(addr: &str) -> SocketAddr {
    use std::net::{IpAddr, Ipv4Addr};

    // 64-bit FNV-1a over the lowercased address. A 32-bit hash made collisions
    // between two `.onion` peers likely enough to be ground out, which would
    // let the second peer be rejected by dedup and the first suppressed via a
    // failure ban on the shared synthetic key (T11).
    let lower = addr.to_lowercase();
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in lower.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }

    // Map into the 198.18.0.0/15 benchmarking range: 17 bits of address space
    // (2 in the second octet, 8 in the third, 7 in the fourth) plus a port.
    let second = 18 + ((hash >> 16) & 1) as u8;
    let third = (hash >> 24) as u8;
    let fourth = (hash >> 32) as u8;
    let port = 1_024 + ((hash >> 40) as u16 % (u16::MAX - 1_024));
    SocketAddr::new(IpAddr::V4(Ipv4Addr::new(198, second, third, fourth)), port)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::message::NetMessage;

    fn manager() -> PeerManager {
        PeerManager::new_testnet(0, "127.0.0.1:22526")
    }

    fn test_addr(port: u16) -> SocketAddr {
        format!("127.0.0.1:{}", port).parse().unwrap()
    }

    #[tokio::test]
    async fn dropping_manager_releases_idle_listener() {
        let addr = TcpListener::bind(test_addr(0))
            .await
            .unwrap()
            .local_addr()
            .unwrap();
        let mut pm = PeerManager::new_testnet(0, &addr.to_string());
        pm.start().await.unwrap();
        assert!(TcpListener::bind(addr).await.is_err());
        drop(pm);
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                match TcpListener::bind(addr).await {
                    Ok(_) => break,
                    Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
                        tokio::task::yield_now().await
                    }
                    Err(e) => panic!("rebind failed: {e}"),
                }
            }
        })
        .await
        .expect("the idle listener must stop without another inbound connection");
    }

    #[tokio::test]
    async fn connected_hostname_is_not_redialed_until_removed() {
        let mut pm = manager();
        let listener = tokio::net::TcpListener::bind(test_addr(0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        let seed = format!("localhost:{}", addr.port());
        pm.register_connected(&seed, stream, TransportMode::Clearnet)
            .unwrap();
        assert!(!pm.try_dial_host(seed.clone()).await);
        pm.peers.remove(&addr);
        assert!(pm.try_dial_host(seed).await);
    }

    #[tokio::test]
    async fn test_register_and_remove_virtual_peer() {
        let mut pm = PeerManager::new_testnet(0, "127.0.0.1:22526");
        let addr = test_addr(11111);
        let (tx, _rx) = mpsc::channel(8);

        pm.register_virtual_peer(addr, "/vTorrent:test/".into(), tx)
            .unwrap();
        assert_eq!(pm.peer_count(), 1, "virtual peer registered as connected");

        pm.remove_virtual_peer(addr);
        assert_eq!(pm.peer_count(), 0, "removed peer no longer counted");
    }

    #[tokio::test]
    async fn test_duplicate_virtual_peer_registration_rejected() {
        let mut pm = PeerManager::new_testnet(0, "127.0.0.1:22526");
        let addr = test_addr(11112);
        let (tx, _rx) = mpsc::channel(8);

        pm.register_virtual_peer(addr, "/vTorrent:test/".into(), tx.clone())
            .unwrap();
        assert!(pm
            .register_virtual_peer(addr, "/vTorrent:test/".into(), tx)
            .is_err());
        assert_eq!(pm.peer_count(), 1);
    }

    #[tokio::test]
    async fn test_misbehaviour_ban_and_prune() {
        let mut pm = PeerManager::new_testnet(0, "127.0.0.1:22526");
        let addr = test_addr(22222);

        // Enough offences to cross the ban threshold (100 points).
        for _ in 0..10 {
            pm.record_misbehaviour(addr, Misbehaviour::InvalidBlockHeader)
                .await;
        }
        assert!(
            pm.is_banned(addr).await,
            "10 × 20 points must trigger a ban"
        );

        // Prune with no elapsed time: the ban must survive.
        pm.prune_bans().await;
        assert!(pm.is_banned(addr).await);
    }

    #[tokio::test]
    async fn test_network_best_height_tracks_handshakes() {
        let mut pm = PeerManager::new_testnet(0, "127.0.0.1:22526");
        assert_eq!(pm.network_best_height(), 0);

        let addr = test_addr(22222);
        let (tx, _rx) = mpsc::channel(8);
        pm.register_virtual_peer(addr, "/vTorrent:test/".into(), tx)
            .unwrap();

        // Simulate a handshake-complete event through the manager's own
        // event channel, then process it.
        pm.event_tx
            .send(PeerEvent::HandshakeComplete {
                peer_addr: addr,
                version: crate::message::VersionMsg::new(42, "127.0.0.1:1"),
            })
            .await
            .unwrap();
        let _ = pm.process_events().await;
        assert_eq!(pm.network_best_height(), 42);
        assert_eq!(pm.peer_count(), 1);

        pm.note_peer_height(addr, 100);
        assert_eq!(
            pm.network_best_height(),
            100,
            "observed headers must ratchet the peer height forward"
        );
        pm.note_peer_height(addr, 50);
        assert_eq!(
            pm.network_best_height(),
            100,
            "a stale observation must never lower the known height"
        );
    }

    #[test]
    fn test_set_best_height_updates_future_handshakes() {
        let mut pm = manager();
        pm.set_best_height(42);
        assert_eq!(pm.best_height, 42);
        assert_eq!(pm.advertised_height.load(Ordering::Relaxed), 42);
    }

    #[tokio::test]
    async fn test_broadcast_reaches_connected_peers_only() {
        let mut pm = PeerManager::new_testnet(0, "127.0.0.1:22526");
        let a = test_addr(33331);
        let b = test_addr(33334);
        let (tx_a, mut rx_a) = mpsc::channel(8);
        let (tx_b, mut rx_b) = mpsc::channel(8);
        pm.register_virtual_peer(a, "/vA/".into(), tx_a).unwrap();
        pm.register_virtual_peer(b, "/vB/".into(), tx_b).unwrap();

        pm.broadcast(NetMessage::new("ping", vec![])).await;
        assert!(
            rx_a.try_recv().is_ok(),
            "connected peer A receives broadcast"
        );
        assert!(
            rx_b.try_recv().is_ok(),
            "connected peer B receives broadcast"
        );

        // broadcast_except skips the excluded peer.
        pm.broadcast_except(a, NetMessage::new("ping", vec![]))
            .await;
        assert!(rx_a.try_recv().is_err(), "excluded peer gets nothing");
        assert!(rx_b.try_recv().is_ok(), "other peer still receives");
    }

    #[tokio::test]
    async fn test_send_to_unknown_peer_is_noop() {
        let pm = manager();
        // Must not panic or error on an unknown address.
        pm.send_to(test_addr(44444), NetMessage::new("ping", vec![]))
            .await;
    }
}

#[cfg(test)]
mod disconnect_liveness_tests {
    use super::*;

    fn test_addr(port: u16) -> std::net::SocketAddr {
        format!("127.0.0.1:{}", port).parse().unwrap()
    }

    #[tokio::test]
    async fn test_disconnect_never_blocks_on_full_queue() {
        let mut pm = PeerManager::new_testnet(0, "127.0.0.1:22526");
        let addr = test_addr(11131);
        let (tx, _rx) = mpsc::channel(8);
        pm.register_virtual_peer(addr, "/vTorrent:test/".into(), tx.clone())
            .unwrap();
        // Wedge the consumer: fill the 8-slot queue so any blocking send
        // would hang forever (this is what wedged the node loop in prod).
        for _ in 0..8 {
            tx.try_send(crate::peer::PeerCommand::Send(
                crate::message::NetMessage::new("ping", vec![]),
            ))
            .unwrap();
        }
        tokio::time::timeout(std::time::Duration::from_secs(5), pm.disconnect(addr))
            .await
            .expect("disconnect must not block on a wedged peer queue");
        assert_eq!(pm.peers.get(&addr).unwrap().state, PeerState::Disconnecting);
    }

    #[test]
    fn bootstrap_seeds_are_recognised_and_exempt_from_bans() {
        for peer in BOOTSTRAP_PEERS {
            let ip = peer.parse::<std::net::SocketAddr>().unwrap().ip();
            assert!(
                is_bootstrap_seed(peer, ip),
                "{peer} must be recognised as a seed"
            );
        }
        // DNS seed hostnames are recognised even if their A record changes, so
        // the ban exemption keeps applying (T14).
        for seed in DNS_SEEDS {
            let addr = format!("{seed}:22526");
            assert!(
                is_bootstrap_seed(&addr, "203.0.113.9".parse().unwrap()),
                "{addr} must be recognised as a seed by hostname"
            );
        }
        // Case-insensitive hostname match.
        assert!(is_bootstrap_seed(
            "SEED1.VTORRENT.ORG:22526",
            "203.0.113.9".parse().unwrap()
        ));
        // An arbitrary address is not a seed.
        assert!(!is_bootstrap_seed(
            "203.0.113.9:22526",
            "203.0.113.9".parse().unwrap()
        ));
    }

    #[test]
    fn anonymous_addresses_are_detected() {
        // .onion/.i2p must bypass DNS so the Tor/I2P transport is reached.
        assert!(is_anonymous_address("abc.onion:22526"));
        assert!(is_anonymous_address("abc.onion"));
        assert!(is_anonymous_address("xyz.i2p:22526"));
        assert!(is_anonymous_address("xyz.i2p"));
        // Case-insensitive, matching the transport (T12).
        assert!(is_anonymous_address("ABC.ONION:22526"));
        assert!(is_anonymous_address("XYZ.I2P"));
        // Normal addresses must not be treated as anonymous.
        assert!(!is_anonymous_address("127.0.0.1:22526"));
        assert!(!is_anonymous_address("seed1.vtorrent.org:22526"));
        assert!(!is_anonymous_address("91.98.80.38:22526"));
    }

    #[test]
    fn anonymous_peer_keys_are_stable_and_64_bit() {
        // The synthetic key must be deterministic and case-insensitive, and
        // distinct names must not collide (T11).
        let a = anonymous_peer_key("abc.onion:22526");
        let b = anonymous_peer_key("abc.onion:22526");
        let c = anonymous_peer_key("ABC.ONION:22526");
        assert_eq!(a, b, "key must be deterministic");
        assert_eq!(a, c, "key must be case-insensitive");
        let d = anonymous_peer_key("def.onion:22526");
        assert_ne!(a, d, "distinct names must not collide");
        // The key lives in the 198.18.0.0/15 benchmarking range.
        assert_eq!(a.ip().to_string().split('.').next().unwrap(), "198");
    }

    #[test]
    fn dns_seeds_cover_all_three_seed_nodes() {
        // seed3 was previously missing, so a DNS-only bootstrap could never
        // reach the third seed.
        assert_eq!(DNS_SEEDS.len(), 3);
        assert!(DNS_SEEDS.contains(&"seed3.vtorrent.org"));
    }

    #[test]
    fn public_testnet_magic_is_distinct_and_used() {
        use crate::message::{NETWORK_MAGIC, PUBLIC_TESTNET_NETWORK_MAGIC, TESTNET_NETWORK_MAGIC};
        assert_ne!(PUBLIC_TESTNET_NETWORK_MAGIC, NETWORK_MAGIC);
        assert_ne!(PUBLIC_TESTNET_NETWORK_MAGIC, TESTNET_NETWORK_MAGIC);
        let manager = PeerManager::with_transport_config_magic(
            0,
            "127.0.0.1:0",
            PUBLIC_TESTNET_NETWORK_MAGIC,
            false,
            TransportConfig::default(),
        );
        assert_eq!(manager.network_magic, PUBLIC_TESTNET_NETWORK_MAGIC);
    }
}
