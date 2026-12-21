//! Persistent incentive-debt ledger.
//!
//! On restart, journal accounts become debts with stable ledger IDs.
//! A payment transaction stays pending until six confirmations; a transaction
//! that disappears is never re-paid, because the original can still be mined.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::Result;
use std::path::Path;
use vtorrent_torrent::incentive::{PeerBandwidthAccount, MIN_PAYMENT_SATS};

use crate::incentive::journal::JournalAccount;

/// One outstanding debt, independent of the live torrent session that produced
/// it. `id` is stable for the lifetime of the ledger entry so an asynchronous
/// payment result can find it after other entries are removed.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct IncentiveDebt {
    pub id: u64,
    pub key: String,
    pub peer_address: String,
    pub unpaid_satoshis: u64,
    pub pending_txid: Option<[u8; 32]>,
    pub pending_satoshis: u64,
    #[serde(default)]
    pub payment_in_flight: bool,
    /// Last payment failure reason, cleared on a successful broadcast.
    #[serde(default)]
    pub last_error: Option<String>,
    /// Unix timestamp of the last payment attempt.
    #[serde(default)]
    pub last_attempt_at: u64,
    /// Unix timestamp of the next settlement retry while an error is present.
    #[serde(default, alias = "next_attempt")]
    pub next_attempt_at: u64,
    #[serde(default)]
    pub failures: u32,
    #[serde(default)]
    pub last_confirmed_txid: Option<[u8; 32]>,
    #[serde(default)]
    pub review_required: bool,
}

impl IncentiveDebt {
    /// Apply a confirmed payment to the debt. A per-payment cap can cover only
    /// part of it; the remainder stays payable.
    pub fn confirm_payment(&mut self, paid_satoshis: u64) {
        self.unpaid_satoshis = self.unpaid_satoshis.saturating_sub(paid_satoshis);
        self.last_confirmed_txid = self.pending_txid.take();
        self.pending_satoshis = 0;
        self.payment_in_flight = false;
        self.last_error = None;
        self.next_attempt_at = 0;
        self.failures = 0;
    }

    pub fn payment_failed_with_error(&mut self, now: u64, error: Option<&str>) {
        self.payment_in_flight = false;
        self.failures = self.failures.saturating_add(1);
        self.last_attempt_at = now;
        self.next_attempt_at = now.saturating_add(
            vtorrent_torrent::incentive::payment_retry_backoff(self.failures),
        );
        self.last_error = Some(vtorrent_torrent::incentive::sanitize_payment_error(error));
    }

    /// Whether enough time has passed to retry a failed payment.
    pub fn retry_ready(&self, now: u64) -> bool {
        !self.review_required && now >= self.next_attempt_at
    }

    #[cfg(test)]
    pub fn has_outstanding(&self) -> bool {
        self.unpaid_satoshis > 0 || self.pending_txid.is_some() || self.payment_in_flight
    }

