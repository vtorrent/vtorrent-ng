use serde::{Deserialize, Serialize};

// ─── Node / Chain ─────────────────────────────────────────────────────────────

#[derive(Debug, Serialize, Deserialize)]
pub struct NodeInfoResponse {
    pub version: String,
    pub network: String,
    pub block_height: u64,
    pub best_block_hash: String,
    pub connections: usize,
    pub syncing: bool,
    /// Sync progress as a percentage (0.0–100.0). 100.0 means fully synced.
    pub sync_percent: f64,
    /// Number of transactions currently in the mempool.
    pub mempool_size: usize,
    pub uptime_secs: u64,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct BlockHeightResponse {
    pub height: u64,
    pub hash: String,
    pub timestamp: u32,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct BlockResponse {
    pub hash: String,
    pub height: u64,
    pub version: u32,
    pub prev_hash: String,
    pub merkle_root: String,
    pub timestamp: u32,
    pub bits: u32,
    pub nonce: u32,
    pub tx_count: usize,
    pub size_bytes: usize,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct MempoolResponse {
    pub count: usize,
    pub size_bytes: usize,
    pub txids: Vec<String>,
}

/// Detailed transaction data for `GET /api/v1/blockchain/tx/:txid`.
#[derive(Debug, Serialize, Deserialize)]
pub struct TransactionLookupResponse {
    pub txid: String,
    /// `None` when the transaction is still in the mempool.
    pub block_hash: Option<String>,
    /// `None` when the transaction is still in the mempool.
    pub block_height: Option<u32>,
    pub version: u32,
    pub tx_type: String,
    pub inputs: Vec<TransactionInputResponse>,
    pub outputs: Vec<TransactionOutputResponse>,
    pub lock_time: u32,
    pub claim_address: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct TransactionInputResponse {
    pub prev_txid: String,
    pub prev_vout: u32,
    pub script_sig: String,
    pub sequence: u32,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct TransactionOutputResponse {
    pub value_satoshis: u64,
    pub script_pubkey: String,
}

/// Request for `POST /api/v1/blockchain/broadcast`.
/// `raw_tx` is the hexadecimal bincode serialization of a vTorrent transaction.
#[derive(Debug, Serialize, Deserialize)]
pub struct BroadcastTransactionRequest {
    pub raw_tx: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct BroadcastTransactionResponse {
    pub txid: String,
    pub accepted: bool,
    /// True when a live node accepted the transaction for P2P relay.
    pub relayed: bool,
}

#[derive(Debug, Deserialize)]
pub struct WalletUtxosQuery {
    /// Optional public address to inspect; defaults to the imported hot-wallet address.
    pub address: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct WalletUtxoResponse {
    pub txid: String,
    pub vout: u32,
    pub value_satoshis: u64,
    pub script_pubkey: String,
    pub block_height: u32,
    pub block_timestamp: u32,
    /// Height at or after which the output can no longer be spent. Present only
    /// when gated state rent is active.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expiry_height: Option<u32>,
    /// Blocks left before expiry, when an expiry is set.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blocks_until_expiry: Option<u32>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct WalletUtxosResponse {
    pub address: String,
    #[serde(default)]
    pub addresses: Vec<String>,
    pub total_satoshis: u64,
    pub utxos: Vec<WalletUtxoResponse>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct FeeEstimateResponse {
    pub recommended_sat_per_byte: u64,
    pub minimum_sat_per_byte: u64,
    pub median_sat_per_byte: u64,
    pub mempool_transactions: usize,
    /// Target-based estimates: `(target_blocks, sat_per_byte)`, monotonic.
    #[serde(default)]
    pub targets: Vec<FeeTarget>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct FeeTarget {
    pub target_blocks: u32,
    pub sat_per_byte: u64,
    pub source: Option<String>,
    pub confidence: Option<vtorrent_node::mempool::Confidence>,
}

// ─── Wallet ───────────────────────────────────────────────────────────────────

/// A single confirmed transaction summary for the wallet history endpoint.
#[derive(Debug, Serialize, Deserialize)]
pub struct TransactionResponse {
    pub txid: String,
    pub block_height: u32,
    pub timestamp: u32,
    pub tx_type: String,
    pub amount_satoshis: u64,
    pub display: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct BalanceResponse {
    pub confirmed: u64,
    pub unconfirmed: u64,
    pub staking: u64,
    pub display: String,
    /// Confirmed balance of watch-only addresses, reported separately from
    /// spendable funds.
    #[serde(default)]
    pub watch_only: u64,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct AddressesResponse {
    pub addresses: Vec<AddressInfo>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct AddressInfo {
    pub address: String,
    pub label: Option<String>,
    pub balance: u64,
    pub is_change: bool,
    #[serde(default)]
    pub watch_only: bool,
}

#[derive(Serialize, Deserialize)]
pub struct SendRequest {
    pub to_address: String,
    pub amount_satoshis: u64,
    pub passphrase: zeroize::Zeroizing<String>,
    pub otp_code: Option<String>,
    pub memo: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub struct FundColdStakeRequest {
    /// Hex-encoded P2CS scriptPubKey to fund.
    pub script_pubkey: String,
    pub amount_satoshis: u64,
    pub passphrase: zeroize::Zeroizing<String>,
    pub otp_code: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct SendResponse {
    pub txid: String,
    pub amount_satoshis: u64,
    pub fee_satoshis: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_from: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name_fresh: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name_warning: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub struct UnlockRequest {
    pub passphrase: zeroize::Zeroizing<String>,
    pub otp_code: Option<String>,
    /// Seconds to keep unlocked (0 = until manually locked).
    pub timeout_secs: u64,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ChangePassphraseRequest {
    pub current_passphrase: zeroize::Zeroizing<String>,
    pub new_passphrase: zeroize::Zeroizing<String>,
    #[serde(default)]
    pub otp_code: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct UnlockResponse {
    pub success: bool,
    pub expires_at: Option<u64>,
}

// ─── Staking ──────────────────────────────────────────────────────────────────

#[derive(Debug, Serialize, Deserialize)]
pub struct StakingStatusResponse {
    pub enabled: bool,
    pub staking_address: Option<String>,
    pub owned: bool,
    pub warning: Option<String>,
    pub eligible_utxos: usize,
    pub total_staking_satoshis: u64,
    pub eligible_staking_satoshis: u64,
    pub immature_utxos: usize,
    pub immature_staking_satoshis: u64,
    pub expired_utxos: usize,
    pub expired_staking_satoshis: u64,
    pub next_maturity_at: Option<u32>,
    pub next_maturity_in_seconds: Option<u64>,
    pub min_stake_age_seconds: u64,
    pub max_stake_age_seconds: u64,
    /// Expected staking reward per day, in satoshis (divide by COIN for VTR).
    pub expected_reward_per_day: f64,
    pub last_stake_time: Option<u32>,
    pub blocks_staked: u64,
    pub wallet_unlocked: bool,
}

#[derive(Debug, Default, Deserialize)]
pub struct StakeHealthQuery {
    pub address: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StakeHealthUtxo {
    pub txid: String,
    pub vout: u32,
    pub value_sats: u64,
    pub block_height: u32,
    pub block_timestamp: u32,
    pub coin_age_seconds: u64,
    /// `eligible`, `immature`, `expired`, or `dust`.
    pub status: String,
    pub next_eligible_at: Option<u64>,
    pub seconds_until_eligible: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StakeConsolidationGuidance {
    pub recommended: bool,
    pub dust_utxos: usize,
    pub dust_sats: u64,
    pub min_output_sats: u64,
    pub dust_can_form_stakeable: bool,
    pub reason: String,
    pub timing_guidance: String,
    pub fee_guidance: String,
    pub privacy_guidance: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StakeHealthResponse {
    pub address: Option<String>,
    pub as_of_timestamp: u32,
    pub min_stake_amount_sats: u64,
    pub min_stake_age_seconds: u64,
    pub max_stake_age_seconds: u64,
    pub total_staking_sats: u64,
    pub eligible_staking_sats: u64,
    pub effective_stake_weight_sats: u64,
    pub eligible_fraction: f64,
    pub eligible_utxos: usize,
    pub immature_utxos: usize,
    pub immature_sats: u64,
    pub expired_utxos: usize,
    pub expired_sats: u64,
    pub dust_utxos: usize,
    pub dust_sats: u64,
    pub next_maturity_at: Option<u32>,
    pub next_maturity_in_seconds: Option<u64>,
    pub expected_reward_per_day: f64,
    pub consolidation: StakeConsolidationGuidance,
    pub utxos: Vec<StakeHealthUtxo>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActivityResponse {
    pub txid: String,
    pub status: String,
    pub tx_type: String,
    pub amount_satoshis: u64,
    pub timestamp: u32,
    pub block_height: u32,
    pub confirmations: u32,
    pub fee_satoshis: u64,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StakingRewardItem {
    pub height: u64,
    pub timestamp: u32,
    pub block_hash: String,
    pub reward_sats: u64,
    pub staker_address: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StakingRewardsResponse {
    pub tip_height: u64,
    pub rewards: Vec<StakingRewardItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StakingRewardsQuery {
    pub limit: Option<u64>,
    pub address: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub struct StakingStartRequest {
    pub address: String,
    pub staking_wif: Option<zeroize::Zeroizing<String>>,
    pub passphrase: zeroize::Zeroizing<String>,
    pub otp_code: Option<String>,
}

// ─── Torrent ──────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TorrentFileResponse {
    pub index: u32,
    pub path: String,
    pub length: u64,
    pub priority: vtorrent_torrent::metainfo::FilePriority,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TorrentPeerResponse {
    pub ip: String,
    pub port: u16,
    pub peer_id: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct CatalogPreview {
    pub name: String,
    pub tracker: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct TorrentSessionResponse {
    pub id: String,
    pub name: String,
    pub info_hash: String,
    pub state: String,
    pub progress: f64,
    pub size_bytes: u64,
    pub downloaded_bytes: u64,
    pub uploaded_bytes: u64,
    pub download_speed: u64,
    pub upload_speed: u64,
    pub peer_count: usize,
    /// Why the session entered `Error`, when the engine gave up.
    pub error: Option<String>,
    pub files: Vec<TorrentFileResponse>,
    pub selected_bytes_total: u64,
    pub selected_bytes_done: u64,
    pub eta_secs: Option<u64>,
    pub peers: Vec<TorrentPeerResponse>,
    pub trackers: Vec<String>,
    #[serde(default)]
    pub catalog_preview: Option<CatalogPreview>,
    pub download_limit_bytes_per_sec: u64,
    pub upload_limit_bytes_per_sec: u64,
    /// Request pieces in ascending order instead of rarest-first.
    pub sequential: bool,
    pub vtr_earned_satoshis: u64,
    pub vtr_paid_satoshis: u64,
    pub vtr_pending_earned_satoshis: u64,
    pub vtr_pending_owed_satoshis: u64,
    pub vtr_settled_earned_satoshis: u64,
    pub vtr_settled_paid_satoshis: u64,
    /// Number of peers whose incentive payment failed or awaits retry.
    #[serde(default)]
    pub vtr_failed_payment_peers: usize,
    /// Most recent sanitized payment failure reason for this session.
    #[serde(default)]
    pub vtr_last_payment_error: Option<String>,
    /// Earliest Unix timestamp for the next payment retry, or 0 when none is scheduled.
    #[serde(default)]
    pub vtr_next_payment_retry_at: u64,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct IncentivePolicy {
    pub incentive_payments_enabled: bool,
    pub incentive_budget_sats: u64,
    pub incentive_payment_cap_sats: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TorrentSettingsResponse {
    #[serde(flatten)]
    pub incentive_policy: Option<IncentivePolicy>,
    #[serde(flatten)]
    pub settlement: crate::incentive_failures::SettlementStatus,
    pub download_dir: String,
    pub download_limit_bytes_per_sec: u64,
    pub upload_limit_bytes_per_sec: u64,
    pub seed_ratio_target: f64,
    /// Whether this node accepts inbound torrent connections.
    pub seeding: bool,
    /// Number of completed torrents currently served to inbound peers.
    pub seeded_torrents: usize,
    /// Confirmed VTR holding required for downloads and chat. Zero disables it.
    pub vtr_min_holding_sats: u64,
    /// Minimum age in seconds for a confirmed output to count. Zero disables it.
    pub vtr_min_holding_age_secs: u64,
    /// Current peer encryption policy: `off`, `prefer`, or `require`.
    pub torrent_encryption: String,
    /// Automatic inbound-seeder port mapping state.
    pub port_mapping: vtorrent_torrent::portmap::PortMappingStatus,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TorrentSettingsRequest {
    pub download_dir: String,
    pub download_limit_bytes_per_sec: u64,
    pub upload_limit_bytes_per_sec: u64,
    pub seed_ratio_target: f64,
    /// Optional because older clients do not send it. The RPC applies it for
    /// the current process only; the desktop persists its own setting.
    #[serde(default)]
    pub torrent_encryption: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct AddTorrentRequest {
    /// Either a magnet URI or base64-encoded .torrent file bytes.
    pub source: String,
    /// "magnet" or "file"
    pub source_type: String,
    /// VTR wallet address for incentive payments.
    pub wallet_address: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct AddTorrentResponse {
    pub session_id: String,
    pub info_hash: String,
    pub name: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct AdoptTorrentRequest {
    /// Absolute path to a local `.torrent` file.
    pub torrent_path: String,
    /// Absolute download directory. Defaults to the node's configured one.
    #[serde(default)]
    pub download_dir: Option<String>,
    /// Wallet address for incentive receipts. Defaults to the unlocked hot wallet.
    #[serde(default)]
    pub wallet_address: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct AdoptTorrentResponse {
    pub session_id: String,
    pub info_hash: String,
    pub name: String,
    pub adopted_pieces: u32,
}

// ─── DEX / Atomic Swaps ───────────────────────────────────────────────────────

#[derive(Debug, Serialize, Deserialize)]
pub struct DexOrderResponse {
    pub id: String,
    pub maker_address: String,
    #[serde(default)]
    pub maker_pq_address: Option<String>,
    pub offer_amount_satoshis: u64,
    pub offer_asset: String,
    pub request_amount_satoshis: u64,
    pub request_asset: String,
    pub rate: f64,
    pub status: String,
    /// HTLC funding transaction ID once the maker has funded the VTR side.
    pub funding_txid: Option<String>,
    pub created_at: u64,
    pub expires_at: u64,
    #[serde(default)]
    pub match_details: Option<MatchOrderResponse>,
    #[serde(default)]
    pub btc_claim_recorded: bool,
}

#[derive(Serialize, Deserialize)]
pub struct PlaceOrderRequest {
    pub maker_address: String,
    /// The maker's BTC address (where they receive BTC when claiming).
    pub maker_btc_address: Option<String>,
    pub offer_amount_satoshis: u64,
    pub offer_asset: String,
    pub request_amount_satoshis: u64,
    pub request_asset: String,
    /// Expiry in seconds from now.
    pub expiry_secs: u64,
    pub passphrase: zeroize::Zeroizing<String>,
    pub otp_code: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct PlaceOrderResponse {
    pub order_id: String,
    /// The VTR HTLC funding address. `None` until a taker matches the order and
    /// supplies the recipient address (the HTLC redeem script needs it).
    pub htlc_address: Option<String>,
    /// The maker's ML-DSA refund key (`Q…`).
    #[serde(default)]
    pub maker_pq_address: Option<String>,
    pub hash_lock: String,
    pub funding_txid: Option<String>,
    pub status: String,
}

// ─── Legacy Claim ─────────────────────────────────────────────────────────────

#[derive(Debug, Serialize, Deserialize)]
pub struct ClaimCheckRequest {
    /// Legacy VTR address (starts with V).
    pub legacy_address: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ClaimCheckResponse {
    pub address: String,
    pub claimable_satoshis: u64,
    pub display: String,
    pub already_claimed: bool,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ClaimSubmitRequest {
    /// WIF-encoded private key for the legacy address.
    pub wif_private_key: String,
    /// New chain address to receive the claimed VTR.
    pub recipient_address: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ClaimSubmitResponse {
    pub txid: String,
    pub claimed_satoshis: u64,
    pub recipient_address: String,
}

/// Request body for `POST /api/v1/blockchain/bootstrap`.
///
/// Mines the height-1 bootstrap claim block. Genesis has no stakeable UTXO, so
/// this is the only way a fresh chain can begin staking (T3).
#[derive(Debug, Serialize, Deserialize)]
pub struct BootstrapRequest {
    /// WIF-encoded private key for a legacy snapshot address.
    pub wif_private_key: String,
    /// New-chain address to receive the bootstrap claim.
    pub recipient_address: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct BootstrapResponse {
    pub txid: String,
    pub block_hash: String,
    pub block_height: u64,
    pub claimed_satoshis: u64,
    pub recipient_address: String,
}

// ─── Wallet Import ───────────────────────────────────────────────────────────

/// Request body for `POST /api/v1/wallet/import`.
/// Imports a WIF-encoded private key into the hot wallet for signing.
#[derive(Serialize, Deserialize)]
pub struct ImportWalletRequest {
    /// WIF-encoded private key.
    pub wif: zeroize::Zeroizing<String>,
    /// Passphrase used to encrypt the imported key. Required to unlock the
    /// wallet and to sign transactions afterwards.
    pub passphrase: zeroize::Zeroizing<String>,
    /// Optional Base32-encoded TOTP secret. When set, unlock and send require
    /// a valid TOTP code in addition to the passphrase.
    pub otp_secret: Option<zeroize::Zeroizing<String>>,
    /// Explicitly replace an already-imported wallet.
    ///
    /// Importing over an existing wallet destroys the previous encrypted key
    /// (and any funds it controls), so it is refused unless this is set.
    #[serde(default)]
    pub overwrite: bool,
    /// Current wallet passphrase, required when overwriting an existing wallet.
    #[serde(default)]
    pub current_passphrase: zeroize::Zeroizing<String>,
    /// Current TOTP code, required when the existing wallet has 2FA.
    #[serde(default)]
    pub current_otp_code: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ImportWalletResponse {
    /// The derived vTorrent address for this key.
    pub address: String,
    /// The derived ML-DSA authorisation address for VTR swaps.
    pub pq_address: String,
    pub success: bool,
}

#[derive(Serialize, Deserialize)]
pub struct ImportWalletAddressRequest {
    pub wif: zeroize::Zeroizing<String>,
    #[serde(default)]
    pub label: Option<String>,
    pub passphrase: zeroize::Zeroizing<String>,
    #[serde(default)]
    pub otp_code: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ImportWalletAddressResponse {
    pub address: String,
    pub pq_address: String,
    pub label: Option<String>,
    pub success: bool,
}

#[derive(Serialize, Deserialize)]
pub struct RemoveWalletAddressRequest {
    pub address: String,
    pub passphrase: zeroize::Zeroizing<String>,
    #[serde(default)]
    pub otp_code: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct WalletAddressRemovedResponse {
    pub removed: bool,
}

// ─── Watch-only xpub/address management (hot wallet v4) ─────────────────────

#[derive(Serialize, Deserialize)]
pub struct WatchOnlyAddressRequest {
    pub address: String,
    #[serde(default)]
    pub label: Option<String>,
    pub passphrase: zeroize::Zeroizing<String>,
    #[serde(default)]
    pub otp_code: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub struct WatchOnlyAddressRemoveRequest {
    pub address: String,
    pub passphrase: zeroize::Zeroizing<String>,
    #[serde(default)]
    pub otp_code: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub struct WatchOnlyXpubRequest {
    pub xpub: String,
    #[serde(default)]
    pub label: Option<String>,
    pub passphrase: zeroize::Zeroizing<String>,
    #[serde(default)]
    pub otp_code: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub struct WatchOnlyXpubRemoveRequest {
    pub xpub: String,
    pub passphrase: zeroize::Zeroizing<String>,
    #[serde(default)]
    pub otp_code: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub struct WatchOnlyXpubScanRequest {
    pub xpub: String,
    #[serde(default)]
    pub gap_limit: Option<u32>,
    pub passphrase: zeroize::Zeroizing<String>,
    #[serde(default)]
    pub otp_code: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub struct WatchOnlyXpubAddressRequest {
    pub xpub: String,
    #[serde(default)]
    pub change: bool,
    pub passphrase: zeroize::Zeroizing<String>,
    #[serde(default)]
    pub otp_code: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct WatchOnlyXpubsResponse {
    pub xpubs: Vec<vtorrent_wallet::wallet::WatchOnlyXpub>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct WatchOnlyRemovedResponse {
    pub removed: bool,
}

// ─── DEX Matching ───────────────────────────────────────────────────────────

/// Request body for `POST /api/v1/dex/match`.
#[derive(Serialize, Deserialize)]
pub struct MatchOrderRequest {
    /// Hex-encoded order ID to match.
    pub order_id: String,
    /// The taker's VTR address.
    pub taker_address: String,
    /// The taker's ML-DSA claim key (`Q…`).
    pub taker_pq_address: String,
    /// The wallet passphrase (re-verified before signing).
    pub passphrase: zeroize::Zeroizing<String>,
    /// The 6-digit TOTP code (required when 2FA is enabled).
    pub otp_code: Option<String>,
}

/// Response for a successful order match.
#[derive(Debug, Serialize, Deserialize)]
pub struct MatchOrderResponse {
    /// Hex-encoded order ID.
    pub order_id: String,
    /// The maker's VTR address.
    pub maker_address: String,
    /// The maker's ML-DSA refund key (`Q…`).
    #[serde(default)]
    pub maker_pq_address: Option<String>,
    /// The taker's ML-DSA claim key (`Q…`).
    #[serde(default)]
    pub taker_pq_address: Option<String>,
    /// VTR amount being swapped.
    pub vtr_amount: u64,
    /// Target asset (e.g. "BTC").
    pub target_asset: String,
    /// Target asset amount.
    pub target_amount: u64,
    /// Hex-encoded hash lock for the HTLC.
    pub hash_lock: String,
    /// Order expiry timestamp.
    pub expiry: u32,
    /// vTorrent HTLC funding transaction ID accepted into the local mempool.
    pub funding_txid: String,
    /// Maker's BTC receiving address, needed by a taker on another node.
    #[serde(default)]
    pub maker_btc_address: Option<String>,
    /// The taker address the maker funded, so a separate taker can import the
    /// exact HTLC without substituting its current default address.
    #[serde(default)]
    pub taker_address: Option<String>,
}

// ─── SPV ─────────────────────────────────────────────────────────────────────

/// Response for `GET /api/v1/spv/status`.
#[derive(Debug, Serialize, Deserialize)]
pub struct SpvStatusResponse {
    /// Number of headers stored in the SPV chain.
    pub header_count: usize,
    /// Best chain height (0 if no headers).
    pub best_height: u32,
    /// Hex-encoded best chain tip hash (empty string if no headers).
    pub best_hash: String,
}

/// A single block header submitted to the SPV chain.
#[derive(Debug, Serialize, Deserialize)]
pub struct SpvHeaderInput {
    pub version: u32,
    /// Hex-encoded previous block hash (64 hex chars).
    pub prev_hash: String,
    /// Hex-encoded Merkle root (64 hex chars).
    pub merkle_root: String,
    #[serde(default)]
    pub utxo_root: Option<String>,
    pub timestamp: u32,
    pub bits: u32,
    pub nonce: u32,
    #[serde(default)]
    pub stake_modifier: Option<u64>,
    pub height: u32,
}

/// Request body for `POST /api/v1/spv/headers`.
#[derive(Debug, Serialize, Deserialize)]
pub struct SpvAddHeadersRequest {
    pub headers: Vec<SpvHeaderInput>,
}

/// Response for `POST /api/v1/spv/headers`.
#[derive(Debug, Serialize, Deserialize)]
pub struct SpvAddHeadersResponse {
    /// Number of headers successfully added.
    pub added: usize,
    /// New best height after adding headers.
    pub best_height: u32,
    /// Hex-encoded new best hash.
    pub best_hash: String,
}

/// Response for `GET /api/v1/spv/proof/:hash` — PoS StakeProof (if available).
#[derive(Debug, Serialize, Deserialize)]
pub struct SpvProofResponse {
    pub block_hash: String,
    pub proof: Option<serde_json::Value>,
}

// ─── Generic ──────────────────────────────────────────────────────────────────

#[derive(Debug, Serialize, Deserialize)]
pub struct SuccessResponse {
    pub success: bool,
    pub message: String,
}

// ─── Peers ────────────────────────────────────────────────────────────────────

#[derive(Debug, Serialize, Deserialize)]
pub struct PeerInfoResponse {
    pub addr: String,
    pub user_agent: String,
    pub services: u64,
    pub best_height: u32,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct PeersResponse {
    pub count: usize,
    pub peers: Vec<PeerInfoResponse>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct UnbanRequest {
    pub ip: String,
}

// ─── Bitcoin wallet ────────────────────────────────────────────────────────────

#[derive(Debug, Serialize, Deserialize)]
pub struct BtcStatusResponse {
    pub initialized: bool,
    pub balance_satoshis: u64,
    pub address: Option<String>,
    pub best_height: u32,
    pub synced: bool,
    /// True while `balance_satoshis` is withheld pending a rescan or blocked by
    /// the history guard, so a client never renders a hidden balance as zero.
    pub balance_hidden: bool,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct FundingAttestationRequest {
    pub txid: String,
    pub vout: u32,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct BtcSendRequest {
    pub to_address: String,
    pub amount_satoshis: u64,
    pub fee_satoshis: Option<u64>,
    #[serde(default)]
    pub passphrase: zeroize::Zeroizing<String>,
    #[serde(default)]
    pub otp_code: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct BtcSendResponse {
    pub txid: String,
    pub raw_tx: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct BtcPendingInput {
    pub txid: String,
    pub vout: u32,
    pub value_satoshis: u64,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct BtcPendingSendResponse {
    pub txid: String,
    pub has_raw_tx: bool,
    pub inputs: Vec<BtcPendingInput>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct BtcRebroadcastRequest {
    pub txid: String,
    #[serde(default)]
    pub passphrase: zeroize::Zeroizing<String>,
    #[serde(default)]
    pub otp_code: Option<String>,
}

// ─── Swap Orchestration ───────────────────────────────────────────────────────

/// Request body for `POST /api/v1/swap/btc-fund`.
#[derive(Debug, Serialize, Deserialize)]
pub struct BtcFundRequest {
    /// Hex-encoded order ID.
    pub order_id: String,
    /// The taker's BTC refund address.
    pub btc_refund_address: String,
    #[serde(default)]
    pub passphrase: zeroize::Zeroizing<String>,
    #[serde(default)]
    pub otp_code: Option<String>,
}

/// Response for a successful BTC funding.
#[derive(Debug, Serialize, Deserialize)]
pub struct BtcFundResponse {
    pub order_id: String,
    pub btc_funding_txid: String,
    pub status: String,
}

/// Request body for `POST /api/v1/swap/import-btc-funding`.
///
/// Carries the taker's confirmed BTC funding terms to a maker on another node.
/// All txids are Bitcoin display order.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportBtcFundingRequest {
    pub order_id: String,
    pub btc_funding_txid: String,
    pub btc_refund_address: String,
    pub btc_expiry: u32,
    #[serde(default)]
    pub passphrase: zeroize::Zeroizing<String>,
    #[serde(default)]
    pub otp_code: Option<String>,
}

/// Public BTC funding terms recorded in swap status.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BtcFundingInfo {
    pub txid: String,
    pub refund_address: String,
    pub amount_satoshis: u64,
    pub expiry: u32,
}

/// Response for a successful `POST /api/v1/swap/import-btc-funding`.
#[derive(Debug, Serialize, Deserialize)]
pub struct ImportBtcFundingResponse {
    pub order_id: String,
    pub btc_funding: BtcFundingInfo,
    pub status: String,
}

/// Request body for `POST /api/v1/swap/import-match`.
///
/// Carries the maker's match response to a taker on a different node. The
/// handler re-verifies every term against the confirmed VTR funding output
/// before it creates local swap state.
#[derive(Debug, Serialize, Deserialize)]
pub struct ImportMatchRequest {
    pub order_id: String,
    pub maker_address: String,
    pub taker_address: String,
    /// The maker's ML-DSA refund key (`Q…`).
    pub maker_pq_address: String,
    /// The taker's ML-DSA claim key (`Q…`).
    pub taker_pq_address: String,
    pub vtr_amount: u64,
    pub target_asset: String,
    pub target_amount: u64,
    pub hash_lock: String,
    pub expiry: u32,
    pub funding_txid: String,
    /// Optional when the local order book already has the announcement.
    #[serde(default)]
    pub maker_btc_address: Option<String>,
    #[serde(default)]
    pub passphrase: zeroize::Zeroizing<String>,
    #[serde(default)]
    pub otp_code: Option<String>,
}

/// Request body for `POST /api/v1/swap/vtr-claim`.
#[derive(Serialize, Deserialize, Debug)]
pub struct ExternalVtrClaimRequest {
    /// Optional order identifier for the response.
    #[serde(default)]
    pub order_id: String,
    /// HTLC hash lock, 64 hex characters.
    pub hash_lock: String,
    /// Taker VTR address (HTLC recipient).
    pub taker_address: String,
    /// Taker ML-DSA claim key (`Q…`).
    pub taker_pq_address: String,
    /// Maker VTR address (HTLC refund address).
    pub maker_address: String,
    /// Maker ML-DSA refund key (`Q…`).
    pub maker_pq_address: String,
    /// Exact HTLC expiry used when the output was funded.
    pub expiry: u32,
    /// Funded VTR amount in satoshis.
    pub vtr_amount: u64,
    /// VTR funding transaction id, 64 hex characters.
    pub funding_txid: String,
    /// The preimage revealing the hash lock, 64 hex characters.
    pub preimage: String,
    /// Wallet passphrase when using the daemon's imported wallet.
    #[serde(default)]
    pub passphrase: zeroize::Zeroizing<String>,
    #[serde(default)]
    pub otp_code: Option<String>,
    /// Explicit taker WIF for headless use; takes precedence when non-empty.
    #[serde(default)]
    pub taker_wif: zeroize::Zeroizing<String>,
}

#[derive(Serialize, Deserialize, Debug)]
pub struct VtrClaimRequest {
    /// Hex-encoded order ID.
    pub order_id: String,
    /// The secret preimage (revealed by the taker).
    ///
    /// Optional when the taker's own BTC scan has already observed the maker's
    /// claim: the preimage is then taken from the recorded observation, so a
    /// taker on a different node does not need it out of band.
    #[serde(default)]
    pub preimage: String,
    /// Wallet passphrase, used to sign the claim with the wallet's own key.
    ///
    /// Preferred path: the private key never leaves the backend, so the UI must
    /// not send a WIF. Used when `taker_wif` is empty.
    #[serde(default)]
    pub passphrase: zeroize::Zeroizing<String>,
    /// Optional TOTP code when 2FA is enabled.
    #[serde(default)]
    pub otp_code: Option<String>,
    /// Optional explicit taker WIF override (CLI/tests only).
    ///
    /// When non-empty it is used directly instead of the wallet key. The web UI
    /// never sets this; it exists for headless tooling and single-node tests.
    #[serde(default)]
    pub taker_wif: zeroize::Zeroizing<String>,
}

/// Request body for `POST /api/v1/swap/btc-claim`.
#[derive(Debug, Serialize, Deserialize)]
pub struct BtcClaimRequest {
    /// Hex-encoded order ID.
    pub order_id: String,
    #[serde(default)]
    pub passphrase: zeroize::Zeroizing<String>,
    #[serde(default)]
    pub otp_code: Option<String>,
}

/// Request body for `POST /api/v1/swap/refund`.
#[derive(Debug, Serialize, Deserialize)]
pub struct SwapRefundRequest {
    /// Hex-encoded order ID.
    pub order_id: String,
    #[serde(default)]
    pub leg: Option<SwapLeg>,
    /// Wallet passphrase when the node holds an encrypted verifier.
    #[serde(default)]
    pub passphrase: zeroize::Zeroizing<String>,
    /// Optional TOTP code when 2FA is enabled.
    #[serde(default)]
    pub otp_code: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct VtrRefundBumpRequest {
    pub order_id: String,
    pub replaces_txid: String,
    pub total_fee_satoshis: u64,
    #[serde(default)]
    pub approve: bool,
    #[serde(default)]
    pub passphrase: zeroize::Zeroizing<String>,
    #[serde(default)]
    pub otp_code: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BtcClaimBumpRequest {
    pub order_id: String,
    pub replaces_txid: String,
    pub total_fee_satoshis: u64,
    #[serde(default)]
    pub approve: bool,
    #[serde(default)]
    pub passphrase: zeroize::Zeroizing<String>,
    #[serde(default)]
    pub otp_code: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct BtcClaimBumpResponse {
    pub order_id: String,
    pub txid: String,
    pub replaces_txid: String,
    pub total_fee_satoshis: u64,
    pub status: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct VtrRefundBumpResponse {
    pub order_id: String,
    pub txid: String,
    pub replaces_txid: String,
    pub total_fee_satoshis: u64,
    pub status: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct VtrRefundHistoryResponse {
    pub order_id: String,
    pub versions: Vec<VtrRefundVersion>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct VtrRefundVersion {
    pub txid: String,
    pub replaces_txid: Option<String>,
    pub total_fee_satoshis: u64,
    pub approved_at: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SwapLeg {
    Vtr,
    Btc,
}

/// Generic swap action response.
#[derive(Debug, Serialize, Deserialize)]
pub struct SwapActionResponse {
    pub order_id: String,
    pub txid: String,
    pub status: String,
}

// ─── GetTxOut ─────────────────────────────────────────────────────────────────

/// Response for `GET /api/v1/blockchain/utxo/:txid/:vout`.
#[derive(Debug, Serialize, Deserialize)]
pub struct GetTxOutResponse {
    pub txid: String,
    pub vout: u32,
    pub value_satoshis: u64,
    pub script_pubkey: String,
    pub height: u32,
    pub coinbase: bool,
}

// ─── Regtest Faucet ───────────────────────────────────────────────────────────

/// Request body for `POST /api/v1/faucet` (regtest only).
#[derive(Debug, Serialize, Deserialize)]
pub struct FaucetRequest {
    /// The vTorrent address to credit.
    pub address: String,
    /// Amount in satoshis (defaults to 100 VTR if omitted).
    pub amount_satoshis: Option<u64>,
}

/// Request for `POST /api/v1/testnet/faucet`.
#[derive(Debug, Serialize, Deserialize)]
pub struct TestnetFaucetRequest {
    pub address: String,
}

/// Response for `GET /api/v1/testnet/faucet`.
#[derive(Debug, Serialize, Deserialize)]
pub struct TestnetFaucetStatus {
    pub enabled: bool,
    pub drip_satoshis: u64,
    pub address_cooldown_secs: u64,
    pub ip_cooldown_secs: u64,
    pub global_limit: usize,
    pub global_remaining: usize,
}

/// Response for `POST /api/v1/testnet/faucet`.
#[derive(Debug, Serialize, Deserialize)]
pub struct TestnetFaucetResponse {
    pub address: String,
    pub amount_satoshis: u64,
    pub txid: String,
    pub block_height: u64,
    pub cooldown_secs: u64,
}

/// Response for `POST /api/v1/faucet`.
#[derive(Debug, Serialize, Deserialize)]
pub struct FaucetResponse {
    pub address: String,
    pub amount_satoshis: u64,
    pub txid: String,
    pub block_height: u64,
}

#[cfg(test)]
mod models_tests {
    use super::*;

    #[test]
    fn test_staking_rewards_response_roundtrip() {
        let resp = StakingRewardsResponse {
            tip_height: 100,
            rewards: vec![StakingRewardItem {
                height: 99,
                timestamp: 1_700_000_000,
                block_hash: "ab".repeat(32),
                reward_sats: 50_000,
                staker_address: Some("VTest".to_string()),
            }],
        };
        let json = serde_json::to_string(&resp).unwrap();
        let back: StakingRewardsResponse = serde_json::from_str(&json).unwrap();
        assert_eq!(back.tip_height, 100);
        assert_eq!(back.rewards.len(), 1);
        assert_eq!(back.rewards[0].reward_sats, 50_000);
    }

    #[test]
    fn session_response_serializes_new_failure_fields() {
        let resp = TorrentSessionResponse {
            id: "session-1".into(),
            name: "test".into(),
            info_hash: "11".repeat(20),
            state: "Seeding".into(),
            progress: 1.0,
            size_bytes: 1024,
            downloaded_bytes: 1024,
            uploaded_bytes: 2048,
            download_speed: 0,
            upload_speed: 0,
            peer_count: 1,
            error: None,
            files: vec![],
            selected_bytes_total: 1024,
            selected_bytes_done: 1024,
            eta_secs: None,
            peers: vec![],
            trackers: vec![],
            catalog_preview: None,
            download_limit_bytes_per_sec: 0,
            upload_limit_bytes_per_sec: 0,
            sequential: false,
            vtr_earned_satoshis: 500,
            vtr_paid_satoshis: 200,
            vtr_pending_earned_satoshis: 100,
            vtr_pending_owed_satoshis: 50,
            vtr_settled_earned_satoshis: 400,
            vtr_settled_paid_satoshis: 200,
            vtr_failed_payment_peers: 2,
            vtr_last_payment_error: Some("insufficient funds".into()),
            vtr_next_payment_retry_at: 1_700_000_200,
        };
        let value = serde_json::to_value(&resp).unwrap();
        assert_eq!(value["vtr_failed_payment_peers"], 2);
        assert_eq!(value["vtr_last_payment_error"], "insufficient funds");
        assert_eq!(value["vtr_next_payment_retry_at"], 1_700_000_200);
        assert_eq!(value["vtr_earned_satoshis"], 500);
        assert_eq!(value["vtr_settled_paid_satoshis"], 200);
        assert_eq!(value["id"], "session-1");

        let back: TorrentSessionResponse = serde_json::from_value(value).unwrap();
        assert_eq!(back.vtr_failed_payment_peers, 2);
        assert_eq!(
            back.vtr_last_payment_error.as_deref(),
            Some("insufficient funds")
        );
        assert_eq!(back.vtr_next_payment_retry_at, 1_700_000_200);

        let mut legacy = serde_json::to_value(&resp).unwrap();
        let object = legacy.as_object_mut().unwrap();
        object.remove("catalog_preview");
        object.remove("vtr_failed_payment_peers");
        object.remove("vtr_last_payment_error");
        object.remove("vtr_next_payment_retry_at");
        let legacy_back: TorrentSessionResponse = serde_json::from_value(legacy).unwrap();
        assert!(legacy_back.catalog_preview.is_none());
        assert_eq!(legacy_back.vtr_failed_payment_peers, 0);
        assert_eq!(legacy_back.vtr_last_payment_error, None);
        assert_eq!(legacy_back.vtr_next_payment_retry_at, 0);
    }
}
