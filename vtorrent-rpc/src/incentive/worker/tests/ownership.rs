use super::*;
use std::time::Duration;
use vtorrent_node::chain::Chain;

const PEER: &str = "VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k";
const HASH: [u8; 20] = [23; 20];

fn debt(epoch: u64, unpaid: u64) -> PeerBandwidthAccount {
    let mut account = PeerBandwidthAccount::new(PEER.into());
    account.receipt_epoch = epoch;
    account.unpaid_satoshis = unpaid;
    account
}

async fn funded() -> (RpcAppState, PaymentIntent) {
    let state = RpcAppState::new();
    let key = vtorrent_core::keys::PrivateKey::from_bytes(rand::random(), true).unwrap();
    let address = vtorrent_wallet::tx_builder::pubkey_to_vtorrent_address(
        &key.public_key().unwrap().serialize(),
    )
    .unwrap();
    let mut chain = Chain::new_regtest().unwrap();
    chain.mint_to_address(&address, 100_000_000).unwrap();
    *state.chain.lock().await = chain;
    *state.wallet_change_address.write().await = Some(address);
    *state.wallet_wif.write().await = Some(key.to_wif(198).into());
    let payment = vtorrent_wallet_service::prepare_incentive_payment(
        &state.wallet_wif,
        &state.wallet_change_address,
        &state.chain,
        &state.mempool,
        &vtorrent_wallet_service::IncentivePayment {
            peer_address: PEER.into(),
            amount_satoshis: 10_000,
        },
        None,
    )
    .await
    .unwrap();
    let intent = PaymentIntent {
        account_key: format!("ledger\0{}", 0),
        info_hash: HASH,
        receipt_epoch: 7,
        peer_address: PEER.into(),
        amount_satoshis: 10_000,
        txid: payment.tx.txid(),
        raw: serde_json::to_vec(&payment.tx).unwrap(),
        created_at: 1,
    };
    (state, intent)
}

async fn mine_five(state: &RpcAppState, intent: &PaymentIntent) {
    let mut chain = state.chain.lock().await;
    let mut block = chain.get_block_at_height_owned(1).unwrap();
    let prev = chain.best_hash().unwrap();
    block.header.prev_block_hash = prev;
    block.header.stake_modifier =
        vtorrent_node::consensus::compute_stake_modifier(block.header.stake_modifier, &prev);
    block.header.timestamp += 1;
    block.transactions[0].lock_time = 2;
    block.transactions[0].outputs[0].value = 1;
    block.transactions.push(intent.transaction().unwrap());
    block.header.merkle_root = block.compute_merkle_root();
    chain.add_block(block).unwrap();
    for _ in 0..4 {
        chain.mint_to_address(PEER, 1).unwrap();
    }
}

