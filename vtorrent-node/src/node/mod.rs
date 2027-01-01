// Lock order: chain → mempool — always acquire Chain before Mempool to avoid deadlock.
//! vTorrent Node — main event loop.

/// vTorrent Node — main event loop.
///
/// Wires together:
/// - Chain state (vtorrent-node)
/// - P2P peer manager (vtorrent-p2p)
/// - PoS staking engine (vtorrent-node::staking)
/// - Mempool (vtorrent-node)
pub mod bootstrap;
pub mod chain;
pub mod chat;
#[cfg(all(feature = "discovery-lab", target_os = "linux"))]
pub mod discovery;
pub(crate) mod handler;
pub mod overlay;
pub(crate) mod overlay_discovery;
pub mod p2p;
pub(crate) mod peering;
pub(crate) mod proof_retry;
pub(crate) mod proof_service;
pub(crate) mod staking_loop;

pub use chain::handle_block;
pub use chat::{decode_chat_netmessage, encode_chat_netmessage, ChatOverlay, OverlayChatDatagram};
pub use p2p::handle_peer_event;

use std::{
    collections::{HashMap, HashSet, VecDeque},
    net::{IpAddr, SocketAddr},
    sync::Arc,
};
use tokio::sync::{mpsc, watch, Mutex, RwLock};
use tokio::time::{interval, interval_at, Duration, Instant};

use std::path::PathBuf;

use vtorrent_core::time::now_secs;
use vtorrent_onion::TransportConfig;
use vtorrent_overlay::{ConnectionId, Overlay, OverlayConfig, OverlayEvent};

use vtorrent_p2p::{
    compact::CompactBlockPeerState,
    message::{
        encode_v2, is_v2_peer, CmpctBlockMsg, InvItem, InvMsg, InvType, NetMessage, NETWORK_MAGIC,
        PUBLIC_TESTNET_NETWORK_MAGIC, TESTNET_NETWORK_MAGIC,
    },
    peer_manager::{PeerManager, DEFAULT_PORT, TARGET_OUTBOUND},
};

use crate::{
    atomic_swap::{OrderAnnouncement, SwapOrderBook},
    block::{Block, Transaction},
    chain::{Chain, Utxo},
    consensus::TARGET_BLOCK_TIME,
    error::{NodeError, Result},
    events::{EventSender, NodeEvent},
    mempool::Mempool,
    staking::{StakingCommand, StakingEngine},
};
use vtorrent_spv::stake::StakeProof;

const MAX_CACHED_STAKE_PROOFS: usize = 2048;
const MAX_ORPHAN_BLOCKS: usize = 64;
const MAX_ORPHAN_BYTES: usize = 16 * 1024 * 1024;

pub(crate) struct OrphanBlock {
    block: Block,
    peer_addr: SocketAddr,
    peer_version: u32,
    size_bytes: usize,
}

/// Authenticated overlay notifications queued for the node event loop.
pub(crate) enum OverlayIngress {
    PeerConnected {
        node_id: String,
        connection: ConnectionId,
    },
    PeerDisconnected {
        node_id: String,
        connection: ConnectionId,
    },
    Message {
        node_id: String,
        connection: ConnectionId,
        msg: NetMessage,
    },
}

struct OverlayPeer {
    node_id: String,
    connection: ConnectionId,
    version_deadline: Option<Instant>,
}

/// Dispatch one authenticated overlay event to chat ingress or chain ingress.
///
/// Returns `false` when the chain ingress channel is closed.
async fn dispatch_overlay_event(
    event: OverlayEvent,
    chat_tx: Option<&mpsc::Sender<chat::OverlayChatDatagram>>,
    overlay_ingress_tx: &mpsc::Sender<OverlayIngress>,
    #[cfg(all(feature = "discovery-lab", target_os = "linux"))] discovery: Option<
        &discovery::Route,
    >,
) -> bool {
    #[cfg(all(feature = "discovery-lab", target_os = "linux"))]
    if let Some(route) = discovery {
        match &event {
            OverlayEvent::DataReceived {
                from_node_id,
                connection,
                payload,
            } => {
                if route.dispatch(from_node_id, *connection, payload) {
                    return true;
                }
            }
            OverlayEvent::PeerConnected(endpoint, connection) => {
                route.connected(&endpoint.node_id, *connection);
            }
            OverlayEvent::PeerDisconnected(node_id, connection) => {
                route.disconnected(node_id, *connection);
            }
            _ => {}
        }
    }
    let ingress = match event {
        OverlayEvent::PeerConnected(endpoint, connection) => {
            tracing::info!(peer = %endpoint.node_id, "Overlay: peer connected");
            OverlayIngress::PeerConnected {
                node_id: endpoint.node_id,
                connection,
            }
        }
        OverlayEvent::PeerDisconnected(node_id, connection) => {
            tracing::info!(peer = %node_id, "Overlay: peer disconnected");
            OverlayIngress::PeerDisconnected {
                node_id,
                connection,
            }
        }
        OverlayEvent::ExternalAddrDiscovered(addr) => {
            tracing::info!("Overlay: external address confirmed {}", addr);
            return true;
        }
        OverlayEvent::RelayedChat {
            from_node_id,
            payload,
        } => {
            chat::queue_relayed_chat(from_node_id, payload, chat_tx);
            return true;
        }
        OverlayEvent::DataReceived {
            from_node_id,
            connection,
            payload,
        } => match decode_overlay_message(&payload) {
            Ok(msg) => {
                chat::route_overlay_message(
                    msg,
                    from_node_id,
                    connection,
                    chat_tx,
                    overlay_ingress_tx,
                )
                .await;
                return true;
            }
            Err(e) => {
                tracing::debug!("Discarding malformed overlay P2P envelope: {}", e);
                return true;
            }
        },
    };
    if overlay_ingress_tx.send(ingress).await.is_err() {
        tracing::debug!("Overlay ingress channel closed");
        return false;
    }
    true
}

/// Maximum number of messages a single peer may send within one rate-limit
/// window before it is banned. Protects the node's event loop from flood DoS.
pub const MAX_MSGS_PER_WINDOW: u64 = 500;

/// Maximum number of bulk-data (`block`/`tx`) messages per window. The byte
/// budget below is the primary bound; this caps floods of tiny messages.
/// Sync bursts legitimately arrive in large numbers, so this is deliberately
/// far above the control budget.
pub const MAX_DATA_MSGS_PER_WINDOW: u64 = 50_000;

/// Maximum bulk-data bytes a single peer may send within one rate-limit
/// window. A 64-block sync window is ~16 KiB on this testnet and up to
/// ~128 MiB with full 2 MB blocks; 128 MiB admits a legitimate full window
/// while bounding a flood far below the old 5,000 × 2 MB message-count cap.
pub const MAX_DATA_BYTES_PER_WINDOW: u64 = 128 * 1024 * 1024;

/// Rate-limit window length in seconds.
pub const MSG_WINDOW_SECS: u64 = 10;

/// How often (seconds) to sync blocks from peers.
const SYNC_INTERVAL_SECS: u64 = 30;

/// Sync cadence while behind the network tip. A dropped round then costs
/// seconds of idle instead of a full 30s window; at tip the base cadence
/// applies so steady-state chatter is unchanged.
const FAST_SYNC_INTERVAL_SECS: u64 = 3;

/// How long to wait for the last block of an in-flight sync window before
/// clearing it and requesting a fresh window.
const SYNC_WINDOW_TIMEOUT: Duration = Duration::from_secs(30);

/// Sync tick interval for the given sync state. Pure helper for tests.
pub(crate) fn sync_interval_secs(behind: bool) -> u64 {
    if behind {
        FAST_SYNC_INTERVAL_SECS
    } else {
        SYNC_INTERVAL_SECS
    }
}

/// How often (seconds) to run peer maintenance (prune, eviction).
const PEER_MAINTENANCE_SECS: u64 = 60;

/// How often (seconds) to send keepalive pings.
const PING_INTERVAL_SECS: u64 = 120;

/// How often (seconds) to request peer addresses via PEX.
const PEX_INTERVAL_SECS: u64 = 600;

/// How often (seconds) to re-announce to the DHT.
const DHT_REANNOUNCE_SECS: u64 = 1800;

/// Number of headers to request per batch during header sync.
///
/// 500 keeps a single header response manageable on sub-1 mbit links. The
/// client retains the batch and consumes it across 64-block body windows, so
/// this does not re-request headers for every window.
const HEADERS_PER_BATCH: usize = 500;

/// Marks how far the persistent block store has caught up with the in-memory
/// chain. The node waits after each accepted block so a fast sync cannot
/// outrun the event bridge and prune the store tail before reconciliation.
#[derive(Debug, Clone, Default)]
pub struct PersistenceBarrier {
    persisted: Arc<std::sync::atomic::AtomicU32>,
}

impl PersistenceBarrier {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record that every block through `height` is durable.
    pub fn mark(&self, height: u32) {
        self.persisted
            .store(height, std::sync::atomic::Ordering::Release);
    }

