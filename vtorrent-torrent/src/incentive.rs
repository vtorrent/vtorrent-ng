use serde::{Deserialize, Serialize};

mod pieces;
pub use pieces::PieceAccounting;

/// Durable per-peer incentive-account journal.
///
/// Implementations must persist the account before returning `Ok(true)`. A
/// rejected stale write returns `Ok(false)` when a newer `state_version` is
/// already durable; callers must not treat that as a successful reservation.
/// The engine calls this from a blocking task; implementations may use
/// synchronous file I/O.
pub trait IncentiveJournal: Send + Sync + 'static {
    fn writers(&self) -> &tokio_util::task::TaskTracker;

    /// Track blocking writes even when the peer or payment task is cancelled.
    fn write_account(
        self: std::sync::Arc<Self>,
        info_hash: [u8; 20],
        peer_address: String,
        account: PeerBandwidthAccount,
    ) -> tokio::task::JoinHandle<Result<bool, String>> {
        let writers = self.writers().clone();
        writers.spawn_blocking(move || {
            self.upsert(info_hash, &peer_address, account.receipt_epoch, &account)
        })
    }

    fn upsert(
        &self,
        info_hash: [u8; 20],
        peer_address: &str,
        receipt_epoch: u64,
        account: &PeerBandwidthAccount,
    ) -> Result<bool, String>;
    fn remove(
        &self,
        info_hash: [u8; 20],
        peer_address: &str,
        receipt_epoch: u64,
    ) -> Result<(), String>;
    fn set_emitted_total(&self, emitted_total: u64) -> Result<(), String>;
    fn flush(&self) -> Result<(), String>;
}

/// VTR incentive constants.
///
/// The incentive model rewards seeders and charges leechers a small VTR fee
/// per MB downloaded. This creates a sustainable economy where:
/// - Seeders earn VTR for sharing bandwidth
/// - Leechers pay VTR for faster downloads from incentivized peers
/// - The network self-regulates: more VTR reward = more seeders = faster downloads
pub const VTR_PER_GB_SEEDED: f64 = 0.5; // 0.5 VTR per GB, matching settlement
pub const VTR_PER_GB_DOWNLOADED: f64 = 0.5; // 0.5 VTR per GB downloaded from incentivized peers
#[allow(dead_code)]
pub const MIN_PAYMENT_BYTES: u64 = 10 * 1024 * 1024; // Minimum 10 MB before payment is triggered
pub const PAYMENT_INTERVAL_SECS: u64 = 300; // Payment settled every 5 minutes
pub const COIN: u64 = 100_000_000; // 1 VTR = 100,000,000 satoshis
/// How long un-receipted raw bytes or earned upload credit may block removal
/// while the peer has time to send a receipt. Receipt-backed debts are not
/// time-limited.
pub const UNRECEIPTED_DEBT_GRACE_SECS: u64 = 60 * 60;

pub(crate) fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// Maximum stored length of a sanitized incentive payment error, in UTF-8 bytes.
pub const MAX_PAYMENT_ERROR_BYTES: usize = 256;

const DEFAULT_PAYMENT_ERROR: &str = "incentive payment failed";

/// Normalize a payment failure reason for durable storage and UI display.
///
/// Trims surrounding whitespace, collapses whitespace and control characters
/// into single spaces, caps the result at [`MAX_PAYMENT_ERROR_BYTES`] on a UTF-8
/// character boundary, and falls back to a generic message when no usable text
/// remains.
pub fn sanitize_payment_error(error: Option<&str>) -> String {
    let Some(raw) = error else {
        return DEFAULT_PAYMENT_ERROR.to_string();
    };
    let mut cleaned = String::new();
    let mut pending_space = false;
    for ch in raw.chars() {
        if ch.is_whitespace() || ch.is_control() {
            pending_space = true;
        } else {
            if pending_space && !cleaned.is_empty() {
                cleaned.push(' ');
            }
            pending_space = false;
            cleaned.push(ch);
        }
    }
    if cleaned.is_empty() {
        return DEFAULT_PAYMENT_ERROR.to_string();
    }
    if cleaned.len() > MAX_PAYMENT_ERROR_BYTES {
        let mut end = MAX_PAYMENT_ERROR_BYTES;
        while !cleaned.is_char_boundary(end) {
            end -= 1;
        }
        cleaned.truncate(end);
        cleaned.truncate(cleaned.trim_end().len());
    }
    if cleaned.is_empty() {
        DEFAULT_PAYMENT_ERROR.to_string()
    } else {
        cleaned
    }
}
/// Smallest debt worth an on-chain payment. Below this the fixed transaction
/// fee dwarfs the payment, so the debt accumulates instead of retrying forever.
pub const MIN_PAYMENT_SATS: u64 = 10_000;

/// Monotonic-enough per-account epoch. A restart creates a new epoch so a
/// peer's cumulative receipt cannot be compared against a different session.
fn account_epoch() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos() as u64)
        .unwrap_or(0)
        .max(1)
}

/// Tracks bandwidth exchanged with a single peer for incentive accounting.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerBandwidthAccount {
    /// The peer's VTR address (for payment).
    pub peer_address: String,
    /// Uploaded bytes still awaiting settlement.
    pub bytes_uploaded: u64,
    /// Verified downloaded bytes still awaiting settlement.
    pub bytes_downloaded: u64,
    /// Cumulative bytes uploaded to this peer since the account was created.
    #[serde(default)]
    pub total_bytes_uploaded: u64,
    /// Cumulative bytes downloaded from this peer since the account was created.
    #[serde(default)]
    pub total_bytes_downloaded: u64,
    /// Our cumulative downloaded bytes at the last settlement.
    #[serde(default)]
    pub settled_our_downloaded: u64,
    /// The peer's cumulative uploaded bytes at the last settlement.
    #[serde(default)]
    pub settled_peer_uploaded: u64,
    /// Cumulative downloads already acknowledged in the peer's receipt epoch.
    #[serde(default)]
    pub settled_peer_downloaded: u64,
    /// Total VTR earned from this peer (in satoshis).
    pub total_earned_satoshis: u64,
    /// Total VTR paid to this peer (in satoshis).
    pub total_paid_satoshis: u64,
    /// Unix timestamp of last settlement.
    pub last_settlement: u64,
    /// Unix timestamp of last bandwidth activity (upload or download).
    /// Used for eviction: least-recently-active accounts are evicted first,
    /// never active-settled ones (which would delete pending earnings).
    pub last_active: u64,
    /// Whether this peer is participating in the incentive scheme.
    pub incentive_enabled: bool,
    /// Latest verified receipt from this peer for the current settlement.
    #[serde(default)]
    pub peer_receipt: Option<vtorrent_core::receipt::BandwidthReceipt>,
    /// Highest settlement id seen from this peer, for replay rejection.
    #[serde(default)]
    pub last_receipt_id: u64,
    /// This side's cumulative-counter epoch. A restart gets a new value.
    #[serde(default)]
    pub receipt_epoch: u64,
    /// The peer's epoch last seen in a receipt. Kept separate from
    /// [`Self::receipt_epoch`] so adopting a peer's epoch never changes the
    /// epoch this side signs. `None` means no peer receipt has been seen; it
    /// is distinct from a legitimate epoch 0.
    #[serde(default)]
    pub peer_epoch: Option<u64>,
    /// Agreed satoshis settled but not yet confirmed paid on-chain.
    #[serde(default)]
    pub unpaid_satoshis: u64,
    /// A payment for `unpaid_satoshis` is currently in flight.
    #[serde(default)]
    pub payment_in_flight: bool,
    /// Unix timestamp before which a failed payment is not retried.
    #[serde(default)]
    pub next_attempt: u64,
    /// Consecutive failed payment attempts, used to grow the retry delay.
    #[serde(default)]
    pub failures: u32,
    /// Sanitized reason for the most recent failed payment attempt.
    #[serde(default)]
    pub last_payment_error: Option<String>,
    /// Unix timestamp of the most recent failed payment attempt.
    #[serde(default)]
    pub last_payment_failed_at: u64,
    /// A payment transaction that was broadcast but is not yet confirmed.
    ///
    /// The original ID stays pending through five confirmations, even if it
    /// disappears from the local chain and mempool. Never replace it.
    #[serde(default)]
    pub pending_payment: Option<PendingPayment>,
    /// Allows replay to recognize a completed installment after interrupted cleanup.
    #[serde(default)]
    pub last_confirmed_payment: Option<[u8; 32]>,
    /// Monotonic version for journal writes. Incremented on every receipt,
    /// settlement, or payment-state change so an older clone cannot overwrite
    /// a newer durable record.
    #[serde(default)]
    pub state_version: u64,
    /// Bytes observed in partially downloaded pieces for this peer.
    #[serde(default)]
    pub pieces: PieceAccounting,
    /// Upload bytes supported by verified receipts and awaiting settlement.
    #[serde(default)]
    pub supported_upload_bytes: u64,
}

/// Delay before retrying a failed incentive payment.
///
/// The first retry is quick so a transient build or mempool error recovers;
/// repeated failures back off to ten minutes so an unpayable debt (for
/// example a wallet whose only coin is the staking coin) is not rebuilt and
/// signed on every five-second settlement tick.
pub fn payment_retry_backoff(failures: u32) -> u64 {
    match failures {
        0 => 0,
        1 => 5,
        2 => 30,
        3 => 120,
        4 => 300,
        _ => 600,
    }
}

/// A broadcast incentive payment awaiting on-chain confirmation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingPayment {
    pub txid: [u8; 32],
    pub satoshis: u64,
}

impl PeerBandwidthAccount {
    pub fn new(peer_address: String) -> Self {
        PeerBandwidthAccount {
            peer_address,
            bytes_uploaded: 0,
            bytes_downloaded: 0,
            total_bytes_uploaded: 0,
            total_bytes_downloaded: 0,
            settled_our_downloaded: 0,
            settled_peer_uploaded: 0,
            settled_peer_downloaded: 0,
            total_earned_satoshis: 0,
            total_paid_satoshis: 0,
            last_settlement: 0,
            last_active: 0,
            incentive_enabled: true,
            peer_receipt: None,
            last_receipt_id: 0,
            receipt_epoch: account_epoch(),
            peer_epoch: None,
            unpaid_satoshis: 0,
            payment_in_flight: false,
            next_attempt: 0,
            failures: 0,
            last_payment_error: None,
            last_payment_failed_at: 0,
            pending_payment: None,
            last_confirmed_payment: None,
            state_version: 0,
            pieces: PieceAccounting::default(),
            supported_upload_bytes: 0,
        }
    }

