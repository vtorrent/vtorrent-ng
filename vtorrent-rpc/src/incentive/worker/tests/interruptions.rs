use super::*;
use std::time::Duration;

#[tokio::test]
async fn duplicate_live_epochs_cannot_source_a_payment_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let state = RpcAppState::new();
    let mut account = PeerBandwidthAccount::new("VPeer".into());
    account.unpaid_satoshis = MIN_PAYMENT_SATS;
    for _ in 0..2 {
        let mut session = TorrentSession::new(test_metainfo([2; 20]), "VWallet".into());
        session
            .incentive_accounts
            .insert("VPeer".into(), account.clone());
        state
            .torrent_sessions
            .write()
            .await
            .add_session(session)
            .unwrap();
    }
    assert!(start_for_test(&state, dir.path()).await.is_err());
}

#[tokio::test]
async fn a_live_account_cannot_hide_a_different_durable_payment() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("incentive-journal.jsonl");
    let state = RpcAppState::new();
    let mut account = PeerBandwidthAccount::new("VPeer".into());
    account.unpaid_satoshis = MIN_PAYMENT_SATS;
    let mut session = TorrentSession::new(test_metainfo([2; 20]), "VWallet".into());
    session
        .incentive_accounts
        .insert("VPeer".into(), account.clone());
    state
        .torrent_sessions
        .write()
        .await
        .add_session(session)
        .unwrap();
    account.record_payment_broadcast([5; 32], MIN_PAYMENT_SATS);
    JsonlJournal::open(&path)
        .unwrap()
        .upsert([2; 20], "VPeer", account.receipt_epoch, &account)
        .unwrap();
    assert!(start_for_test(&state, dir.path()).await.is_err());
    let saved = JsonlJournal::open(&path).unwrap();
    assert_eq!(
        saved.accounts()[0].account.pending_payment.unwrap().txid,
        [5; 32]
    );
}