    pub fn persisted(&self) -> u32 {
        self.persisted.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Wait until the store has persisted `height`, or the timeout expires.
    pub async fn wait_for(&self, height: u32, timeout: std::time::Duration) -> bool {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            if self.persisted() >= height {
                return true;
            }
            if tokio::time::Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }
}

/// Node configuration.
#[derive(Debug, Clone)]
pub struct NodeConfig {
    /// P2P listen address.
    pub listen_addr: String,
    /// Whether to enable staking.
    pub staking_enabled: bool,
    /// The staking address (must have UTXOs).
    pub staking_address: Option<String>,
    /// The WIF-encoded private key used to sign coinstake inputs.
    pub staking_wif: Option<String>,
    /// Maximum mempool size.
    pub max_mempool: usize,
    /// Additional seed nodes to connect to.
    pub extra_seeds: Vec<String>,
    /// Whether to use DHT bootstrap for peer discovery.
    pub use_dht: bool,
    /// When `true`, skip all internet bootstrap (DHT, DoH, DNS seeds, GitHub
    /// peer list) and only talk to explicitly configured `--seed` peers.
    /// Used for isolated local testnets so they never reach production seeds.
    pub isolated: bool,
    /// This node's public `ip:port`. Learned addresses matching it are
    /// filtered so the node never dials or gossips itself.
    pub public_addr: Option<std::net::SocketAddr>,
    /// Node data directory (for peer cache, chain data, etc.).
    /// Defaults to `~/.vtorrent` on all platforms.
    pub data_dir: PathBuf,
    /// Whether to start the overlay NAT traversal layer.
    pub use_overlay: bool,
    /// Whether to run DHT/GitHub/DNS bootstrap (explicit seeds still work).
    pub bootstrap_enabled: bool,
    /// Overlay UDP port (default 22526; may share the P2P TCP port number).
    pub overlay_port: u16,
    /// Advertised overlay address; bypasses STUN for LAN/container tests.
    pub overlay_advertised_addr: Option<std::net::SocketAddr>,
    /// When `true`, the node operates on the legacy testnet:
    /// - PEX accepts private/RFC1918 addresses
    /// - Looser validation rules may apply in future
    pub testnet: bool,
    /// When `true`, the node uses the public-testnet VTRP magic with the
    /// regtest fast-stake chain. PEX still accepts public addresses.
    pub public_testnet: bool,
    /// When `true`, the node operates in regtest mode:
    /// - A faucet RPC endpoint mints coins to arbitrary addresses
    pub regtest: bool,
    /// When `true` and `regtest` is also true, lower the minimum stake age
    /// to 60 seconds for rapid regtest soak testing.
    pub regtest_fast_stake: bool,
    /// Outbound routing policy for clearnet, Tor SOCKS5, and I2P SAM peers.
    pub transport: TransportConfig,
    /// Load an operator checkpoint from `<data-dir>/checkpoint.json`.
    ///
    /// Off by default so library/test constructors never read a user's home
    /// directory. Production daemon and desktop configs enable it.
    pub load_persisted_checkpoint: bool,
    /// Optional block-store persistence barrier. The daemon/Tauri mark how
    /// far the store has persisted; the node waits after each accepted block.
    pub persistence_barrier: Option<PersistenceBarrier>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CheckpointPin {
    pub height: u32,
    pub hash: [u8; 32],
    pub genesis: [u8; 32],
}

#[derive(serde::Serialize, serde::Deserialize)]
struct CheckpointFile {
    height: u32,
    hash: String,
    /// Genesis hash, so a checkpoint from another chain cannot pin this one.
    genesis: String,
}

fn checkpoint_path(data_dir: &std::path::Path) -> PathBuf {
    data_dir.join("checkpoint.json")
}

/// Read the persisted checkpoint, if one exists.
pub fn read_checkpoint(data_dir: &std::path::Path) -> Result<Option<CheckpointPin>> {
    let path = checkpoint_path(data_dir);
    let metadata = match std::fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(NodeError::Chain(format!(
                "Could not inspect checkpoint {}: {}",
                path.display(),
                error
            )))
        }
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() || metadata.len() > 4096 {
        return Err(NodeError::Chain(format!(
            "Invalid checkpoint file {}",
            path.display()
        )));
    }
    let bytes = std::fs::read(&path).map_err(|error| {
        NodeError::Chain(format!(
            "Could not read checkpoint {}: {}",
            path.display(),
            error
        ))
    })?;
    let file: CheckpointFile = serde_json::from_slice(&bytes).map_err(|error| {
        NodeError::Chain(format!("Invalid checkpoint {}: {}", path.display(), error))
    })?;
    let hash = hex::decode(&file.hash)
        .map_err(|error| NodeError::Chain(format!("Invalid checkpoint hash: {}", error)))?;
    let hash: [u8; 32] = hash
        .try_into()
        .map_err(|_| NodeError::Chain("Checkpoint hash must be 32 bytes".into()))?;
    let genesis = hex::decode(&file.genesis)
        .map_err(|error| NodeError::Chain(format!("Invalid checkpoint genesis: {}", error)))?;
    let genesis: [u8; 32] = genesis
        .try_into()
        .map_err(|_| NodeError::Chain("Checkpoint genesis must be 32 bytes".into()))?;
    Ok(Some(CheckpointPin {
        height: file.height,
        hash,
        genesis,
    }))
}

/// Persist the operator checkpoint so a restart without the CLI flag keeps it.
pub fn persist_checkpoint(
    data_dir: &std::path::Path,
    height: u32,
    hash: [u8; 32],
    genesis: [u8; 32],
) -> Result<()> {
    std::fs::create_dir_all(data_dir)
        .map_err(|error| NodeError::Chain(format!("Could not create data directory: {}", error)))?;
    let path = checkpoint_path(data_dir);
    let bytes = serde_json::to_vec_pretty(&CheckpointFile {
        height,
        hash: hex::encode(hash),
        genesis: hex::encode(genesis),
    })
    .map_err(|error| NodeError::Chain(format!("Could not encode checkpoint: {}", error)))?;
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let tmp = path.with_extension(format!("tmp.{}.{}", std::process::id(), nanos));
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)
            .map_err(|error| NodeError::Chain(format!("Could not write checkpoint: {}", error)))?;
        file.write_all(&bytes)
            .and_then(|_| file.sync_all())
            .map_err(|error| NodeError::Chain(format!("Could not sync checkpoint: {}", error)))?;
    }
    #[cfg(not(unix))]
    {
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
            .map_err(|error| NodeError::Chain(format!("Could not write checkpoint: {}", error)))?;
        file.write_all(&bytes)
            .and_then(|_| file.sync_all())
            .map_err(|error| NodeError::Chain(format!("Could not sync checkpoint: {}", error)))?;
    }
    std::fs::rename(&tmp, &path).map_err(|error| {
        let _ = std::fs::remove_file(&tmp);
        NodeError::Chain(format!("Could not install checkpoint: {}", error))
    })?;
    #[cfg(unix)]
    if let Some(parent) = path.parent() {
        if let Ok(dir) = std::fs::File::open(parent) {
            let _ = dir.sync_all();
        }
    }
    Ok(())
}

fn apply_persisted_checkpoint(config: &NodeConfig, chain: &mut Chain) -> Result<()> {
    if !config.load_persisted_checkpoint || chain.checkpoint().is_some() {
        return Ok(());
    }
    if let Some(pin) = read_checkpoint(&config.data_dir)? {
        if pin.genesis != chain.genesis_block().hash() {
            return Err(NodeError::Chain(
                "Persisted checkpoint belongs to a different genesis".into(),
            ));
        }
        chain.set_checkpoint(pin.height, pin.hash)?;
        tracing::info!(
            height = pin.height,
            hash = %hex::encode(pin.hash),
            "Loaded persisted checkpoint"
        );
    }
    Ok(())
}

impl Default for NodeConfig {
    fn default() -> Self {
        Self {
            listen_addr: format!("0.0.0.0:{}", DEFAULT_PORT),
            staking_enabled: false,
            staking_address: None,
            staking_wif: None,
            max_mempool: 10_000,
            extra_seeds: Vec::new(),
            use_dht: true,
            isolated: false,
            public_addr: None,
            data_dir: default_data_dir(),
            use_overlay: true,
            bootstrap_enabled: true,
            overlay_port: 22526,
            overlay_advertised_addr: None,
            testnet: false,
            public_testnet: false,
            regtest: false,
            regtest_fast_stake: false,
            transport: TransportConfig::default(),
            load_persisted_checkpoint: false,
            persistence_barrier: None,
        }
    }
}

/// Returns the default node data directory (`~/.vtorrent`).
fn default_data_dir() -> PathBuf {
    dirs_home().join(".vtorrent")
}

/// Cross-platform home directory lookup.
fn dirs_home() -> PathBuf {
    // Try $HOME first, then fall back to current directory
    std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("."))
}

