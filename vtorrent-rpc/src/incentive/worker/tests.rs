use super::*;
use crate::incentive::ledger::IncentiveDebt;
use vtorrent_torrent::incentive::MIN_PAYMENT_SATS;
use vtorrent_torrent::metainfo::{Metainfo, TorrentFile};
use vtorrent_torrent::session::TorrentSession;

mod interruptions;
mod ownership;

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
        RetryPolicy::Desktop,
    )
    .await
}

#[tokio::test]
async fn wallet_lock_cancels_preparation_after_the_key_was_copied() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("incentive-ledger.json");
    let state = RpcAppState::new();
    let key = vtorrent_core::keys::PrivateKey::from_bytes(rand::random(), true).unwrap();
    let address = vtorrent_wallet::tx_builder::pubkey_to_vtorrent_address(
        &key.public_key().unwrap().serialize(),
    )
    .unwrap();
    let mut chain = vtorrent_node::chain::Chain::new_regtest().unwrap();
    chain.mint_to_address(&address, 100_000_000).unwrap();
    *state.chain.lock().await = chain;
    *state.wallet_change_address.write().await = Some(address);
    *state.wallet_wif.write().await = Some(key.to_wif(198).into());
    let peer = "VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k";
    let mut account = PeerBandwidthAccount::new(peer.into());
    account.unpaid_satoshis = MIN_PAYMENT_SATS;
    let mut ledger = IncentiveLedger::default();
    ledger.add_account(&[23; 20], peer, &account);
    ledger.save(&path).unwrap();
    let worker = start_for_test(&state, dir.path()).await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        // Tokio hands the lock directly to the queued preparer. Cancel before
        // yielding the single-threaded runtime back to it.
        while let Ok(pool) = state.mempool.try_lock() {
            tokio::task::yield_now().await;
            drop(pool);
        }
    })
    .await
    .unwrap();
    assert_eq!(
        IncentiveLedger::load(&path).unwrap().emitted_total,
        MIN_PAYMENT_SATS
    );
    state.incentive_cancel.cancel();
    state.lock_wallet().await;
    assert!(shutdown(worker).await);
    assert!(state.mempool.lock().await.get_transactions().is_empty());
    assert!(
        IntentStore::open(&dir.path().join("incentive-payment-intents.json"))
            .unwrap()
            .list()
            .is_empty()
    );
    let saved = IncentiveLedger::load(&path).unwrap();
    assert_eq!(saved.emitted_total, 0);
    assert_eq!(saved.debts[0].unpaid_satoshis, MIN_PAYMENT_SATS);
}

async fn funded_daemon_wallet_fixture() -> (
    tempfile::TempDir,
    RpcAppState,
    std::path::PathBuf,
    std::path::PathBuf,
) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("incentive-ledger.json");
    let intents = dir.path().join("incentive-payment-intents.json");
    let state = RpcAppState::new();
    let key = vtorrent_core::keys::PrivateKey::from_bytes(rand::random(), true).unwrap();
    let address = vtorrent_wallet::tx_builder::pubkey_to_vtorrent_address(
        &key.public_key().unwrap().serialize(),
    )
    .unwrap();
    let wif = key.to_wif(198);
    let mut chain = vtorrent_node::chain::Chain::new_regtest().unwrap();
    chain.mint_to_address(&address, 100_000_000).unwrap();
    *state.chain.lock().await = chain;
    *state.wallet_wif.write().await = Some(wif.clone().into());
    *state.wallet_change_address.write().await = Some(address);
    *state.wallet_unlock_expiry.write().await = Some(0);
    let wallet_data = crate::handlers::HotWalletData {
        version: 3,
        wif: zeroize::Zeroizing::new(wif.clone()),
        pq_seed: Some(zeroize::Zeroizing::new(hex::encode(
            crate::handlers::derive_hot_wallet_pq_seed(&wif),
        ))),
        otp_secret: None,
        last_totp_step: None,
        chat_secrets: Default::default(),
        watch_only: Vec::new(),
        watch_only_xpubs: Vec::new(),
        extra_keys: Vec::new(),
    };
    let plaintext = zeroize::Zeroizing::new(serde_json::to_vec(&wallet_data).unwrap());
    *state.wallet_encrypted.write().await =
        Some(vtorrent_wallet::encryption::encrypt_wallet(&plaintext, "pass").unwrap());
    let peer = "VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k";
    let mut account = PeerBandwidthAccount::new(peer.into());
    account.unpaid_satoshis = MIN_PAYMENT_SATS;
    let mut ledger = IncentiveLedger::default();
    ledger.add_account(&[23; 20], peer, &account);
    ledger.save(&path).unwrap();
    (dir, state, path, intents)
}

