use super::*;

fn open_fixture(
    seed: [u8; 64],
    network: bitcoin::Network,
    path: PathBuf,
) -> std::io::Result<BtcWallet> {
    if !path.exists() {
        UtxoSet::new().save(&path)?;
    }
    BtcWallet::with_persistence(seed, network, path)
}

#[test]
fn reorg_fork_point_is_common_ancestor() {
    use bitcoin::blockdata::block::{Header, Version};
    use bitcoin::{BlockHash, CompactTarget, TxMerkleNode};

    fn make_header(prev: [u8; 32], nonce: u32) -> Header {
        let bits = CompactTarget::from_consensus(0x207fffff);
        let mut nonce = nonce;
        loop {
            let header = Header {
                version: Version::ONE,
                prev_blockhash: BlockHash::from_byte_array(prev),
                merkle_root: TxMerkleNode::all_zeros(),
                time: 1_700_000_000 + nonce,
                bits,
                nonce,
            };
            if header.validate_pow(bits.into()).is_ok() {
                return header;
            }
            nonce += 1;
        }
    }

    let mut chain = HeaderChain::unanchored_for_tests();
    let h0 = make_header([0u8; 32], 0);
    let h0_hash = h0.block_hash().to_byte_array();
    chain
        .add_header(&bitcoin::consensus::encode::serialize(&h0), 0)
        .unwrap();
    let h1 = make_header(h0_hash, 1);
    let h1_hash = h1.block_hash().to_byte_array();
    chain
        .add_header(&bitcoin::consensus::encode::serialize(&h1), 1)
        .unwrap();
    let h2 = make_header(h1_hash, 2);
    let h2_hash = h2.block_hash().to_byte_array();
    chain
        .add_header(&bitcoin::consensus::encode::serialize(&h2), 2)
        .unwrap();

    let fork2 = make_header(h1_hash, 20);
    let fork2_hash = fork2.block_hash().to_byte_array();
    chain
        .add_header(&bitcoin::consensus::encode::serialize(&fork2), 2)
        .unwrap();
    let fork3 = make_header(fork2_hash, 30);
    let fork3_hash = fork3.block_hash().to_byte_array();
    chain
        .add_header(&bitcoin::consensus::encode::serialize(&fork3), 3)
        .unwrap();

    assert!(!is_ancestor(&chain, h2_hash, fork3_hash));
    assert!(is_ancestor(&chain, h1_hash, fork3_hash));
    assert_eq!(find_fork(&chain, h2_hash), Some(1));

    // With finite retention the abandoned branch can be pruned entirely;
    // the prune floor is then not a proven common ancestor.
    chain.set_retention(1);
    assert_eq!(chain.retained_floor(), 2);
    assert_eq!(
        find_fork(&chain, h2_hash),
        None,
        "a pruned branch must not report the retained floor as its fork"
    );
    assert_eq!(
        find_fork(&chain, fork3_hash),
        Some(3),
        "the tip is trivially its own fork"
    );
}

#[test]
fn test_next_address_advances() {
    let mut w = BtcWallet::new([7u8; 64]);
    let a = w.next_address().unwrap();
    let b = w.next_address().unwrap();
    assert_ne!(a, b);
    assert!(a.starts_with("bc1q"));
}

#[test]
fn fresh_wallet_adopts_the_retained_floor_and_is_not_blocked() {
    let w = BtcWallet::new([7u8; 64]);
    *w.headers.lock() = HeaderChain::unanchored_for_tests();
    let mut prev = [0u8; 32];
    for height in 0..7u32 {
        let header = test_header(prev, height);
        prev = header.block_hash().to_byte_array();
        w.add_header(&bitcoin::consensus::encode::serialize(&header), height)
            .unwrap();
    }
    w.set_header_retention(2);
    assert_eq!(
        w.retained_floor(),
        4,
        "retention must prune below the floor"
    );

    assert!(
        w.require_retained_wallet_history().is_ok(),
        "a wallet that never scanned has no earlier history to lose"
    );
    assert_eq!(w.birthday(), Some(4), "birthday is recorded at the floor");
    assert!(!w.history_unavailable());
}

#[test]
fn wallet_birthday_below_the_retained_floor_stays_blocked() {
    let mut w = BtcWallet::new([7u8; 64]);
    *w.headers.lock() = HeaderChain::unanchored_for_tests();
    let mut prev = [0u8; 32];
    for height in 0..7u32 {
        let header = test_header(prev, height);
        prev = header.block_hash().to_byte_array();
        w.add_header(&bitcoin::consensus::encode::serialize(&header), height)
            .unwrap();
    }
    w.set_header_retention(2);
    w.set_birthday(1);
    w.add_utxo(Utxo {
        txid: "ee".repeat(32),
        vout: 0,
        value: 1000,
        address: "bc1qtest".to_string(),
        height: 2,
    });

    assert!(
        w.require_retained_wallet_history().is_err(),
        "history below the floor cannot be reconstructed"
    );
    assert!(w.history_unavailable());
}

#[test]
fn wallet_without_funds_adopts_the_advanced_floor() {
    let mut w = BtcWallet::new([7u8; 64]);
    *w.headers.lock() = HeaderChain::unanchored_for_tests();
    let mut prev = [0u8; 32];
    for height in 0..7u32 {
        let header = test_header(prev, height);
        prev = header.block_hash().to_byte_array();
        w.add_header(&bitcoin::consensus::encode::serialize(&header), height)
            .unwrap();
    }
    w.set_header_retention(2);
    w.set_birthday(1);

    assert!(
        w.require_retained_wallet_history().is_ok(),
        "a wallet that never held funds loses nothing when the floor advances"
    );
    assert_eq!(w.birthday(), Some(4));
    assert!(!w.history_unavailable());
}

/// A wallet whose birthday predates the retained floor, with a journal
/// entry at `floor + 1` so the fork at the floor is covered.
fn wallet_awaiting_journal_recovery() -> BtcWallet {
    let mut w = BtcWallet::new([7u8; 64]);
    *w.headers.lock() = HeaderChain::unanchored_for_tests();
    let mut prev = [0u8; 32];
    for height in 0..7u32 {
        let header = test_header(prev, height);
        prev = header.block_hash().to_byte_array();
        w.add_header(&bitcoin::consensus::encode::serialize(&header), height)
            .unwrap();
    }
    w.set_header_retention(2);
    let floor = w.retained_floor();
    assert_eq!(floor, 4, "the fixture must prune below a non-zero floor");
    w.set_birthday(floor - 1);
    w.add_utxo(Utxo {
        txid: "ef".repeat(32),
        vout: 0,
        value: 1_000,
        address: "bc1qtest".to_string(),
        height: floor - 1,
    });
    w.push_undo_for_tests(crate::utxo::UndoEntry {
        height: floor + 1,
        created: vec![],
        removed: vec![],
    });
    w
}

#[test]
fn a_covered_reorg_keeps_history_available_below_the_floor() {
    let mut w = wallet_awaiting_journal_recovery();
    let floor = w.retained_floor();

    assert!(
        w.require_retained_wallet_history().is_err(),
        "precondition: without the rollback the birthday predates the floor"
    );
    assert!(w.reset_for_reorg_at(Some(floor)), "the journal covers it");

    assert!(
        !w.history_unavailable(),
        "a covered rollback loses nothing below the floor, so no alert"
    );
    assert!(
        w.require_retained_wallet_history().is_ok(),
        "the post-fork scan starts at fork + 1 and needs no earlier history"
    );
    assert_eq!(
        w.balance(),
        0,
        "the balance stays hidden until the post-fork scan completes"
    );
}

#[test]
fn a_completed_post_fork_rescan_clears_the_journal_recovered_marker() {
    let mut w = wallet_awaiting_journal_recovery();
    let floor = w.retained_floor();
    assert!(w.reset_for_reorg_at(Some(floor)));
    assert!(w.journal_recovered_for_tests());

    let tip = w.best_hash().unwrap();
    w.note_completed_scan(floor + 1, 2, Some(tip));
    w.set_scan_progress(floor + 3, Some(tip));

    assert!(
        !w.journal_recovered_for_tests(),
        "a completed scan ends the in-process recovery exemption"
    );
}

#[test]
fn finishing_a_stalled_journal_recovery_restores_the_balance_and_guard() {
    let mut w = wallet_awaiting_journal_recovery();
    let floor = w.retained_floor();
    assert!(w.reset_for_reorg_at(Some(floor)));
    assert!(w.journal_recovered_for_tests());
    assert_eq!(w.balance(), 0, "still hidden before the recovery completes");

    w.finish_recovered_scan();

    assert!(
        !w.journal_recovered_for_tests(),
        "nothing above the fork ends the recovery and its exemption"
    );
    assert_eq!(
        w.balance(),
        1_000,
        "the journal already restored everything at or below the fork"
    );
    assert!(!w.rescan_required_for_tests());
}

