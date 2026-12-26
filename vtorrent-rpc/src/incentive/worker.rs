//! Shared six-confirmation incentive settlement and crash recovery.

use crate::state::AppState as RpcAppState;
use std::io::{Error, ErrorKind, Result};
use std::path::Path;
use std::sync::Arc;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use vtorrent_torrent::incentive::{IncentiveJournal, PeerBandwidthAccount, MIN_PAYMENT_SATS};
use vtorrent_torrent::payment::{
    capped_payment_amount, payment_is_final, PaymentDue, PaymentResult, PaymentSender,
};
use vtorrent_torrent::session::SessionManager;

use crate::incentive::{
    intents::{IntentStore, PaymentIntent},
    journal::JsonlJournal,
    ledger::IncentiveLedger,
};

/// Daemon-default process-wide incentive budget (10 VTR).
pub const DEFAULT_INCENTIVE_BUDGET_SATS: u64 = 10 * vtorrent_torrent::incentive::COIN;
/// Daemon-default per-payment cap (1 VTR).
pub const DEFAULT_INCENTIVE_PAYMENT_CAP_SATS: u64 = vtorrent_torrent::incentive::COIN;

mod settlement;
use settlement::Settlement;

#[derive(Clone, Copy, Debug)]
pub enum RetryPolicy {
    Desktop,
    Daemon,
}

/// Owns the settlement loop and its payment worker for one unlocked wallet.
#[derive(Debug)]
pub struct IncentiveShutdown {
    stop: CancellationToken,
    tasks: tokio::task::JoinSet<Result<()>>,
    writers: tokio_util::task::TaskTracker,
}

impl IncentiveShutdown {
    pub fn request_stop(&mut self) {
        self.stop.cancel();
    }
}