async fn check_legacy_recovery(remaining: u64, journal: bool, late_confirmation: bool) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("incentive-ledger.json");
    let intents = dir.path().join("incentive-payment-intents.json");
    let (state, mut intent) = funded().await;
    if !late_confirmation {
        mine_five(&state, &intent).await;
        state.chain.lock().await.mint_to_address(PEER, 1).unwrap();
    }
    let mut account = debt(7, remaining + 10_000);
    account.mark_paid(10_000);
    let mut ledger = IncentiveLedger::default();
    account.payment_in_flight = remaining > 0;
    let charged = if remaining == 0 { 10_000 } else { 20_000 };
    if journal {
        intent.account_key = format!("removed\0{PEER}");
        JsonlJournal::open(&dir.path().join("incentive-journal.jsonl"))
            .unwrap()
            .upsert(HASH, PEER, 7, &account)
            .unwrap();
    } else {
        ledger.add_account(&HASH, PEER, &account);
    }
    ledger.emitted_total = charged;
    ledger.save(&path).unwrap();
    IntentStore::open(&intents)
        .unwrap()
        .put(intent.clone())
        .unwrap();
    for policy in [RetryPolicy::Daemon, RetryPolicy::Desktop] {
        state.incentive_retry_requests.lock().unwrap().push(HASH);
        let worker = start(&state, dir.path(), charged + 10_000, 10_000, policy)
            .await
            .unwrap();
        if late_confirmation && matches!(policy, RetryPolicy::Daemon) {
            assert!(state.mempool.lock().await.get_transactions().is_empty());
            mine_five(&state, &intent).await;
            state.chain.lock().await.mint_to_address(PEER, 1).unwrap();
        }
        tokio::time::timeout(Duration::from_secs(4), async {
            while !state.incentive_retry_requests.lock().unwrap().is_empty() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert!(shutdown(worker).await);
        let saved = IncentiveLedger::load(&path).unwrap();
        assert_eq!(saved.debts[0].unpaid_satoshis, remaining);
        assert!(saved.debts[0].review_required);
        assert!(!saved.debts[0].payment_in_flight);
        assert_eq!(saved.emitted_total, charged);
        assert_eq!(
            IntentStore::open(&intents).unwrap().list()[0].txid,
            intent.txid
        );
        assert!(state.mempool.lock().await.get_transactions().is_empty());
    }
    add_live(&state, [42; 20], 8).await;
    let worker = start(
        &state,
        dir.path(),
        charged + 10_000,
        10_000,
        RetryPolicy::Daemon,
    )
    .await
    .unwrap();
    wait_for_payments(&state, 1).await;
    assert!(shutdown(worker).await);
    let saved = IncentiveLedger::load(&path).unwrap();
    assert_eq!(saved.emitted_total, charged + 10_000);
    assert!(saved.debts[0].review_required);
    assert_eq!(saved.debts[0].unpaid_satoshis, remaining);
    assert!(IntentStore::open(&intents)
        .unwrap()
        .list()
        .iter()
        .any(|i| i.info_hash == [42; 20] && i.txid != intent.txid));
}

#[tokio::test]
async fn legacy_reservation_does_not_prove_which_installment_confirmed() {
    check_legacy_recovery(20_000, false, false).await;
}

#[tokio::test]
async fn legacy_reservation_stays_ambiguous_when_chain_catches_up_after_startup() {
    check_legacy_recovery(20_000, false, true).await;
    check_legacy_recovery(20_000, true, true).await;
}

#[tokio::test]
async fn legacy_paid_live_account_keeps_its_identity_for_review() {
    check_legacy_recovery(0, true, false).await;
}

#[tokio::test]
async fn explicit_legacy_pending_id_identifies_the_confirmed_installment() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("incentive-ledger.json");
    let intents = dir.path().join("incentive-payment-intents.json");
    let (state, intent) = funded().await;
    let mut account = debt(7, 30_000);
    account.record_payment_broadcast(intent.txid, 10_000);
    let mut ledger = IncentiveLedger::default();
    ledger.add_account(&HASH, PEER, &account);
    ledger.emitted_total = 10_000;
    ledger.save(&path).unwrap();
    IntentStore::open(&intents)
        .unwrap()
        .put(intent.clone())
        .unwrap();
    mine_five(&state, &intent).await;
    state.chain.lock().await.mint_to_address(PEER, 1).unwrap();
    for policy in [RetryPolicy::Daemon, RetryPolicy::Desktop] {
        let worker = start(&state, dir.path(), 10_000, 10_000, policy)
            .await
            .unwrap();
        assert!(shutdown(worker).await);
        let saved = IncentiveLedger::load(&path).unwrap();
        assert_eq!(saved.debts[0].unpaid_satoshis, 20_000);
        assert!(!saved.debts[0].review_required);
        assert_eq!(saved.debts[0].last_confirmed_txid, Some(intent.txid));
        assert!(IntentStore::open(&intents).unwrap().list().is_empty());
    }
}

async fn add_live(state: &RpcAppState, hash: [u8; 20], epoch: u64) -> String {
    let wallet_address = state
        .wallet_change_address
        .read()
        .await
        .clone()
        .unwrap_or_else(|| "VWallet".into());
    let mut session = TorrentSession::new(test_metainfo(hash), wallet_address);
    session
        .incentive_accounts
        .insert(PEER.into(), debt(epoch, 10_000));
    state
        .torrent_sessions
        .write()
        .await
        .add_session(session)
        .unwrap()
}

