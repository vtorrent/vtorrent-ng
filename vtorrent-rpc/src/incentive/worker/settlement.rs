use super::*;
use crate::incentive::journal::key;
use std::collections::HashSet;
use std::path::PathBuf;

pub(super) struct Settlement {
    pub rpc: RpcAppState,
    pub ledger: IncentiveLedger,
    pub path: PathBuf,
    pub journal: Arc<JsonlJournal>,
    pub intents: Arc<IntentStore>,
    pub budget: u64,
    pub cap: u64,
    pub policy: RetryPolicy,
}

fn invalid(reason: &'static str) -> Error {
    Error::new(ErrorKind::InvalidData, reason)
}

impl Settlement {
    pub async fn recover(&mut self) -> Result<HashSet<[u8; 32]>> {
        let journal = self.journal.clone();
        let mut records = journal.accounts();
        let mut live = HashSet::new();
        let mut owned = HashSet::new();
        {
            let sessions = self.rpc.torrent_sessions.read().await;
            let mut accounts = std::collections::HashMap::new();
            for session in sessions.list_sessions() {
                for (peer, account) in &session.incentive_accounts {
                    for id in [
                        account.pending_payment.map(|p| p.txid),
                        account.last_confirmed_payment,
                    ]
                    .into_iter()
                    .flatten()
                    {
                        if !owned.insert(id) {
                            return Err(invalid("Conflicting live incentive payment"));
                        }
                    }
                    let identity = key(&session.metainfo.info_hash, peer, account.receipt_epoch);
                    if accounts.insert(identity, account).is_some() {
                        return Err(invalid("Conflicting live incentive identity"));
                    }
                }
            }
            for record in &records {
                let identity = key(
                    &record.info_hash,
                    &record.peer_address,
                    record.receipt_epoch,
                );
                if accounts
                    .get(&identity)
                    .is_some_and(|a| **a != record.account)
                {
                    return Err(invalid("Live incentive account conflicts with journal"));
                }
            }
            live.extend(accounts.into_keys());
        }
        records.retain(|r| !live.contains(&key(&r.info_hash, &r.peer_address, r.receipt_epoch)));
        // A legacy in-flight flag can refer to the next installment. Only a
        // first live payment has proof of zero past installments without a pending ID.
        let mut ambiguous = HashSet::new();
        if self.ledger.reservations.is_none() {
            ambiguous.extend(self.ledger.debts.iter().map(|d| d.key.clone()));
            ambiguous.extend(
                records
                    .iter()
                    .filter(|r| r.account.total_paid_satoshis > 0)
                    .map(|r| key(&r.info_hash, &r.peer_address, r.receipt_epoch)),
            );
        }
        self.ledger
            .merge_journal(records.clone(), vtorrent_core::time::now_secs());
        let mut ids = HashSet::new();
        for debt in &self.ledger.debts {
            let (hash, epoch) = incentive_debt_identity(&debt.key);
            if key(&hash, &debt.peer_address, epoch) != debt.key
                || !ids.insert(debt.id)
                || !live.insert(debt.key.clone())
                || debt.id >= self.ledger.next_id
            {
                return Err(invalid("Conflicting incentive debt identity"));
            }
            if debt.last_confirmed_txid.is_some_and(|id| !owned.insert(id)) {
                return Err(invalid("Conflicting confirmed incentive payment"));
            }
            if let Some(id) = debt.pending_txid {
                if !owned.insert(id)
                    || debt.pending_satoshis == 0
                    || debt.pending_satoshis > debt.unpaid_satoshis
                {
                    return Err(invalid("Conflicting pending incentive debt"));
                }
            }
        }
        let total = self.ledger.emitted_total.max(journal.emitted_total());
        let mut retired = HashSet::new();
        let mut identities = HashSet::new();
        let mut replay = Vec::new();
        for intent in self.intents.list() {
            let identity = intent.identity();
            let tx = intent.transaction()?;
            let debt = self
                .ledger
                .debts
                .iter_mut()
                .find(|d| d.key == identity)
                .ok_or_else(|| invalid("Payment intent has no matching debt"))?;
            if !identities.insert(identity)
                || debt.peer_address != intent.peer_address
                || (intent.account_key.starts_with("ledger\0")
                    && intent.account_key != format!("ledger\0{}", debt.id))
            {
                return Err(invalid("Conflicting incentive account identity"));
            }
            if debt.last_confirmed_txid == Some(intent.txid) {
                retired.insert(intent.txid);
                continue;
            }
            if let Some(id) = debt.pending_txid {
                if id != intent.txid || debt.pending_satoshis != intent.amount_satoshis {
                    return Err(invalid("Conflicting pending incentive payment"));
                }
            } else if !owned.insert(intent.txid) {
                return Err(invalid("Duplicate incentive transaction"));
            } else if !debt.payment_in_flight || ambiguous.contains(&debt.key) {
                debt.review_required = true;
                debt.last_error =
                    Some("Prior payment needs review. Its budget charge was retained.".into());
                continue;
            }
            if intent.amount_satoshis == 0 || intent.amount_satoshis > debt.unpaid_satoshis {
                return Err(invalid("Invalid incentive payment amount"));
            }
            debt.payment_in_flight = false;
            debt.pending_txid = Some(intent.txid);
            debt.pending_satoshis = intent.amount_satoshis;
            replay.push((intent.txid, tx));
        }
        let total = self.ledger.reconcile_reservations(total)?;
        self.confirm_ledger(&mut retired).await;
        self.checkpoint(total).await?;
        self.intents.retire(&retired)?;
        // Once copied, only the ledger advances this epoch's payment state.
        for mut record in records {
            let identity = key(
                &record.info_hash,
                &record.peer_address,
                record.receipt_epoch,
            );
            if self.ledger.debts.iter().any(|d| d.key == identity) {
                journal
                    .remove(record.info_hash, &record.peer_address, record.receipt_epoch)
                    .map_err(Error::other)?;
            } else if record.account.payment_in_flight {
                record.account.payment_in_flight = false;
                record.account.state_version = record.account.state_version.saturating_add(1);
                journal
                    .upsert(
                        record.info_hash,
                        &record.peer_address,
                        record.receipt_epoch,
                        &record.account,
                    )
                    .map_err(Error::other)?;
            }
        }
        self.ledger.debts.retain(|d| d.blocks_removal());
        for (id, tx) in replay {
            if retired.contains(&id)
                || self
                    .rpc
                    .chain
                    .lock()
                    .await
                    .get_transaction_owned(&id)
                    .is_some()
                || self.rpc.mempool.lock().await.get_transaction(&id).is_some()
            {
                continue;
            }
            if let Err(e) = vtorrent_wallet_service::broadcast_incentive_payment(
                &self.rpc.chain,
                &self.rpc.mempool,
                self.rpc.tx_submit.as_ref(),
                &tx,
                &hex::encode(id),
            )
            .await
            {
                tracing::warn!("Original incentive payment remains pending: {e}");
            }
        }
        Ok(owned)
    }

