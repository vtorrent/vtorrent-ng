use crate::ratelimit::SharedRateLimiter;
use crate::ws::EventBroadcaster;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU64};
use std::sync::Arc;
use tokio::sync::{mpsc, Mutex, RwLock};
use vtorrent_btc::wallet::BtcWallet;
use vtorrent_node::atomic_swap::{SwapOrderBook, SwapState};
use vtorrent_node::block::Transaction;
use vtorrent_node::chain::Chain;
use vtorrent_node::mempool::Mempool;
use vtorrent_node::staking::StakingCommand;
use vtorrent_spv::stake::StakeProof;
use vtorrent_spv::SpvChain;
use vtorrent_torrent::session::SessionManager;
use vtorrent_wallet::encryption::EncryptedWallet;
use vtorrent_wallet::otp::TotpSecret;

/// Snapshot of a connected peer's metadata.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct PeerInfo {
    /// Socket address of the peer (e.g. `"1.2.3.4:22526"`).
    pub addr: String,
    /// Peer's self-reported user-agent string.
    pub user_agent: String,
    /// Peer's advertised service flags.
    pub services: u64,
    /// Peer's best known block height.
    pub best_height: u32,
}

/// Runtime health counters for the Bitcoin SPV sync loop.
#[derive(Default)]
pub struct BtcSyncHealth {
    pub best_height: AtomicU64,
    pub last_scanned_height: AtomicU64,
    pub retained_floor: AtomicU64,
    pub synced: AtomicBool,
    pub peer_groups: AtomicU64,
    pub scan_in_progress: AtomicBool,
    pub scan_duration_ms: AtomicU64,
    pub last_success_unix: AtomicU64,
    pub auth_failures: AtomicU64,
    pub scan_errors: AtomicU64,
    pub wallet_history_blocked: AtomicBool,
    /// Whether a BTC wallet is installed, so "never synced" only alerts when
    /// BTC is actually enabled.
    pub configured: AtomicBool,
}

/// Ledger-aware removal check installed by the daemon.
pub type TorrentRemovalGuard =
    Arc<dyn Fn(&vtorrent_torrent::session::TorrentSession) -> Result<(), String> + Send + Sync>;

/// Shared slot for the optional removal guard.
pub type TorrentRemovalGuardSlot = std::sync::Mutex<Option<TorrentRemovalGuard>>;

/// Public-testnet faucet drip and policy.
pub const TESTNET_FAUCET_DRIP: u64 = 100 * vtorrent_node::consensus::COIN;
pub const TESTNET_FAUCET_ADDRESS_COOLDOWN_SECS: u64 = 6 * 60 * 60;
pub const TESTNET_FAUCET_IP_COOLDOWN_SECS: u64 = 24 * 60 * 60;
pub const TESTNET_FAUCET_GLOBAL_LIMIT: usize = 200;
pub const TESTNET_FAUCET_GLOBAL_WINDOW_SECS: u64 = 24 * 60 * 60;
pub const TESTNET_FAUCET_IP_LIMIT: usize = 3;

/// In-memory public-testnet faucet cooldowns. The reverse proxy enforces the
/// per-IP claim limit; the seed enforces address and global limits.
#[derive(Default)]
pub struct TestnetFaucetState {
    pub addresses: std::collections::HashMap<String, tokio::time::Instant>,
    pub ips: std::collections::HashMap<std::net::IpAddr, Vec<tokio::time::Instant>>,
    pub global: Vec<tokio::time::Instant>,
}

impl TestnetFaucetState {
    pub fn prune(&mut self, now: tokio::time::Instant) {
        let address_window = std::time::Duration::from_secs(TESTNET_FAUCET_ADDRESS_COOLDOWN_SECS);
        let global_window = std::time::Duration::from_secs(TESTNET_FAUCET_GLOBAL_WINDOW_SECS);
        self.addresses
            .retain(|_, last| now.duration_since(*last) < address_window);
        self.ips.retain(|_, claims| {
            claims.retain(|last| now.duration_since(*last) < global_window);
            !claims.is_empty()
        });
        self.global
            .retain(|last| now.duration_since(*last) < global_window);
    }

    pub fn address_remaining_secs(&self, address: &str, now: tokio::time::Instant) -> Option<u64> {
        self.addresses.get(address).map(|last| {
            let elapsed = now.duration_since(*last).as_secs();
            TESTNET_FAUCET_ADDRESS_COOLDOWN_SECS.saturating_sub(elapsed)
        })
    }

    pub fn global_remaining(&self) -> usize {
        TESTNET_FAUCET_GLOBAL_LIMIT.saturating_sub(self.global.len())
    }

    pub fn ip_remaining(&self, ip: std::net::IpAddr) -> usize {
        TESTNET_FAUCET_IP_LIMIT.saturating_sub(self.ips.get(&ip).map_or(0, Vec::len))
    }

    pub fn record(&mut self, address: String, ip: std::net::IpAddr, now: tokio::time::Instant) {
        self.addresses.insert(address, now);
        self.ips.entry(ip).or_default().push(now);
        self.global.push(now);
    }
}

/// Original source for a live torrent session, kept so the session can be
/// rebuilt after a node restart. For `.torrent` adds the source is the sidecar
/// path under `<data-dir>/torrents`; for magnets it is the URI.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct TorrentSource {
    pub source_type: String,
    pub source: String,
    pub download_dir: Option<std::path::PathBuf>,
}

/// One on-chain torrent announcement, indexed from an OP_RETURN output.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct CatalogEntry {
    pub info_hash: String,
    pub name: String,
    pub total_size: u64,
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub publisher: Option<String>,
    #[serde(default)]
    pub tracker: Option<String>,
    pub txid: String,
    pub block_height: u32,
    pub block_hash: String,
    pub announced_at: u32,
}