#[test]
fn a_fully_pruned_old_branch_forces_a_full_reset_not_the_journal() {
    let mut w = BtcWallet::new([7u8; 64]);
    *w.headers.lock() = HeaderChain::unanchored_for_tests();
    let mut prev = [0u8; 32];
    let mut hashes = Vec::new();
    for height in 0..7u32 {
        let header = test_header(prev, height);
        prev = header.block_hash().to_byte_array();
        hashes.push(prev);
        w.add_header(&bitcoin::consensus::encode::serialize(&header), height)
            .unwrap();
    }
    w.set_header_retention(2);
    let floor = w.retained_floor();
    assert_eq!(floor, 4, "the fixture must prune below a non-zero floor");
    // A journal entry at floor + 1 would cover a fork *at* the floor, so
    // only the fallback itself decides the path.
    w.push_undo_for_tests(crate::utxo::UndoEntry {
        height: floor + 1,
        created: vec![],
        removed: vec![],
    });
    w.set_scan_progress(floor + 2, Some([3u8; 32]));

    // The abandoned branch's header at height 2 is below the floor.
    let pruned = hashes[2];
    assert!(
        !w.reset_for_reorg_for_tests(pruned),
        "a pruned old branch has no proven common ancestor, so the journal may not claim one"
    );
    assert_eq!(
        w.last_scanned_height(),
        0,
        "the full reset rescans the retained window from its floor"
    );
    assert!(
        w.undo_entries_for_tests().is_empty(),
        "the journal built on the abandoned branch must be dropped"
    );
    assert_eq!(w.last_scanned_tip(), None);
    assert!(
        w.rescan_required_for_tests(),
        "a full reset owes a rescan of the new branch"
    );
    assert!(!w.journal_recovered_for_tests());
}