/// Open the durable incentive state, reconcile a previous process's payments,
/// and start the settlement loop.
pub async fn start(
    rpc_state: &RpcAppState,
    data_dir: &Path,
    incentive_budget_sats: u64,
    incentive_payment_cap_sats: u64,
    policy: RetryPolicy,
) -> Result<IncentiveShutdown> {
    let incentive_ledger_path = data_dir.join("incentive-ledger.json");
    let incentive_live_path = data_dir.join("incentive-live.json");
    if incentive_live_path.exists() {
        return Err(Error::new(
            ErrorKind::InvalidData,
            format!(
                "legacy incentive-live.json is present at {}; this version no longer imports \
             the periodic debt snapshot. Verify incentive-ledger.json and \
             incentive-journal.jsonl, then remove or archive the legacy file before starting.",
                incentive_live_path.display()
            ),
        ));
    }
    let ledger = IncentiveLedger::load(&incentive_ledger_path)?;
    let journal_path = data_dir.join("incentive-journal.jsonl");
    let journal = Arc::new(JsonlJournal::open(&journal_path)?);
    let writers = journal.writers().clone();
    rpc_state
        .torrent_sessions
        .write()
        .await
        .set_journal(journal.clone());

    let removal_ledger_path = incentive_ledger_path.clone();
    let removal_journal = journal.clone();
    let removal_guard: crate::state::TorrentRemovalGuard = Arc::new(move |session| {
        let info_hash = session.metainfo.info_hash;
        if removal_journal
            .accounts()
            .into_iter()
            .any(|record| record.info_hash == info_hash && record.account.blocks_removal())
        {
            return Err(
                "Session has an outstanding incentive debt; settle it before removal".into(),
            );
        }
        let ledger = IncentiveLedger::load(&removal_ledger_path).map_err(|error| {
            tracing::error!(
                error = %error,
                path = %removal_ledger_path.display(),
                "Could not read the incentive ledger for torrent removal"
            );
            "Session incentive state is unavailable; retry after settlement".to_string()
        })?;
        if ledger.has_outstanding_for_info_hash(&info_hash) {
            Err("Session has an outstanding incentive ledger debt; settle it before removal".into())
        } else {
            Ok(())
        }
    });
    *rpc_state
        .torrent_removal_guard
        .lock()
        .unwrap_or_else(|error| error.into_inner()) = Some(removal_guard);

    let intent_store = Arc::new(IntentStore::open(
        &data_dir.join("incentive-payment-intents.json"),
    )?);
    let mut settlement = Settlement {
        rpc: rpc_state.clone(),
        ledger,
        path: incentive_ledger_path,
        journal,
        intents: intent_store.clone(),
        budget: incentive_budget_sats,
        cap: incentive_payment_cap_sats,
        policy,
    };
    let mut owned = settlement.recover().await?;

    let (payment_sender, mut payment_receiver) = PaymentSender::channel();
    let payment_chain = Arc::clone(&rpc_state.chain);
    let payment_mempool = Arc::clone(&rpc_state.mempool);
    let payment_staking_address = Arc::clone(&rpc_state.staking_address);
    let cancel = rpc_state.incentive_cancel.clone();
    let payment_lock_state = rpc_state.clone();
    let payment_tx_submit = rpc_state.tx_submit.clone();
    let intent_store_for_worker = intent_store.clone();
    let (payment_result_tx, mut payment_result_rx) = mpsc::unbounded_channel::<PaymentResult>();
    let stop = rpc_state.incentive_cancel.child_token();
    *rpc_state
        .incentive_worker_stop
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = stop.clone();
    let payment_guard = stop.clone().drop_guard();
    let settlement_guard = stop.clone().drop_guard();
    let mut tasks = tokio::task::JoinSet::new();
    tasks.spawn(async move {
        let _guard = payment_guard;
        while let Some(payment) = payment_receiver.recv().await {
            let peer_address = payment.peer_address.clone();
            let prepare = async {
                let staking_address = payment_staking_address.read().await.clone();
                let session_wallet_address = {
                    let sessions = payment_lock_state.torrent_sessions.read().await;
                    sessions
                        .list_sessions()
                        .iter()
                        .find(|session| session.metainfo.info_hash == payment.info_hash)
                        .map(|session| session.wallet_address.clone())
                };
                let (wif, change_address) = if let Some(address) = session_wallet_address {
                    match crate::handlers::wallet::wallet_wif_for_address(
                        &payment_lock_state,
                        &address,
                    )
                    .await
                    {
                        Some(wif) => (wif, address),
                        None => (
                            payment_lock_state.wallet_wif.read().await.clone().ok_or(
                                vtorrent_wallet_service::IncentivePaymentError::WalletLocked,
                            )?,
                            payment_lock_state
                                .wallet_change_address
                                .read()
                                .await
                                .clone()
                                .ok_or(
                                    vtorrent_wallet_service::IncentivePaymentError::NoChangeAddress,
                                )?,
                        ),
                    }
                } else {
                    (
                        payment_lock_state
                            .wallet_wif
                            .read()
                            .await
                            .clone()
                            .ok_or(vtorrent_wallet_service::IncentivePaymentError::WalletLocked)?,
                        payment_lock_state
                            .wallet_change_address
                            .read()
                            .await
                            .clone()
                            .ok_or(
                                vtorrent_wallet_service::IncentivePaymentError::NoChangeAddress,
                            )?,
                    )
                };
                let wif_lock = tokio::sync::RwLock::new(Some(wif));
                let change_lock = tokio::sync::RwLock::new(Some(change_address));
                vtorrent_wallet_service::prepare_incentive_payment(
                    &wif_lock,
                    &change_lock,
                    &payment_chain,
                    &payment_mempool,
                    &vtorrent_wallet_service::IncentivePayment {
                        peer_address: peer_address.clone(),
                        amount_satoshis: payment.amount_satoshis,
                    },
                    staking_address.as_deref(),
                )
                .await
            };
            let lock_cancel = payment_lock_state
                .incentive_lock_cancel
                .read()
                .await
                .clone();
            tokio::pin!(prepare);
            let prepared = if lock_cancel.is_cancelled() {
                Err(vtorrent_wallet_service::IncentivePaymentError::WalletLocked)
            } else {
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => {
                        Err(vtorrent_wallet_service::IncentivePaymentError::WalletLocked)
                    }
                    _ = lock_cancel.cancelled() => {
                        Err(vtorrent_wallet_service::IncentivePaymentError::WalletLocked)
                    }
                    prepared = &mut prepare => prepared,
                }
            };
            let prepared = match prepared {
                Ok(prepared) => prepared,
                Err(error) => {
                    tracing::warn!("Incentive payment failed: {}", error);
                    let _ = payment_result_tx.send(PaymentResult {
                        account_key: payment.account_key,
                        amount_satoshis: payment.amount_satoshis,
                        success: false,
                        txid: None,
                        error: Some(error.to_string()),
                    });
                    continue;
                }
            };
            let txid = prepared.tx.txid();
            // Evicting an earlier payment makes the same input selectable again.
            // A second reservation may never claim that transaction, even without its body.
            if owned.contains(&txid) {
                let _ = payment_result_tx.send(PaymentResult {
                    account_key: payment.account_key,
                    amount_satoshis: payment.amount_satoshis,
                    success: false,
                    txid: None,
                    error: Some("Transaction already belongs to a prior payment".into()),
                });
                continue;
            }
            let Ok(raw) = serde_json::to_vec(&prepared.tx) else {
                let _ = payment_result_tx.send(PaymentResult {
                    account_key: payment.account_key,
                    amount_satoshis: payment.amount_satoshis,
                    success: false,
                    txid: None,
                    error: Some("payment transaction could not be serialized".into()),
                });
                continue;
            };
            let intent = PaymentIntent {
                account_key: payment.account_key.clone(),
                info_hash: payment.info_hash,
                receipt_epoch: payment.receipt_epoch,
                peer_address: peer_address.clone(),
                amount_satoshis: payment.amount_satoshis,
                txid,
                raw,
                created_at: std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs(),
            };
            let lock_cancelled = payment_lock_state
                .incentive_lock_cancel
                .read()
                .await
                .is_cancelled();
            let locked = cancel.is_cancelled()
                || lock_cancelled
                || payment_lock_state.expire_wallet_unlock_if_due().await;
            if locked {
                let _ = payment_result_tx.send(PaymentResult {
                    account_key: payment.account_key,
                    amount_satoshis: payment.amount_satoshis,
                    success: false,
                    txid: None,
                    error: Some("Wallet locked".into()),
                });
                continue;
            }
            if let Err(error) = intent_store_for_worker.put(intent) {
                tracing::warn!("Could not persist incentive payment intent: {error:#}");
                // An I/O error after rename can leave a recoverable signed intent.
                // Leave this and queued reservations intact until reconciliation.
                return Err(error);
            }
            if cancel.is_cancelled()
                || payment_lock_state
                    .incentive_lock_cancel
                    .read()
                    .await
                    .is_cancelled()
                || payment_lock_state.expire_wallet_unlock_if_due().await
            {
                if let Err(error) = intent_store_for_worker.remove(&payment.account_key) {
                    tracing::error!(
                        "Could not retire locked incentive payment before admission: {error:#}"
                    );
                    return Err(Error::other(
                        "Could not retire locked incentive payment before admission",
                    ));
                }
                let _ = payment_result_tx.send(PaymentResult {
                    account_key: payment.account_key,
                    amount_satoshis: payment.amount_satoshis,
                    success: false,
                    txid: None,
                    error: Some("Wallet locked".into()),
                });
                continue;
            }
            owned.insert(txid);
            match vtorrent_wallet_service::broadcast_incentive_payment(
                &payment_chain,
                &payment_mempool,
                payment_tx_submit.as_ref(),
                &prepared.tx,
                &prepared.txid,
            )
            .await
            {
                Ok(()) => {
                    tracing::info!(
                        "Incentive payment {} sent to {}",
                        prepared.txid,
                        payment.peer_address
                    );
                    let _ = payment_result_tx.send(PaymentResult {
                        account_key: payment.account_key,
                        amount_satoshis: payment.amount_satoshis,
                        success: true,
                        txid: Some(txid),
                        error: None,
                    });
                }
                Err(error) => {
                    tracing::warn!("Incentive payment failed: {}", error);
                    let chain = payment_chain.lock().await;
                    let pool = payment_mempool.lock().await;
                    let visible = chain.get_transaction_owned(&txid).is_some()
                        || pool.get_transaction(&txid).is_some();
                    if !visible
                        && intent_store_for_worker
                            .remove(&payment.account_key)
                            .is_err()
                    {
                        tracing::error!(
                            "Could not retire rejected incentive payment; keeping it reserved"
                        );
                        return Err(Error::other("Could not retire rejected payment"));
                    }
                    if !visible {
                        owned.remove(&txid);
                    }
                    let _ = payment_result_tx.send(PaymentResult {
                        account_key: payment.account_key,
                        amount_satoshis: payment.amount_satoshis,
                        success: visible,
                        txid: visible.then_some(txid),
                        error: Some(error.to_string()),
                    });
                }
            }
        }
        Ok(())
    });
    let stopping = stop.clone();
    tasks.spawn(async move {
        let _guard = settlement_guard;
        let mut ticks = tokio::time::interval(std::time::Duration::from_secs(5));
        loop {
            tokio::select! {
                biased;
                _ = stopping.cancelled() => break,
                _ = ticks.tick() => {}
            }
            let mut results = Vec::new();
            while let Ok(result) = payment_result_rx.try_recv() {
                results.push(result);
            }
            if let Err(e) = settlement.tick(&results, &payment_sender, &stopping).await {
                tracing::error!("Incentive settlement stopped; restart required: {e}");
                return Err(e);
            }
            if payment_result_rx.is_closed() {
                return Err(Error::other("Payment worker stopped"));
            }
        }
        drop(payment_sender);
        let mut results = Vec::new();
        while let Some(result) = payment_result_rx.recv().await {
            results.push(result);
        }
        settlement.apply_results(&results).await?;
        settlement.journal.flush().map_err(Error::other)
    });
    Ok(IncentiveShutdown {
        stop,
        tasks,
        writers,
    })
}