/// Last scrape result for one catalog listing. `None` seeders or leechers means
/// the tracker could not be queried; `error` explains why.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct CatalogAvailability {
    pub seeders: Option<u32>,
    pub leechers: Option<u32>,
    pub checked_at: u64,
    pub error: Option<String>,
}

/// Index of on-chain torrent announcements, persisted beside the node data.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, Default)]
pub struct TorrentCatalog {
    #[serde(default)]
    pub entries: Vec<CatalogEntry>,
    /// Displaced rows keyed by the height that replaced or evicted them.
    #[serde(default)]
    pub undo: std::collections::VecDeque<(u32, CatalogEntry)>,
    #[serde(default)]
    pub last_height: u32,
    #[serde(default)]
    pub last_hash: String,
    /// Heights whose bodies were unavailable during catch-up. They are retried
    /// on the next load instead of being lost when the cursor advances.
    #[serde(default, skip_serializing_if = "std::collections::BTreeSet::is_empty")]
    pub missing: std::collections::BTreeSet<u32>,
}

/// Derived public/signing material for an additional hot-wallet key.
#[derive(Clone)]
pub struct UnlockedHotWalletKey {
    pub wif: zeroize::Zeroizing<String>,
    pub label: Option<String>,
    pub address: String,
    pub pq_key: vtorrent_pq::PqKeypair,
    pub pq_address: String,
    pub chat_secrets: std::collections::BTreeMap<String, vtorrent_chat::ChatSecrets>,
}

impl std::fmt::Debug for UnlockedHotWalletKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UnlockedHotWalletKey")
            .field("wif", &"[REDACTED]")
            .field("label", &self.label)
            .field("address", &self.address)
            .field("pq_key", &"[REDACTED]")
            .field("pq_address", &self.pq_address)
            .finish()
    }
}