/// The vTorrent node.
pub struct Node {
    pub(crate) chain: Arc<Mutex<Chain>>,
    pub(crate) mempool: Arc<Mutex<Mempool>>,
    pub(crate) peer_manager: PeerManager,
    staking: Option<StakingEngine>,
    config: NodeConfig,
    overlay: Option<Overlay>,
    /// Authenticated overlay events awaiting centralized P2P dispatch.
    overlay_rx: mpsc::Receiver<OverlayIngress>,
    overlay_tx: mpsc::Sender<OverlayIngress>,
    /// Bounded ingress for authenticated overlay chat datagrams.
    chat_tx: Option<mpsc::Sender<OverlayChatDatagram>>,
    /// Publishes the overlay transport handle once overlay startup settles.
    chat_overlay_tx: Option<watch::Sender<Option<ChatOverlay>>>,
    #[cfg(all(feature = "discovery-lab", target_os = "linux"))]
    discovery: Option<discovery::Route>,
    /// Candidate sender for the overlay discovery scheduler.
    pub(crate) overlay_candidate_tx:
        Option<mpsc::Sender<crate::node::overlay_discovery::OverlayCandidate>>,
    /// Background overlay discovery tasks, aborted when the node stops.
    overlay_tasks: Vec<tokio::task::JoinHandle<()>>,
    /// Overlay peer identity by its internal virtual socket key.
    overlay_peers: HashMap<std::net::SocketAddr, OverlayPeer>,
    /// Optional event sender — when set, the node emits live events to subscribers.
    event_tx: Option<EventSender>,
    /// Per-peer compact block relay state (BIP-152).
    pub(crate) compact_peers:
        std::collections::HashMap<std::net::SocketAddr, CompactBlockPeerState>,
    /// Last detached DHT bootstrap, so an empty DHT cannot stall every tick.
    last_dht_bootstrap: Option<std::time::Instant>,
    /// Partial compact blocks awaiting `blocktxn` responses (BIP-152).
    /// Keyed by block hash; populated when `cmpctblock` reports missing txs.
    pub(crate) pending_compact_blocks: HashMap<[u8; 32], CmpctBlockMsg>,
    pub(crate) orphan_blocks: HashMap<[u8; 32], OrphanBlock>,
    pub(crate) orphan_order: VecDeque<[u8; 32]>,
    pub(crate) orphan_bytes: usize,
    pub(crate) stake_proofs: Arc<RwLock<HashMap<[u8; 32], StakeProof>>>,
    pub(crate) proof_budget: proof_service::ProofBudget,
    pub(crate) proof_retries: proof_retry::ProofRetries,
    /// Per-peer minimum fee rate (from feefilter messages), satoshis per 1000 bytes.
    pub(crate) peer_fee_filters: std::collections::HashMap<std::net::SocketAddr, u64>,
    /// Per-peer last-seen ping nonce (for pong matching).
    pub(crate) peer_ping_nonces: std::collections::HashMap<std::net::SocketAddr, u64>,
    /// Per-peer message counts for flood rate limiting: (count, window start).
    pub(crate) peer_msg_counts: std::collections::HashMap<std::net::SocketAddr, (u64, u64)>,
    /// Per-peer bulk-data (`block`/`tx`) counts for the higher data budget.
    pub(crate) peer_data_msg_counts: std::collections::HashMap<std::net::SocketAddr, (u64, u64)>,
    /// Per-peer bulk-data bytes for the bulk byte budget.
    pub(crate) peer_data_bytes: std::collections::HashMap<std::net::SocketAddr, (u64, u64)>,
    /// End hash and start time of the sync window currently in flight.
    ///
    /// Only one 64-block body window is requested at a time. Extra header
    /// batches from other peers are ignored until it completes or times out,
    /// which avoids downloading the same window from every seed.
    pub(crate) sync_window: Option<([u8; 32], std::time::Instant)>,
    /// Unknown, contiguous block hashes from the last accepted header batch.
    /// Consumed 64 at a time so a slow link does not re-fetch 2,000 headers
    /// for every body window.
    pub(crate) pending_headers: std::collections::VecDeque<[u8; 32]>,
    /// Peer that supplied `pending_headers`.
    pub(crate) pending_peer: Option<std::net::SocketAddr>,
    /// Per-peer `overlayaddr` counts for the dedicated PEX budget.
    pub(crate) peer_overlay_addr_counts:
        std::collections::HashMap<std::net::SocketAddr, (u64, u64)>,
    /// Per-peer advertised protocol version. Completed live handshakes always
    /// use the current hard-boundary protocol version.
    /// Unknown commands are ignored to allow rolling upgrades.
    pub(crate) peer_versions: std::collections::HashMap<std::net::SocketAddr, u32>,
    /// Shared DEX order book (set by the daemon; used for gossip).
    pub(crate) order_book: Option<Arc<RwLock<SwapOrderBook>>>,
    /// Order IDs already seen via gossip, for deduplication.
    pub(crate) seen_orders: HashSet<[u8; 32]>,
    /// Per-peer count of addresses accepted from PEX, and the window start.
    ///
    /// A single peer could otherwise fill the 10k-entry address book and
    /// evict legitimate entries (a single-peer eclipse). Each peer may
    /// contribute at most `PEX_PER_PEER_QUOTA` addresses per window.
    pub(crate) pex_contributions: std::collections::HashMap<IpAddr, (u32, std::time::Instant)>,
    /// Per-peer bytes served via `getdata`, and the window start.
    ///
    /// A small `getdata` (500 items, ~16 KB) can request up to 500 blocks
    /// (~1 GB out at 2 MB blocks), so the message-count limiter alone does not bound
    /// egress. Each peer gets a byte budget per window.
    pub(crate) peer_served_bytes: std::collections::HashMap<SocketAddr, (u64, std::time::Instant)>,
    /// Per-peer `getaddr` responses in the current hour. `addr` responses can
    /// be far larger than a getdata block, so they share the same egress
    /// concern and need their own small allowance.
    pub(crate) peer_addr_served: std::collections::HashMap<IpAddr, (u32, std::time::Instant)>,
    /// Receiver for locally-submitted transactions (from RPC/wallet).
    /// When a transaction is placed here, the node broadcasts it to all peers.
    tx_submit_rx: mpsc::Receiver<Transaction>,
    /// Cooperative stop signal and its latched flag.
    stop_tx: Option<tokio::sync::watch::Sender<bool>>,
    stop_rx: tokio::sync::watch::Receiver<bool>,
    /// Sender half — cloned and given to AppState so RPC can inject transactions.
    tx_submit_tx: mpsc::Sender<Transaction>,
    /// Receiver for locally-minted blocks (from the regtest faucet).
    /// When a block is placed here, the node announces it to all peers.
    block_submit_rx: mpsc::Receiver<Block>,
    /// Signed order announcements from RPC/desktop, gossiped to peers.
    order_submit_rx: mpsc::Receiver<crate::atomic_swap::OrderAnnouncement>,
    /// Sender half — cloned and given to AppState so the faucet can inject blocks.
    block_submit_tx: mpsc::Sender<Block>,
    order_submit_tx: mpsc::Sender<crate::atomic_swap::OrderAnnouncement>,
    /// Receiver for runtime staking control commands (from RPC/tauri).
    staking_rx: mpsc::Receiver<StakingCommand>,
    /// Sender half — cloned and given to AppState to start/stop staking at runtime.
    staking_control_tx: mpsc::Sender<StakingCommand>,
}

use overlay::*;

fn configured_network_magic(config: &NodeConfig) -> [u8; 4] {
    if config.public_testnet {
        PUBLIC_TESTNET_NETWORK_MAGIC
    } else if config.testnet {
        TESTNET_NETWORK_MAGIC
    } else {
        NETWORK_MAGIC
    }
}

impl Node {
    /// Create a new node.
    pub fn new(config: NodeConfig) -> Result<Self> {
        let mut chain = if config.regtest && config.regtest_fast_stake {
            Chain::new_regtest_fast()?
        } else if config.regtest {
            Chain::new_regtest()?
        } else {
            Chain::new()?
        };
        apply_persisted_checkpoint(&config, &mut chain)?;
        let best_height = chain.best_height();
        let mempool = Mempool::new(config.max_mempool);
        let mut peer_manager = PeerManager::with_transport_config_magic(
            best_height,
            &config.listen_addr,
            configured_network_magic(&config),
            config.testnet,
            config.transport.clone(),
        );
        if let Some(public) = config.public_addr {
            peer_manager.set_public_addr(public);
        }
        let (tx_submit_tx, tx_submit_rx) = mpsc::channel(256);
        let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
        let (order_submit_tx, order_submit_rx) = mpsc::channel(64);
        let (overlay_tx, overlay_rx) = mpsc::channel(256);

        let staking = if config.staking_enabled {
            config.staking_address.as_ref().map(|addr| {
                let fast = config.regtest && config.regtest_fast_stake;
                match &config.staking_wif {
                    Some(wif) if fast => StakingEngine::with_wif_fast(addr.clone(), wif.clone()),
                    Some(wif) => StakingEngine::with_wif(addr.clone(), wif.clone()),
                    None if fast => StakingEngine::new_fast(addr.clone()),
                    None => StakingEngine::new(addr.clone()),
                }
            })
        } else {
            None
        };

        let (block_submit_tx, block_submit_rx) = mpsc::channel(64);
        let (staking_control_tx, staking_rx) = mpsc::channel(16);

        Ok(Self {
            chain: Arc::new(Mutex::new(chain)),
            mempool: Arc::new(Mutex::new(mempool)),
            peer_manager,
            staking,
            config,
            overlay: None,
            overlay_rx,
            overlay_tx,
            chat_tx: None,
            chat_overlay_tx: None,
            #[cfg(all(feature = "discovery-lab", target_os = "linux"))]
            discovery: None,
            overlay_candidate_tx: None,
            overlay_tasks: Vec::new(),
            overlay_peers: HashMap::new(),
            event_tx: None,
            compact_peers: std::collections::HashMap::new(),
            last_dht_bootstrap: None,
            pending_compact_blocks: HashMap::new(),
            orphan_blocks: HashMap::new(),
            orphan_order: VecDeque::new(),
            orphan_bytes: 0,
            stake_proofs: Arc::new(RwLock::new(HashMap::new())),
            proof_budget: proof_service::ProofBudget::default(),
            proof_retries: proof_retry::ProofRetries::default(),
            peer_fee_filters: std::collections::HashMap::new(),
            peer_ping_nonces: std::collections::HashMap::new(),
            peer_msg_counts: std::collections::HashMap::new(),
            peer_data_msg_counts: std::collections::HashMap::new(),
            peer_data_bytes: std::collections::HashMap::new(),
            sync_window: None,
            pending_headers: std::collections::VecDeque::new(),
            pending_peer: None,
            peer_overlay_addr_counts: std::collections::HashMap::new(),
            peer_versions: std::collections::HashMap::new(),
            order_book: None,
            seen_orders: HashSet::new(),
            pex_contributions: std::collections::HashMap::new(),
            peer_served_bytes: std::collections::HashMap::new(),
            peer_addr_served: std::collections::HashMap::new(),
            tx_submit_rx,
            tx_submit_tx,
            stop_tx: Some(stop_tx),
            stop_rx,
            block_submit_rx,
            block_submit_tx,
            order_submit_rx,
            order_submit_tx,
            staking_rx,
            staking_control_tx,
        })
    }

    /// Create a new node with a pre-loaded chain (e.g. loaded from BlockStore on disk).
    ///
    /// This is used by `vtorrent-daemon` when resuming from a persisted chain state
    /// rather than starting from genesis.
    pub fn new_with_chain(config: NodeConfig, mut chain: Chain) -> Result<Self> {
        apply_persisted_checkpoint(&config, &mut chain)?;
        let best_height = chain.best_height();
        let mempool = Mempool::new(config.max_mempool);
        let mut peer_manager = PeerManager::with_transport_config_magic(
            best_height,
            &config.listen_addr,
            configured_network_magic(&config),
            config.testnet,
            config.transport.clone(),
        );
        if let Some(public) = config.public_addr {
            peer_manager.set_public_addr(public);
        }
        let (tx_submit_tx, tx_submit_rx) = mpsc::channel(256);
        let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
        let (order_submit_tx, order_submit_rx) = mpsc::channel(64);
        let (overlay_tx, overlay_rx) = mpsc::channel(256);

        let staking = if config.staking_enabled {
            config.staking_address.as_ref().map(|addr| {
                let fast = config.regtest && config.regtest_fast_stake;
                match &config.staking_wif {
                    Some(wif) if fast => StakingEngine::with_wif_fast(addr.clone(), wif.clone()),
                    Some(wif) => StakingEngine::with_wif(addr.clone(), wif.clone()),
                    None if fast => StakingEngine::new_fast(addr.clone()),
                    None => StakingEngine::new(addr.clone()),
                }
            })
        } else {
            None
        };

        let (block_submit_tx, block_submit_rx) = mpsc::channel(64);
        let (staking_control_tx, staking_rx) = mpsc::channel(16);

        Ok(Self {
            chain: Arc::new(Mutex::new(chain)),
            mempool: Arc::new(Mutex::new(mempool)),
            peer_manager,
            staking,
            config,
            overlay: None,
            overlay_rx,
            overlay_tx,
            chat_tx: None,
            chat_overlay_tx: None,
            #[cfg(all(feature = "discovery-lab", target_os = "linux"))]
            discovery: None,
            overlay_candidate_tx: None,
            overlay_tasks: Vec::new(),
            overlay_peers: HashMap::new(),
            event_tx: None,
            compact_peers: std::collections::HashMap::new(),
            last_dht_bootstrap: None,
            pending_compact_blocks: HashMap::new(),
            orphan_blocks: HashMap::new(),
            orphan_order: VecDeque::new(),
            orphan_bytes: 0,
            stake_proofs: Arc::new(RwLock::new(HashMap::new())),
            proof_budget: proof_service::ProofBudget::default(),
            proof_retries: proof_retry::ProofRetries::default(),
            peer_fee_filters: std::collections::HashMap::new(),
            peer_ping_nonces: std::collections::HashMap::new(),
            peer_msg_counts: std::collections::HashMap::new(),
            peer_data_msg_counts: std::collections::HashMap::new(),
            peer_data_bytes: std::collections::HashMap::new(),
            sync_window: None,
            pending_headers: std::collections::VecDeque::new(),
            pending_peer: None,
            peer_overlay_addr_counts: std::collections::HashMap::new(),
            peer_versions: std::collections::HashMap::new(),
            order_book: None,
            seen_orders: HashSet::new(),
            pex_contributions: std::collections::HashMap::new(),
            peer_served_bytes: std::collections::HashMap::new(),
            peer_addr_served: std::collections::HashMap::new(),
            tx_submit_rx,
            tx_submit_tx,
            stop_tx: Some(stop_tx),
            stop_rx,
            block_submit_rx,
            block_submit_tx,
            order_submit_rx,
            order_submit_tx,
            staking_rx,
            staking_control_tx,
        })
    }