#[tokio::test]
async fn stop_during_retry_prevents_new_reservations() {
    let dir = tempfile::tempdir().unwrap();
    let state = RpcAppState::new();
    let path = dir.path().join("incentive-ledger.json");
    let mut ledger = IncentiveLedger::default();
    let mut account = PeerBandwidthAccount::new("VPeer".into());
    account.unpaid_satoshis = MIN_PAYMENT_SATS;
    ledger.add_account(&[1; 20], "VPeer", &account);
    ledger.save(&path).unwrap();
    state.incentive_retry_requests.lock().unwrap().push([1; 20]);
    let mut worker = start_for_test(&state, dir.path()).await.unwrap();
    let sessions = state.torrent_sessions.read().await;
    tokio::time::timeout(Duration::from_secs(3), async {
        while !state.incentive_retry_requests.lock().unwrap().is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    worker.request_stop();
    drop(sessions);
    assert!(shutdown(worker).await);
    assert!(!state.incentive_cancel.is_cancelled());
    let saved = IncentiveLedger::load(&path).unwrap();
    assert_eq!(saved.debts[0].failures, 0, "attempt started after stop");
    assert_eq!(saved.emitted_total, 0);
}

fn single_writer_runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap()
}

async fn pause_reservation_write(
    state: &RpcAppState,
    dir: &Path,
) -> (String, IncentiveShutdown, std::sync::mpsc::Sender<()>) {
    let mut account = PeerBandwidthAccount::new("VPeer".into());
    account.unpaid_satoshis = MIN_PAYMENT_SATS;
    let mut session = TorrentSession::new(test_metainfo([2; 20]), "VWallet".into());
    session.incentive_accounts.insert("VPeer".into(), account);
    let id = state
        .torrent_sessions
        .write()
        .await
        .add_session(session)
        .unwrap();
    let worker = start_for_test(state, dir).await.unwrap();
    let (send, recv) = std::sync::mpsc::channel();
    tokio::task::spawn_blocking(move || recv.recv_timeout(Duration::from_secs(10)));
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let sessions = state.torrent_sessions.read().await;
            if sessions.get_session(&id).unwrap().incentive_accounts["VPeer"].payment_in_flight {
                return;
            }
            drop(sessions);
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    (id, worker, send)
}

#[test]
fn shutdown_joins_admitted_writes_even_after_payment_timeout() {
    single_writer_runtime().block_on(async {
        let dir = tempfile::tempdir().unwrap();
        let state = RpcAppState::new();
        let (_, worker, release) = pause_reservation_write(&state, dir.path()).await;
        tokio::time::pause();
        let mut stop = Box::pin(shutdown(worker));
        tokio::select! {
            biased;
            _ = &mut stop => panic!("shutdown lost the pending payment"),
            _ = tokio::task::yield_now() => (),
        }
        tokio::time::advance(Duration::from_secs(16)).await;
        tokio::time::resume();
        assert!(
            tokio::time::timeout(Duration::from_millis(100), &mut stop)
                .await
                .is_err(),
            "a queued write can escape the old node"
        );
        release.send(()).unwrap();
        assert!(!stop.await);
        let path = dir.path().join("incentive-journal.jsonl");
        let saved = JsonlJournal::open(&path).unwrap();
        assert_eq!(saved.accounts().len(), 1);
        assert_eq!(
            saved.accounts()[0].account.unpaid_satoshis,
            MIN_PAYMENT_SATS
        );
        assert_eq!(saved.emitted_total(), 0);
    });
}

#[test]
fn newer_receipt_preserves_reservation_and_payment_result() {
    single_writer_runtime().block_on(async {
        let dir = tempfile::tempdir().unwrap();
        let state = RpcAppState::new();
        let (id, worker, release) = pause_reservation_write(&state, dir.path()).await;
        let mut sessions = state.torrent_sessions.write().await;
        let journal = sessions.journal().unwrap();
        let account = sessions
            .get_session_mut(&id)
            .unwrap()
            .incentive_accounts
            .get_mut("VPeer")
            .unwrap();
        account.record_upload(1024);
        assert!(
            account.record_receipt(vtorrent_core::receipt::BandwidthReceipt {
                info_hash: [2; 20],
                window_start: 0,
                window_end: 300,
                uploaded_by_me: 0,
                downloaded_by_me: 1024,
                peer: "VWallet".into(),
                signer: "VPeer".into(),
                settlement_id: 1,
                epoch: 8,
            })
        );
        assert!(journal
            .upsert([2; 20], "VPeer", account.receipt_epoch, account)
            .unwrap());
        drop(sessions);
        release.send(()).unwrap();
        assert!(
            shutdown(worker).await,
            "a concurrent receipt stopped settlement"
        );
        let path = dir.path().join("incentive-journal.jsonl");
        let journal = JsonlJournal::open(&path).unwrap();
        let saved = &journal.accounts()[0].account;
        assert_eq!(saved.last_receipt_id, 1);
        assert_eq!(saved.failures, 1, "locked wallet should fail one attempt");
        assert!(!saved.payment_in_flight);
        assert_eq!(saved.unpaid_satoshis, MIN_PAYMENT_SATS);
        assert_eq!(journal.emitted_total(), 0);
    });
}

#[test]
fn conflicting_durable_record_cannot_authorize_a_payment() {
    conflicting_record(false);
}

#[test]
fn a_later_live_receipt_cannot_replace_a_conflicting_durable_payment() {
    conflicting_record(true);
}

fn conflicting_record(advance_live: bool) {
    single_writer_runtime().block_on(async {
        let dir = tempfile::tempdir().unwrap();
        let state = RpcAppState::new();
        let (id, worker, release) = pause_reservation_write(&state, dir.path()).await;
        let mut sessions = state.torrent_sessions.write().await;
        let journal = sessions.journal().unwrap();
        let account = sessions
            .get_session_mut(&id)
            .unwrap()
            .incentive_accounts
            .get_mut("VPeer")
            .unwrap();
        let mut other = account.clone();
        other.record_payment_broadcast([5; 32], MIN_PAYMENT_SATS);
        assert!(journal
            .upsert([2; 20], "VPeer", other.receipt_epoch, &other)
            .unwrap());
        if advance_live {
            assert!(
                account.record_receipt(vtorrent_core::receipt::BandwidthReceipt {
                    info_hash: [2; 20],
                    window_start: 0,
                    window_end: 300,
                    uploaded_by_me: 0,
                    downloaded_by_me: 0,
                    peer: "VWallet".into(),
                    signer: "VPeer".into(),
                    settlement_id: 1,
                    epoch: 8,
                })
            );
            assert_eq!(account.state_version, other.state_version);
        }
        drop(sessions);
        release.send(()).unwrap();
        assert!(!shutdown(worker).await);
        let path = dir.path().join("incentive-journal.jsonl");
        let saved = JsonlJournal::open(&path).unwrap();
        assert_eq!(
            saved.accounts()[0].account.pending_payment.unwrap().txid,
            [5; 32]
        );
        assert_eq!(saved.emitted_total(), 0);
    });
}