/// Shared application state for the RPC API server.
///
/// `chain` and `mempool` use `Arc<Mutex<...>>` so they can be shared directly
/// with the P2P node (which also uses `tokio::sync::Mutex`). All other fields
/// use `Arc<RwLock<...>>` since they are RPC-only and benefit from concurrent
/// read access.
#[derive(Clone)]
pub struct AppState {
    #[cfg(feature = "discovery-lab")]
    pub discovery: Arc<crate::discovery::Service>,
    #[cfg(feature = "discovery-lab")]
    pub discovery_sessions: Arc<crate::handlers::torrent::DiscoverySessions>,
    /// The blockchain state — shared with the P2P node.
    pub chain: Arc<Mutex<Chain>>,
    /// The transaction mempool — shared with the P2P node.
    pub mempool: Arc<Mutex<Mempool>>,
    /// The DEX order book.
    pub order_book: Arc<RwLock<SwapOrderBook>>,
    /// Active cross-chain swaps keyed by hex order_id.
    pub swaps: Arc<RwLock<std::collections::HashMap<String, SwapState>>>,
    /// The torrent session manager.
    pub torrent_sessions: Arc<RwLock<SessionManager>>,
    /// Directory where downloaded torrent data is written.
    pub download_dir: Arc<RwLock<std::path::PathBuf>>,
    /// Shared torrent upload/download rate limiter.
    pub torrent_limits: Arc<vtorrent_torrent::limits::TorrentRateLimiter>,
    /// Stop seeding once uploaded/downloaded reaches this ratio (0 = disabled).
    pub seed_ratio_target: Arc<RwLock<f64>>,
    /// Cancellation tokens for active torrent engine tasks, keyed by session id.
    pub torrent_cancels:
        Arc<RwLock<std::collections::HashMap<String, tokio_util::sync::CancellationToken>>>,
    /// Tracks running engines, including paused engines still saving their final state.
    pub torrent_tasks: tokio_util::task::TaskTracker,
    /// Inbound seeder registry when the operator enabled `--torrent-listen`.
    /// Registered torrents are served to inbound peers.
    pub torrent_seeder: Arc<RwLock<Option<Arc<vtorrent_torrent::seed::SeederRegistry>>>>,
    /// Path used to persist the torrent session list and settings.
    pub torrent_state_path: Option<PathBuf>,
    /// Read-only startup policy supplied by the daemon.
    pub incentive_policy: Option<crate::models::IncentivePolicy>,
    /// Path used to persist the active network's incentive settlement ledger.
    pub incentive_ledger_path: Option<PathBuf>,
    /// Cancel unsigned payments independently of the desktop node mutex.
    pub incentive_cancel: tokio_util::sync::CancellationToken,
    /// Per-lock generation cancellation for unsigned incentive preparation.
    /// Cancelled while locked and replaced with a fresh token on unlock.
    pub incentive_lock_cancel: Arc<RwLock<tokio_util::sync::CancellationToken>>,
    /// Cancelled on stop or when either payment task exits.
    pub incentive_worker_stop: Arc<std::sync::Mutex<tokio_util::sync::CancellationToken>>,
    /// Info hashes queued by the UI for an immediate incentive payment retry.
    pub incentive_retry_requests: Arc<std::sync::Mutex<Vec<[u8; 20]>>>,
    /// Indexed on-chain torrent announcements.
    pub torrent_catalog: Arc<RwLock<TorrentCatalog>>,
    /// Cached local `.vtr` name registry, rebuilt when the chain tip changes.
    pub name_registry: Arc<RwLock<crate::names::NameRegistry>>,
    /// Serializes privileged admin operations (reindex/rescan).
    pub admin_operation_lock: Arc<Mutex<()>>,
    /// Short-lived tracker scrape results, keyed by info hash and tracker.
    pub catalog_availability_cache:
        Arc<Mutex<std::collections::HashMap<String, (u64, CatalogAvailability)>>>,
    /// Short-lived validated public HTTP tracker results, keyed by tracker URL.
    pub catalog_tracker_cache: Arc<Mutex<std::collections::HashMap<String, (u64, bool)>>>,
    /// Path used to persist the catalog index.
    pub torrent_catalog_path: Option<PathBuf>,
    /// Fresh-scan window for the on-chain catalog, in blocks.
    pub catalog_catchup_blocks: u32,
    /// Maximum catalog entries retained in the persisted archive.
    pub catalog_max_entries: usize,
    /// Per-address cooldown for paid catalog announcements.
    pub catalog_announce_cooldowns:
        Arc<std::sync::Mutex<std::collections::HashMap<String, std::time::Instant>>>,
    /// Original source for each live session, keyed by session id.
    pub torrent_sources: Arc<RwLock<std::collections::HashMap<String, TorrentSource>>>,
    /// Sessions loaded from disk that must resume when the wallet unlocks.
    pub torrent_resume_on_unlock: Arc<RwLock<std::collections::HashSet<String>>>,
    /// Desktop setting: accept inbound torrent connections after a restart.
    pub torrent_seeding_requested: Arc<RwLock<bool>>,
    /// Bound or manually forwarded port before automatic mapping. Zero when stopped.
    pub torrent_announce_port: Arc<AtomicU16>,
    /// Automatic UPnP status for the inbound seeder.
    pub torrent_port_mapping: Arc<RwLock<vtorrent_torrent::portmap::PortMappingStatus>>,
    /// Minimum confirmed VTR holding for torrent downloads and chat. Zero
    /// disables the check. The daemon and desktop set the policy at startup;
    /// library and test constructors stay open.
    pub vtr_min_holding_sats: u64,
    /// Minimum age in seconds for a confirmed output to count toward the
    /// holding policy. Zero disables the age check.
    pub vtr_min_holding_age_secs: u64,
    /// Maximum concurrent download engines. Zero means unlimited.
    pub max_active_downloads: usize,
    /// FIFO sessions waiting for a download slot.
    pub torrent_queue: Arc<Mutex<std::collections::VecDeque<String>>>,
    /// Live limiter for sessions with per-torrent overrides.
    pub torrent_session_limiters: Arc<
        Mutex<std::collections::HashMap<String, Arc<vtorrent_torrent::limits::TorrentRateLimiter>>>,
    >,
    /// Optional ledger-aware guard for torrent removal. The daemon installs a
    /// check against its durable incentive ledger; the desktop has no ledger
    /// and falls back to the session's own outstanding-incentive check.
    pub torrent_removal_guard: Arc<TorrentRemovalGuardSlot>,
    /// SPV header chain for light-client verification.
    pub spv_chain: Arc<RwLock<SpvChain>>,
    pub stake_proofs: Arc<RwLock<std::collections::HashMap<[u8; 32], StakeProof>>>,
    /// Bitcoin SPV wallet (optional — created when a seed is available).
    pub btc_wallet: Arc<RwLock<Option<BtcWallet>>>,
    pub btc_swap_scan_lock: Arc<Mutex<()>>,
    /// Serializes VTR funding-UTXO selection, construction, and admission so
    /// two matches cannot choose the same confirmed outpoint.
    pub vtr_funding_lock: Arc<Mutex<()>>,
    /// Bitcoin network the wallet operates on (mainnet or regtest).
    pub btc_network: Arc<RwLock<bitcoin::Network>>,
    /// Optional explicit Bitcoin peer as `host:port` (regtest). When set, BTC
    /// sync and broadcast use this peer instead of DNS seeds. Stored as a
    /// hostname so container restarts with new IPs are re-resolved per cycle.
    pub btc_peer: Arc<RwLock<Option<String>>>,
    /// Working compact-filter peers learned from successful connections.
    pub btc_peer_cache: Arc<RwLock<Vec<SocketAddr>>>,
    /// Optional path used to persist `btc_peer_cache` across restarts.
    pub btc_peer_cache_path: Option<PathBuf>,
    /// Runtime health counters for the BTC SPV sync loop.
    pub btc_health: Arc<BtcSyncHealth>,
    /// Node start time (Unix timestamp).
    pub start_time: u64,
    /// Number of connected P2P peers.
    pub peer_count: Arc<RwLock<usize>>,
    /// Whether the node is currently syncing.
    pub syncing: Arc<RwLock<bool>>,
    /// Wallet unlock expiry (Unix timestamp, None = locked).
    pub wallet_unlock_expiry: Arc<RwLock<Option<u64>>>,
    /// Staking enabled flag.
    pub staking_enabled: Arc<RwLock<bool>>,
    /// Staking address.
    pub staking_address: Arc<RwLock<Option<String>>>,
    /// Whether the active staking key was imported for cold-stake delegation.
    pub staking_key_imported: Arc<RwLock<bool>>,
    /// Total blocks staked this session.
    pub blocks_staked: Arc<RwLock<u64>>,
    /// Unix timestamp of the most recent staked block (0 = never staked).
    pub last_stake_time: Arc<RwLock<u32>>,
    /// Total staking rewards earned this session (satoshis).
    pub rewards_earned_sats: Arc<RwLock<u64>>,
    /// WebSocket event broadcaster.
    pub events: EventBroadcaster,
    /// Hot wallet WIF private key (in-memory only, never persisted to disk).
    ///
    /// Populated by `POST /api/v1/wallet/unlock` after the passphrase (and TOTP,
    /// if enabled) have been verified against `wallet_encrypted`. Cleared on
    /// wallet lock or daemon restart.
    pub wallet_wif: Arc<RwLock<Option<zeroize::Zeroizing<String>>>>,
    /// Hot wallet ML-DSA authorisation key for VTR swap HTLC claims/refunds.
    pub wallet_pq_key: Arc<RwLock<Option<vtorrent_pq::PqKeypair>>>,
    /// Public Q… address for the hot-wallet PQ authorisation key.
    pub wallet_pq_address: Arc<RwLock<Option<String>>>,
    /// Signed DEX announcements waiting to be gossiped by the node.
    pub order_submit:
        Option<tokio::sync::mpsc::Sender<vtorrent_node::atomic_swap::OrderAnnouncement>>,
    /// The imported hot-wallet WIF encrypted with the wallet passphrase
    /// (Argon2id + ChaCha20-Poly1305). Set on import (and restored from disk
    /// on startup when `wallet_path` is configured); used to verify the
    /// passphrase on unlock and send.
    pub wallet_encrypted: Arc<RwLock<Option<EncryptedWallet>>>,
    /// File path where the encrypted hot wallet is persisted. `None` disables
    /// persistence (standalone/test instances).
    pub wallet_path: Option<std::path::PathBuf>,
    /// Per-wallet encrypted swap recovery records; disabled only in ephemeral instances.
    pub swap_recovery_dir: Option<std::path::PathBuf>,
    pub swap_recovery_lock: Arc<Mutex<()>>,
    /// File path recording the staking intent (`{"address": ...}`). When set,
    /// staking auto-resumes whenever the wallet is unlocked.
    pub staking_state_path: Option<std::path::PathBuf>,
    /// TOTP secret for the hot wallet's 2FA (optional, set on import).
    pub wallet_totp_secret: Arc<RwLock<Option<TotpSecret>>>,
    /// Highest TOTP time-step already accepted for this wallet.
    ///
    /// TOTP codes are valid for a ±1-step window, so without this an observed
    /// code could be replayed within ~90 seconds. Any step at or below this is
    /// rejected.
    pub wallet_totp_last_step: Arc<RwLock<Option<u64>>>,
    /// Derived change address for the hot wallet (from `wallet_wif`).
    pub wallet_change_address: Arc<RwLock<Option<String>>>,
    /// Additional unlocked hot-wallet keys (multi-address wallet), cleared on lock.
    pub wallet_extra_keys: Arc<RwLock<Vec<UnlockedHotWalletKey>>>,
    /// Public watch-only addresses and xpub accounts from the hot wallet.
    /// These contain no signing material and remain visible while locked.
    pub watch_only_entries: Arc<RwLock<Vec<vtorrent_wallet::wallet::WatchOnlyEntry>>>,
    pub watch_only_xpubs: Arc<RwLock<Vec<vtorrent_wallet::wallet::WatchOnlyXpub>>>,
    /// Directory for the encrypted RPC-wallet chat store.
    pub chat_data_dir: Option<PathBuf>,
    /// Chat network selected by the host.
    pub chat_network: Option<vtorrent_chat::ChatNetwork>,
    /// Zeroizing copy of the unlocked hot-wallet passphrase (in-memory only).
    pub hot_wallet_passphrase: Arc<RwLock<Option<zeroize::Zeroizing<String>>>>,
    /// Chat secrets decrypted from the hot wallet while unlocked, keyed by network.
    pub chat_secrets: Arc<RwLock<std::collections::BTreeMap<String, vtorrent_chat::ChatSecrets>>>,
    /// RPC chat identity selected for chat commands (owned V address; `None` = primary).
    pub chat_identity: Arc<RwLock<Option<String>>>,
    /// Serializes unlock, lock, import, and chat-secret writes end-to-end.
    /// Always acquired before `wallet_chat_lock`; no path holds swap/order-book
    /// locks while acquiring it.
    pub wallet_operation_lock: Arc<Mutex<()>>,
    /// Protects in-memory unlocked wallet state and expiry clearing. May be
    /// acquired by `is_wallet_unlocked()` from swap paths that hold
    /// `swaps`/`order_book` locks, so callers must never acquire swap/order
    /// locks while holding this lock.
    pub wallet_chat_lock: Arc<Mutex<()>>,
    /// Shared with detached chat hosts and the embedded desktop worker.
    pub chat_sends: Arc<Mutex<vtorrent_chat_runtime::ChatSendScope>>,
    /// Shared chat runtime handle installed by the daemon. `None` while the
    /// runtime is not running (standalone mode / startup).
    pub chat_runtime: Arc<RwLock<Option<vtorrent_chat_runtime::ChatRuntimeHandle>>>,
    /// P2CS scripts generated by this process. `fund_cold_stake` only accepts
    /// a script in this set, so a caller cannot redirect funds to an arbitrary
    /// cold key without first generating it through `create_cold_stake`.
    pub cold_stake_scripts: Arc<RwLock<std::collections::HashSet<Vec<u8>>>>,
    /// Single-use, short-lived WebSocket tokens (token -> expiry Unix seconds).
    /// Keeps the long-lived API key out of WebSocket URLs and headers.
    pub ws_tokens: Arc<RwLock<std::collections::HashMap<String, u64>>>,
    /// Short-lived, single-use dust-consolidation quotes keyed by quote id.
    pub consolidation_quotes: crate::consolidation::ConsolidationQuoteStore,
    pub(crate) cpfp_quotes: crate::cpfp::QuoteStore,
    /// Best block height reported by any connected peer (used for sync % calculation).
    pub best_peer_height: Arc<RwLock<u64>>,
    /// Channel for submitting locally-created transactions into the node's event loop.
    /// `None` when running in standalone/test mode (no live P2P node).
    pub tx_submit: Option<mpsc::Sender<Transaction>>,
    /// Channel for submitting locally-minted blocks (regtest faucet) into the
    /// node's event loop so they are announced to peers. `None` in standalone mode.
    pub block_submit: Option<mpsc::Sender<vtorrent_node::block::Block>>,
    /// Channel for enabling/disabling staking at runtime. `None` in standalone mode.
    pub staking_control: Option<mpsc::Sender<StakingCommand>>,
    /// Shared ban manager for operator unbans. `None` in standalone mode.
    pub ban_manager: Option<Arc<tokio::sync::RwLock<vtorrent_p2p::ban_manager::BanManager>>>,
    /// Live list of connected peers — updated by the daemon event bridge.
    pub peer_list: Arc<RwLock<Vec<PeerInfo>>>,
    /// Optional RPC API key. When set, sensitive endpoints require the
    /// `X-API-Key` header to match (constant-time compared).
    pub rpc_api_key: Option<String>,
    /// Path to the secp256k1 key that signs cold-stake funding attestations.
    /// `None` disables the endpoint.
    pub cold_stake_attestor_key_path: Option<PathBuf>,
    /// Regtest mode: enables the faucet endpoint and relaxed staking.
    pub regtest: bool,
    /// Public-testnet profile (`VTRP`, unisolated P2P, explicit seeds only).
    pub public_testnet: bool,
    /// Whether this node exposes the public testnet faucet route.
    pub testnet_faucet: bool,
    /// Trust `X-Forwarded-For` from the faucet reverse proxy for the per-IP cap.
    pub testnet_faucet_trust_proxy: bool,
    /// Human-readable network label (e.g. "vtorrent-mainnet", "vtorrent-testnet",
    /// "vtorrent-regtest"). Set by the daemon from its config.
    pub network: String,
    /// Regtest mock time (Unix timestamp). When set, time-dependent checks
    /// (e.g. HTLC expiry) use this instead of the wall clock. `None` = real time.
    pub mock_time: Arc<RwLock<Option<u64>>>,
    /// Per-IP rate limiter (sliding window, 100 req/min).
    pub rate_limiter: SharedRateLimiter,
    /// Faucet per-address cooldown (address → last claim time). Prevents
    /// draining the regtest faucet by repeated requests from the same address.
    pub faucet_cooldowns:
        Arc<tokio::sync::RwLock<std::collections::HashMap<String, std::time::Instant>>>,
    /// Public-testnet faucet address/global cooldown state.
    pub testnet_faucet_state: Arc<Mutex<TestnetFaucetState>>,
    /// Public-testnet faucet process counters.
    pub testnet_faucet_claims: Arc<std::sync::atomic::AtomicU64>,
    pub testnet_faucet_rejections_invalid: Arc<std::sync::atomic::AtomicU64>,
    pub testnet_faucet_rejections_address: Arc<std::sync::atomic::AtomicU64>,
    pub testnet_faucet_rejections_ip: Arc<std::sync::atomic::AtomicU64>,
    pub testnet_faucet_rejections_global: Arc<std::sync::atomic::AtomicU64>,
}