fn select_due_ledger_payments(
    ledger: &mut IncentiveLedger,
    now: u64,
    per_payment_cap: u64,
    budget: u64,
    emitted_total: &mut u64,
) -> (Vec<PaymentDue>, bool) {
    let mut due_payments = Vec::new();
    let mut changed = false;
    for debt in &mut ledger.debts {
        if debt.pending_txid.is_some()
            || debt.payment_in_flight
            || debt.unpaid_satoshis == 0
            || !debt.retry_ready(now)
        {
            continue;
        }
        let amount = capped_payment_amount(
            debt.unpaid_satoshis,
            per_payment_cap,
            budget.saturating_sub(*emitted_total),
        );
        if amount < MIN_PAYMENT_SATS {
            continue;
        }
        debt.payment_in_flight = true;
        *emitted_total = (*emitted_total).saturating_add(amount);
        let (info_hash, receipt_epoch) = incentive_debt_identity(&debt.key);
        due_payments.push(PaymentDue {
            peer_address: debt.peer_address.clone(),
            amount_satoshis: amount,
            account_key: format!("ledger\u{0}{}", debt.id),
            info_hash,
            receipt_epoch,
        });
        changed = true;
    }
    (due_payments, changed)
}

fn apply_ledger_payment_results(
    ledger: &mut IncentiveLedger,
    results: &[PaymentResult],
    now: u64,
    emitted_total: &mut u64,
    policy: RetryPolicy,
) -> (bool, Vec<String>) {
    let mut ledger_changed = false;
    let mut completed_ledger_intents = Vec::new();
    for result in results {
        let Some(id) = result
            .account_key
            .strip_prefix("ledger\u{0}")
            .and_then(|value| value.parse::<u64>().ok())
        else {
            continue;
        };
        let Some(debt) = ledger.debt_mut(id) else {
            continue;
        };
        completed_ledger_intents.push(result.account_key.clone());
        if result.success {
            if let Some(txid) = result.txid {
                debt.pending_txid = Some(txid);
                debt.pending_satoshis = result.amount_satoshis;
            }
            debt.last_error = None;
            debt.failures = 0;
            debt.next_attempt_at = 0;
        } else {
            *emitted_total = (*emitted_total).saturating_sub(result.amount_satoshis);
            debt.payment_failed_with_error(now, result.error.as_deref());
            if matches!(policy, RetryPolicy::Desktop) {
                debt.next_attempt_at = now.saturating_add(300);
            }
        }
        debt.last_attempt_at = now;
        debt.payment_in_flight = false;
        ledger_changed = true;
    }
    (ledger_changed, completed_ledger_intents)
}