    async fn checkpoint(&mut self, total: u64) -> Result<()> {
        let reducing = total < self.ledger.emitted_total;
        if reducing && !journal_set_budget(&self.journal, total).await {
            return Err(Error::other("Could not release incentive budget"));
        }
        self.ledger.emitted_total = total;
        self.ledger.save(&self.path)?;
        if !reducing && !journal_set_budget(&self.journal, total).await {
            return Err(Error::other("Could not persist incentive budget"));
        }
        Ok(())
    }

    async fn persist(&self, updates: Vec<JournalAccountUpdate>) -> Result<()> {
        for update in updates {
            if !journal_upsert(&self.journal, update).await {
                return Err(Error::other("Incentive account was not saved"));
            }
        }
        Ok(())
    }

    pub async fn apply_results(&mut self, results: &[PaymentResult]) -> Result<()> {
        if results.is_empty() {
            return Ok(());
        }
        let mut total = self.ledger.emitted_total;
        let now = vtorrent_core::time::now_secs();
        let updates = {
            let mut sessions = self.rpc.torrent_sessions.write().await;
            for result in results {
                let (route, target) = result
                    .account_key
                    .split_once('\0')
                    .ok_or_else(|| invalid("Invalid payment route"))?;
                let identity = if route == "ledger" {
                    target
                        .parse()
                        .ok()
                        .and_then(|id| self.ledger.debt_mut(id))
                        .map(|d| d.key.clone())
                } else {
                    sessions
                        .payment_account_mut(route, target)
                        .map(|(hash, account)| key(&hash, target, account.receipt_epoch))
                }
                .ok_or_else(|| invalid("Unknown incentive payment result"))?;
                if result.success != result.txid.is_some()
                    || self
                        .ledger
                        .reservations
                        .as_mut()
                        .and_then(|r| r.remove(&identity))
                        != Some(result.amount_satoshis)
                {
                    return Err(invalid("Payment result does not match reservation"));
                }
            }
            apply_ledger_payment_results(&mut self.ledger, results, now, &mut total, self.policy);
            let updates = apply_session_payment_results(&mut sessions, results, now, &mut total).0;
            sessions.prune_removed_payments();
            updates
        };
        self.persist(updates).await?;
        self.checkpoint(total).await
    }