impl AppState {
    pub fn incentive_payments_enabled(&self) -> bool {
        self.incentive_policy
            .is_none_or(|policy| policy.incentive_payments_enabled)
    }

    pub(crate) fn incentive_retries_available(&self) -> bool {
        self.incentive_payments_enabled()
            && !self
                .incentive_worker_stop
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_cancelled()
    }

    /// Create an AppState that shares the live chain and mempool Arcs from the
    /// P2P node.  This is the constructor used by `vtorrent-daemon` so that RPC
    /// responses always reflect the current chain state.
    pub fn new_with_shared(chain: Arc<Mutex<Chain>>, mempool: Arc<Mutex<Mempool>>) -> Self {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();

        AppState {
            chain,
            mempool,
            order_book: Arc::new(RwLock::new(SwapOrderBook::new())),
            swaps: Arc::new(RwLock::new(std::collections::HashMap::new())),
            torrent_sessions: Arc::new(RwLock::new(SessionManager::new())),
            download_dir: Arc::new(RwLock::new(std::path::PathBuf::from("downloads"))),
            #[cfg(feature = "discovery-lab")]
            discovery: Arc::default(),
            #[cfg(feature = "discovery-lab")]
            discovery_sessions: Arc::default(),
            torrent_limits: Arc::new(vtorrent_torrent::limits::TorrentRateLimiter::new(0, 0)),
            seed_ratio_target: Arc::new(RwLock::new(0.0)),
            torrent_cancels: Arc::new(RwLock::new(std::collections::HashMap::new())),
            torrent_tasks: Default::default(),
            torrent_seeder: Arc::new(RwLock::new(None)),
            torrent_state_path: None,
            incentive_ledger_path: None,
            incentive_policy: None,
            incentive_cancel: Default::default(),
            incentive_lock_cancel: Arc::new(
                RwLock::new(tokio_util::sync::CancellationToken::new()),
            ),
            incentive_worker_stop: Default::default(),
            incentive_retry_requests: Arc::new(std::sync::Mutex::new(Vec::new())),
            torrent_catalog: Arc::new(RwLock::new(TorrentCatalog::default())),
            name_registry: Arc::new(RwLock::new(crate::names::NameRegistry::default())),
            admin_operation_lock: Arc::new(Mutex::new(())),
            catalog_availability_cache: Arc::new(Mutex::new(std::collections::HashMap::new())),
            catalog_tracker_cache: Arc::new(Mutex::new(std::collections::HashMap::new())),
            torrent_catalog_path: None,
            catalog_catchup_blocks: 50_000,
            catalog_max_entries: 50_000,
            catalog_announce_cooldowns: Arc::new(std::sync::Mutex::new(
                std::collections::HashMap::new(),
            )),
            torrent_sources: Arc::new(RwLock::new(std::collections::HashMap::new())),
            torrent_resume_on_unlock: Arc::new(RwLock::new(std::collections::HashSet::new())),
            torrent_seeding_requested: Arc::new(RwLock::new(false)),
            torrent_announce_port: Arc::new(AtomicU16::new(0)),
            torrent_port_mapping: Arc::new(RwLock::new(
                vtorrent_torrent::portmap::PortMappingStatus::default(),
            )),
            vtr_min_holding_sats: 0,
            vtr_min_holding_age_secs: 0,
            max_active_downloads: 3,
            torrent_queue: Arc::new(Mutex::new(std::collections::VecDeque::new())),
            torrent_session_limiters: Arc::new(Mutex::new(std::collections::HashMap::new())),
            torrent_removal_guard: Arc::new(std::sync::Mutex::new(None)),
            spv_chain: Arc::new(RwLock::new(SpvChain::new())),
            stake_proofs: Arc::new(RwLock::new(std::collections::HashMap::new())),
            btc_wallet: Arc::new(RwLock::new(None)),
            btc_swap_scan_lock: Arc::new(Mutex::new(())),
            vtr_funding_lock: Arc::new(Mutex::new(())),
            btc_network: Arc::new(RwLock::new(bitcoin::Network::Bitcoin)),
            btc_peer: Arc::new(RwLock::new(None)),
            btc_peer_cache: Arc::new(RwLock::new(Vec::new())),
            btc_peer_cache_path: None,
            btc_health: Arc::new(BtcSyncHealth::default()),
            start_time: now,
            peer_count: Arc::new(RwLock::new(0)),
            syncing: Arc::new(RwLock::new(false)),
            wallet_unlock_expiry: Arc::new(RwLock::new(None)),
            staking_enabled: Arc::new(RwLock::new(false)),
            staking_address: Arc::new(RwLock::new(None)),
            staking_key_imported: Arc::new(RwLock::new(false)),
            blocks_staked: Arc::new(RwLock::new(0)),
            last_stake_time: Arc::new(RwLock::new(0)),
            rewards_earned_sats: Arc::new(RwLock::new(0)),
            events: EventBroadcaster::new(1024),
            wallet_wif: Arc::new(RwLock::new(None)),
            wallet_pq_key: Arc::new(RwLock::new(None)),
            wallet_pq_address: Arc::new(RwLock::new(None)),
            order_submit: None,
            wallet_encrypted: Arc::new(RwLock::new(None)),
            wallet_totp_secret: Arc::new(RwLock::new(None)),
            wallet_totp_last_step: Arc::new(RwLock::new(None)),
            wallet_change_address: Arc::new(RwLock::new(None)),
            wallet_extra_keys: Arc::new(RwLock::new(Vec::new())),
            watch_only_entries: Arc::new(RwLock::new(Vec::new())),
            watch_only_xpubs: Arc::new(RwLock::new(Vec::new())),
            chat_data_dir: None,
            chat_network: None,
            hot_wallet_passphrase: Arc::new(RwLock::new(None)),
            chat_secrets: Arc::new(RwLock::new(std::collections::BTreeMap::new())),
            chat_identity: Arc::new(RwLock::new(None)),
            wallet_operation_lock: Arc::new(Mutex::new(())),
            wallet_chat_lock: Arc::new(Mutex::new(())),
            chat_sends: Arc::default(),
            chat_runtime: Arc::new(RwLock::new(None)),
            cold_stake_scripts: Arc::new(RwLock::new(std::collections::HashSet::new())),
            ws_tokens: Arc::new(RwLock::new(std::collections::HashMap::new())),
            consolidation_quotes: crate::consolidation::new_consolidation_quote_store(),
            cpfp_quotes: Default::default(),
            best_peer_height: Arc::new(RwLock::new(0)),
            tx_submit: None,
            block_submit: None,
            staking_control: None,
            ban_manager: None,
            peer_list: Arc::new(RwLock::new(Vec::new())),
            wallet_path: None,
            swap_recovery_dir: None,
            swap_recovery_lock: Arc::new(Mutex::new(())),
            staking_state_path: None,
            rpc_api_key: None,
            cold_stake_attestor_key_path: None,
            regtest: false,
            public_testnet: false,
            testnet_faucet: false,
            testnet_faucet_trust_proxy: false,
            network: "vtorrent-mainnet".to_string(),
            mock_time: Arc::new(RwLock::new(None)),
            rate_limiter: crate::ratelimit::new_shared_limiter(),
            faucet_cooldowns: Arc::new(tokio::sync::RwLock::new(std::collections::HashMap::new())),
            testnet_faucet_state: Arc::new(Mutex::new(TestnetFaucetState::default())),
            testnet_faucet_claims: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            testnet_faucet_rejections_invalid: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            testnet_faucet_rejections_address: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            testnet_faucet_rejections_ip: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            testnet_faucet_rejections_global: Arc::new(std::sync::atomic::AtomicU64::new(0)),
        }
    }