    /// Record bytes uploaded to this peer.
    pub fn record_upload(&mut self, bytes: u64) {
        self.bytes_uploaded = self.bytes_uploaded.saturating_add(bytes);
        self.total_bytes_uploaded = self.total_bytes_uploaded.saturating_add(bytes);
        self.last_active = now_secs();
    }

    /// Record bytes downloaded from this peer.
    pub fn record_download(&mut self, bytes: u64) {
        self.bytes_downloaded = self.bytes_downloaded.saturating_add(bytes);
        self.total_bytes_downloaded = self.total_bytes_downloaded.saturating_add(bytes);
        self.last_active = now_secs();
    }

    pub fn accept_piece_block(&mut self, owner: &std::sync::Arc<()>, bytes: u64) {
        self.pieces.accept(owner, bytes);
        self.state_version = self.state_version.saturating_add(1);
        self.last_active = now_secs();
    }

    pub fn complete_piece_download(&mut self, owner: &std::sync::Arc<()>, full_bytes: u64) -> u64 {
        self.pieces.snapshot();
        let eligible = self.pieces.complete(owner);
        let ineligible = full_bytes.saturating_sub(eligible);
        self.total_bytes_downloaded = self.total_bytes_downloaded.saturating_add(full_bytes);
        self.bytes_downloaded = self.bytes_downloaded.saturating_add(eligible);
        self.settled_our_downloaded = self.settled_our_downloaded.saturating_add(ineligible);
        self.state_version = self.state_version.saturating_add(1);
        self.last_active = now_secs();
        eligible
    }

    /// Update the last-activity timestamp.
    pub fn touch(&mut self, timestamp: u64) {
        self.last_active = timestamp;
    }

    /// Calculate how much VTR we should receive from this peer for our uploads.
    /// Returns the amount in satoshis.
    ///
    /// Uses integer arithmetic (u128 intermediate) to avoid floating-point
    /// precision loss on large byte counts.
    pub fn calculate_earned(&self) -> u64 {
        if !self.incentive_enabled {
            return 0;
        }
        // Displayed earnings use the settlement rate so the UI never promises
        // more than a peer can actually be paid.
        calculate_earned_for_bytes(self.bytes_uploaded)
    }

    /// Calculate how much VTR we owe this peer for their uploads to us.
    /// Returns the amount in satoshis.
    pub fn calculate_owed(&self) -> u64 {
        if !self.incentive_enabled {
            return 0;
        }
        calculate_owed_for_bytes(self.bytes_downloaded)
    }

    /// Whether this account is a removal/eviction liability.
    ///
    /// Receipt-backed obligations (unpaid, in-flight, pending, agreed) always
    /// block. Un-receipted raw bytes and earned-but-unreceipted upload credit
    /// block only for a bounded grace after the last activity; after that the
    /// peer has had ample time to send a receipt, and holding the session
    /// forever would make it undeletable. A disputed receipt is cleared by the
    /// settlement loop but the raw bytes remain, so the grace is what lets an
    /// operator remove it.
    pub fn blocks_removal(&self) -> bool {
        self.blocks_removal_at(now_secs())
    }

    /// Time-aware form of [`Self::blocks_removal`].
    pub fn blocks_removal_at(&self, now: u64) -> bool {
        if self.payment_in_flight
            || self.pending_payment.is_some()
            || self
                .unpaid_satoshis
                .saturating_add(self.agreed_owed().map_or(0, |a| a.satoshis))
                >= MIN_PAYMENT_SATS
        {
            return true;
        }
        let recent = self.last_active == 0
            || now.saturating_sub(self.last_active) <= UNRECEIPTED_DEBT_GRACE_SECS;
        recent
            && (self.calculate_owed() >= MIN_PAYMENT_SATS
                || self.calculate_earned() >= MIN_PAYMENT_SATS)
    }

    /// Check if a settlement is due based on bytes transferred or time elapsed.
    pub fn needs_settlement(&self, current_timestamp: u64) -> bool {
        if current_timestamp < self.next_attempt {
            return false;
        }
        let time_elapsed = current_timestamp.saturating_sub(self.last_settlement);
        let bytes_total = self.bytes_uploaded.saturating_add(self.bytes_downloaded);
        time_elapsed >= PAYMENT_INTERVAL_SECS || bytes_total >= MIN_PAYMENT_BYTES
    }

    /// Move the current download cost into the unpaid balance and credit only
    /// uploads acknowledged by the peer.
    ///
    /// `total_paid_satoshis` is only advanced by [`Self::mark_paid`] after the
    /// payment transaction has been broadcast, so a failed or skipped payment
    /// is retried instead of being reported as paid.
    ///
    /// Returns (earned_satoshis, owed_satoshis) for this settlement period.
    pub fn settle(&mut self, current_timestamp: u64) -> (u64, u64) {
        let owed = self.calculate_owed();
        let earned = self.settle_agreed(current_timestamp, owed, self.bytes_downloaded);
        (earned, owed)
    }

    /// Settle using an externally agreed amount and byte count.
    ///
    /// `agreed_bytes` advances the cumulative baselines by exactly the bytes
    /// that were paid for, so a peer whose receipt lags behind our counter is
    /// not paid twice and the unpaid remainder is reconsidered next time.
    ///
    /// Returns the earned amount for this period. Uploads without a matching
    /// receipt remain pending.
    fn take_upload_settlement(&mut self) -> (u64, bool) {
        let credited = self.supported_upload_bytes.min(self.bytes_uploaded);
        let changed = self.supported_upload_bytes != 0;
        self.supported_upload_bytes = 0;
        self.bytes_uploaded -= credited;
        let earned = if self.incentive_enabled {
            calculate_earned_for_bytes(credited)
        } else {
            0
        };
        self.total_earned_satoshis = self.total_earned_satoshis.saturating_add(earned);
        (earned, changed)
    }

    /// Credit upload bytes acknowledged by the latest verified receipt.
    pub fn settle_uploads(&mut self) -> u64 {
        let (earned, changed) = self.take_upload_settlement();
        if changed {
            self.state_version = self.state_version.saturating_add(1);
        }
        earned
    }

    pub fn settle_agreed(
        &mut self,
        current_timestamp: u64,
        agreed_satoshis: u64,
        agreed_bytes: u64,
    ) -> u64 {
        self.pieces.snapshot();
        let (earned, _) = self.take_upload_settlement();
        let agreed_bytes = agreed_bytes.min(self.bytes_downloaded);
        let signed_bytes = if let Some(receipt) = &self.peer_receipt {
            let signed = receipt
                .uploaded_by_me
                .saturating_sub(self.settled_peer_uploaded);
            let (discarded, excluded, _) =
                self.pieces.settlement_counts(signed, self.bytes_downloaded);
            self.pieces.consume(discarded, excluded);
            discarded
                .saturating_add(excluded)
                .saturating_add(agreed_bytes)
        } else {
            agreed_bytes
        };
        self.unpaid_satoshis = self.unpaid_satoshis.saturating_add(agreed_satoshis);
        self.settled_our_downloaded = self
            .settled_our_downloaded
            .saturating_add(agreed_bytes)
            .min(self.total_bytes_downloaded);
        self.settled_peer_uploaded = self.settled_peer_uploaded.saturating_add(signed_bytes);
        self.bytes_downloaded -= agreed_bytes;
        self.pieces.clear_legacy_buffered();
        self.pieces.clear_receipt_snapshot();
        self.last_settlement = current_timestamp;
        self.peer_receipt = None;
        self.state_version = self.state_version.saturating_add(1);
        earned
    }

    /// Confirm that a payment was broadcast. Returns the remaining unpaid amount.
    pub fn mark_paid(&mut self, satoshis: u64) -> u64 {
        let paid = satoshis.min(self.unpaid_satoshis);
        self.unpaid_satoshis = self.unpaid_satoshis.saturating_sub(paid);
        self.total_paid_satoshis = self.total_paid_satoshis.saturating_add(paid);
        self.payment_in_flight = false;
        self.pending_payment = None;
        self.failures = 0;
        self.next_attempt = 0;
        self.last_payment_error = None;
        self.last_payment_failed_at = 0;
        self.state_version = self.state_version.saturating_add(1);
        self.unpaid_satoshis
    }

    /// Record a broadcast payment without clearing the debt.
    ///
    /// Mempool admission is not settlement: the transaction can be evicted,
    /// lost on restart, or invalidated by a reorg. The obligation is cleared
    /// only by [`Self::payment_confirmed`].
    pub fn record_payment_broadcast(&mut self, txid: [u8; 32], satoshis: u64) {
        self.payment_in_flight = false;
        self.failures = 0;
        self.next_attempt = 0;
        self.last_payment_error = None;
        self.last_payment_failed_at = 0;
        self.pending_payment = Some(PendingPayment {
            txid,
            satoshis: satoshis.min(self.unpaid_satoshis),
        });
        self.state_version = self.state_version.saturating_add(1);
    }

    /// The pending payment was observed in a confirmed block.
    pub fn payment_confirmed(&mut self) {
        if let Some(pending) = self.pending_payment.take() {
            self.last_confirmed_payment = Some(pending.txid);
            self.mark_paid(pending.satoshis);
        }
        self.payment_in_flight = false;
        self.last_payment_error = None;
        self.last_payment_failed_at = 0;
    }

    /// The pending payment is not currently visible in the chain or mempool.
    ///
    /// Keep the pending marker: a broadcast transaction can still be mined
    /// later, so clearing it and paying again would risk a double payment.
    /// An operator must resolve a transaction that is permanently stuck.
    pub fn payment_missing(&mut self) {
        self.payment_in_flight = false;
        self.state_version = self.state_version.saturating_add(1);
    }

    /// Clear the in-flight marker after a failed payment and defer the next
    /// attempt. Without the delay an unpayable debt is rebuilt and signed on
    /// every settlement tick.
    pub fn payment_failed(&mut self) {
        self.payment_failed_at(now_secs());
    }

    /// Time-aware form of [`Self::payment_failed`].
    pub fn payment_failed_at(&mut self, now: u64) {
        self.payment_failed_with_error_at(None, now);
    }

    /// Record a failed payment attempt with a sanitized reason and time.
    pub fn payment_failed_with_error_at(&mut self, error: Option<&str>, now: u64) {
        self.payment_in_flight = false;
        self.failures = self.failures.saturating_add(1);
        self.next_attempt = now.saturating_add(payment_retry_backoff(self.failures));
        self.last_payment_error = Some(sanitize_payment_error(error));
        self.last_payment_failed_at = now;
        self.state_version = self.state_version.saturating_add(1);
    }