async fn wait_reserved(state: &RpcAppState, id: &str) {
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            let sessions = state.torrent_sessions.read().await;
            if sessions.get_session(id).unwrap().incentive_accounts[PEER].payment_in_flight {
                break;
            }
            drop(sessions);
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("session never selected");
}

async fn check_evicted_payment(with_intent: bool) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("incentive-ledger.json");
    let intents = dir.path().join("incentive-payment-intents.json");
    let (state, intent) = funded().await;
    let mut older = debt(7, 10_000);
    older.record_payment_broadcast(intent.txid, 10_000);
    let mut ledger = IncentiveLedger::default();
    ledger.add_account(&HASH, PEER, &older);
    ledger.emitted_total = 10_000;
    ledger.save(&path).unwrap();
    if with_intent {
        IntentStore::open(&intents)
            .unwrap()
            .put(intent.clone())
            .unwrap();
    }
    let id = add_live(&state, HASH, 8).await;
    let worker = start_for_test(&state, dir.path()).await.unwrap();
    state.mempool.lock().await.remove_transaction(&intent.txid);
    wait_reserved(&state, &id).await;
    assert!(shutdown(worker).await);
    let sessions = state.torrent_sessions.read().await;
    let newer = &sessions.get_session(&id).unwrap().incentive_accounts[PEER];
    assert!(
        newer.pending_payment.is_none(),
        "one transaction credited to two epochs"
    );
    assert_eq!(newer.unpaid_satoshis, 10_000);
    assert_eq!(newer.failures, 1);
    assert!(state.mempool.lock().await.get_transactions().is_empty());
    let saved = IncentiveLedger::load(&path).unwrap();
    assert_eq!(saved.debts[0].pending_txid, Some(intent.txid));
    assert_eq!(saved.emitted_total, 10_000);
    assert_eq!(
        IntentStore::open(&intents).unwrap().list().len(),
        usize::from(with_intent)
    );
}

#[tokio::test]
async fn evicted_payment_remains_owned_by_its_epoch() {
    check_evicted_payment(true).await;
}

#[tokio::test]
async fn pending_id_without_a_body_remains_owned_by_its_epoch() {
    check_evicted_payment(false).await;
}

#[tokio::test]
async fn live_and_recovered_epochs_cannot_share_a_pending_id() {
    let dir = tempfile::tempdir().unwrap();
    let (state, intent) = funded().await;
    let mut account = debt(7, 10_000);
    account.record_payment_broadcast(intent.txid, 10_000);
    let mut ledger = IncentiveLedger::default();
    ledger.add_account(&HASH, PEER, &account);
    ledger.emitted_total = 20_000;
    ledger
        .save(&dir.path().join("incentive-ledger.json"))
        .unwrap();
    let mut session = TorrentSession::new(test_metainfo(HASH), "VWallet".into());
    account.receipt_epoch = 8;
    session.incentive_accounts.insert(PEER.into(), account);
    state
        .torrent_sessions
        .write()
        .await
        .add_session(session)
        .unwrap();
    assert_eq!(
        start_for_test(&state, dir.path()).await.unwrap_err().kind(),
        ErrorKind::InvalidData
    );
}

#[tokio::test]
async fn eviction_before_the_next_tick_cannot_assign_a_newly_signed_payment_twice() {
    let dir = tempfile::tempdir().unwrap();
    let (state, intent) = funded().await;
    let first = add_live(&state, HASH, 7).await;
    let worker = start_for_test(&state, dir.path()).await.unwrap();
    wait_for_payments(&state, 1).await;
    state.mempool.lock().await.remove_transaction(&intent.txid);
    let second = add_live(&state, HASH, 8).await;
    next_tick(&state).await;
    wait_reserved(&state, &second).await;
    assert!(shutdown(worker).await);
    let sessions = state.torrent_sessions.read().await;
    let older = &sessions.get_session(&first).unwrap().incentive_accounts[PEER];
    let newer = &sessions.get_session(&second).unwrap().incentive_accounts[PEER];
    assert_eq!(older.pending_payment.unwrap().txid, intent.txid);
    assert!(newer.pending_payment.is_none());
    assert_eq!(newer.failures, 1);
    assert_eq!(
        IncentiveLedger::load(&dir.path().join("incentive-ledger.json"))
            .unwrap()
            .emitted_total,
        10_000
    );
}