    /// Create a new AppState with a fresh chain and empty components.
    /// Used by standalone RPC server instances and tests.
    pub fn new() -> Self {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();

        AppState {
            chain: Arc::new(Mutex::new(
                Chain::new().expect("failed to initialize chain"),
            )),
            mempool: Arc::new(Mutex::new(Mempool::new(10_000))),
            order_book: Arc::new(RwLock::new(SwapOrderBook::new())),
            swaps: Arc::new(RwLock::new(std::collections::HashMap::new())),
            torrent_sessions: Arc::new(RwLock::new(SessionManager::new())),
            download_dir: Arc::new(RwLock::new(std::path::PathBuf::from("downloads"))),
            #[cfg(feature = "discovery-lab")]
            discovery: Arc::default(),
            #[cfg(feature = "discovery-lab")]
            discovery_sessions: Arc::default(),
            torrent_limits: Arc::new(vtorrent_torrent::limits::TorrentRateLimiter::new(0, 0)),
            seed_ratio_target: Arc::new(RwLock::new(0.0)),
            torrent_cancels: Arc::new(RwLock::new(std::collections::HashMap::new())),
            torrent_tasks: Default::default(),
            torrent_seeder: Arc::new(RwLock::new(None)),
            torrent_state_path: None,
            incentive_ledger_path: None,
            incentive_policy: None,
            incentive_cancel: Default::default(),
            incentive_lock_cancel: Arc::new(
                RwLock::new(tokio_util::sync::CancellationToken::new()),
            ),
            incentive_worker_stop: Default::default(),
            incentive_retry_requests: Arc::new(std::sync::Mutex::new(Vec::new())),
            torrent_catalog: Arc::new(RwLock::new(TorrentCatalog::default())),
            name_registry: Arc::new(RwLock::new(crate::names::NameRegistry::default())),
            admin_operation_lock: Arc::new(Mutex::new(())),
            catalog_availability_cache: Arc::new(Mutex::new(std::collections::HashMap::new())),
            catalog_tracker_cache: Arc::new(Mutex::new(std::collections::HashMap::new())),
            torrent_catalog_path: None,
            catalog_catchup_blocks: 50_000,
            catalog_max_entries: 50_000,
            catalog_announce_cooldowns: Arc::new(std::sync::Mutex::new(
                std::collections::HashMap::new(),
            )),
            torrent_sources: Arc::new(RwLock::new(std::collections::HashMap::new())),
            torrent_resume_on_unlock: Arc::new(RwLock::new(std::collections::HashSet::new())),
            torrent_seeding_requested: Arc::new(RwLock::new(false)),
            torrent_announce_port: Arc::new(AtomicU16::new(0)),
            torrent_port_mapping: Arc::new(RwLock::new(
                vtorrent_torrent::portmap::PortMappingStatus::default(),
            )),
            vtr_min_holding_sats: 0,
            vtr_min_holding_age_secs: 0,
            max_active_downloads: 3,
            torrent_queue: Arc::new(Mutex::new(std::collections::VecDeque::new())),
            torrent_session_limiters: Arc::new(Mutex::new(std::collections::HashMap::new())),
            torrent_removal_guard: Arc::new(std::sync::Mutex::new(None)),
            spv_chain: Arc::new(RwLock::new(SpvChain::new())),
            stake_proofs: Arc::new(RwLock::new(std::collections::HashMap::new())),
            btc_wallet: Arc::new(RwLock::new(None)),
            btc_swap_scan_lock: Arc::new(Mutex::new(())),
            vtr_funding_lock: Arc::new(Mutex::new(())),
            btc_network: Arc::new(RwLock::new(bitcoin::Network::Bitcoin)),
            btc_peer: Arc::new(RwLock::new(None)),
            btc_peer_cache: Arc::new(RwLock::new(Vec::new())),
            btc_peer_cache_path: None,
            btc_health: Arc::new(BtcSyncHealth::default()),
            start_time: now,
            peer_count: Arc::new(RwLock::new(0)),
            syncing: Arc::new(RwLock::new(false)),
            wallet_unlock_expiry: Arc::new(RwLock::new(None)),
            staking_enabled: Arc::new(RwLock::new(false)),
            staking_address: Arc::new(RwLock::new(None)),
            staking_key_imported: Arc::new(RwLock::new(false)),
            blocks_staked: Arc::new(RwLock::new(0)),
            last_stake_time: Arc::new(RwLock::new(0)),
            rewards_earned_sats: Arc::new(RwLock::new(0)),
            events: EventBroadcaster::new(1024),
            wallet_wif: Arc::new(RwLock::new(None)),
            wallet_pq_key: Arc::new(RwLock::new(None)),
            wallet_pq_address: Arc::new(RwLock::new(None)),
            order_submit: None,
            wallet_encrypted: Arc::new(RwLock::new(None)),
            wallet_totp_secret: Arc::new(RwLock::new(None)),
            wallet_totp_last_step: Arc::new(RwLock::new(None)),
            wallet_change_address: Arc::new(RwLock::new(None)),
            wallet_extra_keys: Arc::new(RwLock::new(Vec::new())),
            watch_only_entries: Arc::new(RwLock::new(Vec::new())),
            watch_only_xpubs: Arc::new(RwLock::new(Vec::new())),
            chat_data_dir: None,
            chat_network: None,
            hot_wallet_passphrase: Arc::new(RwLock::new(None)),
            chat_secrets: Arc::new(RwLock::new(std::collections::BTreeMap::new())),
            chat_identity: Arc::new(RwLock::new(None)),
            wallet_operation_lock: Arc::new(Mutex::new(())),
            wallet_chat_lock: Arc::new(Mutex::new(())),
            chat_sends: Arc::default(),
            chat_runtime: Arc::new(RwLock::new(None)),
            cold_stake_scripts: Arc::new(RwLock::new(std::collections::HashSet::new())),
            ws_tokens: Arc::new(RwLock::new(std::collections::HashMap::new())),
            consolidation_quotes: crate::consolidation::new_consolidation_quote_store(),
            cpfp_quotes: Default::default(),
            best_peer_height: Arc::new(RwLock::new(0)),
            tx_submit: None,
            block_submit: None,
            staking_control: None,
            ban_manager: None,
            peer_list: Arc::new(RwLock::new(Vec::new())),
            wallet_path: None,
            swap_recovery_dir: None,
            swap_recovery_lock: Arc::new(Mutex::new(())),
            staking_state_path: None,
            rpc_api_key: None,
            cold_stake_attestor_key_path: None,
            regtest: false,
            public_testnet: false,
            testnet_faucet: false,
            testnet_faucet_trust_proxy: false,
            network: "vtorrent-mainnet".to_string(),
            mock_time: Arc::new(RwLock::new(None)),
            rate_limiter: crate::ratelimit::new_shared_limiter(),
            faucet_cooldowns: Arc::new(tokio::sync::RwLock::new(std::collections::HashMap::new())),
            testnet_faucet_state: Arc::new(Mutex::new(TestnetFaucetState::default())),
            testnet_faucet_claims: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            testnet_faucet_rejections_invalid: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            testnet_faucet_rejections_address: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            testnet_faucet_rejections_ip: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            testnet_faucet_rejections_global: Arc::new(std::sync::atomic::AtomicU64::new(0)),
        }
    }

