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
use vtorrent_torrent::incentive::{IncentiveJournal, PeerBandwidthAccount, MIN_PAYMENT_SATS};
use vtorrent_torrent::payment::{
    capped_payment_amount, payment_is_final, PaymentDue, PaymentResult, PaymentSender,
};

use crate::incentive::{
    intents::{IntentStore, PaymentIntent},
    journal::JsonlJournal,
    ledger::IncentiveLedger,
};

/// Daemon-default process-wide incentive budget (10 VTR).
pub const DEFAULT_INCENTIVE_BUDGET_SATS: u64 = 10 * vtorrent_torrent::incentive::COIN;
/// Daemon-default per-payment cap (1 VTR).
pub const DEFAULT_INCENTIVE_PAYMENT_CAP_SATS: u64 = vtorrent_torrent::incentive::COIN;

/// Sends a shutdown request; the worker acknowledges after flushing the journal
/// and saving the ledger.
pub type IncentiveShutdown = mpsc::Sender<oneshot::Sender<()>>;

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
    tokio::spawn(async move {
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
    let (ledger_tx, mut ledger_shutdown_rx) = mpsc::channel::<oneshot::Sender<()>>(1);
    // Periodic torrent incentive settlement — runs every 5 minutes; the loop
    // itself polls every 5 seconds so payment results and txids are drained
    // promptly. `needs_settlement` enforces the settlement cadence.
    let torrent_sessions_for_settlement = Arc::clone(&rpc_state.torrent_sessions);
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(tokio::time::Duration::from_secs(5));
        let mut last_saved_budget = emitted_total;
        loop {
            tokio::select! {
                _ = interval.tick() => {}
                Some(ack) = ledger_shutdown_rx.recv() => {
                    let flush_journal = journal.clone();
                    let _ = tokio::task::spawn_blocking(move || flush_journal.flush()).await;
                    journal_set_budget(&journal, emitted_total).await;
                    ledger.emitted_total = emitted_total;
                    if let Err(error) = ledger.save(&ledger_path) {
                        tracing::error!(
                            "Could not save the incentive ledger at shutdown: {error:#}"
                        );
                    }
                    let _ = ack.send(());
                    break;
                }
            }
            let mut results = Vec::new();
            while let Ok(result) = payment_result_rx.try_recv() {
                results.push(result);
            }

            // Ledger results are keyed by a stable debt id, not a session.
            let mut ledger_changed = false;
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs();
            let mut completed_ledger_intents = Vec::new();
            for result in &results {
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
                    emitted_total = emitted_total.saturating_sub(result.amount_satoshis);
                    debt.last_error = result
                        .error
                        .clone()
                        .or_else(|| Some("incentive payment failed".into()));
                    debt.next_attempt_at = now.saturating_add(300);
                }
                debt.last_attempt_at = now;
                debt.payment_in_flight = false;
                ledger_changed = true;
            }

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
            let mut due_ledger_payments = Vec::new();
            for debt in &mut ledger.debts {
                if debt.pending_txid.is_some()
                    || debt.payment_in_flight
                    || debt.unpaid_satoshis == 0
                {
                    continue;
                }
                let amount = capped_payment_amount(
                    debt.unpaid_satoshis,
                    incentive_payment_cap_sats,
                    incentive_budget_sats.saturating_sub(emitted_total),
                );
                if amount < MIN_PAYMENT_SATS {
                    continue;
                }
                debt.payment_in_flight = true;
                emitted_total = emitted_total.saturating_add(amount);
                let (info_hash, receipt_epoch) = incentive_debt_identity(&debt.key);
                due_ledger_payments.push(PaymentDue {
                    peer_address: debt.peer_address.clone(),
                    amount_satoshis: amount,
                    account_key: format!("ledger\u{0}{}", debt.id),
                    info_hash,
                    receipt_epoch,
                });
                ledger_changed = true;
            }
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

            let mut journal_updates = Vec::new();
            let mut due_payments = Vec::new();
            let mut completed_session_intents = Vec::new();
            let mut pending = Vec::new();
            {
                let mut guard = torrent_sessions_for_settlement.write().await;
                for result in results
                    .iter()
                    .filter(|result| !result.account_key.starts_with("ledger\u{0}"))
                {
                    let Some((session_id, peer_key)) = result.account_key.split_once('\u{0}')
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
                    match (result.success, result.txid) {
                        (true, Some(txid)) => {
                            account.record_payment_broadcast(txid, result.amount_satoshis);
                        }
                        _ => {
                            emitted_total = emitted_total.saturating_sub(result.amount_satoshis);
                            account.payment_failed();
                        }
                    }
                    completed_session_intents.push(result.account_key.clone());
                    journal_updates.push((info_hash, peer_key.to_string(), account.clone()));
                }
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
            let mut durable = true;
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
    });
    Ok(ledger_tx)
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
    let (ack_tx, ack_rx) = oneshot::channel();
    if worker.send(ack_tx).await.is_ok() {
        let _ = tokio::time::timeout(std::time::Duration::from_secs(15), ack_rx).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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

        let worker = start_for_test(&state, directory.path()).await.unwrap();
        shutdown(worker).await;

        assert!(directory.path().join("incentive-ledger.json").exists());
    }
}
