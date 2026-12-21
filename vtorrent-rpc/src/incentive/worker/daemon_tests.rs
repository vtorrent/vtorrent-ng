use super::*;
use crate::incentive::journal::JsonlJournal;
use crate::incentive::ledger::{IncentiveDebt, IncentiveLedger};
use crate::state::AppState as RpcAppState;
use vtorrent_torrent::incentive::{IncentiveJournal, PeerBandwidthAccount, MIN_PAYMENT_SATS};
use vtorrent_torrent::metainfo::{Metainfo, TorrentFile};
use vtorrent_torrent::payment::PaymentResult;
use vtorrent_torrent::session::{SessionManager, TorrentSession};

fn test_metainfo(info_hash: [u8; 20]) -> Metainfo {
    Metainfo {
        info_hash,
        name: "daemon-incentive.iso".into(),
        total_size: 1024 * 1024,
        piece_length: 262144,
        piece_count: 4,
        pieces: Vec::new(),
        announce: None,
        announce_list: Vec::new(),
        files: vec![TorrentFile {
            path: vec!["daemon-incentive.iso".into()],
            length: 1024 * 1024,
            md5sum: None,
        }],
        created_at: None,
        comment: None,
        single_file: false,
        is_private: false,
    }
}

fn journal_account(
    path: &std::path::Path,
    info_hash: [u8; 20],
    peer: &str,
) -> Option<PeerBandwidthAccount> {
    JsonlJournal::open(path)
        .ok()?
        .accounts()
        .into_iter()
        .find(|record| record.info_hash == info_hash && record.peer_address == peer)
        .map(|record| record.account)
}

#[tokio::test]
async fn daemon_records_session_payment_failure_reason() {
    let directory = tempfile::tempdir().unwrap();
    let journal_path = directory.path().join("incentive-journal.jsonl");
    let concrete = Arc::new(JsonlJournal::open(&journal_path).unwrap());
    let journal: Arc<dyn IncentiveJournal> = concrete.clone();
    let info_hash = [0x41u8; 20];
    let mut sessions = SessionManager::new();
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
    let persisted = journal_account(&journal_path, info_hash, "VPeer").unwrap();
    assert_eq!(persisted.failures, 1);
    assert_eq!(
        persisted.last_payment_error.as_deref(),
        Some("insufficient funds")
    );
    assert_eq!(persisted.last_payment_failed_at, now);
    assert_eq!(persisted.next_attempt, now + 5);
    assert_eq!(persisted.state_version, 4);

    let txid = [7u8; 32];
    let success = PaymentResult {
        account_key: key,
        amount_satoshis: MIN_PAYMENT_SATS,
        success: true,
        txid: Some(txid),
        error: None,
    };
    let (updates, completed) =
        apply_session_payment_results(&mut sessions, &[success], now + 1, &mut emitted_total);
    assert_eq!(completed.len(), 1);
    let cleared = &sessions
        .get_session(&session_id)
        .unwrap()
        .incentive_accounts["VPeer"];
    assert_eq!(cleared.failures, 0);
    assert_eq!(cleared.last_payment_error, None);
    assert_eq!(cleared.last_payment_failed_at, 0);
    assert_eq!(cleared.next_attempt, 0);
    assert_eq!(cleared.state_version, 5);
    assert_eq!(
        cleared.pending_payment.map(|pending| pending.txid),
        Some(txid)
    );
    assert_eq!(updates.len(), 1);
    for (hash, peer, account) in &updates {
        assert!(journal_upsert(&journal, *hash, peer, account.receipt_epoch, account).await);
    }
    let persisted = journal_account(&journal_path, info_hash, "VPeer").unwrap();
    assert_eq!(persisted.failures, 0);
    assert_eq!(persisted.last_payment_error, None);
    assert_eq!(persisted.last_payment_failed_at, 0);
    assert_eq!(persisted.next_attempt, 0);
    assert_eq!(persisted.state_version, 5);
    assert_eq!(
        persisted.pending_payment.map(|pending| pending.txid),
        Some(txid)
    );
}