#[test]
fn reopening_a_wallet_drops_a_previous_processs_journal() {
    let path = std::env::temp_dir().join(format!(
        "btc-journal-reload-{}-{}.json",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let mut w = open_fixture([7u8; 64], bitcoin::Network::Regtest, path.clone()).unwrap();
    w.push_undo_for_tests(crate::utxo::UndoEntry {
        height: 4,
        created: vec![],
        removed: vec![],
    });
    w.set_scan_progress(5, Some([7u8; 32]));
    assert_eq!(
        UtxoSet::load(&path).unwrap().undo_entries().len(),
        1,
        "precondition: the journal reached disk"
    );
    drop(w);

    let loaded = open_fixture([7u8; 64], bitcoin::Network::Regtest, path.clone()).unwrap();

    assert!(
        loaded.undo_entries_for_tests().is_empty(),
        "journal scope is one process; a crash must not hand it to the next"
    );
    assert_eq!(
        loaded.last_scanned_tip(),
        None,
        "the recorded tip belongs to the abandoned journal"
    );
    assert_eq!(
        loaded.last_scanned_height(),
        5,
        "the scan cursor itself still resumes"
    );
    std::fs::remove_file(path).unwrap();
}

#[test]
fn clearing_the_chain_cache_clears_the_journal() {
    let mut w = BtcWallet::new([7u8; 64]);
    w.push_undo_for_tests(crate::utxo::UndoEntry {
        height: 3,
        created: vec![],
        removed: vec![],
    });
    w.set_scan_progress(4, Some([3u8; 32]));
    assert_eq!(w.last_scanned_height(), 4);
    assert_eq!(w.last_scanned_tip(), Some([3u8; 32]));

    w.reset_chain_cache();

    assert!(
        w.undo_entries_for_tests().is_empty(),
        "restart path must not replay stale entries"
    );
    assert_eq!(
        w.last_scanned_tip(),
        None,
        "a full reset must not keep the abandoned tip"
    );
}

#[test]
fn a_covered_reorg_does_not_raise_the_history_alert() {
    let mut w = wallet_awaiting_journal_recovery();
    let floor = w.retained_floor();
    assert!(
        w.require_retained_wallet_history().is_err(),
        "precondition: the alert is armed before the rollback"
    );
    assert!(w.history_unavailable(), "precondition: the alert is up");

    assert!(w.reset_for_reorg_at(Some(floor)), "the journal covers it");

    assert!(
        !w.history_unavailable(),
        "a covered reorg is recoverable, not an operator incident"
    );
}

#[test]
fn a_covered_rollback_keeps_a_rescan_the_wallet_already_owed() {
    let mut w = wallet_awaiting_journal_recovery();
    let floor = w.retained_floor();
    assert!(
        w.require_retained_wallet_history().is_err(),
        "precondition: the wallet is blocked with a standing case-3 alert"
    );
    assert!(w.rescan_required_for_tests());
    assert!(w.history_unavailable(), "precondition: the alert is up");

    assert!(w.reset_for_reorg_at(Some(floor)), "the journal covers it");

    let tip = w.best_hash().unwrap();
    w.note_completed_scan(floor + 1, 2, Some(tip));
    w.set_scan_progress(floor + 3, Some(tip));

    assert!(
        w.rescan_required_for_tests(),
        "a covered rollback cannot clear a rescan the wallet already owed"
    );
    assert!(
        w.history_unavailable(),
        "the critical alert must survive the rollback and its rescan"
    );
    assert!(w.balance_hidden(), "the balance must stay hidden");
    assert!(!w.journal_recovered_for_tests());
}

#[test]
fn balance_hidden_tracks_a_covered_rollback_until_it_completes() {
    let mut w = wallet_awaiting_journal_recovery();
    let floor = w.retained_floor();
    assert!(!w.balance_hidden(), "precondition: nothing is hidden yet");

    assert!(w.reset_for_reorg_at(Some(floor)));
    assert!(
        w.balance_hidden(),
        "a covered rollback hides the balance while it rescans"
    );

    w.finish_recovered_scan();

    assert!(
        !w.balance_hidden(),
        "completing the recovery makes the balance visible again"
    );
    assert_eq!(w.balance(), 1_000);
}

#[test]
fn a_full_reset_discards_reservation_observations() {
    let mut w = BtcWallet::new([7u8; 64]);
    let record = Utxo {
        txid: "ad".repeat(32),
        vout: 0,
        value: 900,
        address: "bc1qtest".to_string(),
        height: 2,
    };
    {
        let mut set = w.utxos.lock();
        set.reserve_utxo(record.clone());
        assert!(set.note_spend(&record.txid, record.vout));
        set.record_reservation_spend(record.clone(), 10);
    }

    w.reset_chain_cache();
    w.push_undo_for_tests(crate::utxo::UndoEntry {
        height: 6,
        created: vec![],
        removed: vec![],
    });

    assert!(w.reset_for_reorg_at_for_tests(Some(5)));
    assert!(
        w.reserved_utxo(&record.txid, record.vout).is_none(),
        "an observation from the abandoned branch must not re-reserve the input"
    );
    assert!(
        !w.reserved_input_spent(&record.txid, record.vout),
        "a full reset must drop the stale chain-derived spend marker too"
    );
}

#[tokio::test]
async fn already_recorded_reserved_spend_releases_expired_contract_without_another_peer_scan() {
    let w = BtcWallet::new([7u8; 64]);
    let record = Utxo {
        txid: "ce".repeat(32),
        vout: 0,
        value: 50_000,
        address: "bc1qtest".into(),
        height: 1,
    };
    {
        let mut set = w.utxos.lock();
        set.reserve_utxo(record.clone());
        set.record_swap_contract(contract("order", Some((&record.txid, record.vout))));
        assert!(set.note_spend(&record.txid, record.vout));
    }
    assert!(w
        .scan_reserved_input_spent(&record.txid, 0, &[])
        .await
        .unwrap());
    assert!(w.release_swap_reservation("order").unwrap());
    assert!(w.swap_contract("order").is_none());
}

#[tokio::test]
async fn full_reset_invalidates_spent_reserved_release_proof() {
    let mut w = BtcWallet::new([7u8; 64]);
    let record = Utxo {
        txid: "cf".repeat(32),
        vout: 0,
        value: 50_000,
        address: "bc1qtest".into(),
        height: 1,
    };
    {
        let mut set = w.utxos.lock();
        set.reserve_utxo(record.clone());
        set.record_swap_contract(contract("order", Some((&record.txid, record.vout))));
        assert!(set.note_spend(&record.txid, record.vout));
    }
    w.reset_for_reorg_at_for_tests(None);
    assert!(!w.reserved_input_spent(&record.txid, 0));
    assert!(
        !w.scan_reserved_input_spent(&record.txid, 0, &[])
            .await
            .unwrap(),
        "a reset marker cannot prove a current confirmed spend"
    );
    assert!(
        w.swap_contract("order").is_some(),
        "expired recovery must stay until a fresh scan confirms the spend"
    );
}

#[test]
fn a_covered_rollback_does_not_require_a_rescan_until_it_finishes() {
    let mut w = wallet_awaiting_journal_recovery();
    let floor = w.retained_floor();
    assert!(
        !w.rescan_required_for_tests(),
        "precondition: the wallet owes no rescan before the reorg"
    );

    assert!(w.reset_for_reorg_at(Some(floor)));
    assert!(
        !w.rescan_required_for_tests(),
        "a covered rollback resumes from the fork, so it must not demand a full rescan"
    );
    assert_eq!(w.balance(), 0, "the balance stays hidden during the rescan");
    assert!(w.rescan_on_sync_for_tests());

    w.finish_recovered_scan();

    assert!(!w.rescan_required_for_tests());
    assert!(
        !w.rescan_on_sync_for_tests(),
        "finishing the recovery must stop hiding the balance"
    );
    assert_eq!(
        w.balance(),
        1_000,
        "finishing the recovery must stop hiding the balance"
    );
}

#[test]
fn a_full_reset_keeps_a_pending_send_hidden_during_rescan() {
    let mut w = BtcWallet::with_network([7u8; 64], bitcoin::Network::Regtest);
    let owned = Utxo {
        txid: "ab".repeat(32),
        vout: 0,
        value: 100_000,
        address: w.current_address().unwrap(),
        height: 100,
    };
    w.add_utxo(owned.clone());
    let recipient = crate::keys::derive_address(&[9u8; 64], 0, bitcoin::Network::Regtest).unwrap();
    w.send_to(&recipient, 50_000, 1_000).unwrap();
    w.reset_chain_cache();
    assert!(!w.utxos.lock().add(owned.clone()));
    assert!(w.utxo_for_tests(&owned.txid, owned.vout).is_none());
    assert_eq!(w.pending_removal_count_for_tests(), 1);
}

#[test]
fn a_full_reset_preserves_pending_send_across_restart() {
    let dir = std::env::temp_dir().join(format!(
        "vtr-btc-reset-pending-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("utxos.json");
    let mut w = open_fixture([7u8; 64], bitcoin::Network::Regtest, path.clone()).unwrap();
    let owned = Utxo {
        txid: "ac".repeat(32),
        vout: 0,
        value: 100_000,
        address: w.current_address().unwrap(),
        height: 100,
    };
    w.add_utxo(owned.clone());
    let recipient = crate::keys::derive_address(&[9u8; 64], 0, bitcoin::Network::Regtest).unwrap();
    w.send_to(&recipient, 50_000, 1_000).unwrap();
    w.reset_chain_cache();
    drop(w);
    let reopened = open_fixture([7u8; 64], bitcoin::Network::Regtest, path).unwrap();
    assert_eq!(reopened.pending_removal_count_for_tests(), 1);
    assert!(!reopened.utxos.lock().add(owned));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn send_at_pending_capacity_keeps_the_input_spendable() {
    let mut w = BtcWallet::with_network([7u8; 64], bitcoin::Network::Regtest);
    let owned = Utxo {
        txid: "ab".repeat(32),
        vout: 0,
        value: 100_000,
        address: w.current_address().unwrap(),
        height: 100,
    };
    w.add_utxo(owned.clone());
    let other = Utxo {
        txid: "cd".repeat(32),
        ..owned.clone()
    };
    w.utxos
        .lock()
        .fill_pending_for_test(MAX_UNDO_ENTRIES, other);
    let recipient = crate::keys::derive_address(&[9u8; 64], 0, bitcoin::Network::Regtest).unwrap();
    let error = w.send_to(&recipient, 50_000, 1_000).unwrap_err();
    assert!(error.to_string().contains("pending-send capacity"));
    assert!(w.utxo_for_tests(&owned.txid, owned.vout).is_some());
    assert_eq!(w.pending_removal_count_for_tests(), MAX_UNDO_ENTRIES);
}

#[test]
fn a_pending_send_keeps_its_raw_transaction_across_restart() {
    let dir = std::env::temp_dir().join(format!(
        "vtr-btc-pending-raw-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("utxos.json");
    let mut w = open_fixture([7u8; 64], bitcoin::Network::Regtest, path.clone()).unwrap();
    let owned = Utxo {
        txid: "ae".repeat(32),
        vout: 0,
        value: 100_000,
        address: w.current_address().unwrap(),
        height: 100,
    };
    w.add_utxo(owned.clone());
    let recipient = crate::keys::derive_address(&[9u8; 64], 0, bitcoin::Network::Regtest).unwrap();
    let (txid, raw, _) = w.send_to(&recipient, 50_000, 1_000).unwrap();
    drop(w);

    let reopened = open_fixture([7u8; 64], bitcoin::Network::Regtest, path).unwrap();
    let recovered = reopened
        .pending_send_raw(&txid)
        .expect("the signed transaction must survive restart");
    assert_eq!(recovered, raw);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn checked_open_runs_its_check_after_acquiring_and_retains_the_writer_lock() {
    let dir = std::env::temp_dir().join(format!(
        "vtr-btc-checked-lock-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("utxos.json");
    UtxoSet::new().save(&path).unwrap();

    let wallet = BtcWallet::with_persistence_checked(
        [7; 64],
        bitcoin::Network::Regtest,
        path.clone(),
        || {
            let error = crate::utxo::lock_state_path(&path)
                .expect_err("the check must run while the wallet holds its writer lock");
            assert!(crate::repair::is_writer_contention(&error), "{error}");
            Ok(())
        },
    )
    .unwrap();

    let error = crate::utxo::lock_state_path(&path)
        .expect_err("the opened wallet must retain its writer lock");
    assert!(crate::repair::is_writer_contention(&error), "{error}");

    drop(wallet);
    crate::utxo::lock_state_path(&path).unwrap();
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_second_writer_cannot_open_the_same_state() {
    let dir = std::env::temp_dir().join(format!(
        "vtr-btc-single-writer-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("utxos.json");
    UtxoSet::new().save(&path).unwrap();
    let first =
        BtcWallet::with_persistence([7; 64], bitcoin::Network::Regtest, path.clone()).unwrap();
    let error = BtcWallet::with_persistence([7; 64], bitcoin::Network::Regtest, path.clone())
        .err()
        .expect("a second writer must be refused");
    assert!(error.to_string().contains("in use"), "{error}");
    drop(first);
    BtcWallet::with_persistence([7; 64], bitcoin::Network::Regtest, path).unwrap();
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[test]
fn symlinked_state_path_cannot_bypass_the_writer_lock() {
    let dir = std::env::temp_dir().join(format!(
        "vtr-btc-symlink-lock-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("state.json");
    let alias = dir.join("alias.json");
    UtxoSet::new().save(&path).unwrap();
    std::os::unix::fs::symlink(&path, &alias).unwrap();
    let first = BtcWallet::with_persistence([7; 64], bitcoin::Network::Regtest, path).unwrap();
    assert!(BtcWallet::with_persistence([7; 64], bitcoin::Network::Regtest, alias).is_err());
    drop(first);
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[test]
fn hardlinked_state_path_cannot_bypass_the_writer_lock() {
    let dir = std::env::temp_dir().join(format!(
        "vtr-btc-hardlink-lock-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("state.json");
    let alias = dir.join("alias.json");
    UtxoSet::new().save(&path).unwrap();
    let first =
        BtcWallet::with_persistence([7; 64], bitcoin::Network::Regtest, path.clone()).unwrap();
    std::fs::hard_link(&path, &alias).unwrap();
    assert!(BtcWallet::with_persistence([7; 64], bitcoin::Network::Regtest, alias).is_err());
    drop(first);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_scan_observed_spend_retires_the_pending_record() {
    let mut w = BtcWallet::with_network([7u8; 64], bitcoin::Network::Regtest);
    let owned = Utxo {
        txid: "af".repeat(32),
        vout: 0,
        value: 100_000,
        address: w.current_address().unwrap(),
        height: 100,
    };
    w.add_utxo(owned);
    let recipient = crate::keys::derive_address(&[9u8; 64], 0, bitcoin::Network::Regtest).unwrap();
    let (txid, _, selected) = w.send_to(&recipient, 50_000, 1_000).unwrap();
    assert!(w.pending_send_raw(&txid).is_some());

    {
        let mut set = w.utxos.lock();
        for input in &selected {
            set.take_pending_removal(&txid, &input.txid, input.vout);
        }
    }

    assert!(
        w.pending_send(&txid).is_none(),
        "a confirmed spend must leave no retryable record"
    );
    assert!(w.pending_send_raw(&txid).is_none());
    assert_eq!(w.pending_removal_count_for_tests(), 0);
}

#[cfg(unix)]
#[test]
fn scan_save_failure_preserves_pending_send_on_restart() {
    use crate::utxo::UndoEntry;

    for after_rename in [false, true] {
        let dir = std::env::temp_dir().join(format!(
            "vtr-btc-scan-failed-save-{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            after_rename
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("utxos.json");
        let mut wallet = open_fixture([7; 64], bitcoin::Network::Regtest, path.clone()).unwrap();
        let owned = Utxo {
            txid: "ab".repeat(32),
            vout: 0,
            value: 100_000,
            address: wallet.current_address().unwrap(),
            height: 100,
        };
        wallet.add_utxo(owned.clone());
        let recipient =
            crate::keys::derive_address(&[9; 64], 0, bitcoin::Network::Regtest).unwrap();
        let (txid, raw, _) = wallet.send_to(&recipient, 50_000, 1_000).unwrap();
        {
            let mut set = wallet.utxos.lock();
            let removed = set
                .take_pending_removal(&txid, &owned.txid, owned.vout)
                .unwrap();
            set.push_undo(UndoEntry {
                height: 101,
                created: vec![],
                removed: vec![removed],
            });
        }
        if after_rename {
            crate::utxo::fail_next_parent_sync_for_test();
        } else {
            crate::utxo::fail_next_rename_for_test();
        }
        assert!(wallet.try_save_utxos().is_err());
        drop(wallet);
        let reopened = open_fixture([7; 64], bitcoin::Network::Regtest, path).unwrap();
        assert_eq!(reopened.pending_send_raw(&txid), Some(raw));
        assert!(!reopened.utxos.lock().add(owned));
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[test]
fn failed_scan_batch_save_is_reported_to_the_caller() {
    let dir = std::env::temp_dir().join(format!(
        "vtr-btc-scan-report-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("utxos.json");
    let wallet = open_fixture([7; 64], bitcoin::Network::Regtest, path).unwrap();
    crate::utxo::fail_next_rename_for_test();
    let error = wallet.finish_scan_batch(1, 1, None).unwrap_err();
    assert!(error.to_string().contains("injected pre-rename failure"));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn failed_scan_progress_save_does_not_advance_cursor() {
    let dir = std::env::temp_dir().join(format!(
        "vtr-btc-progress-failure-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("utxos.json");
    let mut wallet = open_fixture([7; 64], bitcoin::Network::Regtest, path).unwrap();
    crate::utxo::fail_next_rename_for_test();
    assert!(!wallet.set_scan_progress(100, None));
    assert_eq!(wallet.last_scanned_height(), 0);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn failed_birthday_save_does_not_change_birthday() {
    let dir = std::env::temp_dir().join(format!(
        "vtr-btc-birthday-save-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("utxos.json");
    let mut wallet = open_fixture([7; 64], bitcoin::Network::Regtest, path).unwrap();
    crate::utxo::fail_next_rename_for_test();
    wallet.set_birthday(100);
    assert_eq!(wallet.birthday(), None);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn initial_birthday_and_cursor_are_saved_together() {
    let dir = std::env::temp_dir().join(format!(
        "vtr-btc-initial-birthday-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("utxos.json");
    let mut wallet = open_fixture([7; 64], bitcoin::Network::Regtest, path.clone()).unwrap();
    let original = std::fs::read(&path).unwrap();
    crate::utxo::fail_next_rename_for_test();
    assert!(!wallet.set_initial_birthday(100));
    assert_eq!(wallet.birthday(), None);
    assert_eq!(wallet.last_scanned_height(), 0);
    assert_eq!(std::fs::read(&path).unwrap(), original);
    assert!(wallet.set_initial_birthday(100));
    drop(wallet);
    let reopened = open_fixture([7; 64], bitcoin::Network::Regtest, path).unwrap();
    assert_eq!(reopened.birthday(), Some(100));
    assert_eq!(reopened.last_scanned_height(), 100);
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[test]
fn uncertain_scan_progress_save_keeps_cursor_retryable() {
    let dir = std::env::temp_dir().join(format!(
        "vtr-btc-progress-uncertain-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("utxos.json");
    let mut wallet = open_fixture([7; 64], bitcoin::Network::Regtest, path.clone()).unwrap();
    crate::utxo::fail_next_parent_sync_for_test();
    assert!(!wallet.set_scan_progress(100, None));
    assert_eq!(wallet.last_scanned_height(), 0);
    assert!(wallet.set_scan_progress(100, None));
    assert_eq!(wallet.last_scanned_height(), 100);
    drop(wallet);
    let reopened = open_fixture([7; 64], bitcoin::Network::Regtest, path).unwrap();
    assert_eq!(reopened.last_scanned_height(), 100);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn failed_recovery_completion_keeps_the_wallet_hidden() {
    let dir = std::env::temp_dir().join(format!(
        "vtr-btc-recovery-save-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("utxos.json");
    let mut wallet = open_fixture([7; 64], bitcoin::Network::Regtest, path).unwrap();
    wallet.rescan_on_sync.store(true, Ordering::Release);
    wallet.journal_recovered.store(true, Ordering::Release);
    wallet.utxos.lock().set_rescan_required(true);
    crate::utxo::fail_next_rename_for_test();
    assert!(!wallet.finish_recovered_scan());
    assert!(wallet.rescan_on_sync.load(Ordering::Acquire));
    assert!(wallet.journal_recovered.load(Ordering::Acquire));
    assert!(wallet.utxos.lock().rescan_required());
    assert!(wallet.finish_recovered_scan());
    assert!(!wallet.rescan_on_sync.load(Ordering::Acquire));
    assert!(!wallet.journal_recovered.load(Ordering::Acquire));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_covered_reorg_keeps_a_pending_send_hidden() {
    let mut w = BtcWallet::with_network([7u8; 64], bitcoin::Network::Regtest);
    let address = w.current_address().unwrap();
    let owned = Utxo {
        txid: "ab".repeat(32),
        vout: 0,
        value: 100_000,
        address,
        height: 100,
    };
    w.add_utxo(owned.clone());
    // Coverage starts at 61 so a fork at 60 is covered; the output itself
    // predates the send and must survive the rollback.
    w.push_undo_for_tests(crate::utxo::UndoEntry {
        height: 61,
        created: vec![],
        removed: vec![],
    });
    w.set_last_scanned_height(101);
    let recipient = crate::keys::derive_address(&[9u8; 64], 0, bitcoin::Network::Regtest).unwrap();

    let (_, _, selected) = w.send_to(&recipient, 50_000, 1_000).unwrap();
    assert_eq!(selected.len(), 1);
    assert!(
        w.utxo_for_tests(&owned.txid, owned.vout).is_none(),
        "precondition: the send removed the output from the set"
    );

    assert!(
        w.reset_for_reorg_at_for_tests(Some(60)),
        "the journal covers fork 60"
    );
    assert!(
        w.utxo_for_tests(&owned.txid, owned.vout).is_none(),
        "a reorg does not prove the send left the mempool; keep its input hidden"
    );
    assert_eq!(w.pending_removal_count_for_tests(), 1);
}

#[test]
fn a_send_whose_removal_cannot_be_persisted_fails_and_keeps_its_inputs() {
    let dir = std::env::temp_dir().join(format!(
        "vtorrent_btc_send_save_failure_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut w = open_fixture([7u8; 64], bitcoin::Network::Regtest, dir.join("utxos.json")).unwrap();
    let owned = Utxo {
        txid: "ba".repeat(32),
        vout: 0,
        value: 100_000,
        address: w.current_address().unwrap(),
        height: 100,
    };
    w.add_utxo(owned.clone());
    // A path whose parent directory does not exist fails the write for
    // every user, root included.
    let original = dir.join("utxos.json");
    let before = std::fs::read(&original).unwrap();
    w.utxo_path = Some(dir.join("missing").join("utxos.json"));
    let recipient = crate::keys::derive_address(&[9u8; 64], 0, bitcoin::Network::Regtest).unwrap();

    let error = w.send_to(&recipient, 50_000, 1_000).unwrap_err();
    assert!(
        error.to_string().contains("Could not persist BTC send"),
        "the error must name the persist failure, got: {error}"
    );
    assert_eq!(
        std::fs::read(&original).unwrap(),
        before,
        "a send that cannot persist its removal must not rewrite the original file"
    );
    assert_eq!(
        w.utxo_for_tests(&owned.txid, owned.vout)
            .map(|utxo| utxo.value),
        Some(100_000),
        "the rolled-back set must still hold the selected outpoint"
    );
    assert_eq!(w.utxos.lock().total(), 100_000);
    assert_eq!(
        w.pending_removal_count_for_tests(),
        0,
        "a failed persist must roll the recorded removal back too"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn failed_send_write_keeps_committed_inputs_after_restart() {
    let dir = std::env::temp_dir().join(format!(
        "vtr-btc-send-write-restart-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("utxos.json");
    let mut wallet = open_fixture([7; 64], bitcoin::Network::Regtest, path.clone()).unwrap();
    let owned = Utxo {
        txid: "ab".repeat(32),
        vout: 0,
        value: 100_000,
        address: wallet.current_address().unwrap(),
        height: 100,
    };
    wallet.add_utxo(owned.clone());
    let before = std::fs::read(&path).unwrap();
    crate::utxo::fail_next_rename_for_test();
    let recipient = crate::keys::derive_address(&[9; 64], 0, bitcoin::Network::Regtest).unwrap();
    assert!(wallet.send_to(&recipient, 50_000, 1_000).is_err());
    drop(wallet);
    assert_eq!(std::fs::read(&path).unwrap(), before);
    let reopened = open_fixture([7; 64], bitcoin::Network::Regtest, path).unwrap();
    assert_eq!(
        reopened
            .utxo_for_tests(&owned.txid, owned.vout)
            .map(|u| u.value),
        Some(owned.value)
    );
    assert!(reopened.pending_sends().is_empty());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn orphaned_partial_temp_file_does_not_release_committed_send_after_restart() {
    let dir = std::env::temp_dir().join(format!(
        "vtr-btc-partial-send-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("utxos.json");
    let mut wallet = open_fixture([7; 64], bitcoin::Network::Regtest, path.clone()).unwrap();
    let owned = Utxo {
        txid: "cd".repeat(32),
        vout: 0,
        value: 100_000,
        address: wallet.current_address().unwrap(),
        height: 100,
    };
    wallet.add_utxo(owned.clone());
    let recipient = crate::keys::derive_address(&[9; 64], 0, bitcoin::Network::Regtest).unwrap();
    let (txid, raw, _) = wallet.send_to(&recipient, 50_000, 1_000).unwrap();
    drop(wallet);
    std::fs::write(path.with_extension("tmp"), b"{\"pending_removals\": [").unwrap();
    let reopened = open_fixture([7; 64], bitcoin::Network::Regtest, path).unwrap();
    assert_eq!(reopened.pending_send_raw(&txid), Some(raw));
    assert!(!reopened.utxos.lock().add(owned));
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[test]
fn send_with_uncertain_directory_sync_keeps_inputs_held_after_restart() {
    let dir = std::env::temp_dir().join(format!(
        "vtr-btc-uncertain-sync-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("utxos.json");
    let mut wallet = open_fixture([7; 64], bitcoin::Network::Regtest, path.clone()).unwrap();
    let owned = Utxo {
        txid: "da".repeat(32),
        vout: 0,
        value: 100_000,
        address: wallet.current_address().unwrap(),
        height: 100,
    };
    wallet.add_utxo(owned.clone());
    let recipient = crate::keys::derive_address(&[9; 64], 0, bitcoin::Network::Regtest).unwrap();
    crate::utxo::fail_next_parent_sync_for_test();
    assert!(
        wallet.send_to(&recipient, 50_000, 1_000).is_err(),
        "send must not return signed bytes when durability is uncertain"
    );
    assert!(
        !wallet.utxos.lock().add(owned.clone()),
        "uncertain save must keep input held in memory"
    );
    drop(wallet);
    let reopened = open_fixture([7; 64], bitcoin::Network::Regtest, path).unwrap();
    assert!(
        !reopened.utxos.lock().add(owned),
        "visible renamed record must keep input held after restart"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[test]
fn uncertain_address_index_save_does_not_reuse_index_in_process() {
    let dir = std::env::temp_dir().join(format!(
        "vtr-btc-address-sync-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("utxos.json");
    let mut wallet = open_fixture([7; 64], bitcoin::Network::Regtest, path.clone()).unwrap();
    let initial = wallet.current_address().unwrap();
    crate::utxo::fail_next_parent_sync_for_test();
    assert!(wallet.next_address().is_err());
    assert_ne!(wallet.current_address().unwrap(), initial);
    drop(wallet);
    let reopened = open_fixture([7; 64], bitcoin::Network::Regtest, path).unwrap();
    assert_ne!(reopened.current_address().unwrap(), initial);
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[test]
fn uncertain_reservation_release_keeps_the_input_reserved() {
    let dir = std::env::temp_dir().join(format!(
        "vtr-btc-release-sync-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("utxos.json");
    let wallet = open_fixture([7; 64], bitcoin::Network::Regtest, path.clone()).unwrap();
    let owned = Utxo {
        txid: "ea".repeat(32),
        vout: 0,
        value: 100_000,
        address: wallet.current_address().unwrap(),
        height: 100,
    };
    wallet.add_utxo(owned.clone());
    let htlc = crate::htlc::BtcHtlc {
        hash_lock: [3; 32],
        recipient: owned.address.clone(),
        refund_address: owned.address.clone(),
        expiry: 1_900_000_000,
        amount: 90_000,
        network: bitcoin::Network::Regtest,
    };
    let funding = htlc
        .build_funding_tx([1; 32], 0, 100_000, 1_000, &owned.address)
        .unwrap();
    wallet
        .reserve_swap_input(
            &owned,
            &bitcoin::consensus::serialize(&funding),
            "order".into(),
            &htlc,
        )
        .unwrap();
    crate::utxo::fail_next_parent_sync_for_test();
    assert!(wallet.release_swap_reservation("order").is_err());
    assert!(
        wallet.utxos.lock().swap_contract("order").is_none(),
        "the released version must remain in memory"
    );
    drop(wallet);
    let reopened = open_fixture([7; 64], bitcoin::Network::Regtest, path).unwrap();
    let released_on_disk = reopened.utxos.lock().swap_contract("order").is_none()
        && reopened.utxo_for_tests(&owned.txid, owned.vout).is_some();
    assert!(
        released_on_disk,
        "the visible renamed record must be the released version"
    );
    assert!(
        reopened.utxo_for_tests(&owned.txid, owned.vout).is_some(),
        "released input remains spendable after restart"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn partial_scan_release_frees_the_input_and_keeps_the_contract() {
    let wallet = BtcWallet::new([7u8; 64]);
    let owned = Utxo {
        txid: "fb".repeat(32),
        vout: 0,
        value: 100_000,
        address: wallet.current_address().unwrap(),
        height: 100,
    };
    wallet.add_utxo(owned.clone());
    let htlc = crate::htlc::BtcHtlc {
        hash_lock: [3; 32],
        recipient: owned.address.clone(),
        refund_address: owned.address.clone(),
        expiry: 1_900_000_000,
        amount: 90_000,
        network: bitcoin::Network::Bitcoin,
    };
    let funding = htlc
        .build_funding_tx([1; 32], 0, 100_000, 1_000, &owned.address)
        .unwrap();
    wallet
        .reserve_swap_input(
            &owned,
            &bitcoin::consensus::serialize(&funding),
            "order".into(),
            &htlc,
        )
        .unwrap();
    assert!(wallet.release_swap_input_keep_contract("order").unwrap());
    // The contract is retained for a later refund or manual recovery.
    assert!(wallet.swap_contract("order").is_some());
    // The outpoint is spendable again, not silently re-reserved.
    assert!(
        wallet
            .list_utxos()
            .iter()
            .any(|utxo| utxo.txid == owned.txid && utxo.vout == owned.vout),
        "released input must be visible to coin selection"
    );
}

#[test]
fn failed_persistence_path_change_keeps_the_working_path() {
    let dir = std::env::temp_dir().join(format!(
        "vtr-btc-path-change-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let good = dir.join("utxos.json");
    let mut wallet = open_fixture([7; 64], bitcoin::Network::Regtest, good.clone()).unwrap();
    let owned = Utxo {
        txid: "fa".repeat(32),
        vout: 0,
        value: 100_000,
        address: wallet.current_address().unwrap(),
        height: 100,
    };
    wallet.add_utxo(owned.clone());
    let good_before = std::fs::read(&good).unwrap();

    let bad = dir.join("missing").join("utxos.json");
    assert!(wallet.set_utxo_path(bad.clone()).is_err());
    assert_eq!(
        wallet.utxo_path,
        Some(good.clone()),
        "a failed path change must not keep the unwritable path"
    );
    assert_eq!(
        std::fs::read(&good).unwrap(),
        good_before,
        "the good file must be unchanged"
    );

    wallet.next_address().unwrap();
    let persisted: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&good).unwrap()).unwrap();
    assert_ne!(
        persisted["next_index"].as_u64(),
        Some(0),
        "later saves must still reach the working path"
    );
    assert!(!bad.exists());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn legacy_wallet_with_pruned_history_is_not_opened_or_modified() {
    let dir = std::env::temp_dir().join(format!(
        "vtr-btc-pruned-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("utxos.json");
    let original = br#"{"utxos":[],"last_scanned_height":100,"undo":[]}"#;
    std::fs::write(&path, original).unwrap();
    let error = open_fixture([7; 64], bitcoin::Network::Regtest, path.clone())
        .err()
        .expect("legacy history must not be silently upgraded");
    assert!(error.to_string().contains("legacy"));
    assert_eq!(std::fs::read(&path).unwrap(), original);
    assert!(BtcWallet::with_persistence_attested_seed(
        [7; 64],
        bitcoin::Network::Regtest,
        path.clone(),
        true
    )
    .is_err());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn missing_wallet_state_is_not_treated_as_new() {
    let dir = std::env::temp_dir().join(format!(
        "vtr-btc-missing-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("utxos.json");
    let error = BtcWallet::with_persistence([7; 64], bitcoin::Network::Regtest, path.clone())
        .err()
        .expect("missing state cannot prove a seed is new");
    assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
    assert!(!path.exists());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn explicit_new_seed_attestation_creates_one_v3_file() {
    let dir = std::env::temp_dir().join(format!(
        "vtr-btc-new-seed-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("utxos.json");
    let wallet = BtcWallet::with_persistence_attested_seed(
        [7; 64],
        bitcoin::Network::Regtest,
        path.clone(),
        true,
    )
    .unwrap();
    assert!(path.exists());
    drop(wallet);
    let reopened = BtcWallet::with_persistence([7; 64], bitcoin::Network::Regtest, path).unwrap();
    assert_eq!(reopened.birthday(), None);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn repeated_attestation_cannot_recreate_lost_wallet_state() {
    let dir = std::env::temp_dir().join(format!(
        "vtr-btc-repeat-attestation-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("utxos.json");
    let wallet = BtcWallet::with_persistence_attested_seed(
        [7; 64],
        bitcoin::Network::Regtest,
        path.clone(),
        true,
    )
    .unwrap();
    drop(wallet);
    std::fs::remove_file(&path).unwrap();
    assert!(
        BtcWallet::with_persistence_attested_seed(
            [7; 64],
            bitcoin::Network::Regtest,
            path.clone(),
            true,
        )
        .is_err(),
        "repeated attestation must not recreate lost state"
    );
    assert!(!path.exists());
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[test]
fn attested_creation_ignores_a_stale_temporary_symlink() {
    let dir = std::env::temp_dir().join(format!(
        "vtr-btc-new-seed-symlink-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("utxos.json");
    let victim = dir.join("victim.txt");
    std::fs::write(&victim, b"must not be overwritten").unwrap();
    std::os::unix::fs::symlink(&victim, path.with_extension("tmp")).unwrap();

    BtcWallet::with_persistence_attested_seed(
        [7; 64],
        bitcoin::Network::Regtest,
        path.clone(),
        true,
    )
    .unwrap();
    assert_eq!(std::fs::read(&victim).unwrap(), b"must not be overwritten");
    assert!(path.exists());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn version_two_wallet_with_unknown_provenance_is_not_opened() {
    let dir = std::env::temp_dir().join(format!(
        "vtr-btc-v2-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("utxos.json");
    let original = br#"{"utxos":[],"journal_version":2,"undo":[]}"#;
    std::fs::write(&path, original).unwrap();
    let error = open_fixture([7; 64], bitcoin::Network::Regtest, path.clone())
        .err()
        .expect("version 2 does not prove that the wallet was never upgraded");
    assert!(error.to_string().contains("legacy"));
    assert_eq!(std::fs::read(&path).unwrap(), original);
    UtxoSet::load(&path).unwrap().save(&path).unwrap();
    let after: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(after["journal_version"], 2);
    assert!(open_fixture([7; 64], bitcoin::Network::Regtest, path).is_err());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn unknown_future_wallet_version_is_not_opened() {
    let dir = std::env::temp_dir().join(format!(
        "vtr-btc-future-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("utxos.json");
    let original = br#"{"utxos":[],"journal_version":255}"#;
    std::fs::write(&path, original).unwrap();
    assert!(open_fixture([7; 64], bitcoin::Network::Regtest, path.clone()).is_err());
    assert_eq!(std::fs::read(path).unwrap(), original);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn legacy_wallet_with_retained_history_is_also_refused() {
    let dir = std::env::temp_dir().join(format!(
        "vtr-btc-legacy-upgrade-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("utxos.json");
    let spent = Utxo {
        txid: "ab".repeat(32),
        vout: 0,
        value: 100_000,
        address: crate::keys::derive_address(&[7; 64], 0, bitcoin::Network::Regtest).unwrap(),
        height: 100,
    };
    // A file written by a build that did not record the sending transaction.
    let legacy = serde_json::json!({
        "utxos": [],
        "next_index": 0,
        "last_scanned_height": 107,
        "undo": [{
            "height": 106,
            "created": [],
            "removed": [{"utxo": spent, "prior": "Free"}],
        }],
    });
    std::fs::write(&path, serde_json::to_vec(&legacy).unwrap()).unwrap();

    let before = std::fs::read(&path).unwrap();
    let error = open_fixture([7; 64], bitcoin::Network::Regtest, path.clone())
        .err()
        .expect("retained entries do not prove complete history");
    assert!(error.to_string().contains("legacy"));
    assert_eq!(std::fs::read(&path).unwrap(), before);
    std::fs::remove_dir_all(dir).unwrap();
}

/// A send must hold the one `utxos` guard from mutation through persist, so
/// a concurrent writer cannot slip an insertion under the rollback that
/// would then discard it.
#[cfg(unix)]
#[test]
fn a_send_keeps_the_utxo_set_locked_across_its_persist() {
    let dir = std::env::temp_dir().join(format!(
        "vtorrent_btc_send_lock_window_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("utxos.json");
    let mut w = open_fixture([7u8; 64], bitcoin::Network::Regtest, path.clone()).unwrap();
    let owned = Utxo {
        txid: "bc".repeat(32),
        vout: 0,
        value: 100_000,
        address: w.current_address().unwrap(),
        height: 100,
    };
    w.add_utxo(owned.clone());
    let (release_send, release_receive) = std::sync::mpsc::channel();
    let shared = w.utxos.clone();
    let marker = Utxo {
        txid: "0d".repeat(32),
        vout: 7,
        value: 777,
        address: "bc1qmarker".to_string(),
        height: 0,
    };
    let observer_marker = marker.clone();
    let observer = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(50));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let mut saw_lock_held = false;
        loop {
            match shared.try_lock() {
                Some(mut set) => {
                    set.add(observer_marker.clone());
                    return saw_lock_held;
                }
                None if std::time::Instant::now() < deadline => {
                    if !saw_lock_held {
                        saw_lock_held = true;
                        let _ = release_send.send(());
                    }
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                None => return false,
            }
        }
    });
    let recipient = crate::keys::derive_address(&[9u8; 64], 0, bitcoin::Network::Regtest).unwrap();
    let (w, result) = std::thread::spawn(move || {
        crate::utxo::pause_next_save_before_rename_for_test(release_receive);
        crate::utxo::fail_next_rename_for_test();
        let result = w.send_to(&recipient, 50_000, 1_000);
        (w, result)
    })
    .join()
    .unwrap();
    let observed = observer.join().unwrap();

    assert!(
        observed,
        "the observer must see the set guard held across the paused save"
    );
    let error = result.unwrap_err();
    assert!(
        error.to_string().contains("Could not persist BTC send"),
        "the send must fail on the persist, got: {error}"
    );
    assert_eq!(
        w.utxo_for_tests(&marker.txid, marker.vout)
            .map(|utxo| utxo.value),
        Some(777),
        "a concurrent insertion must not be discarded by the send's rollback"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A restore is the compensating write for a failed broadcast: when it
/// cannot persist, memory must not claim an input the file does not hold.
#[test]
fn a_restore_whose_write_fails_rolls_back_and_reports() {
    let dir = std::env::temp_dir().join(format!(
        "vtorrent_btc_restore_save_failure_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("utxos.json");
    let mut w = open_fixture([7u8; 64], bitcoin::Network::Regtest, path.clone()).unwrap();
    let owned = Utxo {
        txid: "bd".repeat(32),
        vout: 0,
        value: 100_000,
        address: w.current_address().unwrap(),
        height: 100,
    };
    w.add_utxo(owned.clone());
    let recipient = crate::keys::derive_address(&[9u8; 64], 0, bitcoin::Network::Regtest).unwrap();
    let (_, _, selected) = w.send_to(&recipient, 50_000, 1_000).unwrap();
    assert!(w.utxo_for_tests(&owned.txid, owned.vout).is_none());

    w.utxo_path = Some(dir.join("missing").join("utxos.json"));
    let restored = w.restore_utxos(&selected);

    assert!(
        restored.as_ref().is_err_and(|error| error
            .to_string()
            .contains("Could not persist restored BTC inputs")),
        "the restore must report the persist failure, got: {restored:?}"
    );
    assert!(
        w.utxo_for_tests(&owned.txid, owned.vout).is_none(),
        "a restore whose write failed must not claim an input the file does not hold"
    );
    drop(w);
    let reloaded = open_fixture([7u8; 64], bitcoin::Network::Regtest, path).unwrap();
    assert!(
        reloaded.utxo_for_tests(&owned.txid, owned.vout).is_none(),
        "the failed restore must leave the persisted set unchanged"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Feed a confirmed transaction into the wallet's shared set exactly as the
/// BIP-158 scan does.
fn scan_confirmed_tx(w: &BtcWallet, tx: &bitcoin::Transaction, height: u32) {
    let sync = crate::sync::BtcSync::new(
        w.headers.clone(),
        w.utxos.clone(),
        w.watch_addresses(w.next_index).unwrap(),
        w.network,
    );
    sync.record_matching_outputs(tx, height);
}

/// A transaction paying `address`, with a foreign input the wallet does not
/// track.
fn incoming_tx(address: &str, value: u64, seed: u8) -> bitcoin::Transaction {
    use std::str::FromStr;

    let script = bitcoin::Address::from_str(address)
        .unwrap()
        .require_network(bitcoin::Network::Regtest)
        .unwrap()
        .script_pubkey();
    bitcoin::Transaction {
        version: bitcoin::transaction::Version::TWO,
        lock_time: bitcoin::absolute::LockTime::ZERO,
        input: vec![bitcoin::TxIn {
            previous_output: bitcoin::OutPoint::new(bitcoin::Txid::from_byte_array([seed; 32]), 0),
            script_sig: bitcoin::ScriptBuf::new(),
            sequence: bitcoin::Sequence::MAX,
            witness: bitcoin::Witness::new(),
        }],
        output: vec![bitcoin::TxOut {
            value: bitcoin::Amount::from_sat(value),
            script_pubkey: script,
        }],
    }
}

#[test]
fn a_reorg_at_the_send_cursor_restores_the_sent_input() {
    let mut w = BtcWallet::with_network([7u8; 64], bitcoin::Network::Regtest);
    let owned = Utxo {
        txid: "ab".repeat(32),
        vout: 0,
        value: 100_000,
        address: w.current_address().unwrap(),
        height: 100,
    };
    w.add_utxo(owned.clone());
    w.set_last_scanned_height(101);
    let recipient = crate::keys::derive_address(&[9u8; 64], 0, bitcoin::Network::Regtest).unwrap();

    let (txid, raw, _) = w.send_to(&recipient, 50_000, 1_000).unwrap();
    assert!(
        w.undo_entries_for_tests().is_empty(),
        "a send cannot claim a scanned height: it may confirm at or above the cursor"
    );
    assert_eq!(w.pending_removal_count_for_tests(), 1);

    // The send confirms at 102. The scan adds the change and takes the
    // removal from the pending record, so height 102 owns it.
    let tx: bitcoin::Transaction = bitcoin::consensus::deserialize(&raw).unwrap();
    scan_confirmed_tx(&w, &tx, 102);
    assert_eq!(
        w.pending_removal_count_for_tests(),
        0,
        "the confirming height retires the pending record"
    );
    let entry = w
        .undo_entries_for_tests()
        .into_iter()
        .find(|entry| entry.height == 102)
        .expect("the confirming block is journalled");
    assert!(
        entry
            .removed
            .iter()
            .any(|removed| removed.utxo.txid == owned.txid),
        "the confirming entry must carry the removal so the fold stays complete"
    );
    assert!(
        entry.created.iter().any(|created| created.txid == txid),
        "precondition: the change is journalled at 102"
    );

    // One-block reorg to the cursor the send was built at: below the confirm
    // height, so the spend is reorged out.
    assert!(w.reset_for_reorg_at_for_tests(Some(101)));
    assert!(
        w.utxo_for_tests(&owned.txid, owned.vout).is_none(),
        "an orphaned local send may still be in mempools"
    );
    assert_eq!(w.pending_send_raw(&txid), Some(raw));
    assert!(
        w.utxo_for_tests(&txid, 1).is_none(),
        "the change created above the fork is dropped"
    );
    assert_eq!(
        w.last_scanned_height(),
        102,
        "the post-fork rescan starts at the fork + 1"
    );
}

#[test]
fn a_reorg_below_the_confirm_height_keeps_a_confirmed_send_reserved() {
    let mut w = BtcWallet::with_network([7u8; 64], bitcoin::Network::Regtest);
    let owned = Utxo {
        txid: "cd".repeat(32),
        vout: 0,
        value: 80_000,
        address: w.current_address().unwrap(),
        height: 100,
    };
    w.add_utxo(owned.clone());
    // A block at 104 touched the wallet, so a fork at 103 is covered.
    w.push_undo_for_tests(crate::utxo::UndoEntry {
        height: 104,
        created: vec![],
        removed: vec![],
    });
    w.set_last_scanned_height(105);
    let recipient = crate::keys::derive_address(&[9u8; 64], 0, bitcoin::Network::Regtest).unwrap();

    let (txid, raw, _) = w.send_to(&recipient, 40_000, 1_000).unwrap();
    let tx: bitcoin::Transaction = bitcoin::consensus::deserialize(&raw).unwrap();
    scan_confirmed_tx(&w, &tx, 106);

    let entry = w
        .undo_entries_for_tests()
        .into_iter()
        .find(|entry| entry.height == 106)
        .expect("the confirming block is journalled");
    assert!(
        entry
            .removed
            .iter()
            .any(|removed| removed.utxo.txid == owned.txid),
        "a confirmed send is journalled at its confirm height"
    );

    assert!(w.reset_for_reorg_at_for_tests(Some(103)));
    assert!(
        w.utxo_for_tests(&owned.txid, owned.vout).is_none(),
        "a reorg does not prove the original transaction left mempools"
    );
    assert_eq!(w.pending_send_raw(&txid), Some(raw));
    assert!(
        w.utxo_for_tests(&txid, 1).is_none(),
        "the change from the abandoned block is dropped"
    );
}

#[test]
fn confirmed_local_send_is_retained_after_restart() {
    let dir = std::env::temp_dir().join(format!(
        "vtr-btc-confirmed-restart-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("utxos.json");
    let mut w = open_fixture([7u8; 64], bitcoin::Network::Regtest, path.clone()).unwrap();
    let owned = Utxo {
        txid: "cc".repeat(32),
        vout: 0,
        value: 80_000,
        address: w.current_address().unwrap(),
        height: 100,
    };
    w.add_utxo(owned.clone());
    let recipient = crate::keys::derive_address(&[9u8; 64], 0, bitcoin::Network::Regtest).unwrap();
    let (txid, raw, _) = w.send_to(&recipient, 40_000, 1_000).unwrap();
    let tx: bitcoin::Transaction = bitcoin::consensus::deserialize(&raw).unwrap();
    scan_confirmed_tx(&w, &tx, 106);
    w.try_save_utxos().unwrap();
    drop(w);

    let reopened = open_fixture([7u8; 64], bitcoin::Network::Regtest, path).unwrap();
    assert_eq!(reopened.pending_send_raw(&txid), Some(raw));
    assert!(!reopened.utxos.lock().add(owned));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn competing_confirmation_and_reorg_keep_multi_input_send_held_after_restart() {
    let dir = std::env::temp_dir().join(format!(
        "vtr-btc-competing-send-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("utxos.json");
    let mut wallet = open_fixture([7; 64], bitcoin::Network::Regtest, path.clone()).unwrap();
    let address = wallet.current_address().unwrap();
    let inputs: Vec<_> = ["aa", "bb"]
        .into_iter()
        .map(|id| Utxo {
            txid: id.repeat(32),
            vout: 0,
            value: 50_000,
            address: address.clone(),
            height: 100,
        })
        .collect();
    for input in &inputs {
        wallet.add_utxo(input.clone());
    }
    wallet.set_last_scanned_height(101);
    let recipient = crate::keys::derive_address(&[9; 64], 0, bitcoin::Network::Regtest).unwrap();
    let (txid, raw, _) = wallet.send_to(&recipient, 90_000, 1_000).unwrap();
    let original: bitcoin::Transaction = bitcoin::consensus::deserialize(&raw).unwrap();
    assert_eq!(original.input.len(), 2);
    let mut competing = original.clone();
    competing.input.truncate(1);
    competing.output.truncate(1);
    competing.output[0].value = bitcoin::Amount::from_sat(49_000);
    assert_ne!(competing.compute_txid(), original.compute_txid());
    scan_confirmed_tx(&wallet, &competing, 102);
    assert_eq!(wallet.pending_send_raw(&txid), Some(raw.clone()));
    assert!(wallet.reset_for_reorg_at_for_tests(Some(101)));
    wallet.try_save_utxos().unwrap();
    drop(wallet);
    let reopened = open_fixture([7; 64], bitcoin::Network::Regtest, path).unwrap();
    assert_eq!(reopened.pending_send_raw(&txid), Some(raw));
    for input in inputs {
        assert!(
            !reopened.utxos.lock().add(input),
            "a potentially live send must hold every input"
        );
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_covered_reorg_keeps_a_pending_send_hidden_until_observed() {
    let mut w = BtcWallet::with_network([7u8; 64], bitcoin::Network::Regtest);
    let owned = Utxo {
        txid: "ef".repeat(32),
        vout: 0,
        value: 100_000,
        address: w.current_address().unwrap(),
        height: 100,
    };
    w.add_utxo(owned.clone());
    w.set_last_scanned_height(101);
    let recipient = crate::keys::derive_address(&[9u8; 64], 0, bitcoin::Network::Regtest).unwrap();

    let (_, _, _) = w.send_to(&recipient, 50_000, 1_000).unwrap();
    // Block 102 touched the wallet (an incoming payment), so a fork at 101
    // is covered by its entry.
    let incoming = incoming_tx(&w.current_address().unwrap(), 5_000, 7);
    scan_confirmed_tx(&w, &incoming, 102);

    assert!(w.reset_for_reorg_at_for_tests(Some(101)));
    assert!(
        w.utxo_for_tests(&owned.txid, owned.vout).is_none(),
        "a reorg alone must not make the sent input selectable"
    );
    assert_eq!(
        w.pending_removal_count_for_tests(),
        1,
        "the send remains pending until the scan observes it or a recovery cancels it"
    );

    let unrelated = incoming_tx(
        &crate::keys::derive_address(&[9u8; 64], 9, bitcoin::Network::Regtest).unwrap(),
        1_000,
        8,
    );
    scan_confirmed_tx(&w, &unrelated, 102);
    assert!(
        w.utxo_for_tests(&owned.txid, owned.vout).is_none(),
        "an unrelated rescan must not resurrect the pending send"
    );
}

#[test]
fn advancing_the_floor_past_the_resumed_cursor_abandons_the_recovery() {
    let mut w = wallet_awaiting_journal_recovery();
    let floor = w.retained_floor();
    assert!(w.reset_for_reorg_at(Some(floor)));
    assert!(w.journal_recovered_for_tests());
    let resumed = w.last_scanned_height();
    assert!(resumed >= floor, "precondition: the exemption is active");

    let mut prev = w.best_hash().unwrap();
    for height in 7..9u32 {
        let header = test_header(prev, height);
        prev = header.block_hash().to_byte_array();
        w.add_header(&bitcoin::consensus::encode::serialize(&header), height)
            .unwrap();
    }
    let advanced = w.retained_floor();
    assert!(
        advanced > resumed,
        "the fixture must advance the floor past the resumed cursor"
    );

    assert!(
        w.history_unavailable(),
        "an abandoned recovery must let the critical alert fire"
    );
    assert!(!w.journal_recovered_for_tests());
    assert!(
        w.undo_entries_for_tests().is_empty(),
        "the abandoned journal must not cover a later reorg"
    );
    assert_eq!(w.last_scanned_tip(), None);
    assert!(
        w.rescan_required_for_tests(),
        "the regular case 2/3 path must decide after an abandoned recovery"
    );
}

#[test]
fn the_recovery_exemption_holds_while_the_floor_stays_below_the_cursor() {
    let mut w = wallet_awaiting_journal_recovery();
    let floor = w.retained_floor();
    assert!(w.reset_for_reorg_at(Some(floor)));
    assert!(w.last_scanned_height() >= w.retained_floor());

    assert!(w.require_retained_wallet_history().is_ok());
    assert!(!w.history_unavailable());
    assert!(
        w.journal_recovered_for_tests(),
        "an active exemption must not be abandoned"
    );
}

#[test]
fn a_chain_cache_reset_clears_the_journal_recovered_marker() {
    let mut w = wallet_awaiting_journal_recovery();
    let floor = w.retained_floor();
    assert!(w.reset_for_reorg_at(Some(floor)));
    assert!(w.journal_recovered_for_tests());

    w.reset_chain_cache();

    assert!(
        !w.journal_recovered_for_tests(),
        "a stale exemption must not suppress a later alert"
    );
    assert!(
        w.history_unavailable(),
        "a full reset needs history below the floor again, so the alert returns"
    );
}

#[test]
fn synced_wallet_is_not_blocked_when_the_floor_advances_past_its_birthday() {
    let mut w = BtcWallet::new([7u8; 64]);
    *w.headers.lock() = HeaderChain::unanchored_for_tests();
    let mut prev = [0u8; 32];
    for height in 0..7u32 {
        let header = test_header(prev, height);
        prev = header.block_hash().to_byte_array();
        w.add_header(&bitcoin::consensus::encode::serialize(&header), height)
            .unwrap();
    }
    w.set_header_retention(2);
    w.set_birthday(1);

    assert!(
        !w.history_unavailable(),
        "a wallet with complete history is not blocked by a stale birthday"
    );
}

fn test_header(prev: [u8; 32], nonce: u32) -> bitcoin::blockdata::block::Header {
    use bitcoin::blockdata::block::{Header, Version};
    use bitcoin::{BlockHash, CompactTarget, TxMerkleNode};

    let bits = CompactTarget::from_consensus(0x207fffff);
    let mut nonce = nonce;
    loop {
        let header = Header {
            version: Version::ONE,
            prev_blockhash: BlockHash::from_byte_array(prev),
            merkle_root: TxMerkleNode::all_zeros(),
            time: 1_700_000_000 + nonce,
            bits,
            nonce,
        };
        if header.validate_pow(bits.into()).is_ok() {
            return header;
        }
        nonce += 1;
    }
}

#[test]
fn test_balance_tracks_utxos() {
    let w = BtcWallet::new([7u8; 64]);
    w.add_utxo(Utxo {
        txid: "11".repeat(32),
        vout: 0,
        value: 5000,
        address: "bc1qtest".to_string(),
        height: 1,
    });
    assert_eq!(w.balance(), 5000);
}

#[test]
fn reorg_rebuilds_chain_outputs_from_the_start() {
    let mut w = BtcWallet::new([7u8; 64]);
    for (txid, height) in [("aa", 100u32), ("bb", 120), ("cc", 121)] {
        w.add_utxo(Utxo {
            txid: txid.repeat(32),
            vout: 0,
            value: 1000,
            address: "bc1qtest".to_string(),
            height,
        });
    }
    w.mark_synced();
    w.set_last_scanned_height(200);

    w.reset_chain_cache_from(Some(120));

    assert_eq!(
        w.last_scanned_height(),
        0,
        "reorg must rebuild outputs spent on the abandoned branch"
    );
    assert!(!w.synced(), "a reorg invalidates the synced flag");
    assert_eq!(
        w.balance(),
        0,
        "outputs stay hidden until the shortened rescan completes"
    );
    let kept: Vec<_> = w
        .utxos
        .lock()
        .list()
        .iter()
        .map(|u| u.txid[..2].to_string())
        .collect();
    assert!(kept.is_empty(), "chain outputs must be rebuilt");
}

#[test]
fn rebuilt_lineage_still_forces_a_full_rescan() {
    let mut w = BtcWallet::new([7u8; 64]);
    w.add_utxo(Utxo {
        txid: "dd".repeat(32),
        vout: 0,
        value: 1000,
        address: "bc1qtest".to_string(),
        height: 120,
    });
    w.push_undo_for_tests(crate::utxo::UndoEntry {
        height: 120,
        created: vec![],
        removed: vec![],
    });
    w.set_scan_progress(200, Some([3u8; 32]));

    w.reset_chain_cache();

    assert_eq!(
        w.last_scanned_height(),
        0,
        "an unknown fork means start over"
    );
    assert!(w.utxos.lock().list().is_empty());
    assert!(
        w.undo_entries_for_tests().is_empty(),
        "a full reset must drop the abandoned journal"
    );
    assert_eq!(
        w.last_scanned_tip(),
        None,
        "a full reset must not keep the abandoned tip"
    );
}

#[test]
fn the_height_only_setter_clears_a_stored_tip() {
    let mut w = BtcWallet::new([7u8; 64]);
    w.set_scan_progress(10, Some([5u8; 32]));
    assert_eq!(
        w.last_scanned_tip(),
        Some([5u8; 32]),
        "precondition: a tip is recorded"
    );

    w.set_last_scanned_height(11);

    assert_eq!(w.last_scanned_height(), 11);
    assert_eq!(
        w.last_scanned_tip(),
        None,
        "a cursor written without a tip must not keep the previous lineage"
    );
}

#[test]
fn scan_progress_persists_the_cursor_without_a_previous_processs_tip() {
    let path = std::env::temp_dir().join(format!("btc-progress-{}.json", std::process::id()));
    let mut w = open_fixture([7u8; 64], bitcoin::Network::Regtest, path.clone()).unwrap();
    w.set_scan_progress(42, Some([9u8; 32]));
    drop(w);

    let loaded = open_fixture([7u8; 64], bitcoin::Network::Regtest, path.clone()).unwrap();
    assert_eq!(loaded.last_scanned_height(), 42);
    assert_eq!(
        loaded.last_scanned_tip(),
        None,
        "the tip describes a journal that does not survive the process"
    );
    std::fs::remove_file(path).unwrap();
}

#[test]
fn test_best_height_default_zero() {
    let w = BtcWallet::new([7u8; 64]);
    assert_eq!(w.best_height(), 0);
}

#[test]
fn test_synced_default_false() {
    let w = BtcWallet::new([7u8; 64]);
    assert!(!w.synced());
}

fn contract(order_id: &str, input: Option<(&str, u32)>) -> crate::utxo::SwapContract {
    crate::utxo::SwapContract {
        order_id: order_id.into(),
        funding_txid: "ab".repeat(32),
        hash_lock: [0u8; 32],
        recipient: "bc1qrecipient".into(),
        refund_address: "bc1qrefund".into(),
        expiry: 100,
        amount: 10_000,
        refund_raw: None,
        input_txid: input.map(|(t, _)| t.to_string()),
        input_vout: input.map(|(_, v)| v),
        input_released: false,
    }
}

#[test]
fn test_release_swap_reservation_makes_an_unspent_input_spendable() {
    let dir = std::env::temp_dir().join(format!(
        "vtr-btc-release-spendable-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("utxos.json");
    let w = open_fixture([7u8; 64], bitcoin::Network::Regtest, path.clone()).unwrap();
    w.add_utxo(Utxo {
        txid: "ce".repeat(32),
        vout: 0,
        value: 50_000,
        address: "bc1qtest".into(),
        height: 1,
    });
    let mut set = w.utxos.lock();
    set.reserve_utxo(Utxo {
        txid: "ce".repeat(32),
        vout: 0,
        value: 50_000,
        address: "bc1qtest".into(),
        height: 1,
    });
    set.record_swap_contract(contract("order2", Some((&"ce".repeat(32), 0))));
    set.save(&path).unwrap();
    drop(set);

    assert!(w.release_swap_reservation("order2").unwrap());
    assert_eq!(w.list_utxos().len(), 1, "released input must be spendable");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_release_swap_reservation_restores_input_and_persists() {
    let dir = std::env::temp_dir().join(format!(
        "vtr-btc-release-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("utxos.json");

    let w = open_fixture([7u8; 64], bitcoin::Network::Regtest, path.clone()).unwrap();
    w.add_utxo(Utxo {
        txid: "cd".repeat(32),
        vout: 0,
        value: 50_000,
        address: "bc1qtest".into(),
        height: 1,
    });
    // Reserve the input and record a contract pointing at it.
    let mut set = w.utxos.lock();
    set.reserve(&"cd".repeat(32), 0);
    set.record_swap_contract(contract("order1", Some((&"cd".repeat(32), 0))));
    set.save(&path).unwrap();
    drop(set);
    assert!(w.list_utxos().is_empty());

    assert!(w.release_swap_reservation("order1").unwrap());
    // The contract is gone and the input can be re-added by a rescan.
    assert!(w.swap_contract("order1").is_none());
    w.add_utxo(Utxo {
        txid: "cd".repeat(32),
        vout: 0,
        value: 50_000,
        address: "bc1qtest".into(),
        height: 1,
    });
    assert_eq!(w.list_utxos().len(), 1);

    // The release persisted: a fresh wallet sees no reservation.
    drop(w);
    let reloaded = open_fixture([7u8; 64], bitcoin::Network::Regtest, path.clone()).unwrap();
    reloaded.add_utxo(Utxo {
        txid: "cd".repeat(32),
        vout: 0,
        value: 50_000,
        address: "bc1qtest".into(),
        height: 1,
    });
    assert!(reloaded.list_utxos().is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_released_swap_cannot_be_re_reserved_by_a_covered_rollback() {
    let mut w = BtcWallet::new([7u8; 64]);
    let record = Utxo {
        txid: "ce".repeat(32),
        vout: 0,
        value: 40_000,
        address: "bc1qtest".into(),
        height: 5,
    };
    {
        let mut set = w.utxos.lock();
        set.reserve_utxo(record.clone());
        set.record_swap_contract(contract("order1", Some((&record.txid, record.vout))));
        assert!(set.note_spend(&record.txid, record.vout));
        set.record_reservation_spend(record.clone(), 10);
    }

    assert!(w.release_swap_reservation("order1").unwrap());
    assert!(w.swap_contract("order1").is_none());
    assert!(!w.reserved_input_spent(&record.txid, record.vout));
    assert_eq!(
        w.observed_reservation_spend_count_for_tests(),
        0,
        "releasing the contract must drop the observation that would re-reserve it"
    );

    w.push_undo_for_tests(crate::utxo::UndoEntry {
        height: 11,
        created: vec![],
        removed: vec![],
    });
    assert!(w.reset_for_reorg_at_for_tests(Some(10)));

    assert!(
        w.reserved_utxo(&record.txid, record.vout).is_none(),
        "the contract is gone, so a covered rollback must not re-reserve the outpoint"
    );
    assert!(
        !w.reserved_input_spent(&record.txid, record.vout),
        "an observation of a released swap must not survive the rollback"
    );
}

#[test]
fn test_release_skips_contract_without_tracked_input() {
    // Contracts persisted before input tracking existed must never be
    // auto-released, since we cannot identify the reserved outpoint.
    let w = BtcWallet::new([7u8; 64]);
    {
        let mut set = w.utxos.lock();
        set.record_swap_contract(contract("legacy", None));
    }
    assert!(!w.release_swap_reservation("legacy").unwrap());
    assert!(w.swap_contract("legacy").is_some(), "contract must remain");
}