type JournalAccountUpdate = ([u8; 20], String, PeerBandwidthAccount);
type SessionPaymentResults = (Vec<JournalAccountUpdate>, Vec<String>);

fn apply_session_payment_results(
    sessions: &mut SessionManager,
    results: &[PaymentResult],
    now: u64,
    emitted_total: &mut u64,
) -> SessionPaymentResults {
    let mut journal_updates = Vec::new();
    let mut completed_session_intents = Vec::new();
    for result in results
        .iter()
        .filter(|result| !result.account_key.starts_with("ledger\u{0}"))
    {
        let Some((session_id, peer_key)) = result.account_key.split_once('\u{0}') else {
            continue;
        };
        let Some((info_hash, account)) = sessions.payment_account_mut(session_id, peer_key) else {
            continue;
        };
        match (result.success, result.txid) {
            (true, Some(txid)) => {
                account.record_payment_broadcast(txid, result.amount_satoshis);
            }
            _ => {
                *emitted_total = (*emitted_total).saturating_sub(result.amount_satoshis);
                account.payment_failed_with_error_at(result.error.as_deref(), now);
            }
        }
        completed_session_intents.push(result.account_key.clone());
        journal_updates.push((info_hash, peer_key.to_string(), account.clone()));
    }
    (journal_updates, completed_session_intents)
}