#[tokio::test]
async fn daemon_retry_request_resets_only_matching_session_and_ledger_debt() {
    let directory = tempfile::tempdir().unwrap();
    let journal_path = directory.path().join("incentive-journal.jsonl");
    let ledger_path = directory.path().join("incentive-ledger.json");
    let info_a = [0xAAu8; 20];
    let info_b = [0xBBu8; 20];
    let epoch = 11u64;
    let now = 1_700_000_000;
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

    let mut ledger = IncentiveLedger {
        next_id: 3,
        reservations: None,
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
                next_attempt_at: now + 300,
                failures: 2,
                ..Default::default()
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
                next_attempt_at: now + 300,
                failures: 3,
                ..Default::default()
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
                next_attempt_at: now + 300,
                failures: 1,
                ..Default::default()
            },
        ],
    };
    ledger.save(&ledger_path).unwrap();

    let mut state = RpcAppState::new();
    state.incentive_ledger_path = Some(ledger_path.clone());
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

    let concrete = Arc::new(JsonlJournal::open(&journal_path).unwrap());
    let journal: Arc<dyn IncentiveJournal> = concrete.clone();
    let (ledger_changed, journal_durable) = drain_retry_requests(
        &state.incentive_retry_requests,
        &state.torrent_sessions,
        &journal,
        &mut ledger,
    )
    .await;
    assert!(ledger_changed);
    assert!(journal_durable);
    assert!(state.incentive_retry_requests.lock().unwrap().is_empty());

    {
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
        assert!(!a1.payment_in_flight);
        assert_eq!(a1.state_version, 11);
        let a2 = &sessions
            .get_session(&session_a_id)
            .unwrap()
            .incentive_accounts["VPeerA2"];
        assert_eq!(a2.failures, 0);
        assert_eq!(a2.next_attempt, 0);
        assert_eq!(a2.last_payment_error, None);
        assert_eq!(a2.last_payment_failed_at, 0);
        assert_eq!(a2.unpaid_satoshis, MIN_PAYMENT_SATS);
        assert!(a2.payment_in_flight);
        assert!(a2.pending_payment.is_none());
        assert_eq!(a2.state_version, 21);
        let b = &sessions
            .get_session(&session_b_id)
            .unwrap()
            .incentive_accounts["VPeerB"];
        assert_eq!(b.failures, 3);
        assert_eq!(b.next_attempt, now + 120);
        assert_eq!(b.last_payment_error.as_deref(), Some("peer failure"));
        assert_eq!(b.last_payment_failed_at, now);
        assert_eq!(b.unpaid_satoshis, MIN_PAYMENT_SATS);
        assert!(!b.payment_in_flight);
        assert_eq!(b.state_version, 30);
    }

    let persisted_a1 = journal_account(&journal_path, info_a, "VPeerA1").unwrap();
    assert_eq!(persisted_a1.failures, 0);
    assert_eq!(persisted_a1.last_payment_error, None);
    assert_eq!(persisted_a1.next_attempt, 0);
    assert_eq!(persisted_a1.state_version, 11);
    assert!(!persisted_a1.payment_in_flight);
    let persisted_a2 = journal_account(&journal_path, info_a, "VPeerA2").unwrap();
    assert_eq!(persisted_a2.failures, 0);
    assert_eq!(persisted_a2.last_payment_error, None);
    assert_eq!(persisted_a2.next_attempt, 0);
    assert_eq!(persisted_a2.state_version, 21);
    assert!(persisted_a2.payment_in_flight);
    assert!(persisted_a2.pending_payment.is_none());
    let persisted_b = journal_account(&journal_path, info_b, "VPeerB").unwrap();
    assert_eq!(persisted_b.failures, 3);
    assert_eq!(
        persisted_b.last_payment_error.as_deref(),
        Some("peer failure")
    );
    assert_eq!(persisted_b.next_attempt, now + 120);
    assert_eq!(persisted_b.state_version, 30);

    let mut emitted_total = 0;
    let per_payment_cap = 10 * MIN_PAYMENT_SATS;
    let budget = 10 * MIN_PAYMENT_SATS;
    let (due_ledger_payments, ledger_due_changed) = select_due_ledger_payments(
        &mut ledger,
        now,
        per_payment_cap,
        budget,
        &mut emitted_total,
    );
    assert!(ledger_due_changed);
    assert_eq!(due_ledger_payments.len(), 1);
    assert_eq!(due_ledger_payments[0].account_key, "ledger\u{0}0");
    assert_eq!(due_ledger_payments[0].amount_satoshis, MIN_PAYMENT_SATS);
    assert_eq!(emitted_total, MIN_PAYMENT_SATS);

    let mut journal_updates = Vec::new();
    let mut due_payments = Vec::new();
    {
        let mut sessions = state.torrent_sessions.write().await;
        let settled = select_due_session_payments(
            &mut sessions,
            now,
            per_payment_cap,
            budget,
            &mut emitted_total,
            &mut journal_updates,
            &mut due_payments,
        );
        assert_eq!(settled, 0);
    }
    assert_eq!(due_payments.len(), 1);
    assert_eq!(
        due_payments[0].account_key,
        format!("{session_a_id}\u{0}VPeerA1")
    );
    assert_eq!(due_payments[0].amount_satoshis, 2 * MIN_PAYMENT_SATS);
    assert_eq!(emitted_total, 3 * MIN_PAYMENT_SATS);
    for (hash, peer, account) in &journal_updates {
        assert!(journal_upsert(&journal, *hash, peer, account.receipt_epoch, account).await);
    }

    ledger.emitted_total = emitted_total;
    ledger.save(&ledger_path).unwrap();
    let saved = IncentiveLedger::load(&ledger_path).unwrap();
    let debt = |id: u64| saved.debts.iter().find(|debt| debt.id == id).unwrap();
    let debt_a1 = debt(0);
    assert_eq!(debt_a1.last_error, None);
    assert_eq!(debt_a1.failures, 0);
    assert_eq!(debt_a1.next_attempt_at, 0);
    assert_eq!(debt_a1.unpaid_satoshis, MIN_PAYMENT_SATS);
    assert!(debt_a1.payment_in_flight);
    assert!(debt_a1.pending_txid.is_none());
    let debt_a2 = debt(1);
    assert_eq!(debt_a2.last_error, None);
    assert_eq!(debt_a2.failures, 0);
    assert_eq!(debt_a2.next_attempt_at, 0);
    assert_eq!(debt_a2.unpaid_satoshis, MIN_PAYMENT_SATS);
    assert_eq!(debt_a2.pending_txid, Some(pending_txid));
    assert_eq!(debt_a2.pending_satoshis, MIN_PAYMENT_SATS / 2);
    assert!(debt_a2.payment_in_flight);
    let debt_b = debt(2);
    assert_eq!(debt_b.last_error.as_deref(), Some("b failure"));
    assert_eq!(debt_b.failures, 1);
    assert_eq!(debt_b.next_attempt_at, now + 300);
    assert_eq!(debt_b.unpaid_satoshis, MIN_PAYMENT_SATS);
    assert_eq!(debt_b.pending_txid, Some([0x33u8; 32]));
    assert!(!debt_b.payment_in_flight);

    {
        let sessions = state.torrent_sessions.read().await;
        let a1 = &sessions
            .get_session(&session_a_id)
            .unwrap()
            .incentive_accounts["VPeerA1"];
        assert!(a1.payment_in_flight);
        assert_eq!(a1.state_version, 12);
        let a2 = &sessions
            .get_session(&session_a_id)
            .unwrap()
            .incentive_accounts["VPeerA2"];
        assert!(a2.payment_in_flight);
        assert_eq!(a2.state_version, 21);
        let b = &sessions
            .get_session(&session_b_id)
            .unwrap()
            .incentive_accounts["VPeerB"];
        assert_eq!(b.state_version, 30);
        assert_eq!(b.failures, 3);
    }
    let persisted_a1 = journal_account(&journal_path, info_a, "VPeerA1").unwrap();
    assert!(persisted_a1.payment_in_flight);
    assert_eq!(persisted_a1.state_version, 12);

    {
        let mut sessions = state.torrent_sessions.write().await;
        let locked_failure = PaymentResult {
            account_key: format!("{session_a_id}\u{0}VPeerA1"),
            amount_satoshis: 2 * MIN_PAYMENT_SATS,
            success: false,
            txid: None,
            error: Some("wallet locked; insufficient funds".into()),
        };
        let (updates, completed) = apply_session_payment_results(
            &mut sessions,
            &[locked_failure],
            now + 10,
            &mut emitted_total,
        );
        assert_eq!(completed.len(), 1);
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
        assert_eq!(a1.state_version, 13);
        assert_eq!(updates.len(), 1);
    }
    assert_eq!(emitted_total, MIN_PAYMENT_SATS);

    let failed_debt = PaymentResult {
        account_key: "ledger\u{0}0".into(),
        amount_satoshis: MIN_PAYMENT_SATS,
        success: false,
        txid: None,
        error: Some("insufficient funds".into()),
    };
    let (changed, completed) = apply_ledger_payment_results(
        &mut ledger,
        &[failed_debt],
        now + 10,
        &mut emitted_total,
        RetryPolicy::Daemon,
    );
    assert!(changed);
    assert_eq!(completed, vec!["ledger\u{0}0".to_string()]);
    assert_eq!(emitted_total, 0);
    let debt = ledger.debt_mut(0).unwrap();
    assert_eq!(debt.last_error.as_deref(), Some("insufficient funds"));
    assert_eq!(debt.failures, 1);
    assert_eq!(debt.next_attempt_at, now + 15);
    assert!(!debt.payment_in_flight);
    assert_eq!(debt.unpaid_satoshis, MIN_PAYMENT_SATS);
}