    /// Returns a clone of the Arc wrapping the chain Mutex.
    /// Used by vtorrent-daemon to share the live chain with the RPC server.
    pub fn chain_arc(&self) -> Arc<Mutex<Chain>> {
        Arc::clone(&self.chain)
    }

    /// Returns a clone of the Arc wrapping the ban manager.
    /// Used to share operator unban access with the RPC server.
    pub fn ban_manager_handle(&self) -> Arc<RwLock<vtorrent_p2p::ban_manager::BanManager>> {
        Arc::clone(&self.peer_manager.ban_manager)
    }

    /// Returns a clone of the Arc wrapping the mempool Mutex.
    /// Used by vtorrent-daemon to share the live mempool with the RPC server.
    pub fn mempool_arc(&self) -> Arc<Mutex<Mempool>> {
        Arc::clone(&self.mempool)
    }

    pub fn stake_proofs_arc(&self) -> Arc<RwLock<HashMap<[u8; 32], StakeProof>>> {
        Arc::clone(&self.stake_proofs)
    }

    pub(crate) async fn cache_stake_proof(&self, block_hash: [u8; 32], proof: StakeProof) {
        let mut proofs = self.stake_proofs.write().await;
        if proofs.len() >= MAX_CACHED_STAKE_PROOFS && !proofs.contains_key(&block_hash) {
            if let Some(old) = proofs.keys().next().copied() {
                proofs.remove(&old);
            }
        }
        proofs.insert(block_hash, proof);
    }

    pub(crate) async fn cache_canonical_stake_proof(
        &self,
        block_hash: [u8; 32],
        proof: StakeProof,
    ) -> Option<StakeProof> {
        let chain = self.chain.lock().await;
        if chain
            .block_height(&block_hash)
            .is_none_or(|height| chain.block_hash_at_height(height) != Some(block_hash))
        {
            self.stake_proofs.write().await.remove(&block_hash);
            return None;
        }
        if !chain.stake_proof_matches(&block_hash, &proof) {
            return None;
        }
        self.cache_stake_proof(block_hash, proof.clone()).await;
        drop(chain);
        Some(proof)
    }

    /// Attach an event sender so the node can emit live events to subscribers.
    /// Call this before `start()` — typically done by `vtorrent-daemon` to bridge
    /// the node event channel to the RPC WebSocket broadcaster.
    pub fn set_event_sender(&mut self, tx: EventSender) {
        self.event_tx = Some(tx);
    }

    /// Enable overlay chat ingress and publish the overlay transport handle.
    ///
    /// Call before `start()`: the returned receiver drains authenticated
    /// `"chat"` overlay datagrams and the watch resolves to `Some` when the
    /// overlay is running or `None` if it is disabled or fails to start.
    pub fn enable_chat(
        &mut self,
    ) -> (
        mpsc::Receiver<OverlayChatDatagram>,
        watch::Receiver<Option<ChatOverlay>>,
    ) {
        let (chat_tx, chat_rx) = mpsc::channel(chat::CHAT_INGRESS_CAPACITY);
        let (chat_overlay_tx, chat_overlay_rx) = watch::channel(None);
        self.chat_tx = Some(chat_tx);
        self.chat_overlay_tx = Some(chat_overlay_tx);
        (chat_rx, chat_overlay_rx)
    }

    fn publish_chat_overlay(&self, overlay: Option<ChatOverlay>) {
        if let Some(tx) = &self.chat_overlay_tx {
            let _ = tx.send(overlay);
        }
    }

    /// Attach the shared DEX order book so the node can gossip orders.
    pub fn set_order_book(&mut self, order_book: Arc<RwLock<SwapOrderBook>>) {
        self.order_book = Some(order_book);
    }

    /// Broadcast a signed order announcement to all connected peers.
    ///
    /// The maker signs the terms with the order's own key, so a receiving peer
    /// can prove the announcement came from `maker_address`.
    pub async fn broadcast_order(
        &mut self,
        order: &crate::atomic_swap::SwapOrder,
        maker_key: &vtorrent_core::keys::PrivateKey,
    ) {
        let mut ann = OrderAnnouncement::from_order(order);
        if ann.sign(maker_key).is_err() {
            tracing::warn!("Could not sign the order announcement; not broadcasting");
            return;
        }
        self.seen_orders.insert(order.order_id);
        let payload = if self.peer_versions.values().any(|v| is_v2_peer(*v)) {
            encode_v2(&ann).unwrap_or_else(|e| {
                tracing::warn!("Failed to bincode order announcement: {}", e);
                Vec::new()
            })
        } else {
            match serde_json::to_vec(&ann) {
                Ok(p) => p,
                Err(e) => {
                    tracing::warn!("Failed to serialize order announcement: {}", e);
                    return;
                }
            }
        };
        // Empty payload means serialization failed — skip broadcast
        if payload.is_empty() {
            return;
        }
        self.peer_manager
            .broadcast(NetMessage::new("dexorder", payload))
            .await;
    }

    /// Returns a cloned sender that can be used to submit locally-created
    /// transactions (e.g. from the RPC wallet) into the node's event loop.
    /// The node will add them to the mempool and broadcast an `inv` to peers.
    /// Sender for signed DEX announcements to gossip.
    pub fn order_submit_sender(&self) -> mpsc::Sender<crate::atomic_swap::OrderAnnouncement> {
        self.order_submit_tx.clone()
    }

    pub fn tx_submit_sender(&self) -> mpsc::Sender<Transaction> {
        self.tx_submit_tx.clone()
    }

    /// Returns a cloned sender that can be used to submit locally-minted
    /// blocks (e.g. from the regtest faucet) into the node's event loop.
    /// The node will announce them to peers via an `inv`.
    pub fn block_submit_sender(&self) -> mpsc::Sender<Block> {
        self.block_submit_tx.clone()
    }

    /// Returns a cloned sender used to enable/disable staking at runtime.
    /// Commands are processed in the node's event loop, updating the staking
    /// engine without restarting the node.
    pub fn staking_control(&self) -> mpsc::Sender<StakingCommand> {
        self.staking_control_tx.clone()
    }

    /// Emit an event to all subscribers (best-effort; silently drops if no subscribers).
    pub(crate) fn emit(&self, event: NodeEvent) {
        if let Some(tx) = &self.event_tx {
            let _ = tx.send(std::sync::Arc::new(event));
        }
    }

    /// Returns the path to the peer address book cache file.
    fn peers_cache_path(&self) -> PathBuf {
        self.config.data_dir.join("peers.dat")
    }

    /// A handle that asks the running node to leave its event loop.
    pub fn stop_handle(&self) -> tokio::sync::watch::Sender<bool> {
        self.stop_tx
            .clone()
            .expect("node stop channel is initialised at construction")
    }

    pub async fn bind_listener(&mut self) -> Result<()> {
        self.peer_manager.bind_listener().await.map_err(|e| {
            NodeError::Chain(format!(
                "P2P start failed on {}: {e}",
                self.config.listen_addr
            ))
        })
    }

    async fn start_network(&mut self) -> Result<()> {
        tracing::info!("Starting vTorrent node on {}", self.config.listen_addr);

        // Ensure data directory exists
        if let Err(e) = std::fs::create_dir_all(&self.config.data_dir) {
            tracing::warn!(
                "Could not create data dir {:?}: {}",
                self.config.data_dir,
                e
            );
        }

        // ── Stage 0: Load peer cache from previous run (instant warm start) ──
        let cache_path = self.peers_cache_path();
        match self.peer_manager.addr_book.load(&cache_path) {
            Ok(n) if n > 0 => {
                tracing::info!("Warm start: {} peers loaded from cache", n);
                // Immediately try cached peers before doing any network bootstrap
                let candidates = self.peer_manager.get_peer_candidates(TARGET_OUTBOUND);
                for addr in candidates {
                    let _ = self
                        .peer_manager
                        .try_dial_addr_with_source(
                            addr,
                            vtorrent_p2p::peer_manager::DialSource::Pex,
                        )
                        .await;
                }
            }
            Ok(_) => tracing::info!("No peer cache found — cold start"),
            Err(e) => tracing::warn!("Could not load peer cache: {}", e),
        }

        // Start P2P listener
        if let Err(e) = self.peer_manager.start().await {
            self.publish_chat_overlay(None);
            return Err(NodeError::Chain(format!("P2P start failed: {}", e)));
        }

        // ── Stage 0.5: Start the overlay NAT traversal layer ─────────────────
        if self.config.use_overlay && !self.config.isolated {
            self.start_overlay().await;
        } else {
            self.publish_chat_overlay(None);
        }

        // ── Stage 1: DHT + Cloudflare DoH in parallel (decentralized) ────────
        if self.config.bootstrap_enabled && self.config.use_dht && !self.config.isolated {
            self.bootstrap_via_dht().await;
            self.last_dht_bootstrap = Some(std::time::Instant::now());
        }

        // ── Stage 2: Explicitly configured extra seeds ────────────────────────
        if !self.config.extra_seeds.is_empty() {
            self.connect_to_extra_seeds().await;
        }

        // ── Stage 3: GitHub-hosted peer list (if still no peers) ─────────────
        if self.config.bootstrap_enabled
            && !self.config.isolated
            && self.peer_manager.peer_count() == 0
        {
            tracing::info!("No peers yet — trying GitHub bootstrap peer list...");
            self.bootstrap_via_github().await;
        }

        // ── Stage 4: Legacy DNS seeds (absolute last resort) ──────────────────
        if self.config.bootstrap_enabled
            && !self.config.isolated
            && self.peer_manager.peer_count() == 0
        {
            tracing::warn!("No peers found via any decentralized source, trying legacy DNS seeds");
            self.connect_to_dns_seeds().await;
        }
        Ok(())
    }