fn drain_retry_queue(retry_requests: &Arc<std::sync::Mutex<Vec<[u8; 20]>>>) -> Vec<[u8; 20]> {
    let queued = {
        let mut queue = retry_requests
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        std::mem::take(&mut *queue)
    };
    let mut seen = std::collections::HashSet::new();
    queued
        .into_iter()
        .filter(|info_hash| seen.insert(*info_hash))
        .collect()
}

async fn drain_retry_requests(
    retry_requests: &Arc<std::sync::Mutex<Vec<[u8; 20]>>>,
    sessions: &Arc<tokio::sync::RwLock<SessionManager>>,
    journal: &Arc<JsonlJournal>,
    ledger: &mut IncentiveLedger,
) -> (bool, bool) {
    let info_hashes = drain_retry_queue(retry_requests);
    if info_hashes.is_empty() {
        return (false, true);
    }
    let mut ledger_changed = false;
    let mut journal_durable = true;
    for info_hash in info_hashes {
        let mut updates = Vec::new();
        {
            let mut guard = sessions.write().await;
            for session in guard.sessions_mut() {
                if session.metainfo.info_hash != info_hash {
                    continue;
                }
                for (peer_key, account) in session.incentive_accounts.iter_mut() {
                    let before = account.state_version;
                    account.retry_payment_now();
                    if account.state_version != before {
                        updates.push((info_hash, peer_key.clone(), account.clone()));
                    }
                }
            }
        }
        for update in updates {
            journal_durable &= journal_upsert(journal, update).await;
        }
        let prefix = format!("{}:", hex::encode(info_hash));
        for debt in &mut ledger.debts {
            if debt.review_required || !debt.key.starts_with(&prefix) {
                continue;
            }
            debt.last_error = None;
            debt.failures = 0;
            debt.next_attempt_at = 0;
            ledger_changed = true;
        }
    }
    (ledger_changed, journal_durable)
}

fn incentive_debt_identity(key: &str) -> ([u8; 20], u64) {
    let mut parts = key.splitn(3, ':');
    let info_hash = parts
        .next()
        .and_then(|value| hex::decode(value).ok())
        .and_then(|bytes| <[u8; 20]>::try_from(bytes).ok())
        .unwrap_or([0u8; 20]);
    let _peer = parts.next();
    let receipt_epoch = parts
        .next()
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(0);
    (info_hash, receipt_epoch)
}

async fn journal_upsert(
    journal: &Arc<JsonlJournal>,
    (info_hash, peer, account): JournalAccountUpdate,
) -> bool {
    let writers = journal.writers().clone();
    let journal = journal.clone();
    match writers
        .spawn_blocking(move || journal.save_payment_state(info_hash, &peer, &account))
        .await
    {
        Ok(Ok(written)) => written,
        Ok(Err(error)) => {
            tracing::warn!("Incentive journal write failed: {}", error);
            false
        }
        Err(error) => {
            tracing::warn!("Incentive journal task failed: {}", error);
            false
        }
    }
}