    /// Clear failure backoff and error metadata so the next pass retries.
    ///
    /// Debt and pending/in-flight state are preserved.
    pub fn retry_payment_now(&mut self) {
        let has_failure_state = self.failures > 0
            || self.next_attempt > 0
            || self.last_payment_error.is_some()
            || self.last_payment_failed_at > 0;
        if !has_failure_state {
            return;
        }
        self.failures = 0;
        self.next_attempt = 0;
        self.last_payment_error = None;
        self.last_payment_failed_at = 0;
        self.state_version = self.state_version.saturating_add(1);
    }

    /// Write off a residual debt that is below the economic payment minimum.
    ///
    /// Such a debt can never be paid (the fee exceeds it) and otherwise blocks
    /// session deletion and eviction forever. Returns the amount written off.
    pub fn write_off_dust(&mut self, minimum_satoshis: u64) -> u64 {
        if self.payment_in_flight || self.pending_payment.is_some() {
            return 0;
        }
        if self.unpaid_satoshis == 0 || self.unpaid_satoshis >= minimum_satoshis {
            return 0;
        }
        let dust = self.unpaid_satoshis;
        self.unpaid_satoshis = 0;
        self.state_version = self.state_version.saturating_add(1);
        dust
    }

    /// Drop a receipt that could not be agreed on.
    ///
    /// A disputed receipt is not a liability: no payment is made without an
    /// agreement. Keeping it forever would block settlement and session
    /// removal, so a later cumulative receipt is allowed to re-anchor.
    pub fn clear_disputed_receipt(&mut self) {
        if self.peer_receipt.take().is_some() {
            self.pieces.clear_receipt_snapshot();
            self.state_version = self.state_version.saturating_add(1);
        }
    }

    /// Store a verified peer receipt. Returns false for a replayed id.
    pub fn record_receipt(&mut self, receipt: vtorrent_core::receipt::BandwidthReceipt) -> bool {
        self.record_receipt_internal(receipt, 0, None, None, true)
    }

    pub fn record_receipt_with_credit(
        &mut self,
        receipt: vtorrent_core::receipt::BandwidthReceipt,
        credit_bytes: u64,
    ) -> bool {
        self.record_receipt_internal(receipt, 0, Some(credit_bytes), None, true)
    }

    pub(crate) fn record_receipt_with_credit_settlement(
        &mut self,
        receipt: vtorrent_core::receipt::BandwidthReceipt,
        credit_bytes: u64,
        pending_at_receipt: u64,
        settle_epoch: bool,
    ) -> bool {
        self.record_receipt_internal(
            receipt,
            0,
            Some(credit_bytes),
            Some(pending_at_receipt),
            settle_epoch,
        )
    }

    #[cfg(test)]
    pub(crate) fn record_receipt_with_partial_pieces(
        &mut self,
        receipt: vtorrent_core::receipt::BandwidthReceipt,
        partial_bytes: u64,
    ) -> bool {
        self.record_receipt_internal(receipt, partial_bytes, None, None, true)
    }

    fn record_receipt_internal(
        &mut self,
        receipt: vtorrent_core::receipt::BandwidthReceipt,
        partial_bytes: u64,
        history_credit: Option<u64>,
        pending_at_receipt: Option<u64>,
        settle_epoch: bool,
    ) -> bool {
        if partial_bytes != 0 {
            self.pieces.set_legacy_buffered(partial_bytes);
        }
        self.pieces.snapshot();
        if self
            .peer_epoch
            .is_some_and(|current| receipt.epoch < current)
        {
            return false;
        }
        let previous_acknowledged = if self.peer_epoch == Some(receipt.epoch) {
            self.settled_peer_downloaded
        } else {
            0
        };
        if self.peer_epoch == Some(receipt.epoch)
            && (receipt.settlement_id <= self.last_receipt_id
                || receipt.downloaded_by_me < previous_acknowledged)
        {
            return false;
        }
        let legacy_increase = receipt
            .downloaded_by_me
            .saturating_sub(previous_acknowledged);
        let credit = history_credit.map_or(legacy_increase, |credit| credit.min(legacy_increase));
        let pending_limit = pending_at_receipt.map_or(self.bytes_uploaded, |pending| {
            pending.min(self.bytes_uploaded)
        });
        if self.peer_epoch != Some(receipt.epoch) {
            let first = self.peer_epoch.is_none();
            // The peer's epoch changed (normally a restart), so its cumulative
            // counter restarted. Settle the previous epoch's agreement first,
            // and leave our own unsettled downloads pending. Anchor the new
            // counter so its next delta covers those downloads instead of
            // discarding them. This changes only the peer's epoch, never the
            // epoch we sign.
            if !first && settle_epoch {
                if let Some(agreement) = self.agreed_owed() {
                    // A peer may put the window end up to 600 s in the future.
                    // Never let that delay our own next settlement.
                    let settled_at = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_secs()
                        .min(receipt.window_end);
                    self.settle_agreed(settled_at, agreement.satoshis, agreement.bytes);
                } else {
                    self.settle_uploads();
                }
            }
            self.peer_epoch = Some(receipt.epoch);
            self.settled_peer_downloaded = 0;
            if !first {
                self.pieces.retire_epoch();
            }
            self.pieces.snapshot_receipt();
            // Anchor both counters so the next receipt pays exactly the bytes
            // this receipt acknowledges. If the peer's new counter is below
            // our unsettled total, the older bytes cannot be attested by the
            // reset epoch; forgive that unacknowledged remainder rather than
            // carrying it forever and blocking every future payment.
            let unsettled = self.bytes_downloaded;
            let acknowledged = unsettled.min(receipt.uploaded_by_me);
            self.settled_our_downloaded = self.total_bytes_downloaded.saturating_sub(acknowledged);
            self.bytes_downloaded = acknowledged;
            let (discarded, excluded, _) = self
                .pieces
                .settlement_counts(receipt.uploaded_by_me, acknowledged);
            // Only the excess beyond this peer's verified and buffered blocks
            // predates the transfer. Buffered blocks never increase what we owe.
            self.settled_peer_uploaded = receipt
                .uploaded_by_me
                .saturating_sub(acknowledged)
                .saturating_sub(self.pieces.active_buffered())
                .saturating_sub(if first { discarded } else { 0 })
                .saturating_sub(excluded);
            self.settled_peer_downloaded = receipt.downloaded_by_me;
            self.last_receipt_id = receipt.settlement_id;
            self.peer_receipt = Some(receipt);
            self.supported_upload_bytes = self
                .supported_upload_bytes
                .saturating_add(credit)
                .min(pending_limit);
            self.state_version = self.state_version.saturating_add(1);
            return true;
        }
        self.pieces.snapshot_receipt();
        self.last_receipt_id = receipt.settlement_id;
        self.settled_peer_downloaded = receipt.downloaded_by_me;
        self.peer_receipt = Some(receipt);
        self.supported_upload_bytes = self
            .supported_upload_bytes
            .saturating_add(credit)
            .min(pending_limit);
        self.state_version = self.state_version.saturating_add(1);
        true
    }

    /// Amount payable, or `None` without a matching receipt.
    ///
    /// Counters are cumulative, so a missed or clock-skewed window does not
    /// permanently dispute an honest claim: the next receipt covers the whole
    /// unpaid delta.
    pub fn agreed_owed(&self) -> Option<AgreedOwed> {
        let receipt = self.peer_receipt.as_ref()?;
        if receipt.uploaded_by_me < self.settled_peer_uploaded {
            return None;
        }
        let our_bytes = self.bytes_downloaded;
        let signed = receipt
            .uploaded_by_me
            .saturating_sub(self.settled_peer_uploaded);
        let (_, _, their_bytes) = self.pieces.settlement_counts(signed, our_bytes);
        let mine_satoshis = calculate_owed_for_bytes(our_bytes);
        let theirs_satoshis = calculate_owed_for_bytes(their_bytes);
        match agree_on_satoshis(mine_satoshis, theirs_satoshis) {
            ReceiptAgreement::Agreed { satoshis } => {
                let bytes = if mine_satoshis <= theirs_satoshis {
                    our_bytes
                } else {
                    their_bytes
                };
                Some(AgreedOwed { satoshis, bytes })
            }
            ReceiptAgreement::Disputed { .. } => None,
        }
    }
}

/// A receipt-verified amount and the byte delta it covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AgreedOwed {
    pub satoshis: u64,
    pub bytes: u64,
}

/// Session-level incentive summary for the UI.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IncentiveSummary {
    /// Total VTR earned this session (in satoshis).
    pub total_earned_satoshis: u64,
    /// Total VTR paid this session (in satoshis).
    pub total_paid_satoshis: u64,
    /// Estimated VTR earned for unsettled uploads (in satoshis).
    pub pending_earned_satoshis: u64,
    /// Estimated VTR owed for unsettled downloads (in satoshis).
    pub pending_owed_satoshis: u64,
    /// Total bytes uploaded this session.
    pub total_bytes_uploaded: u64,
    /// Total bytes downloaded this session.
    pub total_bytes_downloaded: u64,
    /// Number of peers with incentive enabled.
    pub incentive_peer_count: usize,
    /// Number of incentive peers with a failed or pending-retry payment.
    #[serde(default)]
    pub failed_payment_peers: usize,
    /// Most recent sanitized payment failure reason across failed peers.
    #[serde(default)]
    pub last_payment_error: Option<String>,
    /// Earliest retry timestamp among failed peers, or 0 when none is scheduled.
    #[serde(default)]
    pub next_payment_retry_at: u64,
}

impl IncentiveSummary {
    /// Format earned VTR as a human-readable string.
    pub fn earned_vtr_display(&self) -> String {
        format!("{:.6} VTR", self.total_earned_satoshis as f64 / COIN as f64)
    }

    /// Format paid VTR as a human-readable string.
    pub fn paid_vtr_display(&self) -> String {
        format!("{:.6} VTR", self.total_paid_satoshis as f64 / COIN as f64)
    }

    /// Format uploaded bytes as human-readable.
    pub fn uploaded_display(&self) -> String {
        format_bytes(self.total_bytes_uploaded)
    }

    /// Format downloaded bytes as human-readable.
    pub fn downloaded_display(&self) -> String {
        format_bytes(self.total_bytes_downloaded)
    }
}