async fn wait_for_reservation_charge(path: &Path, expected: u64) {
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            if IncentiveLedger::load(path).unwrap().emitted_total == expected {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("payment reservation was not charged");
}

#[tokio::test]
async fn daemon_wallet_lock_cancels_unsigned_preparation_and_unlock_resumes() {
    let (dir, state, path, intents) = funded_daemon_wallet_fixture().await;
    let chain_guard = state.chain.lock().await;
    let worker = start(
        &state,
        dir.path(),
        DEFAULT_INCENTIVE_BUDGET_SATS,
        DEFAULT_INCENTIVE_PAYMENT_CAP_SATS,
        RetryPolicy::Daemon,
    )
    .await
    .unwrap();
    wait_for_reservation_charge(&path, MIN_PAYMENT_SATS).await;
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    state.lock_wallet().await;
    assert!(state.incentive_lock_cancel.read().await.is_cancelled());
    drop(chain_guard);
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert!(
        IntentStore::open(&intents).unwrap().list().is_empty(),
        "locked wallet must cancel unsigned preparation before intent persistence"
    );
    assert!(state.mempool.lock().await.get_transactions().is_empty());
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            if IncentiveLedger::load(&path).unwrap().emitted_total == 0 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("cancelled payment reservation was not released");
    assert!(IntentStore::open(&intents).unwrap().list().is_empty());
    assert!(state.mempool.lock().await.get_transactions().is_empty());
    crate::handlers::unlock_with_passphrase(&state, "pass", None, 0)
        .await
        .unwrap();
    assert!(!state.incentive_lock_cancel.read().await.is_cancelled());
    state
        .incentive_retry_requests
        .lock()
        .unwrap()
        .push([23; 20]);
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            if !state.mempool.lock().await.get_transactions().is_empty() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("unlock did not restore incentive payment preparation");
    assert_eq!(IntentStore::open(&intents).unwrap().list().len(), 1);
    state.lock_wallet().await;
    assert_eq!(
        IntentStore::open(&intents).unwrap().list().len(),
        1,
        "lock must preserve already persisted signed payment intents"
    );
    assert!(!state.mempool.lock().await.get_transactions().is_empty());
    assert!(shutdown(worker).await);
}

#[tokio::test]
async fn daemon_wallet_expiry_cancels_unsigned_preparation_before_admission() {
    let (dir, state, path, intents) = funded_daemon_wallet_fixture().await;
    let chain_guard = state.chain.lock().await;
    let worker = start(
        &state,
        dir.path(),
        DEFAULT_INCENTIVE_BUDGET_SATS,
        DEFAULT_INCENTIVE_PAYMENT_CAP_SATS,
        RetryPolicy::Daemon,
    )
    .await
    .unwrap();
    wait_for_reservation_charge(&path, MIN_PAYMENT_SATS).await;
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    *state.wallet_unlock_expiry.write().await = Some(vtorrent_core::time::now_secs());
    drop(chain_guard);
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            if IncentiveLedger::load(&path).unwrap().emitted_total == 0
                && state.wallet_wif.read().await.is_none()
                && state.incentive_lock_cancel.read().await.is_cancelled()
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("expiry did not cancel unsigned preparation and release its reservation");
    assert!(IntentStore::open(&intents).unwrap().list().is_empty());
    assert!(state.mempool.lock().await.get_transactions().is_empty());
    assert!(state.wallet_change_address.read().await.is_none());
    assert!(shutdown(worker).await);
}

#[tokio::test]
async fn pending_payment_survives_restart() {
    use vtorrent_node::chain::Chain;
    let cap = MIN_PAYMENT_SATS;
    let peer = "VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k";
    for (live, policy) in [
        (true, RetryPolicy::Desktop),
        (false, RetryPolicy::Daemon),
        (false, RetryPolicy::Desktop),
        (true, RetryPolicy::Daemon),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("incentive-ledger.json");
        let intents = dir.path().join("incentive-payment-intents.json");
        let mut state = RpcAppState::new();
        let (submit, receiver) = mpsc::channel(1);
        drop(receiver);
        state.tx_submit = Some(submit);
        let key = vtorrent_core::keys::PrivateKey::from_bytes(rand::random(), true).unwrap();
        let address = vtorrent_wallet::tx_builder::pubkey_to_vtorrent_address(
            &key.public_key().unwrap().serialize(),
        )
        .unwrap();
        let mut chain = Chain::new_regtest().unwrap();
        chain.mint_to_address(&address, 100_000_000).unwrap();
        *state.chain.lock().await = chain;
        *state.wallet_change_address.write().await = Some(address.clone());
        *state.wallet_wif.write().await = Some(key.to_wif(198).into());
        let hash = [23; 20];
        let mut account = PeerBandwidthAccount::new(peer.into());
        account.unpaid_satoshis = 3 * cap;
        if live {
            let mut s = TorrentSession::new(test_metainfo(hash), address.clone());
            s.incentive_accounts.insert(peer.into(), account);
            state.torrent_sessions.write().await.add_session(s).unwrap();
        } else {
            let mut ledger = IncentiveLedger::default();
            ledger.add_account(&hash, peer, &account);
            ledger.save(&path).unwrap();
        }
        let worker = start(&state, dir.path(), cap, cap, policy).await.unwrap();
        let tx = tokio::time::timeout(std::time::Duration::from_secs(3), async {
            loop {
                if let Some(tx) = state.mempool.lock().await.get_transactions().pop() {
                    break tx;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("no payment admitted");
        shutdown(worker).await;
        let id = tx.txid();
        let saved = IntentStore::open(&intents).unwrap().list();
        assert_eq!(
            saved.len(),
            1,
            "pending payment must survive shutdown (live={live})"
        );
        assert_eq!(saved[0].txid, id);
        let mut corrupt = saved[0].clone();
        corrupt.txid[0] ^= 1;
        assert!(corrupt.transaction().is_err());
        let mut mismatched = saved[0].clone();
        mismatched.amount_satoshis += 1;
        assert!(mismatched.transaction().is_err());
        let mut next = RpcAppState::new();
        next.chain = state.chain.clone();
        drop(state);
        if live {
            let mut disk: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            disk["reservations"] = serde_json::json!({(saved[0].identity()): cap});
            std::fs::write(&path, serde_json::to_vec(&disk).unwrap()).unwrap();
        }
        for _ in 0..2 {
            let worker = start(&next, dir.path(), cap, cap, policy).await.unwrap();
            shutdown(worker).await;
            let ledger = IncentiveLedger::load(&path).unwrap();
            assert_eq!(ledger.emitted_total, cap);
            assert_eq!(ledger.debts[0].pending_txid, Some(id));
            let mut pool = next.mempool.lock().await;
            assert_eq!(pool.get_transactions().len(), 1);
            assert!(pool.get_transaction(&id).is_some());
            pool.remove_transaction(&id);
        }
        {
            let mut chain = next.chain.lock().await;
            let mut block = chain.get_block_at_height_owned(1).unwrap();
            let prev = chain.best_hash().unwrap();
            block.header.prev_block_hash = prev;
            block.header.stake_modifier = vtorrent_node::consensus::compute_stake_modifier(
                block.header.stake_modifier,
                &prev,
            );
            block.header.timestamp += 1;
            block.transactions[0].lock_time = 2;
            block.transactions[0].outputs[0].value = 1;
            block.transactions.push(tx);
            block.header.merkle_root = block.compute_merkle_root();
            chain.add_block(block).unwrap();
            for _ in 0..4 {
                chain.mint_to_address(peer, 1).unwrap();
            }
        }
        let worker = start(&next, dir.path(), cap, cap, policy).await.unwrap();
        shutdown(worker).await;
        assert_eq!(IntentStore::open(&intents).unwrap().list().len(), 1);
        assert_eq!(
            IncentiveLedger::load(&path).unwrap().debts[0].unpaid_satoshis,
            3 * cap
        );
        next.chain.lock().await.mint_to_address(peer, 1).unwrap();
        for pass in 0..2 {
            if pass == 1 {
                IntentStore::open(&intents)
                    .unwrap()
                    .put(saved[0].clone())
                    .unwrap();
            }
            let worker = start(&next, dir.path(), cap, cap, policy).await.unwrap();
            shutdown(worker).await;
            let ledger = IncentiveLedger::load(&path).unwrap();
            assert_eq!(ledger.debts[0].unpaid_satoshis, 2 * cap);
            assert!(ledger.debts[0].pending_txid.is_none());
            assert_eq!(ledger.emitted_total, cap);
            assert!(IntentStore::open(&intents).unwrap().list().is_empty());
        }
    }
}

#[tokio::test]
async fn a_live_account_and_ledger_cannot_both_pay_the_same_epoch() {
    let dir = tempfile::tempdir().unwrap();
    let state = RpcAppState::new();
    let mut ledger = IncentiveLedger::default();
    let mut account = PeerBandwidthAccount::new("VPeer".into());
    account.unpaid_satoshis = MIN_PAYMENT_SATS;
    ledger.add_account(&[1; 20], "VPeer", &account);
    ledger
        .save(&dir.path().join("incentive-ledger.json"))
        .unwrap();
    let mut s = TorrentSession::new(test_metainfo([1; 20]), "VWallet".into());
    s.incentive_accounts.insert("VPeer".into(), account);
    state.torrent_sessions.write().await.add_session(s).unwrap();
    assert!(start_for_test(&state, dir.path()).await.is_err());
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
    let ledger = IncentiveLedger::load(&directory.path().join("incentive-ledger.json")).unwrap();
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
async fn timeout_releases_only_unused_principal() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("incentive-ledger.json");
    let journal = dir.path().join("incentive-journal.jsonl");
    let state = RpcAppState::new();
    let staking = state.staking_address.write().await;
    let mut ledger = IncentiveLedger::default();
    let mut account = PeerBandwidthAccount::new("VPeer".into());
    account.unpaid_satoshis = 80_000;
    ledger.add_account(&[1; 20], "VPeer", &account);
    let mut s = TorrentSession::new(test_metainfo([2; 20]), "VWallet".into());
    s.incentive_accounts.insert("VPeer".into(), account.clone());
    state.torrent_sessions.write().await.add_session(s).unwrap();
    account.record_payment_broadcast([9; 32], 23_000);
    ledger.add_account(&[3; 20], "VPeer", &account);
    ledger.emitted_total = 41_000 + 23_000;
    ledger.save(&path).unwrap();
    let worker = start(&state, dir.path(), 101_000, 25_000, RetryPolicy::Desktop)
        .await
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while IncentiveLedger::load(&path).unwrap().emitted_total != 101_000 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    tokio::time::pause();
    shutdown(worker).await;
    tokio::time::resume();
    drop(staking);
    let next = RpcAppState::new();
    assert_eq!(
        JsonlJournal::open(&journal).unwrap().emitted_total(),
        101_000
    );
    let tmp = path.with_extension("json.tmp");
    std::fs::create_dir(&tmp).unwrap();
    assert!(start_for_test(&next, dir.path()).await.is_err());
    assert_eq!(
        JsonlJournal::open(&journal).unwrap().emitted_total(),
        64_000
    );
    assert_eq!(IncentiveLedger::load(&path).unwrap().emitted_total, 101_000);
    std::fs::remove_dir(tmp).unwrap();
    for _ in 0..2 {
        let worker = start(&next, dir.path(), 101_000, 14_000, RetryPolicy::Daemon)
            .await
            .unwrap();
        shutdown(worker).await;
        let mut ledger = IncentiveLedger::load(&path).unwrap();
        assert_eq!(ledger.emitted_total, 64_000);
        assert_eq!(
            JsonlJournal::open(&journal).unwrap().emitted_total(),
            64_000
        );
        assert_eq!(ledger.debts.len(), 3);
        assert_eq!(ledger.debts[1].pending_txid, Some([9; 32]));
        let mut total = ledger.emitted_total;
        let (due, _) = select_due_ledger_payments(&mut ledger, 1, 14_000, 101_000, &mut total);
        assert_eq!(due.len(), 2);
        assert_eq!(total, 92_000);
    }
}

#[tokio::test]
async fn interrupted_budget_increase_and_invalid_reservations() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("incentive-ledger.json");
    let mut ledger = IncentiveLedger::default();
    let mut account = PeerBandwidthAccount::new("VPeer".into());
    account.unpaid_satoshis = 70_000;
    account.payment_in_flight = true;
    ledger.add_account(&[1; 20], "VPeer", &account);
    let journal = dir.path().join("incentive-journal.jsonl");
    JsonlJournal::open(&journal)
        .unwrap()
        .set_emitted_total(64_000)
        .unwrap();
    ledger.emitted_total = 79_000;
    let state = RpcAppState::new();
    for (identity, amount, valid) in [
        ("wrong".to_string(), 15_000, false),
        (ledger.debts[0].key.clone(), 81_000, false),
        (ledger.debts[0].key.clone(), 15_000, true),
    ] {
        ledger.reservations = Some([(identity, amount)].into());
        ledger.save(&path).unwrap();
        let result = start(&state, dir.path(), 0, 0, RetryPolicy::Desktop).await;
        if valid {
            shutdown(result.unwrap()).await;
            assert_eq!(IncentiveLedger::load(&path).unwrap().emitted_total, 64_000);
        } else {
            assert!(result.is_err());
            assert_eq!(IncentiveLedger::load(&path).unwrap().emitted_total, 79_000);
        }
    }
}

#[tokio::test]
async fn uncertain_legacy_charge_survives_manual_retry_and_allows_unrelated_payments() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("incentive-ledger.json");
    let state = RpcAppState::new();
    let mut ledger = IncentiveLedger::default();
    let mut account = PeerBandwidthAccount::new("VPeer".into());
    account.unpaid_satoshis = 70_000;
    ledger.add_account(&[2; 20], "VPeer", &account);
    account.payment_in_flight = true;
    ledger.add_account(&[1; 20], "VPeer", &account);
    ledger.emitted_total = 30_000;
    ledger.save(&path).unwrap();
    for _ in 0..2 {
        let worker = start(&state, dir.path(), 0, 50_000, RetryPolicy::Daemon)
            .await
            .unwrap();
        shutdown(worker).await;
        let mut recovered = IncentiveLedger::load(&path).unwrap();
        state.incentive_retry_requests.lock().unwrap().push([1; 20]);
        let journal =
            Arc::new(JsonlJournal::open(&dir.path().join("incentive-journal.jsonl")).unwrap());
        drain_retry_requests(
            &state.incentive_retry_requests,
            &state.torrent_sessions,
            &journal,
            &mut recovered,
        )
        .await;
        assert_eq!(recovered.emitted_total, 30_000);
        assert!(recovered.debts[1].review_required);
        assert!(recovered.debts[1].last_error.is_some());
        let mut total = recovered.emitted_total;
        let (due, _) = select_due_ledger_payments(&mut recovered, 1, 12_000, 80_000, &mut total);
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].info_hash, [2; 20]);
        assert_eq!(total, 42_000);
    }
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
            if sessions.get_session(&id).unwrap().incentive_accounts["VPeer"].payment_in_flight {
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
    let ledger = IncentiveLedger::load(&directory.path().join("incentive-ledger.json")).unwrap();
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
    let journal = Arc::new(JsonlJournal::open(&journal_path).unwrap());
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
    for update in updates {
        assert!(journal_upsert(&journal, update).await);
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
    for update in updates {
        assert!(journal_upsert(&journal, update).await);
    }
    let persisted = journal_account_from_disk(&journal_path, info_hash, "VPeer").unwrap();
    assert_eq!(
        persisted.get("last_payment_error"),
        Some(&serde_json::Value::Null)
    );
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

#[test]
fn disputed_payment_preserves_signed_earnings() {
    use vtorrent_core::receipt::BandwidthReceipt;
    const MIB: u64 = 1024 * 1024;
    let mut sessions = SessionManager::new();
    let mut session = TorrentSession::new(test_metainfo([9; 20]), "VLocal".into());
    let mut account = PeerBandwidthAccount::new("VPeer".into());
    account.peer_epoch = Some(7);
    account.record_upload(MIB);
    account.record_download(MIB);
    let receipt = BandwidthReceipt {
        info_hash: [9; 20],
        window_start: 0,
        window_end: 300,
        uploaded_by_me: 2 * MIB,
        downloaded_by_me: MIB / 2,
        peer: "VLocal".into(),
        signer: "VPeer".into(),
        settlement_id: 1,
        epoch: 7,
    };
    assert!(account.record_receipt(receipt));
    assert!(account.agreed_owed().is_none());
    session.incentive_accounts.insert("VPeer".into(), account);
    let session_id = sessions.add_session(session).unwrap();
    let mut emitted_total = 0;
    let mut updates = Vec::new();
    let mut due = Vec::new();
    let settled = select_due_session_payments(
        &mut sessions,
        1_700_000_000,
        MIN_PAYMENT_SATS,
        MIN_PAYMENT_SATS,
        &mut emitted_total,
        &mut updates,
        &mut due,
    );
    assert_eq!(settled, 0);
    assert!(due.is_empty());
    assert_eq!(updates.len(), 1);
    assert_eq!(updates[0].0, [9; 20]);
    let updated = &sessions
        .get_session(&session_id)
        .unwrap()
        .incentive_accounts["VPeer"];
    assert_eq!(updated.total_earned_satoshis, 24_414);
    assert_eq!(updated.bytes_uploaded, MIB / 2);
    assert_eq!(updated.unpaid_satoshis, 0);
    assert!(updated.peer_receipt.is_none());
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
        reservations: None,
        emitted_total: MIN_PAYMENT_SATS + MIN_PAYMENT_SATS / 2,
        debts: vec![
            IncentiveDebt {
                id: 0,
                key: format!("{}:VPeerA1:10", hex::encode(info_a)),
                peer_address: "VPeerA1".into(),
                unpaid_satoshis: MIN_PAYMENT_SATS,
                pending_txid: None,
                pending_satoshis: 0,
                payment_in_flight: false,
                last_error: Some("old failure".into()),
                last_attempt_at: now - 10,
                next_attempt_at: now + 300,
                ..Default::default()
            },
            IncentiveDebt {
                id: 1,
                key: format!("{}:VPeerA2:10", hex::encode(info_a)),
                peer_address: "VPeerA2".into(),
                unpaid_satoshis: MIN_PAYMENT_SATS,
                pending_txid: Some(pending_txid),
                pending_satoshis: MIN_PAYMENT_SATS / 2,
                payment_in_flight: true,
                last_error: Some("pending failure".into()),
                last_attempt_at: now - 5,
                next_attempt_at: now + 300,
                ..Default::default()
            },
            IncentiveDebt {
                id: 2,
                key: format!("{}:VPeerB:10", hex::encode(info_b)),
                peer_address: "VPeerB".into(),
                unpaid_satoshis: MIN_PAYMENT_SATS,
                pending_txid: Some([0x33u8; 32]),
                pending_satoshis: MIN_PAYMENT_SATS,
                payment_in_flight: false,
                last_error: Some("b failure".into()),
                last_attempt_at: now - 20,
                next_attempt_at: now + 300,
                ..Default::default()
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
        if IncentiveLedger::load(&ledger_path).unwrap().debts[0].payment_in_flight
            && journal_a1.is_some_and(|account| {
                account["payment_in_flight"] == true
                    && account["failures"] == 0
                    && account["next_attempt"] == 0
            })
        {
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
        reservations: None,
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
            ..Default::default()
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
        reservations: None,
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
            ..Default::default()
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
        reservations: None,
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
            ..Default::default()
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
    let (changed, completed) = apply_ledger_payment_results(
        &mut ledger,
        &[failure],
        now,
        &mut emitted_total,
        RetryPolicy::Desktop,
    );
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
    apply_ledger_payment_results(
        &mut ledger,
        &[no_error],
        now,
        &mut emitted_total,
        RetryPolicy::Desktop,
    );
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
    apply_ledger_payment_results(
        &mut ledger,
        &[long_failure],
        now,
        &mut emitted_total,
        RetryPolicy::Desktop,
    );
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
    apply_ledger_payment_results(
        &mut ledger,
        &[success],
        now,
        &mut untouched_emitted,
        RetryPolicy::Desktop,
    );
    let debt = ledger.debt_mut(7).unwrap();
    assert_eq!(debt.last_error, None);
    assert_eq!(debt.next_attempt_at, 0);
    assert_eq!(debt.pending_txid, Some(txid));
    assert_eq!(debt.pending_satoshis, MIN_PAYMENT_SATS);
    assert_eq!(debt.last_attempt_at, now);
    assert!(!debt.payment_in_flight);
    assert_eq!(untouched_emitted, 123);
}