    /// Check if the wallet is currently unlocked.
    ///
    /// If the unlock has expired, the hot key is cleared from memory so it
    /// cannot linger indefinitely. Serialized with unlock/lock/import and
    /// chat-secret writes so an expiry clear cannot clobber a fresh unlock.
    pub async fn is_wallet_unlocked(&self) -> bool {
        let _guard = self.wallet_chat_lock.lock().await;
        self.wallet_unlocked_under_lock().await
    }

    /// Check unlock state when the caller already holds `wallet_chat_lock`.
    ///
    /// Re-checks expiry and clears all unlocked state under the held lock.
    pub(crate) async fn wallet_unlocked_under_lock(&self) -> bool {
        let expiry = *self.wallet_unlock_expiry.read().await;
        match expiry {
            None => false,
            Some(exp) => {
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs();
                if exp != 0 && now >= exp {
                    self.clear_unlocked_wallet_state().await;
                    false
                } else {
                    true
                }
            }
        }
    }

    /// Clear in-memory unlocked wallet state. Caller must hold
    /// `wallet_chat_lock`.
    pub(crate) async fn clear_unlocked_wallet_state(&self) {
        #[cfg(feature = "discovery-lab")]
        self.discovery.cancel_all();
        self.cpfp_quotes.lock().await.clear();
        let cancel = self.incentive_lock_cancel.read().await.clone();
        cancel.cancel();
        self.chat_sends.lock().await.revoke().await;
        *self.wallet_wif.write().await = None;
        *self.wallet_pq_key.write().await = None;
        *self.wallet_pq_address.write().await = None;
        *self.wallet_change_address.write().await = None;
        self.wallet_extra_keys.write().await.clear();
        self.cold_stake_scripts.write().await.clear();
        *self.wallet_unlock_expiry.write().await = None;
        *self.hot_wallet_passphrase.write().await = None;
        self.chat_secrets.write().await.clear();
        *self.chat_identity.write().await = None;
    }