/// Build a cumulative receipt for the caller to sign. Within each peer's
/// epoch, [`PeerBandwidthAccount::record_receipt`] rejects repeated or older IDs.
pub fn build_receipt(
    account: &PeerBandwidthAccount,
    info_hash: [u8; 20],
    window_start: u64,
    window_end: u64,
    signer: &str,
    settlement_id: u64,
) -> vtorrent_core::receipt::BandwidthReceipt {
    vtorrent_core::receipt::BandwidthReceipt {
        info_hash,
        window_start,
        window_end,
        uploaded_by_me: account.total_bytes_uploaded,
        downloaded_by_me: account.total_bytes_downloaded,
        peer: account.peer_address.clone(),
        signer: signer.to_string(),
        settlement_id,
        epoch: account.receipt_epoch,
    }
}

/// Default tolerance for bilateral receipt agreement, in parts per 10,000
/// (500 = 5%). Lost packets and retransmits mean the two sides rarely agree
/// exactly; a payment is made on the **agreed** (minimum) figure when the two
/// receipts are within this tolerance, and withheld otherwise.
pub const RECEIPT_TOLERANCE_BPS: u64 = 500;

/// Outcome of comparing two signed receipts for the same window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReceiptAgreement {
    /// Both sides agree within tolerance; pay this many satoshis (the minimum
    /// of the two claims, so neither side can inflate the payment).
    Agreed { satoshis: u64 },
    /// The claims differ by more than the tolerance — withhold payment.
    Disputed { mine: u64, theirs: u64 },
}

/// Satoshis owed for downloading `bytes` from a peer (0.5 VTR/GB).
pub fn calculate_owed_for_bytes(bytes: u64) -> u64 {
    const GB: u128 = 1024 * 1024 * 1024;
    ((bytes as u128 * (COIN as u128 / 2)) / GB) as u64
}

/// Satoshis earned for uploading `bytes` to a peer (0.5 VTR/GB).
pub fn calculate_earned_for_bytes(bytes: u64) -> u64 {
    calculate_owed_for_bytes(bytes)
}

fn agree_on_satoshis(mine_satoshis: u64, theirs: u64) -> ReceiptAgreement {
    let hi = mine_satoshis.max(theirs);
    let lo = mine_satoshis.min(theirs);
    let diff = hi - lo;
    if diff.saturating_mul(10_000) <= hi.saturating_mul(RECEIPT_TOLERANCE_BPS) {
        ReceiptAgreement::Agreed { satoshis: lo }
    } else {
        ReceiptAgreement::Disputed {
            mine: mine_satoshis,
            theirs,
        }
    }
}

/// Compare what we earned from a peer against what the peer's signed receipt
/// claims we uploaded, and decide whether to pay.
///
/// `mine_satoshis` is what our own accounting says we are owed for uploads to
/// the peer; `their_receipt_uploaded` is the bytes the peer's signed receipt says
/// it downloaded from us. Both directions use the same settlement rate.
pub fn agree_on_upload(mine_satoshis: u64, their_receipt_uploaded: u64) -> ReceiptAgreement {
    agree_on_satoshis(
        mine_satoshis,
        calculate_earned_for_bytes(their_receipt_uploaded),
    )
}

/// Compare what we owe a peer for their uploads against the bytes their signed
/// receipt says they uploaded.
pub fn agree_on_download(mine_satoshis: u64, their_receipt_uploaded: u64) -> ReceiptAgreement {
    agree_on_satoshis(
        mine_satoshis,
        calculate_owed_for_bytes(their_receipt_uploaded),
    )
}

/// Aggregate incentive accounts into a session summary.
pub fn aggregate_summary(accounts: &[PeerBandwidthAccount]) -> IncentiveSummary {
    let mut summary = IncentiveSummary {
        total_earned_satoshis: 0,
        total_paid_satoshis: 0,
        pending_earned_satoshis: 0,
        pending_owed_satoshis: 0,
        total_bytes_uploaded: 0,
        total_bytes_downloaded: 0,
        incentive_peer_count: 0,
        failed_payment_peers: 0,
        last_payment_error: None,
        next_payment_retry_at: 0,
    };
    let mut latest_error_key: Option<(u64, u64, &str)> = None;
    for account in accounts {
        summary.total_earned_satoshis = summary
            .total_earned_satoshis
            .saturating_add(account.total_earned_satoshis);
        summary.total_paid_satoshis = summary
            .total_paid_satoshis
            .saturating_add(account.total_paid_satoshis);
        summary.pending_earned_satoshis = summary
            .pending_earned_satoshis
            .saturating_add(account.calculate_earned());
        summary.pending_owed_satoshis = summary
            .pending_owed_satoshis
            .saturating_add(account.calculate_owed());
        summary.total_bytes_uploaded = summary
            .total_bytes_uploaded
            .saturating_add(account.total_bytes_uploaded);
        summary.total_bytes_downloaded = summary
            .total_bytes_downloaded
            .saturating_add(account.total_bytes_downloaded);
        if account.incentive_enabled {
            summary.incentive_peer_count += 1;
        }
        let failed = account.failures > 0 || account.last_payment_error.is_some();
        if failed {
            summary.failed_payment_peers += 1;
            if account.next_attempt > 0
                && (summary.next_payment_retry_at == 0
                    || account.next_attempt < summary.next_payment_retry_at)
            {
                summary.next_payment_retry_at = account.next_attempt;
            }
            if let Some(error) = account.last_payment_error.as_deref() {
                let key = (
                    account.last_payment_failed_at,
                    account.last_settlement,
                    account.peer_address.as_str(),
                );
                if latest_error_key.is_none_or(|current| key > current) {
                    latest_error_key = Some(key);
                    summary.last_payment_error = Some(error.to_string());
                }
            }
        }
    }
    summary
}