    /// Start the node and release its listeners before returning.
    pub async fn start(&mut self) -> Result<()> {
        let result = self.run_until_stopped().await;
        #[cfg(all(feature = "discovery-lab", target_os = "linux"))]
        self.stop_discovery_fixture().await;
        self.peer_manager.stop_listening().await;
        result
    }

    async fn run_until_stopped(&mut self) -> Result<()> {
        let mut stop = self.stop_rx.clone();
        tokio::select! {
            biased;
            _ = stop.wait_for(|stopped| *stopped) => {
                self.publish_chat_overlay(None);
                return Ok(());
            }
            result = self.start_network() => result?,
        }
        // Periodic timers. Start fast: the handshake getheaders may arrive
        // before the first peer's advertised height is recorded, and a slow
        // client must not wait 30 s between 64-block sync windows.
        let mut sync_ticker = interval(Duration::from_secs(FAST_SYNC_INTERVAL_SECS));
        let stake_tick_secs = if self.config.regtest && self.config.regtest_fast_stake {
            1
        } else {
            TARGET_BLOCK_TIME
        };
        let mut stake_ticker = interval(Duration::from_secs(stake_tick_secs));
        let mut peer_ticker = interval(Duration::from_secs(PEER_MAINTENANCE_SECS));
        let mut ping_ticker = interval(Duration::from_secs(PING_INTERVAL_SECS));
        let mut pex_ticker = interval(Duration::from_secs(PEX_INTERVAL_SECS));
        let mut dht_ticker = interval(Duration::from_secs(DHT_REANNOUNCE_SECS));
        let mut overlay_addr_ticker = interval(Duration::from_secs(600));
        let mut overlay_handshake_ticker = interval(Duration::from_secs(1));
        let mut proof_retry_at = std::time::Instant::now();

        loop {
            if *self.stop_rx.borrow() {
                tracing::info!("Node stop requested; leaving the event loop");
                break;
            }
            tokio::select! {
                // Cooperative stop: a Tauri or daemon caller can ask the node
                // to release its listeners and locks without restarting.
                changed = self.stop_rx.changed() => {
                    if changed.is_ok() && *self.stop_rx.borrow() {
                        tracing::info!("Node stop requested; leaving the event loop");
                        break;
                    }
                }
                // Poll peer events every 100ms
                _ = tokio::time::sleep(Duration::from_millis(100)) => {
                    let best_height = {
                        let chain = self.chain.lock().await;
                        chain.best_height()
                    };
                    self.peer_manager.set_best_height(best_height);
                    let events = self.peer_manager.process_events().await;
                    for event in events {
                        if let Err(e) = self.handle_peer_event(event).await {
                            tracing::warn!("Peer event error: {}", e);
                        }
                    }
                    let now = std::time::Instant::now();
                    if now >= proof_retry_at {
                        self.retry_stake_proofs(now).await;
                        proof_retry_at = std::time::Instant::now() + Duration::from_secs(1);
                    }
                }

                _ = overlay_handshake_ticker.tick() => self.expire_overlay_handshakes(Instant::now()).await,
                // Authenticated overlay payloads share the same protocol handler as TCP peers.
                Some(ingress) = self.overlay_rx.recv() => {
                    if let Err(e) = self.handle_overlay_ingress(ingress).await {
                        tracing::warn!("Overlay peer event error: {}", e);
                    }
                }

                // Periodic sync
                _ = sync_ticker.tick() => {
                    self.request_blocks_from_peers().await;
                    let our_height = { self.chain.lock().await.best_height() };
                    let behind = self.peer_manager.network_best_height() > our_height
                        || self.peer_manager.peer_count() == 0;
                    let secs = sync_interval_secs(behind);
                    sync_ticker = interval_at(
                        Instant::now() + Duration::from_secs(secs),
                        Duration::from_secs(secs),
                    );
                }

                // Periodic staking attempt
                _ = stake_ticker.tick() => {
                    if self.staking.is_some() {
                        if let Err(e) = self.attempt_stake().await {
                            tracing::debug!("Stake attempt: {}", e);
                        }
                    }
                }

                // Periodic peer maintenance
                _ = peer_ticker.tick() => {
                    self.maintain_peers().await;
                    let height = {
                        let chain = self.chain.lock().await;
                        chain.best_height()
                    };
                    let mp_size = {
                        let mp = self.mempool.lock().await;
                        mp.size()
                    };
                    tracing::info!(
                        "Peers: {} | Height: {} | Mempool: {} txs | AddrBook: {}",
                        self.peer_manager.peer_count(),
                        height,
                        mp_size,
                        self.peer_manager.addr_book.len()
                    );
                    // Persist address book to disk every minute
                    let cache_path = self.peers_cache_path();
                    if let Err(e) = self.peer_manager.addr_book.save(&cache_path) {
                        tracing::debug!("Could not save peer cache: {}", e);
                    }
                }

                // Keepalive: send ping to all connected peers every 2 minutes
                _ = ping_ticker.tick() => {
                    self.send_keepalive_pings().await;
                }

                // PEX: periodically send getaddr and self-announce
                _ = pex_ticker.tick() => {
                    self.do_pex_maintenance().await;
                    // Prune expired bans and decay misbehaviour scores.
                    // Without this the ban manager's maps grow without bound
                    // (remote-triggerable memory exhaustion via IP rotation).
                    self.peer_manager.prune_bans().await;
                }

                Some(ann) = self.order_submit_rx.recv() => {
                    if ann.verify() {
                        let payload = match serde_json::to_vec(&ann) {
                            Ok(payload) => payload,
                            Err(error) => {
                                tracing::warn!("Could not serialize DEX announcement: {}", error);
                                Vec::new()
                            }
                        };
                        if !payload.is_empty() {
                            self.peer_manager
                                .broadcast(NetMessage::new("dexorder", payload))
                                .await;
                        }
                    } else {
                        tracing::warn!("Refusing to gossip an unsigned DEX announcement");
                    }
                }

                // Re-share overlay endpoints with handshaken peers.
                _ = overlay_addr_ticker.tick() => {
                    if self.overlay.is_some() {
                        let peers: Vec<_> = self.peer_versions.keys().copied().collect();
                        for peer in peers {
                            self.send_overlay_addrs(peer).await;
                        }
                    }
                }

                // DHT: periodically re-announce ourselves
                _ = dht_ticker.tick() => {
                    if self.config.use_dht && !self.config.isolated {
                        self.dht_announce().await;
                    }
                }
                // Locally-submitted transactions from RPC/wallet
                Some(tx) = self.tx_submit_rx.recv() => {
                    let txid = tx.txid();
                    let size_bytes = tx.serialized_size();
                    // Route through admit_with_chain_fee like the P2P path:
                    // add_transaction would trust tx.fee_sats() (which assumes
                    // every input is worth 100k sats, fabricating fees) and
                    // skip script verification entirely.
                    let admission_fee = {
                        let chain = self.chain.lock().await;
                        let mut mp = self.mempool.lock().await;
                        let already_admitted = mp.get_transaction(&txid).is_some();
                        match mp.admit_with_chain_fee(&chain, tx) {
                            Ok(fee) => Some((fee, already_admitted)),
                            Err(e) => {
                                tracing::warn!(
                                    txid = %hex::encode(txid),
                                    "Local tx submission rejected: {}",
                                    e
                                );
                                None
                            }
                        }
                    };
                    if let Some((fee_sats, already_admitted)) = admission_fee {
                        if !already_admitted {
                            self.emit(NodeEvent::TxUnconfirmed { txid, fee_sats, size_bytes });
                        }
                        let inv_msg = InvMsg {
                            items: vec![InvItem {
                                inv_type: InvType::Transaction,
                                hash: txid,
                            }],
                        };
                        let payload = if self.peer_versions.values().any(|v| is_v2_peer(*v)) {
                            encode_v2(&inv_msg).unwrap_or_else(|e| {
                                tracing::warn!("Failed to bincode inv: {}", e);
                                Vec::new()
                            })
                        } else {
                            match serde_json::to_vec(&inv_msg) {
                                Ok(p) => p,
                                Err(e) => {
                                    tracing::warn!("Failed to serialize inv message: {}", e);
                                    Vec::new()
                                }
                            }
                        };
                        if !payload.is_empty() {
                            self.peer_manager.broadcast(
                                NetMessage::new("inv", payload)
                            ).await;
                            tracing::info!(
                                "Local tx {} announced to peers",
                                hex::encode(txid)
                            );
                        }
                    }
                }
                // Locally-minted blocks from the regtest faucet
                Some(block) = self.block_submit_rx.recv() => {
                    let block_hash = block.hash();
                    // Faucet blocks are minted directly into the chain via
                    // Chain::mint_to_address. Emit the NewBlock event so the
                    // daemon's event bridge persists them to the block store —
                    // without this, faucet blocks exist only in memory and the
                    // store replay fails on restart (height gap → truncation).
                    {
                        let chain = self.chain.lock().await;
                        let height = chain.block_height(&block_hash).unwrap_or(0);
                        let chain_ref = &*chain;
                        let utxos_added: Vec<crate::chain::Utxo> = block
                            .transactions
                            .iter()
                            .flat_map(|tx| {
                                let txid = tx.txid();
                                tx.outputs.iter().enumerate().filter_map(move |(vout, _)| {
                                    let vout = vout as u32;
                                    chain_ref.get_utxo(&txid, vout).map(|u| Utxo {
                                        txid,
                                        vout,
                                        value: u.value,
                                        script_pubkey: u.script_pubkey.clone(),
                                        height,
                                        timestamp: u.timestamp,
                                    })
                                })
                            })
                            .collect();
                        let utxos_removed: Vec<([u8; 32], u32)> = block
                            .transactions
                            .iter()
                            .flat_map(|tx| {
                                tx.inputs
                                    .iter()
                                    .map(|i| (i.prev_txid, i.prev_vout))
                            })
                            .collect();
                        let claimed = block
                            .transactions
                            .iter()
                            .filter_map(|tx| tx.claim_address.clone())
                            .collect();
                        self.emit(NodeEvent::NewBlock {
                            height,
                            hash: block_hash,
                            tx_count: block.transactions.len(),
                            timestamp: block.header.timestamp,
                            size_bytes: serde_json::to_vec(&block).map(|v| v.len()).unwrap_or(0),
                            block: std::sync::Arc::new(block.clone()),
                            utxos_added,
                            utxos_removed,
                            claimed_addresses: claimed,
                        });
                    }
                    let inv_msg = InvMsg {
                        items: vec![InvItem {
                            inv_type: InvType::Block,
                            hash: block_hash,
                        }],
                    };
                    let payload = if self.peer_versions.values().any(|v| is_v2_peer(*v)) {
                        encode_v2(&inv_msg).unwrap_or_else(|e| {
                            tracing::warn!("Failed to bincode block inv: {}", e);
                            Vec::new()
                        })
                    } else {
                        match serde_json::to_vec(&inv_msg) {
                            Ok(p) => p,
                            Err(e) => {
                                tracing::warn!("Failed to serialize block inv: {}", e);
                                continue;
                            }
                        }
                    };
                    if payload.is_empty() {
                        continue;
                    }
                    self.peer_manager.broadcast(
                        NetMessage::new("inv", payload)
                    ).await;
                    tracing::info!(
                        "Local block {} announced to peers",
                        hex::encode(block_hash)
                    );
                }
                // Runtime staking control from RPC/tauri
                Some(cmd) = self.staking_rx.recv() => {
                    match cmd {
                        StakingCommand::Start { address, wif, pq_key } => {
                            let fast = self.config.regtest && self.config.regtest_fast_stake;
                            self.staking = Some(StakingEngine::with_keys(
                                address, wif, pq_key, fast,
                            ));
                            tracing::info!("Staking enabled via runtime control");
                        }
                        StakingCommand::Stop => {
                            self.staking = None;
                            tracing::info!("Staking disabled via runtime control");
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// Bootstrap peer discovery using the BitTorrent DHT network AND
    /// Cloudflare DNS-over-HTTPS simultaneously.
    ///
    /// Both sources run in parallel (via `spawn_blocking`) and their results
    /// are merged into the PEX address book before connection attempts begin.
    /// This ensures we can bootstrap even when UDP (DHT) or plain DNS is blocked.
    async fn bootstrap_via_dht(&mut self) {
        bootstrap::bootstrap_via_dht(self).await;
    }

    /// Announce ourselves on the DHT so other nodes can find us.
    async fn dht_announce(&self) {
        bootstrap::dht_announce(self).await;
    }

    /// Connect to explicitly configured extra seed nodes.
    async fn connect_to_extra_seeds(&mut self) {
        bootstrap::connect_to_extra_seeds(self).await;
    }

    /// Bootstrap from the GitHub-hosted peer list (Stage 3 fallback).
    async fn bootstrap_via_github(&mut self) {
        bootstrap::bootstrap_via_github(self).await;
    }

    /// Connect to legacy DNS seed nodes (fallback only).
    async fn connect_to_dns_seeds(&mut self) {
        bootstrap::connect_to_dns_seeds(self).await;
    }

    /// Handle a raw network message from a peer.
    ///
    /// Thin wrapper: rate limiting and command dispatch live in
    /// `handler::dispatch_message` so the routing table is testable
    /// independently of the connection loop.
    async fn handle_message(
        &mut self,
        peer_addr: std::net::SocketAddr,
        msg: NetMessage,
    ) -> Result<()> {
        handler::dispatch_message(self, peer_addr, msg).await
    }

    /// Request new blocks from peers if we are behind.
    ///
    /// Uses `getheaders` (up to 2000 headers per round) which is significantly
    /// Send a ping to every connected peer to confirm liveness.
    ///
    /// Peers that have an outstanding unanswered ping from the *previous* cycle
    /// Deserialize a block from raw bytes.
    /// Start the overlay NAT traversal layer.
    ///
    /// Binds a UDP socket, discovers our external address via STUN, and begins
    /// accepting hole-punch requests from other nodes. Authenticated overlay
    /// payloads are decoded and routed through the same P2P message handler as
    /// TCP-delivered traffic.
    async fn start_overlay(&mut self) {
        let key_path = self.config.data_dir.join("overlay.key");
        let overlay_config = OverlayConfig {
            listen_port: self.config.overlay_port,
            advertised_addr: self.config.overlay_advertised_addr,
            key_file: Some(key_path),
            ..OverlayConfig::default()
        };

        match Overlay::start(overlay_config).await {
            Ok((overlay, events)) => self.install_overlay(overlay, events),
            Err(e) => {
                tracing::warn!("Overlay failed to start (non-fatal): {}", e);
                self.publish_chat_overlay(None);
            }
        }
    }

    fn install_overlay(&mut self, overlay: Overlay, events: mpsc::Receiver<OverlayEvent>) {
        if let Some(ext) = overlay.external_addr {
            tracing::info!("Overlay ready — external UDP address: {}", ext);
            tracing::info!("Overlay node ID: {}", &overlay.keypair.node_id()[..16]);
        }

        // Publish our overlay endpoint to the PEX address book so peers
        // can learn it via addr messages.
        if let Some(ep) = overlay.our_endpoint() {
            tracing::debug!("Overlay endpoint: {}", ep);
        }

        let (candidate_tx, scheduler_handle) =
            crate::node::overlay_discovery::spawn_discovery(overlay.clone());
        self.overlay_tasks.push(scheduler_handle);
        self.overlay_candidate_tx = Some(candidate_tx.clone());
        let allow_private = self.config.testnet;
        if self.config.bootstrap_enabled {
            let github_tx = candidate_tx.clone();
            let github_handle = tokio::spawn(async move {
                // Overlay seeds expire from the candidate book after an
                // hour; refresh well inside that TTL so a long-lived
                // node keeps a current list without restarting.
                let mut refresh = interval(Duration::from_secs(1800));
                loop {
                    refresh.tick().await;
                    crate::node::bootstrap::bootstrap_overlay_via_github(&github_tx, allow_private)
                        .await;
                }
            });
            self.overlay_tasks.push(github_handle);
        }
        if self.config.bootstrap_enabled && self.config.use_dht {
            let dht_overlay = overlay.clone();
            let dht_tx = candidate_tx;
            let dht_handle = tokio::spawn(async move {
                let mut announce = interval(Duration::from_secs(1800));
                let mut discover = interval(Duration::from_secs(300));
                loop {
                    tokio::select! {
                        _ = announce.tick() => {
                            crate::node::bootstrap::overlay_dht_announce(&dht_overlay).await;
                        }
                        _ = discover.tick() => {
                            crate::node::bootstrap::overlay_dht_discover(
                                &dht_tx,
                                allow_private,
                            )
                            .await;
                        }
                    }
                }
            });
            self.overlay_tasks.push(dht_handle);
        }

        let chat_overlay = ChatOverlay::new(overlay.clone());
        self.overlay = Some(overlay);
        self.publish_chat_overlay(Some(chat_overlay));
        self.spawn_overlay_dispatch(events);
    }

    fn spawn_overlay_dispatch(&mut self, mut events: mpsc::Receiver<OverlayEvent>) {
        #[cfg(all(feature = "discovery-lab", target_os = "linux"))]
        let discovery = self.discovery.clone();
        let overlay_ingress_tx = self.overlay_tx.clone();
        let chat_tx = self.chat_tx.clone();

        // Convert authenticated overlay events into virtual P2P peer events.
        // The node event loop owns protocol state and handles them alongside
        // TCP peers, preserving a single validation and dispatch path.
        let event_handle = tokio::spawn(async move {
            while let Some(event) = events.recv().await {
                if !dispatch_overlay_event(
                    event,
                    chat_tx.as_ref(),
                    &overlay_ingress_tx,
                    #[cfg(all(feature = "discovery-lab", target_os = "linux"))]
                    discovery.as_ref(),
                )
                .await
                {
                    break;
                }
            }
        });
        self.overlay_tasks.push(event_handle);
    }
}

impl Drop for Node {
    fn drop(&mut self) {
        #[cfg(all(feature = "discovery-lab", target_os = "linux"))]
        if let Some(route) = self.discovery.take() {
            route.shutdown();
        }
        if let Some(overlay) = &self.overlay {
            overlay.shutdown();
        }
        for handle in self.overlay_tasks.drain(..) {
            handle.abort();
        }
    }
}

#[cfg(test)]
mod chat_integration_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn persistence_barrier_waits_for_the_store() {
        let barrier = PersistenceBarrier::new();
        let mark = barrier.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            mark.mark(9);
        });
        assert!(
            barrier.wait_for(9, std::time::Duration::from_secs(1)).await,
            "the barrier must observe the store mark"
        );
        assert!(
            !barrier
                .wait_for(10, std::time::Duration::from_millis(20))
                .await,
            "a height the store has not reached must time out"
        );
    }

    #[test]
    fn checkpoint_file_roundtrips_and_rejects_tampering() {
        let dir = std::env::temp_dir().join(format!(
            "vtr-checkpoint-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let hash = [0xab; 32];
        let genesis = [0x11; 32];
        persist_checkpoint(&dir, 42, hash, genesis).unwrap();
        assert_eq!(
            read_checkpoint(&dir).unwrap(),
            Some(CheckpointPin {
                height: 42,
                hash,
                genesis,
            })
        );
        std::fs::write(dir.join("checkpoint.json"), b"not json").unwrap();
        assert!(read_checkpoint(&dir).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn persisted_checkpoint_is_bound_to_the_chain_genesis() {
        let dir = std::env::temp_dir().join(format!(
            "vtr-checkpoint-genesis-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mut chain = Chain::new().unwrap();
        let genesis = chain.genesis_block().hash();
        let config = NodeConfig {
            data_dir: dir.clone(),
            load_persisted_checkpoint: true,
            ..NodeConfig::default()
        };

        persist_checkpoint(&dir, 1, [0xab; 32], [0x11; 32]).unwrap();
        assert!(apply_persisted_checkpoint(&config, &mut chain).is_err());
        assert!(chain.checkpoint().is_none());

        persist_checkpoint(&dir, 1, [0xab; 32], genesis).unwrap();
        apply_persisted_checkpoint(&config, &mut chain).unwrap();
        assert_eq!(chain.checkpoint(), Some((1, [0xab; 32])));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn overlay_message_roundtrip_preserves_command_and_payload() {
        let message = NetMessage::new("ping", vec![1, 2, 3, 4]);
        let encoded = encode_overlay_message(&message);
        let decoded = decode_overlay_message(&encoded).expect("valid overlay envelope");
        assert_eq!(decoded.command_str(), "ping");
        assert_eq!(decoded.payload, vec![1, 2, 3, 4]);
    }

    #[test]
    fn chat_netmessage_envelope_roundtrips_through_overlay_decode() {
        let frame = vec![0x01, 0x02, 0x03, 0x04, 0x05];
        let encoded = encode_chat_netmessage(&frame);
        assert_eq!(encoded.len(), 16 + frame.len());
        let decoded = decode_overlay_message(&encoded).expect("valid chat envelope");
        assert_eq!(decoded.command_str(), "chat");
        assert_eq!(decoded.payload, frame);
    }

    #[tokio::test]
    async fn chat_overlay_command_is_routed_and_not_chain_dispatched() {
        let (chat_tx, mut chat_rx) = mpsc::channel(4);
        let (chain_tx, mut chain_rx) = mpsc::channel(4);
        let peer = "ab".repeat(32);

        let route = chat::route_overlay_message(
            NetMessage::new("chat", vec![1, 2, 3]),
            peer.clone(),
            ConnectionId::fresh(),
            Some(&chat_tx),
            &chain_tx,
        )
        .await;
        assert_eq!(route, chat::OverlayMessageRoute::Chat);
        let datagram = chat_rx.try_recv().expect("chat datagram queued");
        assert_eq!(datagram.from_node_id, peer);
        assert_eq!(datagram.payload, vec![1, 2, 3]);
        assert!(
            chain_rx.try_recv().is_err(),
            "chat must not enter chain dispatch"
        );

        let route = chat::route_overlay_message(
            NetMessage::new("ping", vec![9]),
            peer.clone(),
            ConnectionId::fresh(),
            Some(&chat_tx),
            &chain_tx,
        )
        .await;
        assert_eq!(route, chat::OverlayMessageRoute::Chain);
        match chain_rx.try_recv().expect("ping queued for chain") {
            OverlayIngress::Message { node_id, msg, .. } => {
                assert_eq!(node_id, peer);
                assert_eq!(msg.command_str(), "ping");
                assert_eq!(msg.payload, vec![9]);
            }
            _ => panic!("expected chain Message ingress"),
        }
        assert!(chat_rx.try_recv().is_err(), "ping must not enter chat");
    }

    #[tokio::test]
    async fn overlay_event_bridge_routes_relayed_chat_only_to_chat_ingress() {
        let (chat_tx, mut chat_rx) = mpsc::channel(4);
        let (chain_tx, mut chain_rx) = mpsc::channel(4);
        let source = "ef".repeat(32);
        let payload = vec![9, 8, 7, 6];

        assert!(
            dispatch_overlay_event(
                OverlayEvent::RelayedChat {
                    from_node_id: source.clone(),
                    payload: payload.clone(),
                },
                Some(&chat_tx),
                &chain_tx,
                #[cfg(all(feature = "discovery-lab", target_os = "linux"))]
                None,
            )
            .await
        );
        let datagram = chat_rx.try_recv().expect("relayed chat queued");
        assert_eq!(datagram.from_node_id, source);
        assert_eq!(datagram.payload, payload);
        assert!(
            chain_rx.try_recv().is_err(),
            "relayed chat must not enter chain ingress"
        );

        let ping = NetMessage::new("ping", vec![1, 2]);
        let encoded = encode_overlay_message(&ping);
        assert!(
            dispatch_overlay_event(
                OverlayEvent::DataReceived {
                    from_node_id: source.clone(),
                    connection: ConnectionId::fresh(),
                    payload: encoded,
                },
                Some(&chat_tx),
                &chain_tx,
                #[cfg(all(feature = "discovery-lab", target_os = "linux"))]
                None,
            )
            .await
        );
        assert!(chat_rx.try_recv().is_err());
        match chain_rx
            .try_recv()
            .expect("non-chat data enters chain ingress")
        {
            OverlayIngress::Message { node_id, msg, .. } => {
                assert_eq!(node_id, source);
                assert_eq!(msg.command_str(), "ping");
            }
            _ => panic!("expected chain Message ingress"),
        }
    }

    #[tokio::test]
    async fn chat_ingress_drops_oversize_and_full_queue_without_blocking() {
        let (chat_tx, mut chat_rx) = mpsc::channel(chat::CHAT_INGRESS_CAPACITY);
        let (chain_tx, mut chain_rx) = mpsc::channel(4);
        let peer = "cd".repeat(32);

        let oversize = vec![0u8; chat::MAX_CHAT_FRAME + 1];
        let route = chat::route_overlay_message(
            NetMessage::new("chat", oversize),
            peer.clone(),
            ConnectionId::fresh(),
            Some(&chat_tx),
            &chain_tx,
        )
        .await;
        assert_eq!(route, chat::OverlayMessageRoute::Chat);
        assert!(chat_rx.try_recv().is_err(), "oversize chat frame dropped");
        assert!(
            chain_rx.try_recv().is_err(),
            "oversize chat frame must not enter chain dispatch"
        );

        let max_frame = vec![7u8; chat::MAX_CHAT_FRAME];
        let route = chat::route_overlay_message(
            NetMessage::new("chat", max_frame),
            peer.clone(),
            ConnectionId::fresh(),
            Some(&chat_tx),
            &chain_tx,
        )
        .await;
        assert_eq!(route, chat::OverlayMessageRoute::Chat);
        let accepted = chat_rx.try_recv().expect("exact max frame accepted");
        assert_eq!(accepted.payload.len(), chat::MAX_CHAT_FRAME);

        for i in 0..chat::CHAT_INGRESS_CAPACITY {
            let route = chat::route_overlay_message(
                NetMessage::new("chat", vec![i as u8]),
                peer.clone(),
                ConnectionId::fresh(),
                Some(&chat_tx),
                &chain_tx,
            )
            .await;
            assert_eq!(route, chat::OverlayMessageRoute::Chat);
        }

        let overflow = vec![0xaa, 0xbb];
        let route = tokio::time::timeout(
            std::time::Duration::from_millis(50),
            chat::route_overlay_message(
                NetMessage::new("chat", overflow.clone()),
                peer.clone(),
                ConnectionId::fresh(),
                Some(&chat_tx),
                &chain_tx,
            ),
        )
        .await
        .expect("full chat queue must drop without blocking");
        assert_eq!(route, chat::OverlayMessageRoute::Chat);

        let mut drained = Vec::new();
        while let Ok(datagram) = chat_rx.try_recv() {
            drained.push(datagram.payload);
        }
        assert_eq!(drained.len(), chat::CHAT_INGRESS_CAPACITY);
        assert!(
            !drained.contains(&overflow),
            "the overflow datagram must be dropped"
        );
        assert!(chain_rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn overlay_bind_failure_publishes_none() {
        let dir = tempfile::tempdir().unwrap();
        let held = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let addr = held.local_addr().unwrap();
        let mut node = Node::new(NodeConfig {
            regtest: true,
            listen_addr: "127.0.0.1:0".into(),
            data_dir: dir.path().into(),
            use_overlay: true,
            use_dht: false,
            bootstrap_enabled: false,
            overlay_port: addr.port(),
            overlay_advertised_addr: Some(addr),
            ..NodeConfig::default()
        })
        .unwrap();
        let (_ingress, rx) = node.enable_chat();
        node.start_overlay().await;
        assert!(rx.has_changed().unwrap() && rx.borrow().is_none());
        assert!(node.overlay.is_none());
        assert!(node.overlay_tasks.is_empty());
    }

    #[tokio::test]
    async fn chat_overlay_handle_exposes_node_id_and_advertised_endpoint() {
        fn assert_send_sync_clone<T: Send + Sync + Clone>() {}
        assert_send_sync_clone::<ChatOverlay>();

        let dir = tempfile::tempdir().unwrap();
        let advertised: std::net::SocketAddr = "127.0.0.1:22526".parse().unwrap();
        let mut node = Node::new(NodeConfig {
            listen_addr: "127.0.0.1:0".to_string(),
            data_dir: dir.path().to_path_buf(),
            regtest: true,
            use_overlay: true,
            use_dht: false,
            bootstrap_enabled: false,
            overlay_port: 0,
            overlay_advertised_addr: Some(advertised),
            ..NodeConfig::default()
        })
        .expect("node init failed");
        let (_chat_rx, mut overlay_rx) = node.enable_chat();
        node.start_overlay().await;

        let handle = {
            let value = tokio::time::timeout(
                std::time::Duration::from_secs(2),
                overlay_rx.wait_for(Option::is_some),
            )
            .await
            .expect("overlay watch must resolve")
            .expect("watch must stay open");
            value.as_ref().cloned().expect("overlay handle available")
        };

        let expected_id = node.overlay.as_ref().unwrap().keypair.node_id();
        assert_eq!(handle.node_id(), expected_id);
        assert_eq!(handle.endpoint(), Some(advertised));

        let unknown_peer = "ff".repeat(32);
        assert!(!handle.is_connected(&unknown_peer).await);
        assert!(handle.send(&unknown_peer, b"chat-frame").await.is_err());
        assert!(handle.known_endpoint(&unknown_peer).await.is_none());
        assert!(!handle.connect_known(&unknown_peer).await.unwrap());
    }

    #[tokio::test]
    async fn stop_during_bootstrap_releases_listener_before_returning() {
        let dir = tempfile::tempdir().unwrap();
        let seed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        let mut node = Node::new(NodeConfig {
            listen_addr: addr.to_string(),
            data_dir: dir.path().to_path_buf(),
            regtest: true,
            isolated: true,
            extra_seeds: vec![seed.local_addr().unwrap().to_string()],
            ..NodeConfig::default()
        })
        .unwrap();
        let stop = node.stop_handle();
        let _block_seed_dial = node.peer_manager.ban_manager.clone().write_owned().await;
        let mut running = Box::pin(node.start());
        tokio::select! {
            biased;
            _ = &mut running => panic!("bootstrap did not wait for the seed dial"),
            _ = tokio::task::yield_now() => (),
        }
        assert_eq!(
            std::net::TcpListener::bind(addr).unwrap_err().kind(),
            std::io::ErrorKind::AddrInUse
        );
        stop.send(true).unwrap();
        tokio::time::timeout(Duration::from_secs(2), running)
            .await
            .unwrap()
            .unwrap();
        let _rebound =
            std::net::TcpListener::bind(addr).expect("listener survived bootstrap cancellation");
    }

    #[tokio::test]
    async fn stop_before_bootstrap_skips_listener_and_seed_dials() {
        let dir = tempfile::tempdir().unwrap();
        let occupied = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut node = Node::new(NodeConfig {
            listen_addr: occupied.local_addr().unwrap().to_string(),
            data_dir: dir.path().to_path_buf(),
            regtest: true,
            isolated: true,
            extra_seeds: vec![occupied.local_addr().unwrap().to_string()],
            ..NodeConfig::default()
        })
        .unwrap();
        node.stop_handle().send(true).unwrap();
        node.start().await.unwrap();
    }

    #[tokio::test]
    async fn chat_overlay_watch_resolves_none_when_overlay_disabled() {
        let dir = tempfile::tempdir().unwrap();
        let mut node = Node::new(NodeConfig {
            listen_addr: "127.0.0.1:0".to_string(),
            data_dir: dir.path().to_path_buf(),
            regtest: true,
            use_overlay: false,
            use_dht: false,
            bootstrap_enabled: false,
            isolated: true,
            ..NodeConfig::default()
        })
        .expect("node init failed");
        let (_chat_rx, mut overlay_rx) = node.enable_chat();
        let stop = node.stop_handle();
        let task = tokio::spawn(async move {
            let _ = node.start().await;
        });

        let resolved = tokio::time::timeout(std::time::Duration::from_secs(2), async {
            overlay_rx.changed().await.expect("watch must stay open");
            overlay_rx.borrow().clone()
        })
        .await
        .expect("overlay watch must not hang when overlay is disabled");
        assert!(resolved.is_none());

        let _ = stop.send(true);
        let _ = tokio::time::timeout(std::time::Duration::from_secs(2), task).await;
    }

    #[test]
    fn overlay_message_rejects_invalid_envelopes() {
        assert!(decode_overlay_message(&[0; 15]).is_err());

        let mut malformed = encode_overlay_message(&NetMessage::new("ping", vec![1]));
        malformed[12..16].copy_from_slice(&(2u32).to_le_bytes());
        assert!(decode_overlay_message(&malformed).is_err());
    }

    #[test]
    fn overlay_port_defaults_to_22526_and_is_configurable() {
        assert_eq!(NodeConfig::default().overlay_port, 22526);
        assert_eq!(
            vtorrent_overlay::OverlayConfig::default().listen_port,
            22526
        );
    }

    #[test]
    fn overlay_peer_address_is_stable_and_private() {
        let node_id = "11".repeat(32);
        let first = overlay_peer_addr(&node_id).expect("valid node id");
        let second = overlay_peer_addr(&node_id).expect("valid node id");
        assert_eq!(first, second);
        assert_eq!(first.ip().to_string().split('.').next(), Some("198"));
    }

    fn test_node() -> Node {
        Node::new(NodeConfig {
            listen_addr: "127.0.0.1:0".to_string(),
            use_overlay: false,
            use_dht: false,
            ..NodeConfig::default()
        })
        .expect("node init failed")
    }

    fn isolated_test_node() -> Node {
        Node::new(NodeConfig {
            listen_addr: "127.0.0.1:0".to_string(),
            use_overlay: false,
            use_dht: false,
            isolated: true,
            ..NodeConfig::default()
        })
        .expect("node init failed")
    }

    /// An isolated node must never dial the production seeds.
    ///
    /// Regtest shares the mainnet magic and the production port, so gossiping a
    /// locally-minted non-PoS block to a live seed is exactly the accident
    /// `--isolated` exists to prevent. Every other bootstrap stage checks the
    /// flag; `maintain_peers` did not, so an isolated regtest node called all
    /// three public seeds on every low-peer tick.
    /// Positive control for the test above: an *unisolated* node must still
    /// dial the hardcoded seeds, otherwise the guard could be "fixed" by
    /// disabling the fallback entirely and no test would notice.
    #[tokio::test]
    async fn maintain_peers_still_dials_public_seeds_when_not_isolated() {
        let mut node = test_node();
        node.maintain_peers().await;
        assert!(
            node.peer_manager.pending_dial_count() > 0,
            "a non-isolated node with no peers must reach for the bootstrap seeds"
        );
    }

    /// A configured seed on loopback must be dialable while isolated: the
    /// smoke fleet and the recovery scenarios depend on it, so isolation must
    /// suppress the *public* fallbacks only.
    #[tokio::test]
    async fn isolated_node_dials_its_configured_local_seed() {
        let mut node = Node::new(NodeConfig {
            listen_addr: "127.0.0.1:0".to_string(),
            use_overlay: false,
            use_dht: false,
            isolated: true,
            extra_seeds: vec!["127.0.0.1:22499".to_string()],
            ..NodeConfig::default()
        })
        .expect("node init failed");
        node.maintain_peers().await;
        assert!(
            node.peer_manager.pending_dial_count() > 0,
            "an isolated node must still dial explicitly configured seeds"
        );
    }

    #[tokio::test]
    async fn maintain_peers_does_not_dial_public_seeds_when_isolated() {
        let mut node = isolated_test_node();
        // The dial is queued by maintain_peers; without a listener the ticks
        // are cheap and nothing is awaited on a real connection.
        node.maintain_peers().await;
        assert_eq!(
            node.peer_manager.pending_dial_count(),
            0,
            "an isolated node queued outbound dials"
        );
    }

    #[tokio::test]
    async fn invalid_tx_from_peer_records_misbehaviour() {
        use crate::block::{Transaction, TxType};
        use vtorrent_p2p::ban_manager::Misbehaviour;

        let mut node = test_node();
        let peer_addr: std::net::SocketAddr = "127.0.0.1:12345".parse().unwrap();

        // An empty transaction fails consensus validation.
        let bad_tx = Transaction {
            version: 1,
            tx_type: TxType::Standard,
            inputs: vec![],
            outputs: vec![],
            lock_time: 0,
            claim_address: None,
            claim_signature: None,
            auth: Vec::new(),
        };
        let msg = NetMessage::new("tx", serde_json::to_vec(&bad_tx).unwrap());
        node.handle_message(peer_addr, msg).await.unwrap();

        assert_eq!(
            node.peer_manager
                .ban_manager
                .read()
                .await
                .score(peer_addr.ip()),
            Misbehaviour::InvalidTransaction.score()
        );
    }

    #[tokio::test]
    async fn malformed_message_records_misbehaviour() {
        use vtorrent_p2p::ban_manager::Misbehaviour;

        let mut node = test_node();
        let peer_addr: std::net::SocketAddr = "127.0.0.1:12346".parse().unwrap();

        // A "tx" message whose payload is not a valid transaction.
        let msg = NetMessage::new("tx", b"not-a-transaction".to_vec());
        node.handle_message(peer_addr, msg).await.unwrap();

        assert_eq!(
            node.peer_manager
                .ban_manager
                .read()
                .await
                .score(peer_addr.ip()),
            Misbehaviour::MalformedMessage.score()
        );
    }

    #[tokio::test]
    async fn message_flood_triggers_ban() {
        let mut node = test_node();
        let peer_addr: std::net::SocketAddr = "127.0.0.1:12347".parse().unwrap();

        // A legitimate, penalty-free message ("getaddr") sent faster than the
        // per-peer rate limit should trigger a ban.
        for _ in 0..=MAX_MSGS_PER_WINDOW {
            node.handle_message(peer_addr, NetMessage::new("getaddr", vec![]))
                .await
                .unwrap();
        }

        assert!(
            node.peer_manager.is_banned(peer_addr).await,
            "flooding peer should be banned"
        );
    }

    #[tokio::test]
    async fn test_dexorder_gossip_adds_to_book() {
        use crate::atomic_swap::{OrderAnnouncement, SwapOrder, SwapOrderBook};
        use std::sync::Arc;
        use tokio::sync::RwLock;

        let mut node = test_node();
        let book = Arc::new(RwLock::new(SwapOrderBook::new()));
        node.set_order_book(book.clone());

        let order = SwapOrder::new(
            "VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUT".to_string(),
            1_000_000_000,
            "BTC".to_string(),
            100_000,
            48 * 3600,
        );
        let key = vtorrent_core::keys::PrivateKey::from_bytes([0x31; 32], true).unwrap();
        let address = vtorrent_core::address::Address::from_pubkey(
            &key.public_key().unwrap(),
            true,
            vtorrent_core::network::mainnet::PUBKEY_ADDRESS_PREFIX,
        );
        let mut order = order;
        order.maker_address = address.to_string();
        let mut ann = OrderAnnouncement::from_order(&order);
        ann.order_id = ann.compute_order_id();
        ann.sign(&key).unwrap();
        let payload = serde_json::to_vec(&ann).unwrap();
        let peer_addr: std::net::SocketAddr = "127.0.0.1:12348".parse().unwrap();

        node.handle_message(peer_addr, NetMessage::new("dexorder", payload))
            .await
            .unwrap();

        assert_eq!(book.read().await.open_order_count(), 1);

        // An unsigned announcement for the same terms must be refused.
        let mut unsigned = ann.clone();
        unsigned.signature = None;
        unsigned.order_id[0] ^= 0x01;
        let payload = serde_json::to_vec(&unsigned).unwrap();
        node.handle_message(peer_addr, NetMessage::new("dexorder", payload))
            .await
            .unwrap();
        assert_eq!(book.read().await.open_order_count(), 1);
    }
}

#[cfg(test)]
mod sync_interval_tests {
    use super::*;

    #[test]
    fn test_sync_interval_adapts_to_sync_state() {
        // FAST must stay below SYNC (3 < 30) so a dropped round while
        // behind costs seconds of idle instead of a full 30s window.
        assert_eq!(sync_interval_secs(true), 3);
        assert_eq!(sync_interval_secs(false), 30);
    }
}
