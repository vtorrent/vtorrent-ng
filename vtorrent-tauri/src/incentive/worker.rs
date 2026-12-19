//! Desktop incentive settlement worker.
//!
//! The desktop node embeds the same torrent engine as the daemon, so it also
//! needs the daemon's payment path: signed payment intents persisted before
//! broadcast, a durable journal, a six-confirmation ledger, and a removal guard.
//! Startup reconciles payments that were in flight when the process died.

use anyhow::Result;
use std::path::Path;
use std::sync::Arc;
use tokio::sync::{mpsc, oneshot};
use vtorrent_rpc::state::AppState as RpcAppState;
use vtorrent_torrent::incentive::{
    sanitize_payment_error, IncentiveJournal, PeerBandwidthAccount, MIN_PAYMENT_SATS,
};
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

/// Owns the settlement loop and its payment worker for one unlocked wallet.
#[derive(Debug)]
pub struct IncentiveShutdown {
    stop: oneshot::Sender<()>,
    tasks: tokio::task::JoinSet<()>,
}

/// Open the durable incentive state, reconcile a previous process's payments,
/// and start the settlement loop.
pub async fn start(
    rpc_state: &RpcAppState,
    data_dir: &Path,
    incentive_budget_sats: u64,
    incentive_payment_cap_sats: u64,
) -> Result<IncentiveShutdown> {
    let incentive_ledger_path = data_dir.join("incentive-ledger.json");
    let incentive_live_path = data_dir.join("incentive-live.json");
    if incentive_live_path.exists() {
        anyhow::bail!(
            "legacy incentive-live.json is present at {}; this version no longer imports \
             the periodic debt snapshot. Verify incentive-ledger.json and \
             incentive-journal.jsonl, then remove or archive the legacy file before starting.",
            incentive_live_path.display()
        );
    }
    let mut ledger = IncentiveLedger::load(&incentive_ledger_path)?;
    let journal_path = data_dir.join("incentive-journal.jsonl");
    let concrete_journal = Arc::new(JsonlJournal::open(&journal_path)?);
    let journal_budget = concrete_journal.emitted_total();
    let mut journal_accounts = concrete_journal.accounts();
    let journal: Arc<dyn IncentiveJournal> = concrete_journal.clone();
    rpc_state
        .torrent_sessions
        .write()
        .await
        .set_journal(journal.clone());

    let removal_ledger_path = incentive_ledger_path.clone();
    let removal_journal = concrete_journal.clone();
    let removal_guard: vtorrent_rpc::state::TorrentRemovalGuard = Arc::new(move |session| {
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

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    // Reconcile payments that were in flight when the process died. The worker
    // persists the signed tx before broadcast, so an intent is the
    // authoritative bridge between the account reservation and the chain.
    let startup_intents = intent_store.list();
    let mut confirmed_ledger_intents = Vec::new();
    let mut intent_identities = std::collections::HashSet::new();
    for intent in &startup_intents {
        intent_identities.insert((
            intent.info_hash,
            intent.peer_address.clone(),
            intent.receipt_epoch,
        ));
        let (confirmed, in_chain) = {
            let chain = rpc_state.chain.lock().await;
            match chain.get_transaction_owned(&intent.txid) {
                Some((_, _, height)) => (payment_is_final(chain.best_height(), height), true),
                None => (false, false),
            }
        };
        let in_mempool = if in_chain {
            true
        } else {
            rpc_state
                .mempool
                .lock()
                .await
                .get_transaction(&intent.txid)
                .is_some()
        };
        let visible = in_chain || in_mempool;
        if let Some(id) = intent
            .account_key
            .strip_prefix("ledger\u{0}")
            .and_then(|value| value.parse::<u64>().ok())
        {
            if let Some(debt) = ledger.debt_mut(id) {
                if confirmed {
                    debt.confirm_payment(intent.amount_satoshis);
                    confirmed_ledger_intents.push(intent.account_key.clone());
                } else {
                    debt.pending_txid = Some(intent.txid);
                    debt.pending_satoshis = intent.amount_satoshis;
                    debt.payment_in_flight = false;
                }
            }
        } else if let Some(record) = journal_accounts.iter_mut().find(|record| {
            record.info_hash == intent.info_hash
                && record.peer_address == intent.peer_address
                && record.receipt_epoch == intent.receipt_epoch
        }) {
            record
                .account
                .record_payment_broadcast(intent.txid, intent.amount_satoshis);
            if confirmed {
                record.account.payment_confirmed();
            }
            journal_upsert(
                &journal,
                record.info_hash,
                &record.peer_address,
                record.receipt_epoch,
                &record.account,
            )
            .await;
        }
        if !visible {
            if let Ok(tx) = intent.transaction() {
                if let Err(error) = vtorrent_wallet_service::broadcast_incentive_payment(
                    rpc_state.chain.as_ref(),
                    rpc_state.mempool.as_ref(),
                    rpc_state.tx_submit.as_ref(),
                    &tx,
                    &hex::encode(intent.txid),
                )
                .await
                {
                    tracing::warn!(
                        txid = %hex::encode(intent.txid),
                        "Could not rebroadcast an incentive payment intent: {}",
                        error
                    );
                }
            }
        }
        if confirmed && !intent.account_key.starts_with("ledger\u{0}") {
            if let Err(error) = intent_store.remove(&intent.account_key) {
                tracing::warn!("Could not remove a confirmed payment intent: {error:#}");
            }
        }
    }
    // A reservation with no intent was made before the worker persisted the
    // signed transaction, so it was never broadcast. Release it.
    for record in &mut journal_accounts {
        if record.account.payment_in_flight
            && record.account.pending_payment.is_none()
            && !intent_identities.contains(&(
                record.info_hash,
                record.peer_address.clone(),
                record.receipt_epoch,
            ))
        {
            record.account.payment_in_flight = false;
            record.account.state_version = record.account.state_version.saturating_add(1);
            journal_upsert(
                &journal,
                record.info_hash,
                &record.peer_address,
                record.receipt_epoch,
                &record.account,
            )
            .await;
        }
    }
    for debt in &mut ledger.debts {
        if debt.payment_in_flight && debt.pending_txid.is_none() {
            let has_intent = startup_intents
                .iter()
                .any(|intent| intent.account_key == format!("ledger\u{0}{}", debt.id));
            if !has_intent {
                debt.payment_in_flight = false;
            }
        }
    }
    // The journal is authoritative for its exact epoch-scoped keys.
    // Receipt-backed bytes become payable debt here; a different epoch is
    // a separate account and both remain.
    let journal_keys: std::collections::HashSet<String> = journal_accounts
        .iter()
        .map(|record| {
            format!(
                "{}:{}:{}",
                hex::encode(record.info_hash),
                record.peer_address,
                record.receipt_epoch
            )
        })
        .collect();
    ledger.merge_journal(journal_accounts, now);
    // A zero debt with no journal record is fully settled and safe to
    // prune. A zero debt that still has a journal record is kept as the
    // no-repay guard until that tombstone is durable.
    ledger
        .debts
        .retain(|debt| debt.blocks_removal() || journal_keys.contains(&debt.key));
    ledger.emitted_total = ledger.emitted_total.max(journal_budget);
    if ledger.emitted_total > journal_budget {
        journal_set_budget(&journal, ledger.emitted_total).await;
    }
    if let Err(error) = ledger.save(&incentive_ledger_path) {
        tracing::warn!("Could not save the recovered incentive ledger: {error:#}");
    } else {
        for key in confirmed_ledger_intents {
            if let Err(error) = intent_store.remove(&key) {
                tracing::warn!("Could not remove a confirmed payment intent: {error:#}");
            }
        }
    }

    let (payment_sender, mut payment_receiver) = PaymentSender::channel();
    let payment_wif = Arc::clone(&rpc_state.wallet_wif);
    let payment_change = Arc::clone(&rpc_state.wallet_change_address);
    let payment_chain = Arc::clone(&rpc_state.chain);
    let payment_mempool = Arc::clone(&rpc_state.mempool);
    let payment_check_chain = Arc::clone(&rpc_state.chain);
    let payment_check_mempool = Arc::clone(&rpc_state.mempool);
    let payment_staking_address = Arc::clone(&rpc_state.staking_address);
    let payment_tx_submit = rpc_state.tx_submit.clone();
    let intent_store_for_worker = intent_store.clone();
    let (payment_result_tx, mut payment_result_rx) = mpsc::unbounded_channel::<PaymentResult>();
    let mut tasks = tokio::task::JoinSet::new();
    tasks.spawn(async move {
        while let Some(payment) = payment_receiver.recv().await {
            let peer_address = payment.peer_address.clone();
            let staking_address = payment_staking_address.read().await.clone();
            let prepared = vtorrent_wallet_service::prepare_incentive_payment(
                &payment_wif,
                &payment_change,
                &payment_chain,
                &payment_mempool,
                &vtorrent_wallet_service::IncentivePayment {
                    peer_address: peer_address.clone(),
                    amount_satoshis: payment.amount_satoshis,
                },
                staking_address.as_deref(),
            )
            .await;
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
            let Some(txid) = hex::decode(&prepared.txid)
                .ok()
                .and_then(|bytes| <[u8; 32]>::try_from(bytes).ok())
            else {
                let _ = payment_result_tx.send(PaymentResult {
                    account_key: payment.account_key,
                    amount_satoshis: payment.amount_satoshis,
                    success: false,
                    txid: None,
                    error: Some("payment transaction id was invalid".into()),
                });
                continue;
            };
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
            if let Err(error) = intent_store_for_worker.put(intent) {
                tracing::warn!("Could not persist incentive payment intent: {error:#}");
                let _ = payment_result_tx.send(PaymentResult {
                    account_key: payment.account_key,
                    amount_satoshis: payment.amount_satoshis,
                    success: false,
                    txid: None,
                    error: Some(format!("could not persist the payment intent: {error}")),
                });
                continue;
            }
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
                    let _ = intent_store_for_worker.remove(&payment.account_key);
                    let _ = payment_result_tx.send(PaymentResult {
                        account_key: payment.account_key,
                        amount_satoshis: payment.amount_satoshis,
                        success: false,
                        txid: None,
                        error: Some(error.to_string()),
                    });
                }
            }
        }
    });

    let mut emitted_total = ledger.emitted_total;
    let ledger_path = incentive_ledger_path;
    let intent_store_for_settlement = intent_store;
    let (stop, mut ledger_shutdown_rx) = oneshot::channel();
    // Periodic torrent incentive settlement — runs every 5 minutes; the loop
    // itself polls every 5 seconds so payment results and txids are drained
    // promptly. `needs_settlement` enforces the settlement cadence.
    let torrent_sessions_for_settlement = Arc::clone(&rpc_state.torrent_sessions);
    let incentive_retry_requests = Arc::clone(&rpc_state.incentive_retry_requests);
    tasks.spawn(async move {
        let mut interval = tokio::time::interval(tokio::time::Duration::from_secs(5));
        let mut last_saved_budget = emitted_total;
        loop {
            tokio::select! {
                biased;
                _ = &mut ledger_shutdown_rx => break,
                _ = interval.tick() => {}
            }
            let mut results = Vec::new();
            while let Ok(result) = payment_result_rx.try_recv() {
                results.push(result);
            }

            // Ledger results are keyed by a stable debt id, not a session.
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs();
            let (results_changed, completed_ledger_intents) =
                apply_ledger_payment_results(&mut ledger, &results, now, &mut emitted_total);
            let mut journal_updates = Vec::new();
            let mut completed_session_intents = Vec::new();
            {
                let mut guard = torrent_sessions_for_settlement.write().await;
                let (updates, completed) =
                    apply_session_payment_results(&mut guard, &results, now, &mut emitted_total);
                journal_updates.extend(updates);
                completed_session_intents.extend(completed);
            }
            let (retry_ledger_changed, retry_journal_durable) = drain_retry_requests(
                &incentive_retry_requests,
                &torrent_sessions_for_settlement,
                &journal,
                &mut ledger,
            )
            .await;
            let mut ledger_changed = results_changed || retry_ledger_changed;

            // Keep a ledger payment pending until six confirmations; a
            // transaction missing from the local view may still be mined,
            // so it is never re-paid.
            let mut settled_debts = Vec::new();
            for debt in &ledger.debts {
                let Some(txid) = debt.pending_txid else {
                    continue;
                };
                let (confirmed, in_chain) = {
                    let chain = payment_check_chain.lock().await;
                    match chain.get_transaction_owned(&txid) {
                        Some((_, _, height)) => {
                            (payment_is_final(chain.best_height(), height), true)
                        }
                        None => (false, false),
                    }
                };
                let in_mempool = if in_chain {
                    true
                } else {
                    payment_check_mempool
                        .lock()
                        .await
                        .get_transaction(&txid)
                        .is_some()
                };
                if confirmed {
                    settled_debts.push((debt.id, debt.key.clone(), debt.pending_satoshis));
                } else if !in_chain && !in_mempool {
                    tracing::warn!(
                        peer = %debt.peer_address,
                        txid = %hex::encode(txid),
                        "Ledger incentive payment is not in the chain or mempool; keeping it pending"
                    );
                }
            }
            if !settled_debts.is_empty() {
                for debt in &mut ledger.debts {
                    if let Some((_, _, paid)) =
                        settled_debts.iter().find(|(id, _, _)| *id == debt.id)
                    {
                        debt.confirm_payment(*paid);
                    }
                }
                // Keep zero debts until the journal cleanup succeeds. If
                // the journal tombstone is lost, the ledger debt still
                // stops a restart from re-adding and re-paying it.
                for (_, key, _) in &settled_debts {
                    let mut parts = key.splitn(3, ':');
                    let (Some(info_hex), Some(peer_address), Some(epoch)) =
                        (parts.next(), parts.next(), parts.next())
                    else {
                        continue;
                    };
                    let Ok(epoch) = epoch.parse::<u64>() else {
                        continue;
                    };
                    let Ok(info_hash) = hex::decode(info_hex)
                        .ok()
                        .and_then(|bytes| <[u8; 20]>::try_from(bytes).ok())
                        .ok_or(())
                    else {
                        continue;
                    };
                    let live = torrent_sessions_for_settlement
                        .read()
                        .await
                        .find_account(&info_hash, peer_address);
                    if let Some(account) = live {
                        // Never write a live account under an old epoch.
                        // Persist it under its own epoch, then remove the
                        // old record only after that write succeeds.
                        let live_epoch = account.receipt_epoch;
                        if journal_upsert(&journal, info_hash, peer_address, live_epoch, &account)
                            .await
                            && live_epoch != epoch
                        {
                            journal_remove(&journal, info_hash, peer_address, epoch).await;
                        }
                    } else {
                        journal_remove(&journal, info_hash, peer_address, epoch).await;
                    }
                }
                ledger_changed = true;
            }

            // Pay surviving ledger debts from the previous process.
            let (due_ledger_payments, due_ledger_changed) = select_due_ledger_payments(
                &mut ledger,
                now,
                incentive_payment_cap_sats,
                incentive_budget_sats,
                &mut emitted_total,
            );
            ledger_changed |= due_ledger_changed;
            let mut ledger_durable = true;
            if ledger_changed {
                ledger.emitted_total = emitted_total;
                if let Err(error) = ledger.save(&ledger_path) {
                    tracing::warn!("Could not save the incentive ledger: {error:#}");
                    ledger_durable = false;
                }
                journal_set_budget(&journal, emitted_total).await;
            }
            if ledger_durable {
                for key in completed_ledger_intents {
                    if let Err(error) = intent_store_for_settlement.remove(&key) {
                        tracing::warn!(
                            "Could not remove a completed ledger payment intent: {error:#}"
                        );
                    }
                }
                for payment in due_ledger_payments {
                    payment_sender.emit(payment);
                }
            } else {
                for payment in &due_ledger_payments {
                    if let Some(id) = payment
                        .account_key
                        .strip_prefix("ledger\u{0}")
                        .and_then(|value| value.parse::<u64>().ok())
                    {
                        if let Some(debt) = ledger.debt_mut(id) {
                            debt.payment_in_flight = false;
                        }
                    }
                    emitted_total = emitted_total.saturating_sub(payment.amount_satoshis);
                }
                ledger.emitted_total = emitted_total;
                if let Err(error) = ledger.save(&ledger_path) {
                    tracing::warn!("Could not save the rolled-back incentive ledger: {error:#}");
                }
                tracing::warn!(
                    "Rolled back {} recovered incentive reservations after a ledger write failure",
                    due_ledger_payments.len()
                );
            }

            let mut due_payments = Vec::new();
            let mut pending = Vec::new();
            {
                let mut guard = torrent_sessions_for_settlement.write().await;
                for session in guard.sessions_mut() {
                    let session_id = session.id.clone();
                    for (peer_key, account) in session.incentive_accounts.iter() {
                        if let Some(payment) = account.pending_payment {
                            pending.push((session_id.clone(), peer_key.clone(), payment.txid));
                        }
                    }
                }
            }
            // Check pending payments without holding the torrent-session
            // lock, so a slow chain or mempool read cannot block the
            // torrent engine.
            let mut resolved = Vec::new();
            for (session_id, peer_key, txid) in pending {
                let (confirmed, in_chain) = {
                    let chain = payment_check_chain.lock().await;
                    match chain.get_transaction_owned(&txid) {
                        Some((_, _, height)) => {
                            (payment_is_final(chain.best_height(), height), true)
                        }
                        None => (false, false),
                    }
                };
                let in_mempool = if in_chain {
                    true
                } else {
                    payment_check_mempool
                        .lock()
                        .await
                        .get_transaction(&txid)
                        .is_some()
                };
                if confirmed || (!in_chain && !in_mempool) {
                    resolved.push((session_id, peer_key, confirmed, txid));
                }
            }
            let mut guard = torrent_sessions_for_settlement.write().await;
            for (session_id, peer_key, confirmed, txid) in resolved {
                let Ok(session) = guard.get_session_mut(&session_id) else {
                    continue;
                };
                let info_hash = session.metainfo.info_hash;
                let Some(account) = session.incentive_accounts.get_mut(&peer_key) else {
                    continue;
                };
                if confirmed {
                    account.payment_confirmed();
                } else {
                    tracing::warn!(
                        peer = %account.peer_address,
                        txid = %hex::encode(txid),
                        "Incentive payment is not in the chain or mempool; keeping it pending to avoid a double payment"
                    );
                    account.payment_missing();
                }
                journal_updates.push((info_hash, peer_key.clone(), account.clone()));
            }
            let mut settled = 0;
            for session in guard.sessions_mut() {
                let session_id = session.id.clone();
                let info_hash = session.metainfo.info_hash;
                for (peer_key, account) in session.incentive_accounts.iter_mut() {
                    if account.needs_settlement(now) {
                        // Never destroy accounting without a verified
                        // receipt: an unpayable account keeps accumulating
                        // until the peer starts sending receipts.
                        if account.peer_address.is_empty() {
                            continue;
                        }
                        if let Some(agreement) = account.agreed_owed() {
                            account.settle_agreed(now, agreement.satoshis, agreement.bytes);
                            journal_updates.push((info_hash, peer_key.clone(), account.clone()));
                            settled += 1;
                        } else if account.peer_receipt.is_some() {
                            tracing::warn!(
                                peer = %account.peer_address,
                                "Disputed incentive receipt; clearing it so a later cumulative receipt can settle"
                            );
                            account.clear_disputed_receipt();
                            journal_updates.push((info_hash, peer_key.clone(), account.clone()));
                        } else {
                            tracing::debug!(
                                peer = %account.peer_address,
                                "Withholding incentive settlement: no matching signed receipt"
                            );
                        }
                    }
                    if now >= account.next_attempt
                        && account.unpaid_satoshis > 0
                        && !account.payment_in_flight
                        && account.pending_payment.is_none()
                        && !account.peer_address.is_empty()
                    {
                        let amount = capped_payment_amount(
                            account.unpaid_satoshis,
                            incentive_payment_cap_sats,
                            incentive_budget_sats.saturating_sub(emitted_total),
                        );
                        if amount < MIN_PAYMENT_SATS {
                            continue;
                        }
                        account.payment_in_flight = true;
                        account.state_version = account.state_version.saturating_add(1);
                        emitted_total = emitted_total.saturating_add(amount);
                        journal_updates.push((info_hash, peer_key.clone(), account.clone()));
                        due_payments.push(PaymentDue {
                            peer_address: account.peer_address.clone(),
                            amount_satoshis: amount,
                            account_key: format!("{}\u{0}{}", session_id, peer_key),
                            info_hash,
                            receipt_epoch: account.receipt_epoch,
                        });
                    }
                }
            }
            drop(guard);
            let mut durable = retry_journal_durable;
            for (info_hash, peer_address, account) in journal_updates {
                durable &= journal_upsert(
                    &journal,
                    info_hash,
                    &peer_address,
                    account.receipt_epoch,
                    &account,
                )
                .await;
            }
            // Reserve the budget before any payment leaves the process, so
            // a crash cannot reset the cap below what was already spent.
            if emitted_total != last_saved_budget {
                if journal_set_budget(&journal, emitted_total).await {
                    last_saved_budget = emitted_total;
                } else {
                    durable = false;
                }
            }
            if durable {
                for key in completed_session_intents {
                    if let Err(error) = intent_store_for_settlement.remove(&key) {
                        tracing::warn!("Could not remove a completed payment intent: {error:#}");
                    }
                }
                for payment in due_payments {
                    payment_sender.emit(payment);
                }
            } else {
                let mut resets = Vec::new();
                {
                    let mut guard = torrent_sessions_for_settlement.write().await;
                    for payment in &due_payments {
                        let Some((session_id, peer_key)) = payment.account_key.split_once('\u{0}')
                        else {
                            continue;
                        };
                        let Ok(session) = guard.get_session_mut(session_id) else {
                            continue;
                        };
                        let info_hash = session.metainfo.info_hash;
                        let Some(account) = session.incentive_accounts.get_mut(peer_key) else {
                            continue;
                        };
                        account.payment_in_flight = false;
                        account.state_version = account.state_version.saturating_add(1);
                        resets.push((info_hash, peer_key.to_string(), account.clone()));
                    }
                }
                for payment in &due_payments {
                    emitted_total = emitted_total.saturating_sub(payment.amount_satoshis);
                }
                for (info_hash, peer_key, account) in resets {
                    journal_upsert(
                        &journal,
                        info_hash,
                        &peer_key,
                        account.receipt_epoch,
                        &account,
                    )
                    .await;
                }
                tracing::warn!(
                    "Rolled back {} incentive reservations after a journal write failure",
                    due_payments.len()
                );
            }
            if settled > 0 {
                tracing::info!("Torrent incentive: settled {} peer accounts", settled);
            }
        }

        // Finish reserved payments without starting a new settlement round.
        drop(payment_sender);
        let mut results = Vec::new();
        while let Some(result) = payment_result_rx.recv().await {
            results.push(result);
        }
        let now = vtorrent_core::time::now_secs();
        let (_, ledger_intents) = apply_ledger_payment_results(&mut ledger, &results, now, &mut emitted_total);
        let (updates, session_intents) = {
            let mut sessions = torrent_sessions_for_settlement.write().await;
            apply_session_payment_results(&mut sessions, &results, now, &mut emitted_total)
        };
        let mut durable = true;
        for (hash, peer, account) in updates {
            durable &= journal_upsert(&journal, hash, &peer, account.receipt_epoch, &account).await;
        }
        durable &= journal_set_budget(&journal, emitted_total).await;
        if !matches!(tokio::task::spawn_blocking(move || journal.flush()).await, Ok(Ok(()))) {
            tracing::error!("Could not flush the incentive journal at shutdown");
            durable = false;
        }
        ledger.emitted_total = emitted_total;
        if let Err(error) = ledger.save(&ledger_path) {
            tracing::error!("Could not save the incentive ledger at shutdown: {error:#}");
        } else if durable {
            for key in ledger_intents.into_iter().chain(session_intents) {
                if let Err(error) = intent_store_for_settlement.remove(&key) {
                    tracing::warn!("Could not remove a completed payment intent: {error:#}");
                }
            }
        }
    });
    Ok(IncentiveShutdown { stop, tasks })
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
            debt.next_attempt_at = 0;
        } else {
            *emitted_total = (*emitted_total).saturating_sub(result.amount_satoshis);
            debt.last_error = Some(sanitize_payment_error(result.error.as_deref()));
            debt.next_attempt_at = now.saturating_add(300);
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
        let Ok(session) = sessions.get_session_mut(session_id) else {
            continue;
        };
        let info_hash = session.metainfo.info_hash;
        let Some(account) = session.incentive_accounts.get_mut(peer_key) else {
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
    journal: &Arc<dyn IncentiveJournal>,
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
        for (hash, peer_key, account) in updates {
            journal_durable &=
                journal_upsert(journal, hash, &peer_key, account.receipt_epoch, &account).await;
        }
        let prefix = format!("{}:", hex::encode(info_hash));
        for debt in &mut ledger.debts {
            if !debt.key.starts_with(&prefix) {
                continue;
            }
            debt.last_error = None;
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
    journal: &Arc<dyn IncentiveJournal>,
    info_hash: [u8; 20],
    peer_address: &str,
    receipt_epoch: u64,
    account: &PeerBandwidthAccount,
) -> bool {
    let journal = journal.clone();
    let peer_address = peer_address.to_string();
    let account = account.clone();
    match tokio::task::spawn_blocking(move || {
        journal.upsert(info_hash, &peer_address, receipt_epoch, &account)
    })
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

async fn journal_remove(
    journal: &Arc<dyn IncentiveJournal>,
    info_hash: [u8; 20],
    peer_address: &str,
    receipt_epoch: u64,
) {
    let journal = journal.clone();
    let peer_address = peer_address.to_string();
    match tokio::task::spawn_blocking(move || {
        journal.remove(info_hash, &peer_address, receipt_epoch)
    })
    .await
    {
        Ok(Ok(())) => {}
        Ok(Err(error)) => tracing::warn!("Incentive journal delete failed: {}", error),
        Err(error) => tracing::warn!("Incentive journal task failed: {}", error),
    }
}

async fn journal_set_budget(journal: &Arc<dyn IncentiveJournal>, emitted_total: u64) -> bool {
    let journal = journal.clone();
    match tokio::task::spawn_blocking(move || journal.set_emitted_total(emitted_total)).await {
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

/// Flush the journal and save the ledger, bounded so a wedged worker cannot
/// hang node shutdown.
pub async fn shutdown(worker: IncentiveShutdown) {
    let IncentiveShutdown { stop, mut tasks } = worker;
    let _ = stop.send(());
    let drain = async {
        while let Some(result) = tasks.join_next().await {
            if let Err(error) = result {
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
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::incentive::ledger::IncentiveDebt;
    use vtorrent_torrent::incentive::MIN_PAYMENT_SATS;
    use vtorrent_torrent::metainfo::{Metainfo, TorrentFile};
    use vtorrent_torrent::session::TorrentSession;

    fn test_metainfo(info_hash: [u8; 20]) -> Metainfo {
        Metainfo {
            info_hash,
            name: "desktop-incentive.iso".into(),
            total_size: 1024 * 1024,
            piece_length: 262144,
            piece_count: 4,
            pieces: Vec::new(),
            announce: None,
            announce_list: Vec::new(),
            files: vec![TorrentFile {
                path: vec!["desktop-incentive.iso".into()],
                length: 1024 * 1024,
                md5sum: None,
            }],
            created_at: None,
            comment: None,
            single_file: false,
            is_private: false,
        }
    }

    async fn start_for_test(state: &RpcAppState, dir: &Path) -> Result<IncentiveShutdown> {
        start(
            state,
            dir,
            DEFAULT_INCENTIVE_BUDGET_SATS,
            DEFAULT_INCENTIVE_PAYMENT_CAP_SATS,
        )
        .await
    }

    #[tokio::test]
    async fn a_legacy_live_snapshot_fails_closed() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(directory.path().join("incentive-live.json"), b"{}").unwrap();
        let state = RpcAppState::new();

        let error = start_for_test(&state, directory.path())
            .await
            .expect_err("the legacy snapshot must stop startup");

        assert!(
            error.to_string().contains("legacy incentive-live.json"),
            "got: {error}"
        );
    }

    #[tokio::test]
    async fn startup_installs_the_journal_and_blocks_removal_for_debt() {
        let directory = tempfile::tempdir().unwrap();
        let info_hash = [0x5Au8; 20];
        {
            let journal =
                JsonlJournal::open(&directory.path().join("incentive-journal.jsonl")).unwrap();
            let mut account = PeerBandwidthAccount::new("VPeer".into());
            account.unpaid_satoshis = MIN_PAYMENT_SATS;
            journal.upsert(info_hash, "VPeer", 7, &account).unwrap();
        }
        let state = RpcAppState::new();

        let worker = start_for_test(&state, directory.path()).await.unwrap();

        assert!(state.torrent_sessions.read().await.journal().is_some());
        let ledger =
            IncentiveLedger::load(&directory.path().join("incentive-ledger.json")).unwrap();
        assert!(ledger.has_outstanding_for_info_hash(&info_hash));

        let session = TorrentSession::new(
            test_metainfo(info_hash),
            "VPskT3V4CSyoRAYTCgyxZQ2FByJmCCLUUT".into(),
        );
        let guard = state
            .torrent_removal_guard
            .lock()
            .unwrap()
            .clone()
            .expect("the worker must install a removal guard");
        let result = tokio::task::spawn_blocking(move || guard(&session))
            .await
            .unwrap();
        assert!(result.is_err(), "a journal debt must block removal");

        shutdown(worker).await;
    }

    #[tokio::test]
    async fn an_in_flight_reservation_without_an_intent_is_released() {
        let directory = tempfile::tempdir().unwrap();
        let info_hash = [0x77u8; 20];
        let journal_path = directory.path().join("incentive-journal.jsonl");
        {
            let journal = JsonlJournal::open(&journal_path).unwrap();
            let mut account = PeerBandwidthAccount::new("VPeer".into());
            account.payment_in_flight = true;
            account.state_version = 4;
            journal.upsert(info_hash, "VPeer", 9, &account).unwrap();
        }
        let state = RpcAppState::new();

        let worker = start_for_test(&state, directory.path()).await.unwrap();

        let journal = JsonlJournal::open(&journal_path).unwrap();
        let record = journal
            .accounts()
            .into_iter()
            .find(|record| record.info_hash == info_hash)
            .expect("the released record must remain durable");
        assert!(!record.account.payment_in_flight);
        assert!(record.account.state_version > 4);

        shutdown(worker).await;
    }

    #[tokio::test]
    async fn shutdown_flushes_state() {
        let directory = tempfile::tempdir().unwrap();
        let state = RpcAppState::new();
        let chain = Arc::downgrade(&state.chain);
        let mut session = TorrentSession::new(test_metainfo([0x27; 20]), "VWallet".into());
        let mut account = PeerBandwidthAccount::new("VPeer".into());
        account.unpaid_satoshis = MIN_PAYMENT_SATS;
        session.incentive_accounts.insert("VPeer".into(), account);
        let id = state
            .torrent_sessions
            .write()
            .await
            .add_session(session)
            .unwrap();
        let staking = state.staking_address.clone().write_owned().await;

        let worker = start_for_test(&state, directory.path()).await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            loop {
                let sessions = state.torrent_sessions.read().await;
                if sessions.get_session(&id).unwrap().incentive_accounts["VPeer"].payment_in_flight
                {
                    break;
                }
                drop(sessions);
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("payment was never reserved");
        drop(state);
        let mut stopping = tokio::spawn(shutdown(worker));
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(100), &mut stopping)
                .await
                .is_err(),
            "shutdown returned while a payment was still blocked"
        );
        drop(staking);
        stopping.await.unwrap();
        assert!(
            chain.upgrade().is_none(),
            "payment worker still owns the chain"
        );
        let ledger =
            IncentiveLedger::load(&directory.path().join("incentive-ledger.json")).unwrap();
        assert_eq!(
            ledger.emitted_total, 0,
            "the failed payment must release its reservation"
        );
        let saved = journal_account_from_disk(
            &directory.path().join("incentive-journal.jsonl"),
            [0x27; 20],
            "VPeer",
        )
        .unwrap();
        assert_eq!(saved["payment_in_flight"], false);
        assert_eq!(saved["unpaid_satoshis"], MIN_PAYMENT_SATS);
    }

    fn journal_account_from_disk(
        path: &Path,
        info_hash: [u8; 20],
        peer: &str,
    ) -> Option<serde_json::Value> {
        let bytes = std::fs::read(path).ok()?;
        let info = hex::encode(info_hash);
        let mut latest = None;
        for line in bytes.split(|byte| *byte == b'\n') {
            if line.is_empty() {
                continue;
            }
            let Ok(record) = serde_json::from_slice::<serde_json::Value>(line) else {
                continue;
            };
            if record.get("info_hash").and_then(|value| value.as_str()) == Some(info.as_str())
                && record.get("peer_address").and_then(|value| value.as_str()) == Some(peer)
                && record.get("deleted").and_then(|value| value.as_bool()) != Some(true)
            {
                if let Some(account) = record.get("account") {
                    latest = Some(account.clone());
                }
            }
        }
        latest
    }

    #[tokio::test]
    async fn desktop_worker_records_payment_failure_reason_and_clears_on_broadcast() {
        let directory = tempfile::tempdir().unwrap();
        let journal_path = directory.path().join("incentive-journal.jsonl");
        let concrete = Arc::new(JsonlJournal::open(&journal_path).unwrap());
        let journal: Arc<dyn IncentiveJournal> = concrete.clone();
        let info_hash = [0x41u8; 20];
        let mut sessions = vtorrent_torrent::session::SessionManager::new();
        let mut session = TorrentSession::new(test_metainfo(info_hash), "VWallet".into());
        let mut account = PeerBandwidthAccount::new("VPeer".into());
        account.unpaid_satoshis = MIN_PAYMENT_SATS;
        account.payment_in_flight = true;
        account.state_version = 3;
        session.incentive_accounts.insert("VPeer".into(), account);
        let session_id = sessions.add_session(session).unwrap();
        let key = format!("{session_id}\u{0}VPeer");
        let now = 1_700_000_000;
        let mut emitted_total = MIN_PAYMENT_SATS;

        let failed = PaymentResult {
            account_key: key.clone(),
            amount_satoshis: MIN_PAYMENT_SATS,
            success: false,
            txid: None,
            error: Some("insufficient funds".into()),
        };
        let (updates, completed) =
            apply_session_payment_results(&mut sessions, &[failed], now, &mut emitted_total);
        assert_eq!(emitted_total, 0);
        assert_eq!(completed, vec![key.clone()]);
        assert_eq!(updates.len(), 1);
        let updated = &sessions
            .get_session(&session_id)
            .unwrap()
            .incentive_accounts["VPeer"];
        assert_eq!(updated.failures, 1);
        assert_eq!(
            updated.last_payment_error.as_deref(),
            Some("insufficient funds")
        );
        assert_eq!(updated.last_payment_failed_at, now);
        assert_eq!(updated.next_attempt, now + 5);
        assert!(!updated.payment_in_flight);
        assert_eq!(updated.state_version, 4);
        for (hash, peer, account) in &updates {
            assert!(journal_upsert(&journal, *hash, peer, account.receipt_epoch, account).await);
        }
        let persisted = journal_account_from_disk(&journal_path, info_hash, "VPeer").unwrap();
        assert_eq!(persisted["failures"], 1);
        assert_eq!(persisted["last_payment_error"], "insufficient funds");
        assert_eq!(persisted["last_payment_failed_at"], now);
        assert_eq!(persisted["next_attempt"], now + 5);
        assert_eq!(persisted["state_version"], 4);

        let txid = [7u8; 32];
        let success = PaymentResult {
            account_key: key,
            amount_satoshis: MIN_PAYMENT_SATS,
            success: true,
            txid: Some(txid),
            error: None,
        };
        let (updates, _) =
            apply_session_payment_results(&mut sessions, &[success], now + 1, &mut emitted_total);
        let cleared = &sessions
            .get_session(&session_id)
            .unwrap()
            .incentive_accounts["VPeer"];
        assert_eq!(cleared.failures, 0);
        assert_eq!(cleared.last_payment_error, None);
        assert_eq!(cleared.last_payment_failed_at, 0);
        assert_eq!(cleared.next_attempt, 0);
        assert_eq!(
            cleared.pending_payment,
            Some(vtorrent_torrent::incentive::PendingPayment {
                txid,
                satoshis: MIN_PAYMENT_SATS,
            })
        );
        assert_eq!(cleared.state_version, 5);
        for (hash, peer, account) in &updates {
            assert!(journal_upsert(&journal, *hash, peer, account.receipt_epoch, account).await);
        }
        let persisted = journal_account_from_disk(&journal_path, info_hash, "VPeer").unwrap();
        assert!(persisted.get("last_payment_error").is_none());
        assert_eq!(persisted["last_payment_failed_at"], 0);
        assert_eq!(persisted["next_attempt"], 0);
        assert_eq!(persisted["failures"], 0);
        assert_eq!(
            persisted["pending_payment"]["txid"]
                .as_array()
                .unwrap()
                .len(),
            32
        );
    }

    #[tokio::test]
    async fn desktop_retry_request_resets_only_matching_session_and_ledger_debt() {
        let directory = tempfile::tempdir().unwrap();
        let journal_path = directory.path().join("incentive-journal.jsonl");
        let ledger_path = directory.path().join("incentive-ledger.json");
        let info_a = [0xAAu8; 20];
        let info_b = [0xBBu8; 20];
        let epoch = 11u64;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let pending_txid = [0x22u8; 32];

        let mut account_a1 = PeerBandwidthAccount::new("VPeerA1".into());
        account_a1.receipt_epoch = epoch;
        account_a1.unpaid_satoshis = 2 * MIN_PAYMENT_SATS;
        account_a1.failures = 1;
        account_a1.next_attempt = now + 5;
        account_a1.last_payment_error = Some("insufficient funds".into());
        account_a1.last_payment_failed_at = now;
        account_a1.state_version = 10;

        let mut account_a2 = PeerBandwidthAccount::new("VPeerA2".into());
        account_a2.receipt_epoch = epoch;
        account_a2.unpaid_satoshis = MIN_PAYMENT_SATS;
        account_a2.payment_in_flight = true;
        account_a2.failures = 2;
        account_a2.next_attempt = now + 30;
        account_a2.last_payment_error = Some("wallet locked".into());
        account_a2.last_payment_failed_at = now;
        account_a2.state_version = 20;

        let mut account_b = PeerBandwidthAccount::new("VPeerB".into());
        account_b.receipt_epoch = epoch;
        account_b.unpaid_satoshis = MIN_PAYMENT_SATS;
        account_b.failures = 3;
        account_b.next_attempt = now + 120;
        account_b.last_payment_error = Some("peer failure".into());
        account_b.last_payment_failed_at = now;
        account_b.state_version = 30;

        {
            let journal = JsonlJournal::open(&journal_path).unwrap();
            journal
                .upsert(info_a, "VPeerA1", epoch, &account_a1)
                .unwrap();
            journal.upsert(info_b, "VPeerB", epoch, &account_b).unwrap();
        }

        let ledger = IncentiveLedger {
            next_id: 3,
            emitted_total: 0,
            debts: vec![
                IncentiveDebt {
                    id: 0,
                    key: format!("{}:VPeerA1:{epoch}", hex::encode(info_a)),
                    peer_address: "VPeerA1".into(),
                    unpaid_satoshis: MIN_PAYMENT_SATS,
                    pending_txid: None,
                    pending_satoshis: 0,
                    payment_in_flight: false,
                    last_error: Some("old failure".into()),
                    last_attempt_at: now - 10,
                    next_attempt_at: now + 300,
                },
                IncentiveDebt {
                    id: 1,
                    key: format!("{}:VPeerA2:{epoch}", hex::encode(info_a)),
                    peer_address: "VPeerA2".into(),
                    unpaid_satoshis: MIN_PAYMENT_SATS,
                    pending_txid: Some(pending_txid),
                    pending_satoshis: MIN_PAYMENT_SATS / 2,
                    payment_in_flight: true,
                    last_error: Some("pending failure".into()),
                    last_attempt_at: now - 5,
                    next_attempt_at: now + 300,
                },
                IncentiveDebt {
                    id: 2,
                    key: format!("{}:VPeerB:{epoch}", hex::encode(info_b)),
                    peer_address: "VPeerB".into(),
                    unpaid_satoshis: MIN_PAYMENT_SATS,
                    pending_txid: Some([0x33u8; 32]),
                    pending_satoshis: MIN_PAYMENT_SATS,
                    payment_in_flight: false,
                    last_error: Some("b failure".into()),
                    last_attempt_at: now - 20,
                    next_attempt_at: now + 300,
                },
            ],
        };
        ledger.save(&ledger_path).unwrap();

        let state = RpcAppState::new();
        let mut session_a = TorrentSession::new(test_metainfo(info_a), "VWallet".into());
        session_a
            .incentive_accounts
            .insert("VPeerA1".into(), account_a1.clone());
        session_a
            .incentive_accounts
            .insert("VPeerA2".into(), account_a2.clone());
        let session_a_id = {
            let mut sessions = state.torrent_sessions.write().await;
            sessions.add_session(session_a).unwrap()
        };
        let mut session_b = TorrentSession::new(test_metainfo(info_b), "VWallet".into());
        session_b
            .incentive_accounts
            .insert("VPeerB".into(), account_b.clone());
        let session_b_id = {
            let mut sessions = state.torrent_sessions.write().await;
            sessions.add_session(session_b).unwrap()
        };
        state.incentive_retry_requests.lock().unwrap().push(info_a);
        state.incentive_retry_requests.lock().unwrap().push(info_a);

        let worker = start_for_test(&state, directory.path()).await.unwrap();
        let deadline = tokio::time::Instant::now() + tokio::time::Duration::from_secs(3);
        loop {
            let journal_a1 = journal_account_from_disk(&journal_path, info_a, "VPeerA1");
            if journal_a1.is_some_and(|account| {
                account["payment_in_flight"] == true
                    && account["failures"] == 0
                    && account["next_attempt"] == 0
            }) {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "worker did not drain retry and emit due payment in the first pass"
            );
            tokio::time::sleep(tokio::time::Duration::from_millis(10)).await;
        }
        assert!(state.incentive_retry_requests.lock().unwrap().is_empty());

        let sessions = state.torrent_sessions.read().await;
        let a1 = &sessions
            .get_session(&session_a_id)
            .unwrap()
            .incentive_accounts["VPeerA1"];
        assert_eq!(a1.failures, 0);
        assert_eq!(a1.next_attempt, 0);
        assert_eq!(a1.last_payment_error, None);
        assert_eq!(a1.last_payment_failed_at, 0);
        assert_eq!(a1.unpaid_satoshis, 2 * MIN_PAYMENT_SATS);
        assert!(a1.payment_in_flight);
        assert!(a1.state_version >= 12);
        let a2 = &sessions
            .get_session(&session_a_id)
            .unwrap()
            .incentive_accounts["VPeerA2"];
        assert_eq!(a2.failures, 0);
        assert_eq!(a2.next_attempt, 0);
        assert_eq!(a2.last_payment_error, None);
        assert_eq!(a2.last_payment_failed_at, 0);
        assert_eq!(a2.unpaid_satoshis, MIN_PAYMENT_SATS);
        assert_eq!(a2.state_version, 21);
        assert!(a2.payment_in_flight);
        assert!(a2.pending_payment.is_none());
        let b = &sessions
            .get_session(&session_b_id)
            .unwrap()
            .incentive_accounts["VPeerB"];
        assert_eq!(b.failures, 3);
        assert_eq!(b.next_attempt, now + 120);
        assert_eq!(b.last_payment_error.as_deref(), Some("peer failure"));
        assert_eq!(b.last_payment_failed_at, now);
        assert_eq!(b.state_version, 30);
        assert!(!b.payment_in_flight);
        drop(sessions);

        let journal = JsonlJournal::open(&journal_path).unwrap();
        let records = journal.accounts();
        let find = |info: [u8; 20], peer: &str| {
            records
                .iter()
                .find(|record| record.info_hash == info && record.peer_address == peer)
                .unwrap()
                .account
                .clone()
        };
        let journal_a1 = find(info_a, "VPeerA1");
        assert_eq!(journal_a1.failures, 0);
        assert_eq!(journal_a1.last_payment_error, None);
        assert_eq!(journal_a1.next_attempt, 0);
        assert!(journal_a1.payment_in_flight);
        assert!(journal_a1.state_version >= 12);
        let journal_a2 = find(info_a, "VPeerA2");
        assert_eq!(journal_a2.failures, 0);
        assert_eq!(journal_a2.last_payment_error, None);
        assert_eq!(journal_a2.next_attempt, 0);
        assert_eq!(journal_a2.state_version, 21);
        assert!(journal_a2.payment_in_flight);
        assert!(journal_a2.pending_payment.is_none());
        let journal_b = find(info_b, "VPeerB");
        assert_eq!(journal_b.failures, 3);
        assert_eq!(
            journal_b.last_payment_error.as_deref(),
            Some("peer failure")
        );
        assert_eq!(journal_b.next_attempt, now + 120);
        assert_eq!(journal_b.state_version, 30);

        let saved = IncentiveLedger::load(&ledger_path).unwrap();
        let debt = |id: u64| saved.debts.iter().find(|debt| debt.id == id).unwrap();
        let debt_a1 = debt(0);
        assert_eq!(debt_a1.last_error, None);
        assert_eq!(debt_a1.next_attempt_at, 0);
        assert_eq!(debt_a1.last_attempt_at, now - 10);
        assert_eq!(debt_a1.unpaid_satoshis, MIN_PAYMENT_SATS);
        assert!(debt_a1.payment_in_flight);
        assert!(debt_a1.pending_txid.is_none());
        let debt_a2 = debt(1);
        assert_eq!(debt_a2.last_error, None);
        assert_eq!(debt_a2.next_attempt_at, 0);
        assert_eq!(debt_a2.last_attempt_at, now - 5);
        assert_eq!(debt_a2.unpaid_satoshis, MIN_PAYMENT_SATS);
        assert_eq!(debt_a2.pending_txid, Some(pending_txid));
        assert_eq!(debt_a2.pending_satoshis, MIN_PAYMENT_SATS / 2);
        assert!(debt_a2.payment_in_flight);
        let debt_b = debt(2);
        assert_eq!(debt_b.last_error.as_deref(), Some("b failure"));
        assert_eq!(debt_b.next_attempt_at, now + 300);
        assert_eq!(debt_b.last_attempt_at, now - 20);
        assert_eq!(debt_b.unpaid_satoshis, MIN_PAYMENT_SATS);
        assert_eq!(debt_b.pending_txid, Some([0x33u8; 32]));
        assert!(!debt_b.payment_in_flight);

        {
            let mut sessions = state.torrent_sessions.write().await;
            let mut emitted_total = 0;
            let locked_failure = PaymentResult {
                account_key: format!("{session_a_id}\u{0}VPeerA1"),
                amount_satoshis: 2 * MIN_PAYMENT_SATS,
                success: false,
                txid: None,
                error: Some("wallet locked; insufficient funds".into()),
            };
            let (updates, _) = apply_session_payment_results(
                &mut sessions,
                &[locked_failure],
                now + 10,
                &mut emitted_total,
            );
            let a1 = &sessions
                .get_session(&session_a_id)
                .unwrap()
                .incentive_accounts["VPeerA1"];
            assert_eq!(a1.failures, 1);
            assert_eq!(
                a1.last_payment_error.as_deref(),
                Some("wallet locked; insufficient funds")
            );
            assert_eq!(a1.last_payment_failed_at, now + 10);
            assert_eq!(a1.next_attempt, now + 15);
            assert!(!a1.payment_in_flight);
            assert_eq!(updates.len(), 1);
        }
        shutdown(worker).await;
    }

    #[test]
    fn desktop_ledger_due_selection_honors_retry_backoff() {
        let now = 1_700_000_000;
        let next_attempt_at = now + 300;
        let mut ledger = IncentiveLedger {
            next_id: 8,
            emitted_total: 0,
            debts: vec![IncentiveDebt {
                id: 7,
                key: format!("{}:VPeer:1", hex::encode([3u8; 20])),
                peer_address: "VPeer".into(),
                unpaid_satoshis: MIN_PAYMENT_SATS,
                pending_txid: None,
                pending_satoshis: 0,
                payment_in_flight: false,
                last_error: Some("insufficient funds".into()),
                last_attempt_at: now,
                next_attempt_at,
            }],
        };
        let cap = MIN_PAYMENT_SATS;
        let budget = 10 * MIN_PAYMENT_SATS;
        let mut emitted_total = 0;

        let (due, changed) =
            select_due_ledger_payments(&mut ledger, now, cap, budget, &mut emitted_total);
        assert!(due.is_empty());
        assert!(!changed);
        assert_eq!(emitted_total, 0);
        assert_eq!(ledger.emitted_total, 0);
        let debt = ledger.debt_mut(7).unwrap();
        assert!(!debt.payment_in_flight);
        assert_eq!(debt.last_error.as_deref(), Some("insufficient funds"));
        assert_eq!(debt.next_attempt_at, next_attempt_at);

        let (due, changed) = select_due_ledger_payments(
            &mut ledger,
            next_attempt_at - 1,
            cap,
            budget,
            &mut emitted_total,
        );
        assert!(due.is_empty());
        assert!(!changed);
        assert!(!ledger.debt_mut(7).unwrap().payment_in_flight);
        assert_eq!(emitted_total, 0);

        let (due, changed) = select_due_ledger_payments(
            &mut ledger,
            next_attempt_at,
            cap,
            budget,
            &mut emitted_total,
        );
        assert!(changed);
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].account_key, "ledger\u{0}7");
        assert_eq!(due[0].amount_satoshis, MIN_PAYMENT_SATS);
        assert_eq!(emitted_total, MIN_PAYMENT_SATS);
        assert!(ledger.debt_mut(7).unwrap().payment_in_flight);
    }

    #[test]
    fn desktop_ledger_retry_reset_is_eligible_in_same_pass() {
        let now = 1_700_000_000;
        let mut ledger = IncentiveLedger {
            next_id: 8,
            emitted_total: 0,
            debts: vec![IncentiveDebt {
                id: 7,
                key: format!("{}:VPeer:1", hex::encode([3u8; 20])),
                peer_address: "VPeer".into(),
                unpaid_satoshis: MIN_PAYMENT_SATS,
                pending_txid: None,
                pending_satoshis: 0,
                payment_in_flight: false,
                last_error: Some("insufficient funds".into()),
                last_attempt_at: now,
                next_attempt_at: now + 300,
            }],
        };
        let cap = MIN_PAYMENT_SATS;
        let budget = 10 * MIN_PAYMENT_SATS;
        let mut emitted_total = 0;

        let (due, changed) =
            select_due_ledger_payments(&mut ledger, now, cap, budget, &mut emitted_total);
        assert!(due.is_empty());
        assert!(!changed);
        assert!(!ledger.debt_mut(7).unwrap().payment_in_flight);

        let debt = ledger.debt_mut(7).unwrap();
        debt.last_error = None;
        debt.next_attempt_at = 0;
        let (due, changed) =
            select_due_ledger_payments(&mut ledger, now, cap, budget, &mut emitted_total);
        assert!(changed);
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].account_key, "ledger\u{0}7");
        assert_eq!(emitted_total, MIN_PAYMENT_SATS);
        assert!(ledger.debt_mut(7).unwrap().payment_in_flight);
    }

    #[tokio::test]
    async fn desktop_ledger_failure_error_is_sanitized() {
        let mut ledger = IncentiveLedger {
            next_id: 8,
            emitted_total: 0,
            debts: vec![IncentiveDebt {
                id: 7,
                key: format!("{}:VPeer:1", hex::encode([3u8; 20])),
                peer_address: "VPeer".into(),
                unpaid_satoshis: MIN_PAYMENT_SATS,
                pending_txid: None,
                pending_satoshis: 0,
                payment_in_flight: true,
                last_error: None,
                last_attempt_at: 0,
                next_attempt_at: 0,
            }],
        };
        let now = 1_700_000_000;
        let key = "ledger\u{0}7";
        let mut emitted_total = MIN_PAYMENT_SATS;

        let failure = PaymentResult {
            account_key: key.into(),
            amount_satoshis: MIN_PAYMENT_SATS,
            success: false,
            txid: None,
            error: Some("  wallet\n\tlocked\u{0000}  ".into()),
        };
        let (changed, completed) =
            apply_ledger_payment_results(&mut ledger, &[failure], now, &mut emitted_total);
        assert!(changed);
        assert_eq!(completed, vec![key.to_string()]);
        assert_eq!(emitted_total, 0);
        let debt = ledger.debt_mut(7).unwrap();
        assert_eq!(debt.last_error.as_deref(), Some("wallet locked"));
        assert_eq!(debt.next_attempt_at, now + 300);
        assert_eq!(debt.last_attempt_at, now);
        assert!(!debt.payment_in_flight);

        debt.payment_in_flight = true;
        emitted_total = MIN_PAYMENT_SATS;
        let no_error = PaymentResult {
            account_key: key.into(),
            amount_satoshis: MIN_PAYMENT_SATS,
            success: false,
            txid: None,
            error: None,
        };
        apply_ledger_payment_results(&mut ledger, &[no_error], now, &mut emitted_total);
        assert_eq!(
            ledger.debt_mut(7).unwrap().last_error.as_deref(),
            Some("incentive payment failed")
        );

        ledger.debt_mut(7).unwrap().payment_in_flight = true;
        emitted_total = MIN_PAYMENT_SATS;
        let long = format!("error\u{0001}{}", "x".repeat(1_000));
        let long_failure = PaymentResult {
            account_key: key.into(),
            amount_satoshis: MIN_PAYMENT_SATS,
            success: false,
            txid: None,
            error: Some(long),
        };
        apply_ledger_payment_results(&mut ledger, &[long_failure], now, &mut emitted_total);
        let debt = ledger.debt_mut(7).unwrap();
        let stored = debt.last_error.as_deref().unwrap();
        assert!(stored.len() <= vtorrent_torrent::incentive::MAX_PAYMENT_ERROR_BYTES);
        assert!(stored.starts_with("error x"));
        assert!(!stored.chars().any(|ch| ch.is_control()));

        debt.payment_in_flight = true;
        let mut untouched_emitted = 123;
        let txid = [9u8; 32];
        let success = PaymentResult {
            account_key: key.into(),
            amount_satoshis: MIN_PAYMENT_SATS,
            success: true,
            txid: Some(txid),
            error: None,
        };
        apply_ledger_payment_results(&mut ledger, &[success], now, &mut untouched_emitted);
        let debt = ledger.debt_mut(7).unwrap();
        assert_eq!(debt.last_error, None);
        assert_eq!(debt.next_attempt_at, 0);
        assert_eq!(debt.pending_txid, Some(txid));
        assert_eq!(debt.pending_satoshis, MIN_PAYMENT_SATS);
        assert_eq!(debt.last_attempt_at, now);
        assert!(!debt.payment_in_flight);
        assert_eq!(untouched_emitted, 123);
    }
}