    /// Whether this debt should block removal of its live session. Dust below
    /// the payment minimum is not payable and must remain removable; a pending
    /// or in-flight payment always blocks.
    pub fn blocks_removal(&self) -> bool {
        self.review_required
            || self.unpaid_satoshis >= MIN_PAYMENT_SATS
            || self.pending_txid.is_some()
            || self.payment_in_flight
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct IncentiveLedger {
    #[serde(default)]
    pub next_id: u64,
    #[serde(default)]
    pub emitted_total: u64,
    /// Missing in older ledgers, whose in-flight amounts cannot be reconstructed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reservations: Option<BTreeMap<String, u64>>,
    #[serde(default)]
    pub debts: Vec<IncentiveDebt>,
}

impl IncentiveLedger {
    pub(super) fn reconcile_reservations(&mut self, total: u64) -> Result<u64> {
        let invalid = || {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "Inconsistent incentive reservations",
            )
        };
        let legacy = self.reservations.is_none();
        let reservations = self.reservations.get_or_insert_default();
        let mut unused = 0u64;
        let mut pending = 0u64;
        for debt in &mut self.debts {
            let amount = reservations.remove(&debt.key);
            if debt.pending_txid.is_some() {
                if amount.is_some_and(|a| a != debt.pending_satoshis) {
                    return Err(invalid());
                }
                pending = pending
                    .checked_add(debt.pending_satoshis)
                    .ok_or_else(invalid)?;
                continue;
            }
            if let Some(amount) = amount {
                if amount < MIN_PAYMENT_SATS
                    || amount > debt.unpaid_satoshis
                    || debt.review_required
                {
                    return Err(invalid());
                }
                unused = unused.checked_add(amount).ok_or_else(invalid)?;
            } else if legacy && debt.payment_in_flight && total > 0 {
                debt.review_required = true;
                debt.last_error =
                    Some("Older payment needs review. Its budget charge was retained.".into());
            }
            debt.payment_in_flight = false;
        }
        if !reservations.is_empty() || total.saturating_sub(unused) < pending {
            return Err(invalid());
        }
        total.checked_sub(unused).ok_or_else(invalid)
    }

    pub fn load(path: &Path) -> Result<Self> {
        super::read_json(path)
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        super::write_json(path, self)?;
        super::sync_parent(path)
    }

    /// Add an outstanding live account, assigning it a stable ledger id.
    pub fn add_account(
        &mut self,
        info_hash: &[u8; 20],
        peer_address: &str,
        account: &PeerBandwidthAccount,
    ) {
        if account.unpaid_satoshis == 0
            && account.pending_payment.is_none()
            && account.last_confirmed_payment.is_none()
            && account.total_paid_satoshis == 0
        {
            return;
        }
        let (pending_txid, pending_satoshis) = account
            .pending_payment
            .map(|payment| (Some(payment.txid), payment.satoshis))
            .unwrap_or((None, 0));
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        self.debts.push(IncentiveDebt {
            id,
            key: format!(
                "{}:{}:{}",
                hex::encode(info_hash),
                peer_address,
                account.receipt_epoch
            ),
            peer_address: peer_address.to_string(),
            unpaid_satoshis: account.unpaid_satoshis,
            pending_txid,
            pending_satoshis,
            payment_in_flight: account.payment_in_flight,
            last_error: account.last_payment_error.clone(),
            last_attempt_at: account.last_payment_failed_at,
            next_attempt_at: account.next_attempt,
            failures: account.failures,
            last_confirmed_txid: account.last_confirmed_payment,
            ..Default::default()
        });
    }

    pub fn debt_mut(&mut self, id: u64) -> Option<&mut IncentiveDebt> {
        self.debts.iter_mut().find(|debt| debt.id == id)
    }

    /// Whether this torrent still has an outstanding ledger debt. Removing the
    /// live session must not erase an obligation that already moved into the
    /// durable ledger.
    pub fn has_outstanding_for_info_hash(&self, info_hash: &[u8; 20]) -> bool {
        let prefix = format!("{}:", hex::encode(info_hash));
        self.debts
            .iter()
            .any(|debt| debt.blocks_removal() && debt.key.starts_with(&prefix))
            || self
                .reservations
                .as_ref()
                .is_some_and(|reservations| reservations.keys().any(|key| key.starts_with(&prefix)))
    }

    /// Merge replayed journal accounts into the payment queue.
    ///
    /// The journal is authoritative for its exact `(info_hash, peer, receipt
    /// epoch)` key. Receipt-backed but unsettled bytes are converted into debt
    /// at `now`; a different epoch is a different account and both remain.
    pub fn merge_journal(&mut self, accounts: Vec<JournalAccount>, now: u64) {
        let mut by_key: std::collections::HashMap<String, JournalAccount> = accounts
            .into_iter()
            .map(|record| {
                let key = format!(
                    "{}:{}:{}",
                    hex::encode(record.info_hash),
                    record.peer_address,
                    record.receipt_epoch
                );
                (key, record)
            })
            .collect();
        // A ledger debt is the payment-progress record for its key. Never
        // replace it with the pre-payment journal snapshot: preserve the
        // pending txid, in-flight marker, and remaining unpaid amount.
        for debt in &self.debts {
            by_key.remove(&debt.key);
        }
        for record in by_key.into_values() {
            let mut account = record.account;
            account.receipt_epoch = record.receipt_epoch;
            if let Some(agreement) = account.agreed_owed() {
                account.settle_agreed(now, agreement.satoshis, agreement.bytes);
            }
            self.add_account(&record.info_hash, &record.peer_address, &account);
        }
    }
}

#[cfg(test)]
mod tests;