async fn journal_set_budget(journal: &Arc<JsonlJournal>, emitted_total: u64) -> bool {
    let writers = journal.writers().clone();
    let journal = journal.clone();
    match writers
        .spawn_blocking(move || journal.set_emitted_total(emitted_total))
        .await
    {
        Ok(Ok(())) => true,
        Ok(Err(error)) => {
            tracing::warn!("Could not persist the incentive budget: {}", error);
            false
        }
        Err(error) => {
            tracing::warn!("Incentive budget task failed: {}", error);
            false
        }
    }
}

/// Bound the payment drain, then join admitted disk writes before restart.
pub async fn shutdown(mut worker: IncentiveShutdown) -> bool {
    worker.request_stop();
    let mut tasks = worker.tasks;
    let mut complete = true;
    let drain = async {
        while let Some(result) = tasks.join_next().await {
            if let Err(error) = result.map_err(Error::other).and_then(|result| result) {
                complete = false;
                tracing::error!("Incentive task failed: {error}");
            }
        }
    };
    if tokio::time::timeout(std::time::Duration::from_secs(15), drain)
        .await
        .is_err()
    {
        tracing::error!("Incentive shutdown timed out; retaining payment intents for recovery");
        tasks.shutdown().await;
        complete = false;
    }
    worker.writers.close();
    worker.writers.wait().await;
    complete
}

fn select_due_session_payments(
    sessions: &mut SessionManager,
    now: u64,
    per_payment_cap: u64,
    budget: u64,
    emitted_total: &mut u64,
    journal_updates: &mut Vec<JournalAccountUpdate>,
    due_payments: &mut Vec<PaymentDue>,
) -> usize {
    let mut settled = 0;
    for session in sessions.sessions_mut() {
        let session_id = session.id.clone();
        let info_hash = session.metainfo.info_hash;
        for (peer_key, account) in session.incentive_accounts.iter_mut() {
            let mut changed = false;
            if account.needs_settlement(now) {
                // Never destroy accounting without a verified receipt: an
                // unpayable account keeps accumulating until the peer starts
                // sending receipts.
                if account.peer_address.is_empty() {
                    continue;
                }
                if let Some(agreement) = account.agreed_owed() {
                    account.settle_agreed(now, agreement.satoshis, agreement.bytes);
                    changed = true;
                    settled += 1;
                } else if account.peer_receipt.is_some() {
                    let earned = account.settle_uploads();
                    if earned > 0 {
                        tracing::debug!(
                            peer = %account.peer_address,
                            "Credited signed upload acknowledgment while withholding disputed payment"
                        );
                    }
                    tracing::warn!(
                        peer = %account.peer_address,
                        "Disputed incentive receipt; clearing it so a later cumulative receipt can settle"
                    );
                    account.clear_disputed_receipt();
                    changed = true;
                } else {
                    tracing::debug!(
                        peer = %account.peer_address,
                        "Withholding incentive settlement: no matching signed receipt"
                    );
                }
            }
            if account.unpaid_satoshis > 0
                && !account.payment_in_flight
                && account.pending_payment.is_none()
                && !account.peer_address.is_empty()
                && now >= account.next_attempt
            {
                let amount = capped_payment_amount(
                    account.unpaid_satoshis,
                    per_payment_cap,
                    budget.saturating_sub(*emitted_total),
                );
                if amount >= MIN_PAYMENT_SATS {
                    account.payment_in_flight = true;
                    account.state_version = account.state_version.saturating_add(1);
                    changed = true;
                    *emitted_total = (*emitted_total).saturating_add(amount);
                    due_payments.push(PaymentDue {
                        peer_address: account.peer_address.clone(),
                        amount_satoshis: amount,
                        account_key: format!("{}\u{0}{}", session_id, peer_key),
                        info_hash,
                        receipt_epoch: account.receipt_epoch,
                    });
                }
            }
            if changed {
                journal_updates.push((info_hash, peer_key.clone(), account.clone()));
            }
        }
    }
    settled
}

#[cfg(test)]
mod daemon_tests;
#[cfg(test)]
mod tests;