async fn wait_for_payments(state: &RpcAppState, count: usize) {
    tokio::time::timeout(Duration::from_secs(9), async {
        while state.mempool.lock().await.get_transactions().len() < count {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("worker stopped before paying the next torrent");
}

async fn next_tick(state: &RpcAppState) {
    state
        .incentive_retry_requests
        .lock()
        .unwrap()
        .push([99; 20]);
    advance_tick().await;
    tokio::time::timeout(Duration::from_secs(4), async {
        while !state.incentive_retry_requests.lock().unwrap().is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("settlement never reached its next retry pass");
}

async fn advance_tick() {
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(5)).await;
    tokio::time::resume();
}

#[tokio::test]
async fn definitive_rejection_frees_the_transaction_for_a_later_attempt() {
    let dir = tempfile::tempdir().unwrap();
    let (state, intent) = funded().await;
    let id = add_live(&state, HASH, 7).await;
    let path = dir.path().join("incentive-ledger.json");
    let intents = dir.path().join("incentive-payment-intents.json");
    let normal = std::mem::replace(
        &mut *state.mempool.lock().await,
        vtorrent_node::mempool::Mempool::with_byte_limit(10, 1),
    );
    let worker = start(&state, dir.path(), 10_000, 10_000, RetryPolicy::Daemon)
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(4), async {
        while !intents.is_file() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    next_tick(&state).await;
    assert!(IntentStore::open(&intents).unwrap().list().is_empty());
    assert_eq!(IncentiveLedger::load(&path).unwrap().emitted_total, 0);
    assert!(state.mempool.lock().await.get_transactions().is_empty());
    *state.mempool.lock().await = normal;
    crate::incentive_failures::request_incentive_retry(&state, &id)
        .await
        .unwrap();
    next_tick(&state).await;
    wait_for_payments(&state, 1).await;
    assert!(shutdown(worker).await);
    assert_eq!(IncentiveLedger::load(&path).unwrap().emitted_total, 10_000);
    assert!(state
        .mempool
        .lock()
        .await
        .get_transaction(&intent.txid)
        .is_some());
}

#[tokio::test]
async fn interrupted_live_cleanup_never_deducts_a_confirmed_installment_twice() {
    let dir = tempfile::tempdir().unwrap();
    let (state, intent) = funded().await;
    let id = add_live(&state, HASH, 7).await;
    state
        .torrent_sessions
        .write()
        .await
        .get_session_mut(&id)
        .unwrap()
        .incentive_accounts
        .get_mut(PEER)
        .unwrap()
        .unpaid_satoshis = 30_000;
    let intents = dir.path().join("incentive-payment-intents.json");
    let blocked = intents.with_extension("json.tmp");
    let worker = start(&state, dir.path(), 10_000, 10_000, RetryPolicy::Desktop)
        .await
        .unwrap();
    wait_for_payments(&state, 1).await;
    state.mempool.lock().await.remove_transaction(&intent.txid);
    mine_five(&state, &intent).await;
    next_tick(&state).await;
    std::fs::create_dir(&blocked).unwrap();
    state.chain.lock().await.mint_to_address(PEER, 1).unwrap();
    advance_tick().await;
    tokio::time::timeout(Duration::from_secs(4), worker.stop.cancelled())
        .await
        .unwrap();
    assert!(!shutdown(worker).await);
    assert!(!state.incentive_cancel.is_cancelled());
    assert!(
        crate::incentive_failures::request_incentive_retry(&state, &id)
            .await
            .is_err()
    );
    std::fs::remove_dir(blocked).unwrap();
    assert_eq!(
        IntentStore::open(&intents).unwrap().list()[0].txid,
        intent.txid
    );
    let records = JsonlJournal::open(&dir.path().join("incentive-journal.jsonl"))
        .unwrap()
        .accounts();
    assert_eq!(records[0].account.unpaid_satoshis, 20_000);
    assert_eq!(records[0].account.last_confirmed_payment, Some(intent.txid));
    for policy in [RetryPolicy::Daemon, RetryPolicy::Desktop] {
        let mut next = RpcAppState::new();
        next.chain = state.chain.clone();
        let worker = start(&next, dir.path(), 10_000, 10_000, policy)
            .await
            .unwrap();
        assert!(shutdown(worker).await);
        let saved = IncentiveLedger::load(&dir.path().join("incentive-ledger.json")).unwrap();
        assert_eq!(saved.emitted_total, 10_000);
        assert_eq!(saved.debts[0].unpaid_satoshis, 20_000);
        assert_eq!(saved.debts[0].last_confirmed_txid, Some(intent.txid));
        assert!(!saved.debts[0].review_required);
        assert!(next.mempool.lock().await.get_transactions().is_empty());
        assert!(IntentStore::open(&intents).unwrap().list().is_empty());
    }
}

#[tokio::test]
async fn six_confirmations_retire_a_live_payment_even_after_force_removal() {
    use axum::extract::{Path, State};
    for (remove, policy) in [(false, RetryPolicy::Desktop), (true, RetryPolicy::Daemon)] {
        let dir = tempfile::tempdir().unwrap();
        let (state, intent) = funded().await;
        let id = add_live(&state, HASH, 7).await;
        let intents = dir.path().join("incentive-payment-intents.json");
        let journal = dir.path().join("incentive-journal.jsonl");
        let worker = start(&state, dir.path(), 10_000, 10_000, policy)
            .await
            .unwrap();
        wait_for_payments(&state, 1).await;
        state.mempool.lock().await.remove_transaction(&intent.txid);
        mine_five(&state, &intent).await;
        next_tick(&state).await;
        let saved = IntentStore::open(&intents).unwrap().list();
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].txid, intent.txid);
        let pending = JsonlJournal::open(&journal).unwrap().accounts();
        assert_eq!(
            pending[0].account.pending_payment.unwrap().txid,
            intent.txid
        );
        assert_eq!(pending[0].account.total_paid_satoshis, 0);
        let replacement = if remove {
            assert!(crate::handlers::torrent::force_remove_torrent(
                State(Arc::new(state.clone())),
                Path(id.clone())
            )
            .await
            .is_ok());
            assert!(state
                .torrent_sessions
                .read()
                .await
                .get_session(&id)
                .is_err());
            Some(add_live(&state, HASH, 8).await)
        } else {
            None
        };
        state.chain.lock().await.mint_to_address(PEER, 1).unwrap();
        next_tick(&state).await;
        assert!(shutdown(worker).await);
        let records = JsonlJournal::open(&journal).unwrap().accounts();
        let account = &records[0].account;
        assert_eq!(
            account.last_confirmed_payment,
            Some(intent.txid),
            "removed={remove}"
        );
        assert_eq!(account.total_paid_satoshis, 10_000);
        assert_eq!(account.unpaid_satoshis, 0);
        assert!(account.pending_payment.is_none());
        assert!(IntentStore::open(&intents).unwrap().list().is_empty());
        if let Some(new_id) = replacement {
            let sessions = state.torrent_sessions.read().await;
            let newer = &sessions.get_session(&new_id).unwrap().incentive_accounts[PEER];
            assert_eq!(newer.unpaid_satoshis, 10_000);
            assert_eq!(newer.total_paid_satoshis, 0);
            assert!(newer.pending_payment.is_none());
            assert!(newer.last_confirmed_payment.is_none());
        }
    }
}

#[tokio::test]
async fn force_removal_before_preparation_failure_releases_the_reservation() {
    use axum::extract::{Path, State};
    let dir = tempfile::tempdir().unwrap();
    let state = RpcAppState::new();
    let first = add_live(&state, HASH, 7).await;
    let wallet = state.wallet_wif.write().await;
    let worker = start_for_test(&state, dir.path()).await.unwrap();
    wait_reserved(&state, &first).await;
    assert!(crate::handlers::torrent::force_remove_torrent(
        State(Arc::new(state.clone())),
        Path(first)
    )
    .await
    .is_ok());
    drop(wallet);
    assert!(shutdown(worker).await);
    let saved = IncentiveLedger::load(&dir.path().join("incentive-ledger.json")).unwrap();
    assert_eq!(saved.emitted_total, 0);
    assert!(saved.reservations.unwrap().is_empty());
    let records = JsonlJournal::open(&dir.path().join("incentive-journal.jsonl"))
        .unwrap()
        .accounts();
    assert_eq!(records[0].account.failures, 1);
    assert_eq!(records[0].account.unpaid_satoshis, 10_000);
    assert!(!records[0].account.payment_in_flight);
}

#[tokio::test]
async fn force_removal_during_preparation_keeps_the_original_and_the_next_payment() {
    use axum::extract::{Path, State};
    let dir = tempfile::tempdir().unwrap();
    let (state, _) = funded().await;
    let address = state.wallet_change_address.read().await.clone().unwrap();
    state
        .chain
        .lock()
        .await
        .mint_to_address(&address, 80_000_000)
        .unwrap();
    let first = add_live(&state, HASH, 7).await;
    let wallet = state.wallet_wif.write().await;
    let worker = start_for_test(&state, dir.path()).await.unwrap();
    wait_reserved(&state, &first).await;
    assert!(crate::handlers::torrent::force_remove_torrent(
        State(Arc::new(state.clone())),
        Path(first)
    )
    .await
    .is_ok());
    drop(wallet);
    wait_for_payments(&state, 1).await;
    let second = add_live(&state, [24; 20], 8).await;
    next_tick(&state).await;
    wait_for_payments(&state, 2).await;
    assert!(shutdown(worker).await);
    let ledger_path = dir.path().join("incentive-ledger.json");
    let saved = IncentiveLedger::load(&ledger_path).unwrap();
    assert_eq!(saved.emitted_total, 20_000);
    assert!(saved.reservations.unwrap().is_empty());
    let sessions = state.torrent_sessions.read().await;
    assert!(
        sessions.get_session(&second).unwrap().incentive_accounts[PEER]
            .pending_payment
            .is_some()
    );
    drop(sessions);
    let mut next = RpcAppState::new();
    next.chain = state.chain.clone();
    assert!(shutdown(start_for_test(&next, dir.path()).await.unwrap()).await);
    let recovered = IncentiveLedger::load(&ledger_path).unwrap();
    assert_eq!(recovered.debts.len(), 2);
    assert_eq!(recovered.emitted_total, 20_000);
    for debt in recovered.debts {
        let id = debt.pending_txid.unwrap();
        assert!(state.mempool.lock().await.get_transaction(&id).is_some());
        assert!(next.mempool.lock().await.get_transaction(&id).is_some());
    }
}

#[tokio::test]
async fn retry_refuses_requests_after_a_worker_write_failure() {
    let dir = tempfile::tempdir().unwrap();
    let state = RpcAppState::new();
    let id = add_live(&state, HASH, 7).await;
    let mut worker = start_for_test(&state, dir.path()).await.unwrap();
    std::fs::create_dir(dir.path().join("incentive-ledger.json.tmp")).unwrap();
    let mut failed = false;
    tokio::time::timeout(Duration::from_secs(4), async {
        while let Some(result) = worker.tasks.join_next().await {
            failed |= result.unwrap().is_err();
        }
    })
    .await
    .unwrap();
    assert!(failed);
    assert!(!state.incentive_cancel.is_cancelled());
    assert!(
        crate::incentive_failures::request_incentive_retry(&state, &id)
            .await
            .is_err()
    );
    assert!(state.incentive_retry_requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_stopped_worker_cannot_schedule_retries_for_old_failures() {
    use crate::handlers::torrent::list_torrent_sessions_data;
    use crate::incentive_failures::settlement_status;
    let dir = tempfile::tempdir().unwrap();
    let mut state = RpcAppState::new();
    let path = dir.path().join("incentive-ledger.json");
    let mut ledger = IncentiveLedger::default();
    ledger.add_account(&HASH, PEER, &debt(7, 10_000));
    ledger.debts[0]
        .payment_failed_with_error(vtorrent_core::time::now_secs(), Some("wallet locked"));
    ledger.save(&path).unwrap();
    state.incentive_ledger_path = Some(path);
    let id = add_live(&state, HASH, 8).await;
    let worker = start(&state, dir.path(), 0, 10_000, RetryPolicy::Daemon)
        .await
        .unwrap();
    assert!(settlement_status(&state).settlement_next_attempt_at > 0);
    assert!(list_torrent_sessions_data(&state).await.unwrap()[0].vtr_next_payment_retry_at > 0);
    assert!(shutdown(worker).await);
    assert!(state.incentive_payments_enabled());
    assert!(!state.incentive_cancel.is_cancelled());
    assert!(
        crate::incentive_failures::request_incentive_retry(&state, &id)
            .await
            .is_err()
    );
    let status = settlement_status(&state);
    let sessions = list_torrent_sessions_data(&state).await.unwrap();
    assert_eq!(status.settlement_failed_debts, 1);
    assert_eq!(sessions[0].vtr_failed_payment_peers, 1);
    assert_eq!(
        (
            status.settlement_next_attempt_at,
            sessions[0].vtr_next_payment_retry_at
        ),
        (0, 0)
    );
    let worker = start(&state, dir.path(), 0, 10_000, RetryPolicy::Daemon)
        .await
        .unwrap();
    crate::incentive_failures::request_incentive_retry(&state, &id)
        .await
        .unwrap();
    assert!(shutdown(worker).await);
}

async fn check_combined_removal(enabled: bool) {
    use axum::extract::{Path, State};
    let dir = tempfile::tempdir().unwrap();
    let mut state = RpcAppState::new();
    state.incentive_policy = Some(crate::models::IncentivePolicy {
        incentive_payments_enabled: enabled,
        incentive_budget_sats: 0,
        incentive_payment_cap_sats: 10_000,
    });
    state.incentive_ledger_path = Some(dir.path().join("incentive-ledger.json"));
    let mut account = debt(7, 6000);
    account.record_download(128_850);
    account.peer_epoch = Some(7);
    assert!(
        account.record_receipt(vtorrent_core::receipt::BandwidthReceipt {
            info_hash: HASH,
            window_start: 0,
            window_end: 300,
            uploaded_by_me: 128_850,
            downloaded_by_me: 0,
            peer: "VUs".into(),
            signer: PEER.into(),
            settlement_id: 1,
            epoch: 7,
        })
    );
    assert_eq!(account.agreed_owed().unwrap().satoshis, 6000);
    account.unpaid_satoshis = 3999;
    assert!(!account.blocks_removal());
    account.unpaid_satoshis = 4000;
    assert!(account.blocks_removal());
    account.unpaid_satoshis = 6000;
    let mut session = TorrentSession::new(test_metainfo(HASH), "VWallet".into());
    if enabled {
        session.incentive_accounts.insert(PEER.into(), account);
    } else {
        JsonlJournal::open(&dir.path().join("incentive-journal.jsonl"))
            .unwrap()
            .upsert(HASH, PEER, 7, &account)
            .unwrap();
    }
    let id = state
        .torrent_sessions
        .write()
        .await
        .add_session(session)
        .unwrap();
    let result =
        crate::handlers::torrent::remove_torrent(State(Arc::new(state.clone())), Path(id.clone()))
            .await;
    assert!(
        matches!(result, Err(crate::error::RpcError::BadRequest(_))),
        "removed a combined payable debt"
    );
    assert!(state.torrent_sessions.read().await.get_session(&id).is_ok());
}

#[tokio::test]
async fn payable_unpaid_plus_agreed_amount_blocks_live_removal() {
    check_combined_removal(true).await;
}

#[tokio::test]
async fn payable_unpaid_plus_agreed_amount_blocks_disabled_removal() {
    check_combined_removal(false).await;
}