    async fn confirmed(&self, id: &[u8; 32]) -> bool {
        let chain = self.rpc.chain.lock().await;
        chain
            .get_transaction_owned(id)
            .is_some_and(|(_, _, height)| payment_is_final(chain.best_height(), height))
    }

    async fn confirm_ledger(&mut self, retired: &mut HashSet<[u8; 32]>) {
        for debt in &self.ledger.debts {
            if let Some(id) = debt.pending_txid {
                if self.confirmed(&id).await {
                    retired.insert(id);
                }
            }
        }
        for debt in &mut self.ledger.debts {
            if debt.pending_txid.is_some_and(|id| retired.contains(&id)) {
                debt.confirm_payment(debt.pending_satoshis);
            }
        }
    }

    async fn confirm_payments(&mut self) -> Result<()> {
        let mut retired = HashSet::new();
        self.confirm_ledger(&mut retired).await;
        let pending = self.rpc.torrent_sessions.read().await.pending_payments();
        let mut confirmed = Vec::new();
        for (session, peer, id) in pending {
            if self.confirmed(&id).await {
                confirmed.push((session, peer, id));
            }
        }
        if retired.is_empty() && confirmed.is_empty() {
            return Ok(());
        }
        let mut updates = Vec::new();
        {
            let mut sessions = self.rpc.torrent_sessions.write().await;
            for (session, peer, id) in confirmed {
                let (hash, account) = sessions
                    .payment_account_mut(&session, &peer)
                    .ok_or_else(|| invalid("Missing pending incentive account"))?;
                if account.pending_payment.map(|p| p.txid) != Some(id) || !retired.insert(id) {
                    return Err(invalid("Conflicting pending incentive payment"));
                }
                account.payment_confirmed();
                updates.push((hash, peer, account.clone()));
            }
            sessions.prune_removed_payments();
        }
        self.persist(updates).await?;
        self.ledger.save(&self.path)?;
        self.intents.retire(&retired)
    }

    pub async fn tick(
        &mut self,
        results: &[PaymentResult],
        sender: &PaymentSender,
        stopping: &CancellationToken,
    ) -> Result<()> {
        self.apply_results(results).await?;
        self.confirm_payments().await?;
        if stopping.is_cancelled() {
            return Ok(());
        }
        let _ = self.rpc.expire_wallet_unlock_if_due().await;
        if self.rpc.incentive_lock_cancel.read().await.is_cancelled() {
            return Ok(());
        }
        let (changed, durable) = drain_retry_requests(
            &self.rpc.incentive_retry_requests,
            &self.rpc.torrent_sessions,
            &self.journal,
            &mut self.ledger,
        )
        .await;
        if !durable {
            return Err(Error::other("Could not save incentive retry"));
        }
        let mut total = self.ledger.emitted_total;
        let now = vtorrent_core::time::now_secs();
        let mut due;
        let mut updates = Vec::new();
        {
            let mut sessions = self.rpc.torrent_sessions.write().await;
            if stopping.is_cancelled() || self.rpc.incentive_lock_cancel.read().await.is_cancelled()
            {
                drop(sessions);
                if changed {
                    self.ledger.save(&self.path)?;
                }
                return Ok(());
            }
            (due, _) = select_due_ledger_payments(
                &mut self.ledger,
                now,
                self.cap,
                self.budget,
                &mut total,
            );
            select_due_session_payments(
                &mut sessions,
                now,
                self.cap,
                self.budget,
                &mut total,
                &mut updates,
                &mut due,
            );
        }
        self.persist(updates).await?;
        if changed || !due.is_empty() {
            let reservations = self.ledger.reservations.get_or_insert_default();
            for payment in &due {
                let identity = key(
                    &payment.info_hash,
                    &payment.peer_address,
                    payment.receipt_epoch,
                );
                if reservations
                    .insert(identity, payment.amount_satoshis)
                    .is_some()
                {
                    return Err(invalid("Conflicting incentive reservation"));
                }
            }
            self.checkpoint(total).await?;
            for payment in due {
                sender.emit(payment);
            }
        }
        Ok(())
    }
}