    /// Arm a fresh unsigned-payment generation after a successful unlock or
    /// wallet restore. Caller must hold `wallet_chat_lock` so a concurrent lock
    /// cannot cancel the old generation between restoring the key and arming.
    pub async fn arm_incentive_preparation(&self) {
        *self.incentive_lock_cancel.write().await = tokio_util::sync::CancellationToken::new();
    }

    /// Clear an expired unlock so unsigned payments cannot continue to sign.
    pub(crate) async fn expire_wallet_unlock_if_due(&self) -> bool {
        let _guard = self.wallet_chat_lock.lock().await;
        let expiry = *self.wallet_unlock_expiry.read().await;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        if expiry.is_some_and(|exp| exp != 0 && now >= exp) {
            self.clear_unlocked_wallet_state().await;
            true
        } else {
            false
        }
    }

    /// Lock the wallet, clearing the hot key and change address from memory.
    pub async fn lock_wallet(&self) {
        let _operation_guard = self.wallet_operation_lock.lock().await;
        let _guard = self.wallet_chat_lock.lock().await;
        self.clear_unlocked_wallet_state().await;
    }
}

impl Default for AppState {
    fn default() -> Self {
        Self::new()
    }
}

pub fn chat_network_for_profile(
    public_testnet: bool,
    testnet: bool,
    regtest: bool,
) -> vtorrent_chat::ChatNetwork {
    if public_testnet || testnet {
        vtorrent_chat::ChatNetwork::Testnet
    } else if regtest {
        vtorrent_chat::ChatNetwork::Regtest
    } else {
        vtorrent_chat::ChatNetwork::Mainnet
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vtorrent_chat::ChatNetwork;

    #[tokio::test]
    async fn lock_wallet_clears_session_cold_stake_scripts() {
        let state = AppState::new();
        *state.wallet_change_address.write().await = Some("Vtest".into());
        state
            .cold_stake_scripts
            .write()
            .await
            .insert(vec![0x51, 0x52]);
        state.lock_wallet().await;
        assert!(state.wallet_change_address.read().await.is_none());
        assert!(state.cold_stake_scripts.read().await.is_empty());
    }

    #[test]
    fn incentive_state_defaults_and_shares_retry_queue() {
        let state = AppState::new();
        assert!(state.incentive_ledger_path.is_none());
        assert!(state.incentive_retry_requests.lock().unwrap().is_empty());

        let shared = AppState::new_with_shared(
            Arc::new(Mutex::new(Chain::new().expect("chain"))),
            Arc::new(Mutex::new(Mempool::new(10_000))),
        );
        assert!(shared.incentive_ledger_path.is_none());
        assert!(shared.incentive_retry_requests.lock().unwrap().is_empty());

        shared
            .incentive_retry_requests
            .lock()
            .unwrap()
            .push([1u8; 20]);
        let clone = shared.clone();
        clone
            .incentive_retry_requests
            .lock()
            .unwrap()
            .push([2u8; 20]);
        let queued = shared.incentive_retry_requests.lock().unwrap();
        assert_eq!(queued.as_slice(), &[[1u8; 20], [2u8; 20]]);
    }

    #[test]
    fn chat_network_for_profile_maps_public_testnet_and_legacy_testnet_to_testnet() {
        assert_eq!(
            chat_network_for_profile(true, false, true),
            ChatNetwork::Testnet
        );
        assert_eq!(
            chat_network_for_profile(false, true, false),
            ChatNetwork::Testnet
        );
        assert_eq!(
            chat_network_for_profile(false, false, true),
            ChatNetwork::Regtest
        );
        assert_eq!(
            chat_network_for_profile(false, false, false),
            ChatNetwork::Mainnet
        );
    }
}
