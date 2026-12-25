use super::*;

#[test]
fn has_wallet_history_covers_every_state_indicator() {
    assert!(!UtxoSet::new().has_wallet_history());

    let mut set = UtxoSet::new();
    set.insert_direct(utxo("aa", 0, 1));
    assert!(set.has_wallet_history());

    let mut set = UtxoSet::new();
    set.reserve("aa", 0);
    assert!(set.has_wallet_history());

    let mut set = UtxoSet::new();
    set.reserve_utxo(utxo("aa", 0, 1));
    assert!(set.has_wallet_history());

    let mut set = UtxoSet::new();
    set.reserve("aa", 0);
    assert!(set.note_spend("aa", 0));
    assert!(set.has_wallet_history());

    let mut set = UtxoSet::new();
    set.set_next_index(1);
    assert!(set.has_wallet_history());

    let mut set = UtxoSet::new();
    set.set_last_scanned_height(1);
    assert!(set.has_wallet_history());

    let mut set = UtxoSet::new();
    set.set_rescan_required(true);
    assert!(set.has_wallet_history());

    let mut set = UtxoSet::new();
    set.set_birthday(Some(1));
    assert!(set.has_wallet_history());

    let mut set = UtxoSet::new();
    set.set_last_scanned_tip(Some([7u8; 32]));
    assert!(set.has_wallet_history());

    let mut set = UtxoSet::new();
    set.push_undo(UndoEntry {
        height: 1,
        created: vec![],
        removed: vec![],
    });
    assert!(set.has_wallet_history());

    let mut set = UtxoSet::new();
    set.record_pending_removals(&[utxo("aa", 0, 1)], "txid", 1);
    assert!(set.has_wallet_history());

    let mut set = UtxoSet::new();
    set.record_swap_transaction("txid".into(), vec![1]);
    assert!(set.has_wallet_history());

    let mut set = UtxoSet::new();
    set.seen_funds = true;
    assert!(set.has_wallet_history());
}