fn format_bytes(bytes: u64) -> String {
    const GB: u64 = 1024 * 1024 * 1024;
    const MB: u64 = 1024 * 1024;
    const KB: u64 = 1024;
    if bytes >= GB {
        format!("{:.2} GB", bytes as f64 / GB as f64)
    } else if bytes >= MB {
        format!("{:.2} MB", bytes as f64 / MB as f64)
    } else if bytes >= KB {
        format!("{:.2} KB", bytes as f64 / KB as f64)
    } else {
        format!("{} B", bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_earn_calculation() {
        let mut account = PeerBandwidthAccount::new("VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUT".into());
        // Simulate uploading 1 GB
        account.record_upload(1024 * 1024 * 1024);
        let earned = account.calculate_earned();
        // Settlement pays 0.5 VTR/GB, so a 1 GB upload earns 0.5 VTR.
        assert_eq!(earned, COIN / 2);
    }

    #[test]
    fn test_owed_calculation() {
        let mut account = PeerBandwidthAccount::new("VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUT".into());
        // Simulate downloading 2 GB
        account.record_download(2 * 1024 * 1024 * 1024);
        let owed = account.calculate_owed();
        // Should owe 1 VTR (2 GB × 0.5 VTR/GB)
        assert_eq!(owed, COIN);
    }

    #[test]
    fn test_settlement_resets_counters() {
        let mut account = PeerBandwidthAccount::new("VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUT".into());
        account.record_upload(1024 * 1024 * 1024);
        account.record_download(1024 * 1024 * 1024);
        let mut peer = PeerBandwidthAccount::new("VUs".into());
        peer.record_download(1024 * 1024 * 1024);
        peer.record_upload(1024 * 1024 * 1024);
        let receipt = build_receipt(&peer, [1; 20], 0, 300, &account.peer_address, 1);
        assert!(account.record_receipt(receipt));
        let (earned, owed) = account.settle(1_700_000_000);
        assert!(earned > 0);
        assert!(owed > 0);
        assert_eq!(account.bytes_uploaded, 0);
        assert_eq!(account.bytes_downloaded, 0);
        assert_eq!(account.total_earned_satoshis, earned);
        assert_eq!(account.unpaid_satoshis, owed);
        assert_eq!(account.total_paid_satoshis, 0);
        assert_eq!(account.mark_paid(owed), 0);
        assert_eq!(account.total_paid_satoshis, owed);
    }

    #[test]
    fn test_needs_settlement_by_time() {
        let account = PeerBandwidthAccount::new("VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUT".into());
        // last_settlement = 0, current = PAYMENT_INTERVAL_SECS
        assert!(account.needs_settlement(PAYMENT_INTERVAL_SECS));
    }

    #[test]
    fn failed_payment_stays_unpaid_and_is_retried() {
        let mut account = PeerBandwidthAccount::new("VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUT".into());
        account.record_download(2 * 1024 * 1024 * 1024);
        account.settle_agreed(1_700_000_000, COIN, 2 * 1024 * 1024 * 1024);
        assert_eq!(account.unpaid_satoshis, COIN);
        account.payment_failed();
        assert_eq!(account.unpaid_satoshis, COIN);
        assert_eq!(account.total_paid_satoshis, 0);
        assert_eq!(account.mark_paid(COIN), 0);
        assert_eq!(account.total_paid_satoshis, COIN);
    }

    #[test]
    fn broadcast_payment_keeps_the_debt_until_confirmed() {
        let mut account = PeerBandwidthAccount::new("VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUT".into());
        account.record_download(2 * 1024 * 1024 * 1024);
        account.settle_agreed(1_700_000_000, COIN, 2 * 1024 * 1024 * 1024);
        assert_eq!(account.unpaid_satoshis, COIN);

        account.record_payment_broadcast([9u8; 32], COIN);
        assert_eq!(
            account.unpaid_satoshis, COIN,
            "mempool admission must not clear the debt"
        );
        assert!(account.pending_payment.is_some());

        account.payment_missing();
        assert!(
            account.pending_payment.is_some(),
            "a still-mineable transaction must not be paid twice"
        );
        assert_eq!(
            account.unpaid_satoshis, COIN,
            "the original debt remains outstanding"
        );
        account.payment_confirmed();
        assert_eq!(account.unpaid_satoshis, 0);
        assert_eq!(account.total_paid_satoshis, COIN);
    }

    #[test]
    fn test_needs_settlement_by_bytes() {
        let mut account = PeerBandwidthAccount::new("VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUT".into());
        account.record_upload(MIN_PAYMENT_BYTES);
        // Even with timestamp = 1 (no time elapsed), should settle due to bytes
        assert!(account.needs_settlement(1));
    }

    #[test]
    fn test_incentive_disabled_owes_nothing() {
        let mut account = PeerBandwidthAccount::new("VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUT".into());
        account.incentive_enabled = false;
        account.record_download(10 * 1024 * 1024 * 1024); // 10 GB
        assert_eq!(account.calculate_owed(), 0);
    }

    #[test]
    fn test_incentive_disabled_earns_nothing() {
        let mut account = PeerBandwidthAccount::new("VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUT".into());
        account.incentive_enabled = false;
        account.record_upload(10 * 1024 * 1024 * 1024); // 10 GB
        assert_eq!(account.calculate_earned(), 0);
    }

    #[test]
    fn test_summary_display() {
        let summary = IncentiveSummary {
            total_earned_satoshis: 150_000_000,
            total_paid_satoshis: 50_000_000,
            pending_earned_satoshis: 0,
            pending_owed_satoshis: 0,
            total_bytes_uploaded: 2 * 1024 * 1024 * 1024,
            total_bytes_downloaded: 512 * 1024 * 1024,
            incentive_peer_count: 5,
            failed_payment_peers: 0,
            last_payment_error: None,
            next_payment_retry_at: 0,
        };
        assert_eq!(summary.earned_vtr_display(), "1.500000 VTR");
        assert_eq!(summary.paid_vtr_display(), "0.500000 VTR");
        assert_eq!(summary.uploaded_display(), "2.00 GB");
        assert_eq!(summary.downloaded_display(), "512.00 MB");
    }
    #[test]
    fn un_receipted_debt_is_time_bounded() {
        let mut account = PeerBandwidthAccount::new("VQ2BZDB3MzX5CEKVCoFJpzqw4eisdEMJHh".into());
        account.record_download(300 * 1024);
        let now = account.last_active;
        assert!(account.blocks_removal_at(now));
        assert!(!account.blocks_removal_at(now + UNRECEIPTED_DEBT_GRACE_SECS + 1));
    }

    #[test]
    fn earned_credit_is_time_bounded() {
        let mut account = PeerBandwidthAccount::new("VQ2BZDB3MzX5CEKVCoFJpzqw4eisdEMJHh".into());
        account.record_upload(400 * 1024);
        let now = account.last_active;
        assert!(account.blocks_removal_at(now));
        assert!(!account.blocks_removal_at(now + UNRECEIPTED_DEBT_GRACE_SECS + 1));
    }

    #[test]
    fn test_receipt_agreement_within_tolerance_pays_minimum() {
        const GB: u64 = 1024 * 1024 * 1024;
        // We claim 0.5 VTR for 1 GB; the receipt says 0.97 GB (3% less).
        let mine = COIN / 2;
        let their_bytes = GB * 97 / 100;
        match agree_on_upload(mine, their_bytes) {
            ReceiptAgreement::Agreed { satoshis } => {
                assert!(satoshis <= mine, "never pay more than we claim");
                assert!(satoshis > 0);
            }
            other => panic!("expected agreement, got {other:?}"),
        }
    }

    #[test]
    fn test_receipt_agreement_beyond_tolerance_disputes() {
        const GB: u64 = 1024 * 1024 * 1024;
        // We claim 0.5 VTR; the receipt claims 1 VTR (100% more) -> dispute.
        let mine = COIN / 2;
        let their_bytes = GB * 2;
        assert!(matches!(
            agree_on_upload(mine, their_bytes),
            ReceiptAgreement::Disputed { .. }
        ));
    }
    #[test]
    fn test_build_receipt_from_account() {
        let mut account = PeerBandwidthAccount::new("VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k".into());
        account.record_upload(3 * 1024 * 1024 * 1024);
        account.record_download(1024 * 1024 * 1024);
        let r = build_receipt(
            &account,
            [9u8; 20],
            100,
            400,
            "VH6w62jDRYpYHjR2eJjFzXRC4MQvvs93a6",
            7,
        );
        assert_eq!(r.uploaded_by_me, 3 * 1024 * 1024 * 1024);
        assert_eq!(r.downloaded_by_me, 1024 * 1024 * 1024);
        assert_eq!(r.peer, account.peer_address);
        assert_eq!(r.settlement_id, 7);
        assert_eq!(r.info_hash, [9u8; 20]);
    }

    #[test]
    fn earnings_summary_retains_transfer_totals_after_settlement() {
        let mut account = PeerBandwidthAccount::new("VPeer".into());
        account.record_upload(16 * 1024 * 1024);
        account.record_download(14 * 1024 * 1024);
        let mut peer = PeerBandwidthAccount::new("VUs".into());
        peer.record_download(16 * 1024 * 1024);
        peer.record_upload(14 * 1024 * 1024);
        assert!(account.record_receipt(build_receipt(&peer, [1; 20], 0, 300, "VPeer", 1)));
        account.settle(300);
        account.record_upload(32 * 1024);
        let summary = aggregate_summary(&[account]);
        assert_eq!(summary.total_bytes_uploaded, 16_809_984);
        assert_eq!(summary.total_bytes_downloaded, 14_680_064);
        assert_eq!(summary.pending_earned_satoshis, 1_525);
        assert_eq!(summary.pending_owed_satoshis, 0);
    }

    #[test]
    fn uploads_stay_pending_without_a_new_receipt() {
        let mut account = PeerBandwidthAccount::new("VPeer".into());
        let mut peer = PeerBandwidthAccount::new("VUs".into());
        account.record_upload(16 * 1024 * 1024);
        assert_eq!(account.settle_agreed(300, 0, 0), 0);
        assert_eq!(account.calculate_earned(), 781_250);

        peer.record_download(12 * 1024 * 1024);
        let receipt = build_receipt(&peer, [1; 20], 300, 600, "VPeer", 1);
        assert!(account.record_receipt(receipt));
        assert_eq!(account.settle_agreed(600, 0, 0), 585_937);
        assert_eq!(account.settle_agreed(900, 0, 0), 0);
        assert_eq!(account.total_earned_satoshis, 585_937);
        assert_eq!(account.calculate_earned(), 195_312);
    }

    #[test]
    fn settled_earnings_count_only_downloads_acknowledged_by_the_peer() {
        let mut account = PeerBandwidthAccount::new("VPeer".into());
        account.record_upload(16 * 1024 * 1024 + 32 * 1024);
        let mut receipt = vtorrent_core::receipt::BandwidthReceipt {
            info_hash: [1; 20],
            window_start: 0,
            window_end: 300,
            uploaded_by_me: 0,
            downloaded_by_me: 14 * 1024 * 1024,
            peer: "VUs".into(),
            signer: "VPeer".into(),
            settlement_id: 1,
            epoch: 7,
        };
        assert!(account.record_receipt(receipt.clone()));
        assert_eq!(account.settle_agreed(300, 0, 0), 683_593);
        assert_eq!(account.bytes_uploaded, 2 * 1024 * 1024 + 32 * 1024);
        assert_eq!(account.unpaid_satoshis, 0);
        assert!(!account.record_receipt(receipt.clone()));

        receipt.settlement_id += 1;
        assert!(account.record_receipt(receipt.clone()));
        assert_eq!(account.settle_agreed(600, 0, 0), 0);
        receipt.settlement_id += 1;
        receipt.downloaded_by_me += 1024 * 1024;
        assert!(account.record_receipt(receipt.clone()));
        assert_eq!(account.settle_agreed(900, 0, 0), 48_828);

        receipt.epoch += 1;
        receipt.settlement_id = 1;
        receipt.downloaded_by_me = 1024 * 1024;
        assert!(account.record_receipt(receipt));
        assert_eq!(account.settle_agreed(1200, 0, 0), 48_828);
        assert_eq!(account.bytes_uploaded, 32 * 1024);
        assert_eq!(account.total_earned_satoshis, 781_249);
        assert_eq!(account.total_paid_satoshis, 0);
    }

    #[test]
    fn receipt_is_required_for_agreed_payment_and_cannot_be_replayed() {
        use vtorrent_core::receipt::BandwidthReceipt;

        let mut account = PeerBandwidthAccount::new("VPeer".into());
        account.record_download(1024 * 1024 * 1024);
        assert_eq!(account.agreed_owed(), None);
        // Simulate a peer epoch already established by an earlier receipt.
        account.peer_epoch = Some(account.receipt_epoch);

        let receipt = BandwidthReceipt {
            info_hash: [1u8; 20],
            window_start: 0,
            window_end: 300,
            uploaded_by_me: 1024 * 1024 * 1024,
            downloaded_by_me: 0,
            peer: "VUs".into(),
            signer: "VPeer".into(),
            settlement_id: 7,
            epoch: account.receipt_epoch,
        };
        assert!(account.record_receipt(receipt.clone()));
        assert_eq!(
            account.agreed_owed().map(|agreement| agreement.satoshis),
            Some(COIN / 2)
        );
        assert!(!account.record_receipt(receipt));
        let _ = account.settle(300);
        assert_eq!(account.agreed_owed(), None);
    }

    #[test]
    fn first_receipt_pays_for_acknowledged_downloads() {
        const GB: u64 = 1024 * 1024 * 1024;
        use vtorrent_core::receipt::BandwidthReceipt;

        let mut account = PeerBandwidthAccount::new("VPeer".into());
        account.record_download(GB);
        let mut receipt = BandwidthReceipt {
            info_hash: [1u8; 20],
            window_start: 0,
            window_end: 300,
            uploaded_by_me: GB,
            downloaded_by_me: 0,
            peer: "VUs".into(),
            signer: "VPeer".into(),
            settlement_id: 1,
            epoch: account.receipt_epoch,
        };
        assert!(account.record_receipt(receipt.clone()));
        // The first receipt already acknowledges the bytes downloaded before
        // it; the payment is capped by our own count.
        assert_eq!(account.agreed_owed().map(|a| a.satoshis), Some(COIN / 2));
        let baseline = account.agreed_owed().unwrap();
        account.settle_agreed(300, baseline.satoshis, baseline.bytes);

        account.record_download(GB);
        receipt.settlement_id = 2;
        receipt.uploaded_by_me = 2 * GB;
        assert!(account.record_receipt(receipt));
        assert_eq!(
            account.agreed_owed().map(|agreement| agreement.satoshis),
            Some(COIN / 2)
        );
    }

    #[test]
    fn a_lagging_receipt_leaves_the_verified_remainder_pending() {
        const MIB: u64 = 1024 * 1024;
        let mut account = PeerBandwidthAccount::new("VPeer".into());
        let mut peer = PeerBandwidthAccount::new("VUs".into());
        peer.record_upload(MIB);
        account.record_download(MIB);
        assert!(account.record_receipt(build_receipt(&peer, [1; 20], 0, 1, "VPeer", 1)));
        account.record_download(15 * MIB);
        peer.record_upload(14 * MIB + MIB / 2);
        assert!(account.record_receipt(build_receipt(&peer, [1; 20], 0, 31, "VPeer", 31)));
        let agreed = account.agreed_owed().unwrap();
        assert_eq!(agreed.satoshis, 756_835);
        account.settle_agreed(31, agreed.satoshis, agreed.bytes);
        assert_eq!(account.calculate_owed(), 24_414);
        assert!(!account.needs_settlement(330));
        assert!(account.needs_settlement(331));

        peer.record_upload(MIB / 2);
        assert!(account.record_receipt(build_receipt(&peer, [1; 20], 0, 61, "VPeer", 61)));
        let remainder = account.agreed_owed().unwrap();
        assert_eq!(remainder.bytes, MIB / 2);
        assert_eq!(remainder.satoshis, 24_414);
        account.settle_agreed(331, remainder.satoshis, remainder.bytes);
        assert_eq!(account.calculate_owed(), 0);
        assert_eq!(account.unpaid_satoshis, 781_249);
    }

    #[test]
    fn live_owner_tracks_buffer_completion_and_retirement() {
        const HALF: u64 = 128 * 1024;
        let mut account = PeerBandwidthAccount::new("VPeer".into());
        let first = std::sync::Arc::new(());
        let second = std::sync::Arc::new(());
        let third = std::sync::Arc::new(());
        account.accept_piece_block(&first, HALF);
        account.accept_piece_block(&second, HALF);
        assert_eq!(account.complete_piece_download(&second, 2 * HALF), HALF);
        assert_eq!(account.bytes_downloaded, HALF);
        assert_eq!(account.total_bytes_downloaded, 2 * HALF);
        account.pieces.retire_epoch();
        account.accept_piece_block(&third, HALF);
        assert_eq!(account.pieces.complete(&third), HALF);
        assert_eq!(account.pieces.complete(&first), 0);
        assert_eq!(account.pieces.supported(HALF, HALF), HALF);
        drop(first);
        assert_eq!(account.pieces.supported(2 * HALF, HALF), HALF);
        assert_eq!(account.pieces.supported(HALF, HALF), HALF);
        let fourth = std::sync::Arc::new(());
        account.accept_piece_block(&fourth, HALF);
        drop(fourth);
        account.pieces.snapshot();
        assert_eq!(account.pieces.supported(HALF, HALF), 0);
    }

    #[test]
    fn recovered_account_discards_incomplete_piece_bytes() {
        const MIB: u64 = 1 << 20;
        let mut account = PeerBandwidthAccount::new("VPeer".into());
        let mut peer = PeerBandwidthAccount::new("VUs".into());
        let owner = std::sync::Arc::new(());
        account.accept_piece_block(&owner, MIB / 8);
        account.record_download(MIB);
        peer.record_upload(MIB);
        let receipt = build_receipt(&peer, [1; 20], 0, 1, "VPeer", 1);
        let encoded = bincode::serialize(&account).unwrap();
        let mut restored: PeerBandwidthAccount = bincode::deserialize(&encoded).unwrap();
        assert!(restored.record_receipt(receipt.clone()));
        assert_eq!(restored.pieces.supported(MIB, MIB), 7 * MIB / 8);
        assert!(restored.agreed_owed().is_none());
        assert!(account.record_receipt(receipt));
        assert_eq!(account.agreed_owed().unwrap().bytes, MIB);
        drop(owner);
    }

    #[test]
    fn discarded_after_receipt_is_rechecked_before_settlement() {
        const MIB: u64 = 1 << 20;
        let mut account = PeerBandwidthAccount::new("VPeer".into());
        let mut peer = PeerBandwidthAccount::new("VUs".into());
        let owner = std::sync::Arc::new(());
        account.accept_piece_block(&owner, MIB / 8);
        account.record_download(MIB);
        peer.record_upload(MIB + MIB / 8);
        assert!(account.record_receipt(build_receipt(&peer, [1; 20], 0, 1, "VPeer", 1)));
        let agreed = account.agreed_owed().unwrap();
        assert_eq!(agreed.bytes, MIB);
        drop(owner);
        account.pieces.snapshot();
        assert_eq!(account.agreed_owed().unwrap().bytes, MIB);
        account.settle_agreed(1, agreed.satoshis, agreed.bytes);
        assert_eq!(account.settled_peer_uploaded, MIB + MIB / 8);
        assert_eq!(account.calculate_owed(), 0);
    }

    #[test]
    fn buffered_bytes_cannot_dispute_the_verified_mebibyte() {
        const MIB: u64 = 1 << 20;
        for previous in [0, 2 * MIB] {
            for buffered in [0, 32 * 1024, 128 * 1024] {
                let mut account = PeerBandwidthAccount::new("VPeer".into());
                let mut peer = PeerBandwidthAccount::new("VUs".into());
                account.record_download(MIB);
                peer.record_upload(previous + MIB + buffered);
                let first = build_receipt(&peer, [1; 20], 0, 1, "VPeer", 1);
                assert!(account.record_receipt_with_partial_pieces(first, buffered));
                let agreement = account
                    .agreed_owed()
                    .expect("buffered data disputed a verified piece");
                assert_eq!(agreement.bytes, MIB);
                assert_eq!(agreement.satoshis, 48_828);
                account.settle_agreed(1, agreement.satoshis, agreement.bytes);
                account.record_download(MIB / 4);
                peer.record_upload(MIB / 4 - buffered);
                assert!(account.record_receipt(build_receipt(&peer, [1; 20], 0, 2, "VPeer", 2)));
                assert_eq!(account.agreed_owed().unwrap().bytes, MIB / 4);
            }
        }
    }

    #[test]
    fn history_credit_cannot_exceed_the_account_acknowledgment_delta() {
        const MIB: u64 = 1 << 20;
        let mut account = PeerBandwidthAccount::new("VPeer".into());
        account.peer_epoch = Some(7);
        account.record_upload(8 * MIB);
        account.settled_peer_downloaded = 8 * MIB;
        let mut receipt = build_receipt(
            &PeerBandwidthAccount::new("VUs".into()),
            [1; 20],
            0,
            1,
            "VPeer",
            1,
        );
        receipt.epoch = 7;
        receipt.downloaded_by_me = 8 * MIB + MIB / 2;
        assert!(account.record_receipt_with_credit(receipt, 8 * MIB));
        assert_eq!(account.supported_upload_bytes, MIB / 2);
        assert_eq!(account.settle_uploads(), 24_414);
        assert_eq!(account.bytes_uploaded, 8 * MIB - MIB / 2);
    }

    #[test]
    fn old_epoch_excluded_credit_does_not_mask_new_overclaim() {
        const MIB: u64 = 1 << 20;
        let mut account = PeerBandwidthAccount::new("VPeer".into());
        account.peer_epoch = Some(2);
        let owner = std::sync::Arc::new(());
        let mut pieces = PieceAccounting::default();
        pieces.accept(&owner, MIB);
        pieces.retire_epoch();
        pieces.accept(&owner, MIB);
        account.pieces = pieces;
        assert_eq!(account.complete_piece_download(&owner, 2 * MIB), MIB);
        let mut peer = PeerBandwidthAccount::new("VUs".into());
        peer.receipt_epoch = 2;
        peer.record_upload(2 * MIB);
        let second = build_receipt(&peer, [1; 20], 0, 1, "VPeer", 1);
        assert!(account.record_receipt(second));
        let agreed = account.agreed_owed().unwrap();
        assert_eq!(agreed.bytes, MIB);
        account.settle_agreed(1, agreed.satoshis, agreed.bytes);
        let settled_debt = account.unpaid_satoshis;
        assert_eq!(settled_debt, 48_828);
        let mut reset_peer = PeerBandwidthAccount::new("VUs".into());
        reset_peer.receipt_epoch = 3;
        let first = build_receipt(&reset_peer, [1; 20], 0, 2, "VPeer", 1);
        assert!(account.record_receipt(first));
        account.record_download(MIB);
        let mut overclaim_peer = PeerBandwidthAccount::new("VUs".into());
        overclaim_peer.receipt_epoch = 3;
        overclaim_peer.record_upload(2 * MIB);
        let overclaim = build_receipt(&overclaim_peer, [1; 20], 0, 3, "VPeer", 2);
        assert!(account.record_receipt(overclaim));
        assert_eq!(account.agreed_owed(), None);
        assert_eq!(account.unpaid_satoshis, settled_debt);
        drop(owner);
    }

    #[test]
    fn epoch_rollover_without_payments_does_not_create_debt() {
        const MIB: u64 = 1 << 20;
        for settle_epoch in [false, true] {
            let mut account = PeerBandwidthAccount::new("VPeer".into());
            account.peer_epoch = Some(7);
            account.record_upload(MIB);
            account.record_download(MIB);
            let mut peer = PeerBandwidthAccount::new("VUs".into());
            peer.receipt_epoch = 7;
            peer.record_upload(MIB);
            let first = build_receipt(&peer, [1; 20], 0, 1, "VPeer", 1);
            assert!(account.record_receipt(first));
            assert_eq!(account.agreed_owed().unwrap().satoshis, 48_828);
            let reset = build_receipt(&peer, [1; 20], 0, 2, "VPeer", 2);
            let mut reset = reset;
            reset.epoch = 8;
            reset.uploaded_by_me = 0;
            reset.settlement_id = 1;
            assert!(account.record_receipt_with_credit_settlement(reset, 0, MIB, settle_epoch));
            assert_eq!(
                account.unpaid_satoshis,
                if settle_epoch { 48_828 } else { 0 }
            );
            assert_eq!(account.total_earned_satoshis, 0);
            assert_eq!(account.bytes_uploaded, MIB);
        }
    }

    #[test]
    fn new_buffer_after_receipt_does_not_mask_excess() {
        const MIB: u64 = 1 << 20;
        let mut account = PeerBandwidthAccount::new("VPeer".into());
        account.peer_epoch = Some(7);
        account.record_download(MIB);
        let mut peer = PeerBandwidthAccount::new("VUs".into());
        peer.receipt_epoch = 7;
        peer.record_upload(MIB + MIB / 8);
        assert!(account.record_receipt(build_receipt(&peer, [1; 20], 0, 1, "VPeer", 1)));
        assert_eq!(account.agreed_owed(), None);
        let owner = std::sync::Arc::new(());
        account.accept_piece_block(&owner, MIB / 8);
        assert_eq!(account.agreed_owed(), None);
        assert!(account.record_receipt(build_receipt(&peer, [1; 20], 0, 2, "VPeer", 2)));
        assert_eq!(account.agreed_owed().unwrap().bytes, MIB);
        drop(owner);
    }

    #[test]
    fn discarded_bytes_precede_verified_credit() {
        const MIB: u64 = 1 << 20;
        let mut account = PeerBandwidthAccount::new("VPeer".into());
        let mut peer = PeerBandwidthAccount::new("VUs".into());
        assert!(account.record_receipt(build_receipt(&peer, [1; 20], 0, 1, "VPeer", 1)));
        let owner = std::sync::Arc::new(());
        account.accept_piece_block(&owner, MIB / 8);
        drop(owner);
        account.pieces.snapshot();
        account.record_download(MIB);
        peer.record_upload(MIB);
        assert!(account.record_receipt(build_receipt(&peer, [1; 20], 0, 2, "VPeer", 2)));
        assert_eq!(account.agreed_owed(), None);
        account.clear_disputed_receipt();
        let missing = account.pieces.settlement_counts(MIB, MIB);
        assert_eq!(missing.2, 7 * MIB / 8);
        peer.record_upload(MIB / 8);
        assert!(account.record_receipt(build_receipt(&peer, [1; 20], 0, 3, "VPeer", 3)));
        assert_eq!(account.agreed_owed().unwrap().bytes, MIB);
    }

    #[test]
    fn a_receipt_mid_piece_does_not_discount_verified_bytes_later() {
        const VERIFIED: u64 = 17 * 256 * 1024;
        const PARTIAL: u64 = 160 * 1024;
        const TOTAL: u64 = 16 * 1024 * 1024;
        for previous in [0, 2 * 1024 * 1024] {
            let mut account = PeerBandwidthAccount::new("VPeer".into());
            let mut peer = PeerBandwidthAccount::new("VUs".into());
            account.record_download(VERIFIED);
            peer.record_upload(previous + VERIFIED + PARTIAL);
            let first = build_receipt(&peer, [1; 20], 0, 1, "VPeer", 1);
            assert!(account.record_receipt_with_partial_pieces(first.clone(), PARTIAL));
            assert_eq!(account.agreed_owed().unwrap().bytes, VERIFIED);
            assert!(!account.record_receipt(first));
            account.record_download(TOTAL - VERIFIED);
            assert!(account.agreed_owed().is_none());
            account.clear_disputed_receipt();
            peer.record_upload(TOTAL - VERIFIED - PARTIAL);
            let last = build_receipt(&peer, [1; 20], 0, 31, "VPeer", 31);
            assert!(account.record_receipt(last));
            let agreed = account.agreed_owed().unwrap();
            assert_eq!(agreed.satoshis, 781_250);
            assert_eq!(agreed.bytes, TOTAL);
        }
    }

    #[test]
    fn first_receipt_with_prior_session_bytes_does_not_dispute() {
        const GB: u64 = 1024 * 1024 * 1024;
        use vtorrent_core::receipt::BandwidthReceipt;

        let mut account = PeerBandwidthAccount::new("VPeer".into());
        account.record_download(GB);
        let receipt = BandwidthReceipt {
            info_hash: [1u8; 20],
            window_start: 0,
            window_end: 300,
            uploaded_by_me: 10 * GB,
            downloaded_by_me: 0,
            peer: "VUs".into(),
            signer: "VPeer".into(),
            settlement_id: 1,
            epoch: account.receipt_epoch,
        };
        assert!(account.record_receipt(receipt));
        assert_eq!(
            account.agreed_owed().map(|agreement| agreement.satoshis),
            Some(COIN / 2),
            "a cumulative counter from a prior session must not block payment"
        );
    }

    #[test]
    fn first_receipt_pays_only_the_bytes_it_acknowledges() {
        const GB: u64 = 1024 * 1024 * 1024;
        use vtorrent_core::receipt::BandwidthReceipt;

        let mut account = PeerBandwidthAccount::new("VPeer".into());
        account.record_download(2 * GB);
        let receipt = BandwidthReceipt {
            info_hash: [1u8; 20],
            window_start: 0,
            window_end: 300,
            uploaded_by_me: GB,
            downloaded_by_me: 0,
            peer: "VUs".into(),
            signer: "VPeer".into(),
            settlement_id: 1,
            epoch: account.receipt_epoch,
        };
        assert!(account.record_receipt(receipt));
        assert_eq!(
            account.agreed_owed().map(|agreement| agreement.satoshis),
            Some(COIN / 2),
            "only the acknowledged gigabyte is payable"
        );
    }

    #[test]
    fn epoch_reset_without_an_old_receipt_does_not_block_new_downloads() {
        const GB: u64 = 1024 * 1024 * 1024;
        use vtorrent_core::receipt::BandwidthReceipt;

        let mut account = PeerBandwidthAccount::new("VPeer".into());
        account.peer_epoch = Some(account.receipt_epoch);
        account.record_download(100 * GB);
        let mut receipt = BandwidthReceipt {
            info_hash: [1u8; 20],
            window_start: 0,
            window_end: 300,
            uploaded_by_me: 0,
            downloaded_by_me: 0,
            peer: "VUs".into(),
            signer: "VPeer".into(),
            settlement_id: 1,
            epoch: account.receipt_epoch.wrapping_add(1),
        };
        assert!(account.record_receipt(receipt.clone()));
        assert_eq!(account.agreed_owed().map(|a| a.satoshis), Some(0));

        account.record_download(GB);
        receipt.settlement_id = 2;
        receipt.uploaded_by_me = GB;
        assert!(account.record_receipt(receipt));
        assert_eq!(
            account.agreed_owed().map(|agreement| agreement.satoshis),
            Some(COIN / 2),
            "the unacknowledged pre-reset gap must not poison new payments"
        );
    }

    #[test]
    fn receipt_epoch_change_resets_baselines_without_double_paying() {
        const GB: u64 = 1024 * 1024 * 1024;
        use vtorrent_core::receipt::BandwidthReceipt;

        let mut account = PeerBandwidthAccount::new("VPeer".into());
        account.peer_epoch = Some(account.receipt_epoch);
        account.record_download(2 * GB);
        let mut receipt = BandwidthReceipt {
            info_hash: [1u8; 20],
            window_start: 0,
            window_end: 300,
            uploaded_by_me: 2 * GB,
            downloaded_by_me: 0,
            peer: "VUs".into(),
            signer: "VPeer".into(),
            settlement_id: 1,
            epoch: account.receipt_epoch,
        };
        assert!(account.record_receipt(receipt.clone()));
        let first = account.agreed_owed().unwrap();
        assert_eq!(first.satoshis, COIN);
        account.settle_agreed(300, first.satoshis, first.bytes);

        // The peer restarted: its cumulative counter starts over.
        receipt.epoch = account.receipt_epoch.wrapping_add(1);
        receipt.settlement_id = 2;
        receipt.uploaded_by_me = 0;
        assert!(account.record_receipt(receipt.clone()));
        assert_eq!(
            account.agreed_owed().map(|agreement| agreement.satoshis),
            Some(0)
        );
        let baseline = account.agreed_owed().unwrap();
        account.settle_agreed(600, baseline.satoshis, baseline.bytes);

        account.record_download(2 * GB);
        receipt.settlement_id = 3;
        receipt.uploaded_by_me = 2 * GB;
        assert!(account.record_receipt(receipt));
        assert_eq!(
            account.agreed_owed().map(|agreement| agreement.satoshis),
            Some(COIN)
        );
    }

    #[test]
    fn first_receipt_does_not_discard_unsettled_downloads() {
        const GB: u64 = 1024 * 1024 * 1024;
        use vtorrent_core::receipt::BandwidthReceipt;

        let mut account = PeerBandwidthAccount::new("VPeer".into());
        account.record_download(GB);
        let receipt = BandwidthReceipt {
            info_hash: [1u8; 20],
            window_start: 0,
            window_end: 300,
            uploaded_by_me: GB,
            downloaded_by_me: 0,
            peer: "VUs".into(),
            signer: "VPeer".into(),
            settlement_id: 1,
            epoch: account.receipt_epoch,
        };
        assert!(account.record_receipt(receipt.clone()));
        // The first receipt covers the earlier download instead of discarding
        // it while anchoring the peer's epoch.
        assert_eq!(
            account.agreed_owed().map(|agreement| agreement.satoshis),
            Some(COIN / 2),
            "bytes downloaded before the first receipt must remain payable"
        );
    }

    #[test]
    fn epoch_change_settles_the_previous_receipt_before_rebasing() {
        const GB: u64 = 1024 * 1024 * 1024;
        use vtorrent_core::receipt::BandwidthReceipt;

        let mut account = PeerBandwidthAccount::new("VPeer".into());
        account.peer_epoch = Some(account.receipt_epoch);
        account.record_download(2 * GB);
        let mut receipt = BandwidthReceipt {
            info_hash: [1u8; 20],
            window_start: 0,
            window_end: 300,
            uploaded_by_me: 2 * GB,
            downloaded_by_me: 0,
            peer: "VUs".into(),
            signer: "VPeer".into(),
            settlement_id: 1,
            epoch: account.receipt_epoch,
        };
        assert!(account.record_receipt(receipt.clone()));
        assert_eq!(account.agreed_owed().map(|a| a.satoshis), Some(COIN));

        // A new epoch arrives before the first agreement was settled. The old
        // claim must move into the unpaid balance, not disappear.
        receipt.epoch = account.receipt_epoch.wrapping_add(1);
        receipt.settlement_id = 2;
        receipt.uploaded_by_me = 0;
        assert!(account.record_receipt(receipt));
        assert_eq!(account.unpaid_satoshis, COIN);
        assert_eq!(account.total_paid_satoshis, 0);
    }

    #[test]
    fn dust_below_the_payment_minimum_is_written_off() {
        let mut account = PeerBandwidthAccount::new("VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUT".into());
        account.unpaid_satoshis = 100;
        assert_eq!(account.write_off_dust(MIN_PAYMENT_SATS), 100);
        assert_eq!(account.unpaid_satoshis, 0);

        // A payable amount and a pending payment are untouched.
        account.unpaid_satoshis = MIN_PAYMENT_SATS;
        assert_eq!(account.write_off_dust(MIN_PAYMENT_SATS), 0);
        assert_eq!(account.unpaid_satoshis, MIN_PAYMENT_SATS);
        account.unpaid_satoshis = 1;
        account.payment_in_flight = true;
        assert_eq!(account.write_off_dust(MIN_PAYMENT_SATS), 0);
        assert_eq!(account.unpaid_satoshis, 1);
    }

    #[test]
    fn failed_payment_backoff_grows_and_success_resets_it() {
        assert_eq!(payment_retry_backoff(0), 0);
        assert_eq!(payment_retry_backoff(1), 5);
        assert_eq!(payment_retry_backoff(2), 30);
        assert_eq!(payment_retry_backoff(3), 120);
        assert_eq!(payment_retry_backoff(4), 300);
        assert_eq!(payment_retry_backoff(9), 600);

        let mut account = PeerBandwidthAccount::new("VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUT".into());
        account.unpaid_satoshis = MIN_PAYMENT_SATS;
        account.payment_failed_at(1_000);
        assert_eq!((account.failures, account.next_attempt), (1, 1_005));
        assert!(!account.needs_settlement(1_000));
        assert!(account.needs_settlement(1_005));

        account.payment_failed_at(1_005);
        assert_eq!((account.failures, account.next_attempt), (2, 1_035));
        account.record_payment_broadcast([7u8; 32], MIN_PAYMENT_SATS);
        assert_eq!((account.failures, account.next_attempt), (0, 0));
        assert!(account.needs_settlement(1_035));
    }

    #[test]
    fn sanitize_payment_error_trims_bounds_and_removes_controls() {
        assert_eq!(
            sanitize_payment_error(Some("  insufficient\n\tfunds  ")),
            "insufficient funds"
        );
        assert_eq!(
            sanitize_payment_error(Some("first\r\n\tsecond   third")),
            "first second third"
        );
        assert_eq!(sanitize_payment_error(None), "incentive payment failed");
        assert_eq!(sanitize_payment_error(Some("")), "incentive payment failed");
        assert_eq!(
            sanitize_payment_error(Some(" \n\t\r")),
            "incentive payment failed"
        );
        assert_eq!(
            sanitize_payment_error(Some("\u{0000}\u{001f}\u{007f}")),
            "incentive payment failed"
        );

        let long = "é".repeat(200);
        let sanitized = sanitize_payment_error(Some(&long));
        assert!(sanitized.len() <= MAX_PAYMENT_ERROR_BYTES);
        assert!(sanitized.is_char_boundary(sanitized.len()));
        assert!(sanitized.chars().all(|ch| ch == 'é'));
    }

    #[test]
    fn payment_failed_records_reason_backoff_and_clears_on_success() {
        let mut account = PeerBandwidthAccount::new("VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUT".into());
        account.unpaid_satoshis = MIN_PAYMENT_SATS;
        account.payment_in_flight = true;
        let version = account.state_version;

        account.payment_failed_with_error_at(Some("  insufficient\nfunds "), 1_000);
        assert_eq!(account.failures, 1);
        assert_eq!(account.next_attempt, 1_005);
        assert!(!account.payment_in_flight);
        assert_eq!(
            account.last_payment_error.as_deref(),
            Some("insufficient funds")
        );
        assert_eq!(account.last_payment_failed_at, 1_000);
        assert_eq!(account.state_version, version + 1);

        account.payment_failed_with_error_at(None, 1_005);
        assert_eq!(
            account.last_payment_error.as_deref(),
            Some("incentive payment failed")
        );
        account.record_payment_broadcast([7u8; 32], MIN_PAYMENT_SATS);
        assert_eq!(account.last_payment_error, None);
        assert_eq!(account.last_payment_failed_at, 0);

        account.payment_failed_with_error_at(Some("broadcast failed"), 2_000);
        account.mark_paid(MIN_PAYMENT_SATS);
        assert_eq!(account.last_payment_error, None);
        assert_eq!(account.last_payment_failed_at, 0);

        account.payment_failed_with_error_at(Some("still failing"), 2_100);
        account.pending_payment = Some(PendingPayment {
            txid: [8u8; 32],
            satoshis: MIN_PAYMENT_SATS,
        });
        account.payment_confirmed();
        assert_eq!(account.last_payment_error, None);
        assert_eq!(account.last_payment_failed_at, 0);

        let mut generic = PeerBandwidthAccount::new("VPeer".into());
        generic.payment_failed_at(500);
        assert_eq!(
            generic.last_payment_error.as_deref(),
            Some("incentive payment failed")
        );
        assert_eq!(generic.last_payment_failed_at, 500);
    }

    #[test]
    fn retry_payment_now_clears_failure_state_without_touching_debt() {
        let mut account = PeerBandwidthAccount::new("VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUT".into());
        account.unpaid_satoshis = 123_456;
        account.payment_in_flight = true;
        account.pending_payment = Some(PendingPayment {
            txid: [5u8; 32],
            satoshis: 100_000,
        });
        account.payment_failed_with_error_at(Some("insufficient funds"), 1_000);
        account.payment_in_flight = true;
        account.pending_payment = Some(PendingPayment {
            txid: [5u8; 32],
            satoshis: 100_000,
        });
        let version = account.state_version;

        account.retry_payment_now();
        assert_eq!(account.failures, 0);
        assert_eq!(account.next_attempt, 0);
        assert_eq!(account.last_payment_error, None);
        assert_eq!(account.last_payment_failed_at, 0);
        assert_eq!(account.state_version, version + 1);
        assert_eq!(account.unpaid_satoshis, 123_456);
        assert!(account.payment_in_flight);
        assert_eq!(account.pending_payment.map(|p| p.satoshis), Some(100_000));

        account.retry_payment_now();
        assert_eq!(account.state_version, version + 1);

        let mut clean = PeerBandwidthAccount::new("VClean".into());
        clean.unpaid_satoshis = 50_000;
        let clean_version = clean.state_version;
        clean.retry_payment_now();
        assert_eq!(clean.state_version, clean_version);
        assert_eq!(clean.unpaid_satoshis, 50_000);
    }

    #[test]
    fn aggregate_summary_maps_failed_peers_latest_error_and_earliest_retry() {
        let mut healthy = PeerBandwidthAccount::new("VHealthy".into());
        healthy.last_settlement = 500;

        let mut older = PeerBandwidthAccount::new("VOlder".into());
        older.payment_failed_with_error_at(Some("old error"), 100);
        older.next_attempt = 300;
        older.unpaid_satoshis = MIN_PAYMENT_SATS;

        let mut newer = PeerBandwidthAccount::new("VNewer".into());
        newer.payment_failed_with_error_at(Some("newest error"), 200);
        newer.next_attempt = 150;

        let mut legacy = PeerBandwidthAccount::new("VLegacy".into());
        legacy.failures = 1;
        legacy.next_attempt = 0;

        let summary = aggregate_summary(&[healthy, older, newer, legacy]);
        assert_eq!(summary.failed_payment_peers, 3);
        assert_eq!(summary.last_payment_error.as_deref(), Some("newest error"));
        assert_eq!(summary.next_payment_retry_at, 150);

        let clean = aggregate_summary(&[PeerBandwidthAccount::new("VClean".into())]);
        assert_eq!(clean.failed_payment_peers, 0);
        assert_eq!(clean.last_payment_error, None);
        assert_eq!(clean.next_payment_retry_at, 0);
    }

    #[test]
    fn account_round_trips_with_and_without_a_confirmed_payment() {
        let mut account = PeerBandwidthAccount::new("VPeer".into());
        account.unpaid_satoshis = 30_000;
        for expected in [None, Some([7; 32])] {
            if let Some(id) = expected {
                account.record_payment_broadcast(id, 10_000);
                account.payment_confirmed();
            }
            let encoded = bincode::serialize(&account).unwrap();
            let restored: PeerBandwidthAccount = bincode::deserialize(&encoded).unwrap();
            assert_eq!(restored.last_confirmed_payment, expected);
            assert_eq!(restored.last_payment_error, None);
            assert_eq!(restored.state_version, account.state_version);
            assert_eq!(
                restored.unpaid_satoshis,
                if expected.is_some() { 20_000 } else { 30_000 }
            );
        }
    }

    #[test]
    fn old_account_json_defaults_failure_fields() {
        use serde::de::{
            value::{Error as DeError, MapDeserializer},
            Deserialize, IntoDeserializer,
        };
        use serde::forward_to_deserialize_any;

        #[derive(Clone)]
        enum FieldValue {
            Str(&'static str),
            U64(u64),
            Bool(bool),
        }

        impl<'de> serde::Deserializer<'de> for FieldValue {
            type Error = DeError;

            fn deserialize_any<V>(self, visitor: V) -> Result<V::Value, Self::Error>
            where
                V: serde::de::Visitor<'de>,
            {
                match self {
                    Self::Str(value) => visitor.visit_str(value),
                    Self::U64(value) => visitor.visit_u64(value),
                    Self::Bool(value) => visitor.visit_bool(value),
                }
            }

            forward_to_deserialize_any! {
                bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str
                string bytes byte_buf option unit unit_struct newtype_struct seq
                tuple tuple_struct map struct enum identifier ignored_any
            }
        }

        impl<'de> IntoDeserializer<'de, DeError> for FieldValue {
            type Deserializer = Self;

            fn into_deserializer(self) -> Self {
                self
            }
        }

        // An old map-shaped record without the new failure keys exercises the
        // same serde(default) path as JSON written by an older version.
        let legacy = vec![
            ("peer_address", FieldValue::Str("VPeer")),
            ("bytes_uploaded", FieldValue::U64(0)),
            ("bytes_downloaded", FieldValue::U64(0)),
            ("total_earned_satoshis", FieldValue::U64(0)),
            ("total_paid_satoshis", FieldValue::U64(0)),
            ("last_settlement", FieldValue::U64(0)),
            ("last_active", FieldValue::U64(0)),
            ("incentive_enabled", FieldValue::Bool(true)),
        ];
        let old = MapDeserializer::<_, DeError>::new(legacy.into_iter());
        let restored = PeerBandwidthAccount::deserialize(old).expect("deserialize old account");
        assert_eq!(restored.peer_address, "VPeer");
        assert_eq!(restored.settled_peer_downloaded, 0);
        assert_eq!(restored.last_confirmed_payment, None);
        assert_eq!(restored.last_payment_error, None);
        assert_eq!(restored.last_payment_failed_at, 0);

        let mut failed = PeerBandwidthAccount::new("VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUT".into());
        failed.payment_failed_with_error_at(Some("insufficient funds"), 1_234);
        let encoded = bincode::serialize(&failed).expect("serialize failed account");
        let round_trip: PeerBandwidthAccount =
            bincode::deserialize(&encoded).expect("deserialize failed account");
        assert_eq!(
            round_trip.last_payment_error.as_deref(),
            Some("insufficient funds")
        );
        assert_eq!(round_trip.last_payment_failed_at, 1_234);
    }
}