#[test]
fn corrupt_pending_removals_fail_closed() {
    let dir = std::env::temp_dir().join(format!(
        "vtr-corrupt-pending-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("utxos.json");
    let mut json = serde_json::to_value(UtxoSet::new()).unwrap();
    json["pending_removals"] = serde_json::json!([{"txid": "broken"}]);
    std::fs::write(&path, serde_json::to_vec(&json).unwrap()).unwrap();
    assert!(UtxoSet::load(&path).is_err());
    assert!(
        crate::wallet::BtcWallet::with_persistence([7; 64], bitcoin::Network::Regtest, path)
            .is_err()
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn corrupt_undo_cannot_silently_discard_confirmed_send_history() {
    let dir = std::env::temp_dir().join(format!(
        "vtr-corrupt-confirmed-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("utxos.json");
    let mut json = serde_json::to_value(UtxoSet::new()).unwrap();
    json["undo"] = serde_json::json!([{"height": 1, "removed": "corrupt"}]);
    std::fs::write(&path, serde_json::to_vec(&json).unwrap()).unwrap();
    assert!(UtxoSet::load(&path).is_err());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn legacy_journal_removals_become_fail_closed_holds() {
    let dir = std::env::temp_dir().join(format!(
        "vtr-legacy-journal-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("utxos.json");
    let spent = utxo("ba", 0, 100_000);
    let json = serde_json::json!({
        "utxos": [utxo("bb", 0, 5_000)],
        "undo": [{
            "height": 106,
            "created": [],
            "removed": [{"utxo": spent, "prior": "Free"}],
        }],
    });
    std::fs::write(&path, serde_json::to_vec(&json).unwrap()).unwrap();

    let loaded = UtxoSet::load(&path).unwrap();
    assert_eq!(
        loaded.pending_removals().len(),
        1,
        "a legacy confirmed removal must become a hold"
    );
    assert_eq!(loaded.pending_removals()[0].removed.utxo.txid, spent.txid);
    assert!(
        loaded.pending_removals()[0].raw.is_none(),
        "a legacy hold has no signed bytes to retry"
    );
    let mut loaded = loaded;
    assert!(
        !loaded.add(spent),
        "a legacy hold must keep the input unselectable"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn current_format_journal_never_creates_holds() {
    let dir = std::env::temp_dir().join(format!(
        "vtr-current-journal-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("utxos.json");
    let mut set = UtxoSet::new();
    set.push_undo(UndoEntry {
        height: 106,
        created: vec![],
        removed: vec![RemovedOutput {
            utxo: utxo("bc", 0, 100_000),
            prior: PriorState::Free,
        }],
    });
    set.save(&path).unwrap();

    let loaded = UtxoSet::load(&path).unwrap();
    assert!(
        loaded.pending_removals().is_empty(),
        "a spend recorded by current code is not an unknown local send"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn an_out_of_order_journal_entry_cannot_discard_a_local_send() {
    let mut set = UtxoSet::new();
    let input = utxo("aa", 0, 500);
    set.record_pending_removals(std::slice::from_ref(&input), "ff", 5);
    set.record_pending_send_raw("ff", &[1, 2, 3]);
    let removed = set.take_pending_removal("ff", "aa", 0).unwrap();
    set.push_undo(UndoEntry {
        height: 10,
        created: vec![],
        removed: vec![],
    });
    set.push_undo(UndoEntry {
        height: 9,
        created: vec![],
        removed: vec![removed],
    });
    assert_eq!(set.pending_removals().len(), 1);
    assert!(!set.add(input));
    assert_eq!(
        set.pending_removals()[0].raw.as_deref(),
        Some(&[1, 2, 3][..])
    );
}

#[test]
fn pruning_a_confirmed_local_send_retains_its_hold() {
    let mut set = UtxoSet::new();
    let input = utxo("aa", 0, 500);
    set.record_pending_removals(std::slice::from_ref(&input), "ff", 5);
    set.record_pending_send_raw("ff", &[1, 2, 3]);
    let removed = set.take_pending_removal("ff", "aa", 0).unwrap();
    set.push_undo(UndoEntry {
        height: 10,
        created: vec![],
        removed: vec![removed],
    });
    set.prune_undo(11, MAX_UNDO_ENTRIES);
    assert_eq!(set.pending_removals().len(), 1);
    assert!(!set.add(input));
    assert_eq!(
        set.pending_removals()[0].raw.as_deref(),
        Some(&[1, 2, 3][..])
    );
}

fn utxo(txid: &str, vout: u32, value: u64) -> Utxo {
    Utxo {
        txid: txid.to_string(),
        vout,
        value,
        address: "bc1qtest".to_string(),
        height: 100,
    }
}

fn swap_contract(order_id: &str, input: Option<(&str, u32)>) -> SwapContract {
    SwapContract {
        order_id: order_id.to_string(),
        funding_txid: format!("funding{order_id}"),
        hash_lock: [0u8; 32],
        recipient: "bc1q".to_string(),
        refund_address: "bc1q".to_string(),
        expiry: 100,
        amount: 1000,
        refund_raw: None,
        input_txid: input.map(|(txid, _)| txid.to_string()),
        input_vout: input.map(|(_, vout)| vout),
        input_released: false,
    }
}

#[test]
fn test_add_and_total() {
    let mut set = UtxoSet::new();
    set.add(utxo("a", 0, 1000));
    set.add(utxo("b", 0, 2000));
    assert_eq!(set.total(), 3000);
}

#[test]
fn test_dedup() {
    let mut set = UtxoSet::new();
    set.add(utxo("a", 0, 1000));
    set.add(utxo("a", 0, 1000));
    assert_eq!(set.list().len(), 1);
}

#[test]
fn test_select_covers_amount() {
    let mut set = UtxoSet::new();
    set.add(utxo("a", 0, 500));
    set.add(utxo("b", 0, 1000));
    set.add(utxo("c", 0, 2000));
    let selected = set.select(1500, 100).unwrap();
    assert!(selected.iter().map(|u| u.value).sum::<u64>() >= 1600);
}

#[test]
fn test_select_rejects_overflowing_amount_or_fee() {
    let mut set = UtxoSet::new();
    set.add(utxo("a", 0, 1000));
    assert!(set.select(u64::MAX, 1).is_none());
    assert!(set.select(1, u64::MAX).is_none());
    assert!(set.select(crate::MAX_MONEY_SATS + 1, 0).is_none());
}

#[test]
fn test_select_insufficient() {
    let mut set = UtxoSet::new();
    set.add(utxo("a", 0, 100));
    assert!(set.select(1000, 0).is_none());
}

#[test]
fn test_save_and_load() {
    let dir = std::env::temp_dir().join("vtorrent_utxo_test");
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("utxos.json");

    let mut set = UtxoSet::new();
    set.add(utxo("aa", 0, 5000));
    set.add(utxo("bb", 1, 3000));
    set.save(&path).unwrap();

    let loaded = UtxoSet::load(&path).unwrap();
    assert_eq!(loaded.total(), 8000);
    assert_eq!(loaded.list().len(), 2);

    let _ = std::fs::remove_file(&path);
}

#[cfg(unix)]
#[test]
fn save_ignores_a_stale_fixed_temporary_symlink() {
    let dir = std::env::temp_dir().join(format!(
        "vtr-utxo-symlink-{}-{}",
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
    UtxoSet::new().save(&path).unwrap();
    assert_eq!(std::fs::read(&victim).unwrap(), b"must not be overwritten");
    assert!(path.exists());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn create_new_never_replaces_an_existing_file() {
    let dir = std::env::temp_dir().join(format!(
        "vtr-utxo-create-new-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("utxos.json");
    let existing = b"{\"journal_version\":3,\"utxos\":[]}";
    std::fs::write(&path, existing).unwrap();
    let error = UtxoSet::new().create_new(&path).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
    assert_eq!(std::fs::read(&path).unwrap(), existing);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn test_load_nonexistent_returns_empty() {
    let path = std::env::temp_dir().join("nonexistent_utxo_file.json");
    let set = UtxoSet::load(&path).unwrap();
    assert_eq!(set.total(), 0);
}

#[test]
fn test_release_restores_selectability() {
    let mut set = UtxoSet::new();
    set.add(utxo("a", 0, 5000));
    set.reserve("a", 0);
    assert!(set.list().is_empty(), "reserved input must leave selection");
    assert!(set.release("a", 0), "release must report the reservation");
    assert!(!set.release("a", 0), "second release is a no-op");
    // A rescan can now re-add it.
    set.add(utxo("a", 0, 5000));
    assert_eq!(set.list().len(), 1);
}

#[test]
fn test_scan_cursor_round_trips() {
    let dir = std::env::temp_dir().join(format!("vtorrent_utxo_cursor_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("utxos.json");
    let mut set = UtxoSet::new();
    set.set_last_scanned_height(123);
    set.save(&path).unwrap();
    let loaded = UtxoSet::load(&path).unwrap();
    assert_eq!(loaded.last_scanned_height(), 123);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_note_spend_marks_a_reserved_outpoint() {
    let mut set = UtxoSet::new();
    set.add(utxo("a", 0, 5000));
    set.reserve_utxo(utxo("a", 0, 5000));
    assert!(set.reserved_utxo("a", 0).is_some());
    assert!(set.note_spend("a", 0));
    assert!(set.reserved_utxo("a", 0).is_none());
    assert!(set.was_reserved_spent("a", 0));
    assert!(!set.note_spend("a", 0));
    set.clear_spent_reserved("a", 0);
    assert!(!set.was_reserved_spent("a", 0));
}

#[test]
fn add_does_not_revive_a_spent_reservation() {
    let mut set = UtxoSet::new();
    let output = utxo("a", 0, 5000);
    set.reserve_utxo(output.clone());
    assert!(set.note_spend("a", 0));
    assert!(!set.add(output));
    assert!(set.list().is_empty());
    assert!(set.was_reserved_spent("a", 0));
}

#[test]
fn reserve_utxo_clears_a_stale_spent_marker() {
    let mut set = UtxoSet::new();
    set.reserve_utxo(utxo("a", 0, 5000));
    assert!(set.note_spend("a", 0));
    set.reserve_utxo(utxo("a", 0, 5000));
    assert!(!set.was_reserved_spent("a", 0));
    assert!(set.reserved_utxo("a", 0).is_some());
}

#[test]
fn rollback_of_a_spent_reservation_keeps_a_live_contract_reserved() {
    let mut set = UtxoSet::new();
    let output = utxo("a", 0, 5000);
    set.reserve_utxo(output.clone());
    set.record_swap_contract(swap_contract("order", Some(("a", 0))));
    assert!(set.note_spend("a", 0));
    set.restore_removed(RemovedOutput {
        utxo: output,
        prior: PriorState::SpentReserved,
    });
    assert!(set.list().is_empty());
    assert!(set.reserved_utxo("a", 0).is_some());
    assert!(!set.was_reserved_spent("a", 0));
}

#[test]
fn forgetting_a_creation_keeps_a_live_contract_reserved() {
    let mut set = UtxoSet::new();
    set.reserve_utxo(utxo("a", 0, 5000));
    set.record_swap_contract(swap_contract("order", Some(("a", 0))));
    set.forget_outpoint("a", 0);
    assert!(set.reserved_utxo("a", 0).is_some());
}

#[test]
fn test_rollback_above_keeps_blocks_at_or_below_the_fork() {
    let mut set = UtxoSet::new();
    for (txid, height) in [
        ("old", 100u32),
        ("fork", 120),
        ("above", 121),
        ("newer", 130),
    ] {
        set.add(Utxo {
            txid: txid.to_string(),
            vout: 0,
            value: 1000,
            address: "bc1qtest".to_string(),
            height,
        });
    }
    set.reserve("reserved", 0);
    set.set_next_index(9);

    set.rollback_above(120);

    let mut kept: Vec<_> = set.list().iter().map(|u| u.txid.clone()).collect();
    kept.sort();
    assert_eq!(kept, vec!["fork".to_string(), "old".to_string()]);
    assert_eq!(set.next_index(), 9, "address index is not chain state");
    assert!(
        set.release("reserved", 0),
        "reservation must survive a reorg"
    );
}

#[test]
fn test_rollback_above_zero_keeps_only_mempool_entries() {
    let mut set = UtxoSet::new();
    set.add(Utxo {
        txid: "mempool".to_string(),
        vout: 0,
        value: 500,
        address: "bc1qtest".to_string(),
        height: 0,
    });
    set.add(utxo("confirmed", 0, 1000));

    set.rollback_above(0);

    assert_eq!(set.list().len(), 1);
    assert_eq!(set.list()[0].txid, "mempool");
}

#[test]
fn test_clear_chain_utxos_preserves_recovery_metadata() {
    let mut set = UtxoSet::new();
    set.add(utxo("a", 0, 5000));
    set.reserve("b", 0);
    set.reserve_utxo(utxo("c", 0, 5000));
    assert!(set.note_spend("c", 0));
    set.set_next_index(7);
    set.record_swap_transaction("tx1".into(), vec![1, 2, 3]);
    set.record_swap_contract(SwapContract {
        order_id: "order1".into(),
        funding_txid: "tx1".into(),
        hash_lock: [0u8; 32],
        recipient: "bc1q".into(),
        refund_address: "bc1q".into(),
        expiry: 100,
        amount: 1000,
        refund_raw: None,
        input_txid: Some("b".into()),
        input_vout: Some(0),
        input_released: false,
    });

    set.clear_chain_utxos();

    assert!(set.list().is_empty());
    assert_eq!(set.next_index(), 7);
    assert!(
        !set.was_reserved_spent("c", 0),
        "chain-derived spend observations must be rebuilt by a rescan"
    );
    assert!(set.release("b", 0), "reservation must survive a reorg");
    assert!(set.pending_swap_transactions().contains_key("tx1"));
    assert!(set.swap_contract("order1").is_some());
}

#[test]
fn undo_entry_restores_outputs_removed_above_the_fork() {
    let mut set = UtxoSet::new();
    set.add(Utxo {
        txid: "aa".into(),
        vout: 0,
        value: 500,
        address: "bc1q".into(),
        height: 5,
    });
    set.push_undo(UndoEntry {
        height: 6,
        created: vec![Utxo {
            txid: "bb".into(),
            vout: 0,
            value: 700,
            address: "bc1q".into(),
            height: 6,
        }],
        removed: vec![RemovedOutput {
            utxo: Utxo {
                txid: "aa".into(),
                vout: 0,
                value: 500,
                address: "bc1q".into(),
                height: 5,
            },
            prior: PriorState::Free,
        }],
    });
    set.add(Utxo {
        txid: "bb".into(),
        vout: 0,
        value: 700,
        address: "bc1q".into(),
        height: 6,
    });
    set.remove("aa", 0);

    assert!(set.undo_above(5));
    let ids: Vec<_> = set.list().iter().map(|u| u.txid.clone()).collect();
    assert_eq!(
        ids,
        vec!["aa".to_string()],
        "created above fork dropped, removed restored"
    );
    assert_eq!(set.list()[0].value, 500);
    assert_eq!(set.list()[0].height, 5);
}

#[test]
fn undo_restores_reserved_state_instead_of_freeing_the_input() {
    let mut set = UtxoSet::new();
    let reserved = utxo("cc", 0, 900);
    set.reserve_utxo(reserved.clone());
    set.record_swap_contract(SwapContract {
        order_id: "order-cc".into(),
        funding_txid: "ff".into(),
        hash_lock: [0u8; 32],
        recipient: "bc1q".into(),
        refund_address: "bc1q".into(),
        expiry: 100,
        amount: 900,
        refund_raw: None,
        input_txid: Some("cc".into()),
        input_vout: Some(0),
        input_released: false,
    });
    set.note_spend("cc", 0);
    set.push_undo(UndoEntry {
        height: 7,
        created: vec![],
        removed: vec![RemovedOutput {
            utxo: reserved.clone(),
            prior: PriorState::Reserved(reserved.clone()),
        }],
    });

    assert!(set.undo_above(6));
    assert!(
        set.reserved_utxo("cc", 0).is_some(),
        "input returns reserved, not selectable"
    );
    assert!(
        !set.was_reserved_spent("cc", 0),
        "a restored reservation must not stay marked spent"
    );
    assert!(!set.list().iter().any(|u| u.txid == "cc"));
}

#[test]
fn undo_does_not_resurrect_a_reservation_a_released_swap_no_longer_needs() {
    let mut set = UtxoSet::new();
    let reserved = utxo("cd", 0, 900);
    set.reserve_utxo(reserved.clone());
    set.record_swap_contract(SwapContract {
        order_id: "order-cd".into(),
        funding_txid: "fe".into(),
        hash_lock: [0u8; 32],
        recipient: "bc1q".into(),
        refund_address: "bc1q".into(),
        expiry: 100,
        amount: 900,
        refund_raw: None,
        input_txid: Some("cd".into()),
        input_vout: Some(0),
        input_released: false,
    });
    set.push_undo(UndoEntry {
        height: 7,
        created: vec![],
        removed: vec![RemovedOutput {
            utxo: reserved.clone(),
            prior: PriorState::Reserved(reserved.clone()),
        }],
    });
    // The swap is released before the reorg: nothing can release the
    // reservation again, so restoring it would hide the input forever.
    set.note_spend("cd", 0);
    set.remove_swap_contract("order-cd");

    assert!(set.undo_above(6));
    assert!(
        set.reserved_utxo("cd", 0).is_none(),
        "no live swap holds the outpoint, so it must not come back reserved"
    );
    assert!(
        set.list().iter().any(|u| u.txid == "cd" && u.vout == 0),
        "the outpoint must return spendable"
    );
    assert!(!set.was_reserved_spent("cd", 0));
}

#[test]
fn undo_above_restores_a_spent_reserved_outpoint_as_already_spent() {
    let mut set = UtxoSet::new();
    let record = utxo("dd", 0, 400);
    set.reserve_utxo(record.clone());
    set.push_undo(UndoEntry {
        height: 8,
        created: vec![],
        removed: vec![RemovedOutput {
            utxo: record,
            prior: PriorState::SpentReserved,
        }],
    });

    assert!(set.undo_above(7));
    assert!(set.was_reserved_spent("dd", 0));
    assert!(set.reserved_utxo("dd", 0).is_none());
    assert!(
        !set.release("dd", 0),
        "a spent reservation must not reappear as reserved"
    );
    assert!(!set.list().iter().any(|u| u.txid == "dd"));
}

#[test]
fn outpoint_finds_spendable_and_reserved_records() {
    let mut set = UtxoSet::new();
    set.add(utxo("aa", 0, 500));
    set.reserve_utxo(utxo("bb", 1, 700));

    let spendable = set.outpoint("aa", 0).expect("spendable outpoint");
    assert_eq!(spendable.value, 500);
    let reserved = set.outpoint("bb", 1).expect("reserved outpoint");
    assert_eq!(reserved.value, 700);
    assert_eq!(reserved.vout, 1);
    assert_eq!(reserved.height, 100);
    assert!(set.outpoint("cc", 0).is_none());
}

#[test]
fn undo_above_drops_an_outpoint_a_block_created_and_spent() {
    let mut set = UtxoSet::new();
    // A block can create an output and spend it in the same block. Undoing
    // the block must leave the outpoint absent: the restore of the spend
    // must not resurrect the creation that is also being undone.
    let created = Utxo {
        txid: "ab".repeat(32),
        vout: 0,
        value: 700,
        address: "bc1q".into(),
        height: 9,
    };
    set.push_undo(UndoEntry {
        height: 9,
        created: vec![created.clone()],
        removed: vec![RemovedOutput {
            utxo: created,
            prior: PriorState::Free,
        }],
    });

    assert!(set.undo_above(8));
    assert!(
        set.outpoint(&"ab".repeat(32), 0).is_none(),
        "an output created and spent in the undone block must not be restored"
    );
    assert!(set.list().is_empty());
}

#[test]
fn undo_above_reports_no_coverage_when_the_fork_is_below_the_journal() {
    let mut set = UtxoSet::new();
    set.push_undo(UndoEntry {
        height: 10,
        created: vec![],
        removed: vec![],
    });
    assert!(!set.undo_above(5));
    assert_eq!(set.undo_entries().len(), 1, "no partial application");
}

#[test]
fn undo_above_reports_no_coverage_for_an_unordered_or_gapped_journal() {
    // `push_undo` drops an out-of-order entry, so build the bad journals
    // directly: the coverage check must reject them without mutating.
    for entries in [
        vec![
            UndoEntry {
                height: 12,
                created: vec![utxo("aa", 0, 500)],
                removed: vec![],
            },
            UndoEntry {
                height: 10,
                created: vec![],
                removed: vec![],
            },
        ],
        vec![UndoEntry {
            height: 12,
            created: vec![],
            removed: vec![],
        }],
    ] {
        let mut set = UtxoSet::new();
        set.add(utxo("aa", 0, 500));
        set.set_last_scanned_tip(Some([9u8; 32]));
        set.set_undo_raw(entries);
        let before = serde_json::to_string(&set).unwrap();

        assert!(!set.undo_above(9), "a bad journal must not claim coverage");
        assert_eq!(
            serde_json::to_string(&set).unwrap(),
            before,
            "an uncovered rollback must leave the set byte-identical"
        );
    }
}

#[test]
fn undo_above_clears_reservation_state_of_a_dropped_created_outpoint() {
    let record = utxo("aa", 0, 500);
    let mut set = UtxoSet::new();
    set.reserve_utxo(record.clone());
    // The outpoint is created at 101, reserved, then spent while reserved
    // at 102. Its creation is above the fork, so the rollback drops it.
    set.push_undo(UndoEntry {
        height: 101,
        created: vec![record.clone()],
        removed: vec![],
    });
    set.push_undo(UndoEntry {
        height: 102,
        created: vec![],
        removed: vec![RemovedOutput {
            utxo: record.clone(),
            prior: PriorState::Reserved(record.clone()),
        }],
    });
    set.note_spend(&record.txid, record.vout);

    assert!(set.undo_above(100));
    assert!(
        set.outpoint(&record.txid, record.vout).is_none(),
        "a dropped creation must not leave a phantom reservation"
    );
    assert!(!set.was_reserved_spent(&record.txid, record.vout));
    assert!(!set.release(&record.txid, record.vout));
    assert!(!set.reserved.contains(&(record.txid.clone(), record.vout)));
}

#[test]
fn undo_above_does_not_resurrect_a_reservation_for_a_dropped_created_outpoint() {
    let record = utxo("ab", 0, 700);
    let mut set = UtxoSet::new();
    set.reserve_utxo(record.clone());
    assert!(set.note_spend(&record.txid, record.vout));
    // The reconciliation scan observed the spend, but the outpoint's own
    // creation is above the fork, so the replay drops it entirely. Restoring
    // the observation afterwards would reserve an outpoint that no longer
    // exists anywhere else in the set.
    set.record_reservation_spend(record.clone(), 101);
    set.push_undo(UndoEntry {
        height: 101,
        created: vec![record.clone()],
        removed: vec![],
    });
    set.push_undo(UndoEntry {
        height: 102,
        created: vec![],
        removed: vec![],
    });

    assert!(set.undo_above(100));
    assert!(
        set.outpoint(&record.txid, record.vout).is_none(),
        "a dropped creation must not return as a phantom reservation"
    );
    assert!(!set.was_reserved_spent(&record.txid, record.vout));
    assert!(!set.release(&record.txid, record.vout));
    assert!(!set.reserved.contains(&(record.txid.clone(), record.vout)));
}

#[test]
fn undo_above_restores_a_reservation_observed_spent_by_reconciliation() {
    let record = utxo("aa", 0, 500);
    let mut set = UtxoSet::new();
    set.reserve_utxo(record.clone());
    set.record_swap_contract(swap_contract("live", Some((&record.txid, record.vout))));
    assert!(set.note_spend(&record.txid, record.vout));
    set.record_reservation_spend(record.clone(), 10);
    assert!(set.was_reserved_spent(&record.txid, record.vout));
    set.push_undo(UndoEntry {
        height: 10,
        created: vec![],
        removed: vec![],
    });

    assert!(set.undo_above(9));
    assert!(
        !set.was_reserved_spent(&record.txid, record.vout),
        "a covered rollback must not leave the observed spend behind"
    );
    assert!(
        set.reserved_utxo(&record.txid, record.vout).is_some(),
        "the outpoint returns to its pre-observation reserved state"
    );
}

#[test]
fn undo_above_does_not_re_reserve_an_observation_no_contract_holds() {
    let record = utxo("af", 0, 500);
    let mut set = UtxoSet::new();
    set.reserve_utxo(record.clone());
    assert!(set.note_spend(&record.txid, record.vout));
    set.record_reservation_spend(record.clone(), 10);
    set.push_undo(UndoEntry {
        height: 10,
        created: vec![],
        removed: vec![],
    });

    assert!(set.undo_above(9));

    assert!(
        !set.was_reserved_spent(&record.txid, record.vout),
        "the rollback still undoes the observation"
    );
    assert!(
        set.reserved_utxo(&record.txid, record.vout).is_none(),
        "no contract holds the outpoint, so restoring the reservation would hide it forever"
    );
    assert!(
        set.observed_reservation_spends.is_empty(),
        "the restored observation must not be kept for a later rollback"
    );

    assert!(
        set.outpoint(&record.txid, record.vout).is_some(),
        "the observed spend was on the abandoned branch, so the outpoint is unspent again"
    );
    assert_eq!(
        set.total(),
        record.value,
        "a restored outpoint must count toward the balance, not just stop being reserved"
    );
}

#[test]
fn undo_above_restores_an_outpoint_whose_contract_was_released() {
    let record = utxo("aj", 0, 700);
    let mut set = UtxoSet::new();
    set.reserve_utxo(record.clone());
    set.record_swap_contract(swap_contract("order1", Some((&record.txid, record.vout))));
    assert!(set.note_spend(&record.txid, record.vout));
    set.record_reservation_spend(record.clone(), 10);

    set.release(&record.txid, record.vout);
    set.remove_swap_contract("order1");
    assert!(set.reserved_utxo(&record.txid, record.vout).is_none());
    assert_eq!(set.total(), 0, "a spent reservation is not spendable");

    set.push_undo(UndoEntry {
        height: 10,
        created: vec![],
        removed: vec![],
    });
    assert!(set.undo_above(9));

    assert!(
        set.reserved_utxo(&record.txid, record.vout).is_none(),
        "the released contract cannot hold the outpoint again"
    );
    let restored = set
        .outpoint(&record.txid, record.vout)
        .expect("the last copy of the record must return to the spendable set");
    assert_eq!(
        (restored.txid, restored.vout, restored.value),
        (record.txid.clone(), record.vout, record.value)
    );
    assert_eq!(
        set.total(),
        record.value,
        "the restored outpoint must count toward the balance"
    );
}

#[test]
fn a_legacy_contract_keeps_its_outpoint_reserved() {
    let record = utxo("ag", 0, 500);
    let mut set = UtxoSet::new();
    set.record_swap_contract(swap_contract("legacy", None));
    set.push_undo(UndoEntry {
        height: 11,
        created: vec![],
        removed: vec![RemovedOutput {
            utxo: record.clone(),
            prior: PriorState::Reserved(record.clone()),
        }],
    });

    assert!(set.undo_above(10));
    assert!(
        set.reserved_utxo(&record.txid, record.vout).is_some(),
        "a contract without input tracking cannot prove it dropped the input"
    );
}

/// Serialize a funding transaction whose single input spends `txid:vout`.
fn funding_spending_raw(txid: &str, vout: u32) -> Vec<u8> {
    use std::str::FromStr;

    let transaction = bitcoin::Transaction {
        version: bitcoin::transaction::Version::TWO,
        lock_time: bitcoin::absolute::LockTime::ZERO,
        input: vec![bitcoin::TxIn {
            previous_output: bitcoin::OutPoint::new(
                bitcoin::Txid::from_str(txid).expect("test txid is valid hex"),
                vout,
            ),
            script_sig: bitcoin::ScriptBuf::new(),
            sequence: bitcoin::Sequence::MAX,
            witness: bitcoin::Witness::new(),
        }],
        output: vec![],
    };
    bitcoin::consensus::serialize(&transaction)
}

#[test]
fn a_legacy_contract_whose_retained_funding_spends_the_outpoint_keeps_it_reserved() {
    let record = utxo(&"ac".repeat(32), 0, 500);
    let mut set = UtxoSet::new();
    let contract = swap_contract("legacy-funding", None);
    set.record_swap_transaction(
        contract.funding_txid.clone(),
        funding_spending_raw(&record.txid, 0),
    );
    set.record_swap_contract(contract);
    set.push_undo(UndoEntry {
        height: 11,
        created: vec![],
        removed: vec![RemovedOutput {
            utxo: record.clone(),
            prior: PriorState::Reserved(record.clone()),
        }],
    });

    assert!(set.undo_above(10));
    assert!(
        set.reserved_utxo(&record.txid, record.vout).is_some(),
        "the retained funding transaction demonstrably spends the outpoint"
    );
}

#[test]
fn a_legacy_contract_whose_retained_funding_spends_another_outpoint_frees_it() {
    let record = utxo(&"ad".repeat(32), 0, 500);
    let other = "ae".repeat(32);
    let mut set = UtxoSet::new();
    let contract = swap_contract("legacy-elsewhere", None);
    set.record_swap_transaction(
        contract.funding_txid.clone(),
        funding_spending_raw(&other, 1),
    );
    set.record_swap_contract(contract);
    set.push_undo(UndoEntry {
        height: 11,
        created: vec![],
        removed: vec![RemovedOutput {
            utxo: record.clone(),
            prior: PriorState::Reserved(record.clone()),
        }],
    });

    assert!(set.undo_above(10));
    assert!(
        set.reserved_utxo(&record.txid, record.vout).is_none(),
        "a retained funding transaction spending another outpoint frees this one"
    );
    assert_eq!(set.list().len(), 1, "the output itself is restored");
    assert_eq!(
        set.total(),
        record.value,
        "the freed outpoint must count toward the balance"
    );
}

#[test]
fn a_legacy_contract_without_a_retained_funding_still_fails_closed() {
    let record = utxo(&"af".repeat(32), 0, 500);
    let mut set = UtxoSet::new();
    set.record_swap_contract(swap_contract("legacy-no-raw", None));
    set.push_undo(UndoEntry {
        height: 11,
        created: vec![],
        removed: vec![RemovedOutput {
            utxo: record.clone(),
            prior: PriorState::Reserved(record.clone()),
        }],
    });

    assert!(set.undo_above(10));
    assert!(
        set.reserved_utxo(&record.txid, record.vout).is_some(),
        "with no retained raw nothing can prove the outpoint is not held"
    );
    assert!(
        set.legacy_contract_warnings.contains("legacy-no-raw"),
        "an operator must be able to see why the reservation stays stuck"
    );
}

#[test]
fn a_legacy_contract_without_a_retained_funding_warns_once() {
    let record = utxo(&"ag".repeat(32), 0, 500);
    let mut set = UtxoSet::new();
    set.record_swap_contract(swap_contract("legacy-once", None));
    set.push_undo(UndoEntry {
        height: 11,
        created: vec![],
        removed: vec![RemovedOutput {
            utxo: record.clone(),
            prior: PriorState::Reserved(record.clone()),
        }],
    });
    assert!(set.undo_above(10));
    let warned: std::collections::BTreeSet<String> =
        set.legacy_contract_warnings.iter().cloned().collect();

    set.push_undo(UndoEntry {
        height: 21,
        created: vec![],
        removed: vec![RemovedOutput {
            utxo: record.clone(),
            prior: PriorState::Reserved(record.clone()),
        }],
    });
    assert!(set.undo_above(20));
    assert_eq!(
        set.legacy_contract_warnings, warned,
        "a second rollback must not repeat the warning"
    );
}

#[test]
fn an_unparseable_retained_funding_transaction_keeps_its_outpoint_reserved() {
    let record = utxo("ah", 0, 500);
    let mut set = UtxoSet::new();
    set.record_swap_transaction("funding".into(), vec![1, 2, 3]);
    set.push_undo(UndoEntry {
        height: 11,
        created: vec![],
        removed: vec![RemovedOutput {
            utxo: record.clone(),
            prior: PriorState::Reserved(record.clone()),
        }],
    });

    assert!(set.undo_above(10));
    assert!(
        set.reserved_utxo(&record.txid, record.vout).is_some(),
        "an undecodable retained transaction might still spend the input"
    );
}

#[test]
fn an_unparseable_retained_funding_still_warns() {
    let record = utxo("aj", 0, 500);
    let mut set = UtxoSet::new();
    let contract = swap_contract("legacy-corrupt-raw", None);
    set.record_swap_transaction(contract.funding_txid.clone(), vec![1, 2, 3]);
    set.record_swap_contract(contract);
    set.push_undo(UndoEntry {
        height: 11,
        created: vec![],
        removed: vec![RemovedOutput {
            utxo: record.clone(),
            prior: PriorState::Reserved(record.clone()),
        }],
    });

    assert!(set.undo_above(10));
    assert!(
        set.reserved_utxo(&record.txid, record.vout).is_some(),
        "a raw that does not parse cannot rule the reference out"
    );
    assert!(
        set.legacy_contract_warnings.contains("legacy-corrupt-raw"),
        "a present-but-unparseable raw is just as unresolvable as a missing one"
    );
}

#[test]
fn a_non_canonical_stored_txid_still_matches_the_raw_that_spends_it() {
    let canonical = "ab".repeat(32);
    let mut set = UtxoSet::new();
    set.record_swap_transaction("funding".into(), funding_spending_raw(&canonical, 4));

    assert!(
        set.swap_holds_outpoint(&canonical.to_uppercase(), 4),
        "the raw really spends this outpoint, so a differently-cased id must not free it"
    );
}

#[test]
fn an_unparseable_stored_txid_fails_closed() {
    let canonical = "ac".repeat(32);
    let mut set = UtxoSet::new();
    set.record_swap_transaction("funding".into(), funding_spending_raw(&canonical, 2));

    assert!(
        set.swap_holds_outpoint("not-a-txid", 2),
        "an id that cannot be parsed cannot prove it is a different outpoint"
    );
}

#[test]
fn a_contract_for_another_outpoint_frees_the_restored_one() {
    let record = utxo("ai", 0, 500);
    let mut set = UtxoSet::new();
    set.record_swap_contract(swap_contract("live", Some(("b", 1))));
    set.push_undo(UndoEntry {
        height: 11,
        created: vec![],
        removed: vec![RemovedOutput {
            utxo: record.clone(),
            prior: PriorState::Reserved(record.clone()),
        }],
    });

    assert!(set.undo_above(10));
    assert!(
        set.reserved_utxo(&record.txid, record.vout).is_none(),
        "a definite non-reference frees the outpoint"
    );
    assert_eq!(set.list().len(), 1, "the output itself is restored");
}

#[test]
fn undo_above_leaves_an_observation_below_the_fork_alone() {
    let record = utxo("ae", 0, 500);
    let mut set = UtxoSet::new();
    set.reserve_utxo(record.clone());
    assert!(set.note_spend(&record.txid, record.vout));
    set.record_reservation_spend(record.clone(), 10);
    // An entry above the fork makes a fork at 300 covered.
    set.push_undo(UndoEntry {
        height: 301,
        created: vec![],
        removed: vec![],
    });

    assert!(set.undo_above(300));

    assert!(
        set.reserved_utxo(&record.txid, record.vout).is_none(),
        "a spend observed below the fork happened on the surviving branch"
    );
    assert!(
        set.was_reserved_spent(&record.txid, record.vout),
        "the observation must stay spent"
    );
    assert_eq!(
        set.observed_reservation_spends
            .get(&(record.txid.clone(), record.vout))
            .map(|(_, observed_at)| *observed_at),
        Some(10),
        "an observation below the fork is untouched, not discarded"
    );
}

fn folded(entries: &[(&str, u32, u64)]) -> Vec<(String, u32, u64, u32)> {
    let mut folded: Vec<(String, u32, u64, u32)> = entries
        .iter()
        .map(|(txid, vout, value)| (txid.to_string(), *vout, *value, 100))
        .collect();
    folded.sort();
    folded
}

#[test]
fn undo_above_n_blocks_equals_a_forward_fold_to_the_fork() {
    let base = utxo("aa", 0, 500);
    let six = utxo("bb", 0, 600);
    let eight = utxo("cc", 0, 800);
    let mut set = UtxoSet::new();
    // Fold the chain forward: aa is created below the fork, bb at 6 spends
    // aa, cc at 8 spends bb.
    set.add(base.clone());
    // Height 5 is a sentinel so fork 4 is covered (the first journalled
    // height above a fork must be fork + 1).
    set.push_undo(UndoEntry {
        height: 5,
        created: vec![],
        removed: vec![],
    });
    set.push_undo(UndoEntry {
        height: 6,
        created: vec![six.clone()],
        removed: vec![RemovedOutput {
            utxo: base.clone(),
            prior: PriorState::Free,
        }],
    });
    set.push_undo(UndoEntry {
        height: 8,
        created: vec![eight.clone()],
        removed: vec![RemovedOutput {
            utxo: six.clone(),
            prior: PriorState::Free,
        }],
    });
    set.remove(&base.txid, base.vout);
    set.add(six.clone());
    set.remove(&six.txid, six.vout);
    set.add(eight.clone());

    assert!(set.undo_above(4));
    let rolled: Vec<_> = set
        .list()
        .iter()
        .map(|u| (u.txid.clone(), u.vout, u.value, u.height))
        .collect();
    let expected = folded(&[("aa", 0, 500)]);
    assert_eq!(rolled, expected, "N-entry replay must equal the fork state");
}

#[test]
fn a_corrupt_journal_fails_closed() {
    let dir = std::env::temp_dir().join(format!("vtorrent_utxo_corrupt_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("utxos.json");
    let mut set = UtxoSet::new();
    set.add(utxo("aa", 0, 5000));
    set.set_last_scanned_tip(Some([7u8; 32]));
    let mut value = serde_json::to_value(&set).unwrap();
    value["undo"] = serde_json::json!("not-a-journal");
    value["last_scanned_tip"] = serde_json::json!("not-a-tip");
    std::fs::write(&path, serde_json::to_string(&value).unwrap()).unwrap();

    assert!(UtxoSet::load(&path).is_err());

    // The settled balance is not recovery data: corrupting it still fails.
    value["utxos"] = serde_json::json!("not-a-balance");
    std::fs::write(&path, serde_json::to_string(&value).unwrap()).unwrap();
    assert!(UtxoSet::load(&path).is_err());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn push_undo_ignores_an_older_height_and_keeps_coverage() {
    let mut set = UtxoSet::new();
    set.push_undo(UndoEntry {
        height: 9,
        created: vec![],
        removed: vec![],
    });
    set.push_undo(UndoEntry {
        height: 5,
        created: vec![],
        removed: vec![],
    });

    assert_eq!(
        set.undo_entries().len(),
        1,
        "older entries are not appended"
    );
    assert_eq!(set.undo_entries()[0].height, 9);
    assert!(
        set.undo_above(8),
        "a reconciliation scan must not disable journal coverage"
    );
    assert!(set.undo_entries().is_empty());
}

#[test]
fn push_undo_trims_the_oldest_entries_at_the_cap() {
    let mut set = UtxoSet::new();
    for height in 0..=MAX_UNDO_ENTRIES as u32 {
        set.push_undo(UndoEntry {
            height,
            created: vec![],
            removed: vec![],
        });
    }

    assert_eq!(set.undo_entries().len(), MAX_UNDO_ENTRIES);
    assert_eq!(
        set.undo_entries()[0].height,
        1,
        "the oldest entry is dropped"
    );
    assert_eq!(
        set.undo_entries().last().unwrap().height,
        MAX_UNDO_ENTRIES as u32
    );
}

#[test]
fn prune_undo_drops_below_floor_and_enforces_cap() {
    let mut set = UtxoSet::new();
    for height in 1..=5u32 {
        set.push_undo(UndoEntry {
            height,
            created: vec![],
            removed: vec![],
        });
    }
    set.prune_undo(3, 10);
    assert_eq!(set.undo_entries().first().unwrap().height, 3);
    set.prune_undo(0, 2);
    assert_eq!(set.undo_entries().len(), 2);
    assert_eq!(set.undo_entries().last().unwrap().height, 5);
}

#[test]
fn undo_above_keeps_a_pending_send_hidden() {
    let record = utxo("aa", 0, 500);
    let mut set = UtxoSet::new();
    set.add(record.clone());
    set.remove(&record.txid, record.vout);
    set.record_pending_removals(std::slice::from_ref(&record), "ff", 101);
    set.push_undo(UndoEntry {
        height: 102,
        created: vec![],
        removed: vec![],
    });

    assert!(set.undo_above(101));
    assert!(
        set.outpoint(&record.txid, record.vout).is_none(),
        "a possibly live send must keep its input unselectable"
    );
    assert_eq!(
        set.pending_removals().len(),
        1,
        "the send stays pending until the scan observes it"
    );
    assert!(!set.add(record));
}

#[test]
fn a_reloaded_pending_send_keeps_its_input_hidden() {
    let dir = std::env::temp_dir().join(format!("vtorrent_utxo_pending_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("utxos.json");
    let record = utxo("ab", 0, 500);
    let mut set = UtxoSet::new();
    set.add(record.clone());
    set.remove(&record.txid, record.vout);
    set.record_pending_removals(std::slice::from_ref(&record), "ff", 101);
    set.save(&path).unwrap();

    let mut loaded = UtxoSet::load(&path).unwrap();
    loaded.clear_journal();
    assert!(!loaded.add(record));
    assert!(loaded.list().is_empty());
    assert_eq!(loaded.pending_removals().len(), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_failed_broadcast_cancels_its_pending_removal() {
    let record = utxo("aa", 0, 500);
    let mut set = UtxoSet::new();
    set.add(record.clone());
    set.remove(&record.txid, record.vout);
    set.record_pending_removals(std::slice::from_ref(&record), "ff", 101);

    set.cancel_local_removals(std::slice::from_ref(&record));
    assert!(set.add(record.clone()));

    assert!(
        set.pending_removals().is_empty(),
        "the send never happened, so its pending removal must be cancelled"
    );
    assert_eq!(set.list().len(), 1);
}

#[test]
fn clear_undo_clears_pending_removals() {
    let mut set = UtxoSet::new();
    set.record_pending_removals(&[utxo("aa", 0, 500)], "ff", 101);
    set.clear_undo();
    assert!(set.pending_removals().is_empty());
}

#[test]
fn clear_undo_clears_reservation_observations() {
    let mut set = UtxoSet::new();
    let record = utxo("aa", 0, 500);
    set.reserve_utxo(record.clone());
    set.note_spend(&record.txid, record.vout);
    set.record_reservation_spend(record.clone(), 10);

    set.clear_undo();

    assert!(
        set.observed_reservation_spends.is_empty(),
        "a full reset abandons observations made on the old chain state"
    );
}

#[test]
fn prune_undo_keeps_pending_removals_below_the_floor() {
    let mut set = UtxoSet::new();
    set.record_pending_removals(&[utxo("aa", 0, 500)], "ff", 5);
    set.record_pending_removals(&[utxo("bb", 0, 700)], "ee", 6);
    set.push_undo(UndoEntry {
        height: 5,
        created: vec![],
        removed: vec![],
    });

    set.prune_undo(6, MAX_UNDO_ENTRIES);

    assert_eq!(
        set.pending_removals().len(),
        2,
        "a pending removal is self-contained and may be the only copy of an unseen send"
    );
    assert_eq!(set.pending_removals()[0].removed.utxo.txid, "aa");
    assert!(
        set.undo_entries().is_empty(),
        "an undo entry below the floor is pruned"
    );
}

#[test]
fn prune_undo_retains_pending_removals_over_journal_cap() {
    let mut set = UtxoSet::new();
    for vout in 0..3u32 {
        set.record_pending_removals(&[utxo("aa", vout, 500)], "ff", 5);
    }

    set.prune_undo(0, 2);

    assert_eq!(set.pending_removals().len(), 3);
    assert_eq!(
        set.pending_removals()[2].removed.utxo.vout,
        2,
        "all pending records are kept"
    );
}

#[test]
fn pending_input_remains_unselectable_after_undo_pruning() {
    let mut set = UtxoSet::new();
    let input = utxo("aa", 0, 500);
    set.record_pending_removals(std::slice::from_ref(&input), "ff", 5);
    set.prune_undo(0, 0);
    assert!(!set.add(input), "a pending input must not become spendable");
}

#[test]
fn recording_at_capacity_does_not_evict_an_existing_pending_input() {
    let mut set = UtxoSet::new();
    let first = utxo("aa", 0, 500);
    set.record_pending_removals(std::slice::from_ref(&first), "ff", 5);
    let pending = set.pending_removals[0].clone();
    set.pending_removals.resize(MAX_UNDO_ENTRIES, pending);
    set.record_pending_removals(&[utxo("bb", 0, 500)], "ee", 6);
    assert_eq!(
        set.pending_removals
            .iter()
            .filter(|entry| entry.removed.utxo.txid == first.txid)
            .count(),
        MAX_UNDO_ENTRIES,
        "existing pending records must not be silently evicted"
    );
}

#[test]
fn journal_and_tip_round_trip_through_persistence() {
    let path = std::env::temp_dir().join(format!("btc-undo-rt-{}.json", std::process::id()));
    let mut set = UtxoSet::new();
    set.set_last_scanned_tip(Some([7u8; 32]));
    set.push_undo(UndoEntry {
        height: 4,
        created: vec![],
        removed: vec![],
    });
    set.save(&path).unwrap();

    let loaded = UtxoSet::load(&path).unwrap();
    assert_eq!(loaded.last_scanned_tip(), Some([7u8; 32]));
    assert_eq!(loaded.undo_entries().len(), 1);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn test_remove_swap_contract_drops_pending_tx() {
    let mut set = UtxoSet::new();
    set.record_swap_transaction("tx1".into(), vec![1, 2, 3]);
    set.record_swap_contract(SwapContract {
        order_id: "order1".into(),
        funding_txid: "tx1".into(),
        hash_lock: [0u8; 32],
        recipient: "bc1q".into(),
        refund_address: "bc1q".into(),
        expiry: 100,
        amount: 1000,
        refund_raw: None,
        input_txid: Some("a".into()),
        input_vout: Some(0),
        input_released: false,
    });
    let removed = set.remove_swap_contract("order1").unwrap();
    assert_eq!(removed.funding_txid, "tx1");
    assert!(set.swap_contract("order1").is_none());
    assert!(
        set.pending_swap_transactions().is_empty(),
        "pending tx must be dropped with the contract"
    );
}
