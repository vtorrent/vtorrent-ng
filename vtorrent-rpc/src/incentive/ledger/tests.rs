use super::*;

#[test]
fn roundtrips_debts_and_the_budget() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("incentive-ledger.json");
    let mut ledger = IncentiveLedger {
        next_id: 0,
        reservations: None,
        emitted_total: 42,
        debts: Vec::new(),
    };
    let mut account = PeerBandwidthAccount::new("VPeer".into());
    account.unpaid_satoshis = 1_000;
    ledger.add_account(&[7u8; 20], "VPeer", &account);
    assert_eq!(ledger.debts.len(), 1);
    assert_eq!(ledger.debts[0].id, 0);
    ledger.save(&path).unwrap();
    let loaded = IncentiveLedger::load(&path).unwrap();
    assert_eq!(loaded.emitted_total, 42);
    assert_eq!(loaded.debts.len(), 1);
    assert_eq!(loaded.debts[0].unpaid_satoshis, 1_000);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
}

#[test]
fn outstanding_pending_payment_is_recorded() {
    let mut ledger = IncentiveLedger::default();
    let mut account = PeerBandwidthAccount::new("VPeer".into());
    account.unpaid_satoshis = 900;
    account.record_payment_broadcast([9u8; 32], 900);
    ledger.add_account(&[1u8; 20], "VPeer", &account);
    assert_eq!(ledger.debts[0].pending_txid, Some([9u8; 32]));
    assert_eq!(ledger.debts[0].pending_satoshis, 900);
    assert!(ledger.debts[0].blocks_removal());
}

#[test]
fn outstanding_debt_blocks_removal_for_the_same_info_hash() {
    let mut ledger = IncentiveLedger::default();
    let mut account = PeerBandwidthAccount::new("VPeer".into());
    account.unpaid_satoshis = MIN_PAYMENT_SATS;
    ledger.add_account(&[3u8; 20], "VPeer", &account);
    assert!(ledger.has_outstanding_for_info_hash(&[3u8; 20]));
    assert!(!ledger.has_outstanding_for_info_hash(&[4u8; 20]));
    ledger.debts[0].confirm_payment(MIN_PAYMENT_SATS);
    assert!(!ledger.has_outstanding_for_info_hash(&[3u8; 20]));
}

#[test]
fn a_saved_reservation_blocks_removal_before_import() {
    let key = format!("{}:VPeer:9", hex::encode([1; 20]));
    let ledger = IncentiveLedger {
        emitted_total: MIN_PAYMENT_SATS,
        reservations: Some([(key, MIN_PAYMENT_SATS)].into()),
        ..Default::default()
    };
    assert!(ledger.has_outstanding_for_info_hash(&[1; 20]));
    assert!(!ledger.has_outstanding_for_info_hash(&[2; 20]));
}

#[test]
fn dust_below_the_payment_minimum_does_not_block_removal() {
    let mut ledger = IncentiveLedger::default();
    let mut account = PeerBandwidthAccount::new("VPeer".into());
    account.unpaid_satoshis = MIN_PAYMENT_SATS - 1;
    ledger.add_account(&[5u8; 20], "VPeer", &account);
    assert!(ledger.debts[0].has_outstanding());
    assert!(!ledger.has_outstanding_for_info_hash(&[5u8; 20]));
}

#[test]
fn a_partial_payment_leaves_the_remainder_payable() {
    let mut debt = IncentiveDebt {
        id: 1,
        key: "key".into(),
        peer_address: "VPeer".into(),
        unpaid_satoshis: 1_000,
        pending_txid: Some([9u8; 32]),
        pending_satoshis: 400,
        payment_in_flight: true,
        last_error: None,
        last_attempt_at: 0,
        next_attempt_at: 0,
        ..Default::default()
    };
    debt.confirm_payment(400);
    assert_eq!(debt.unpaid_satoshis, 600);
    assert!(debt.has_outstanding());
    assert!(debt.pending_txid.is_none());
    debt.confirm_payment(600);
    assert!(!debt.has_outstanding());
}

fn receipt_account() -> PeerBandwidthAccount {
    use vtorrent_core::receipt::BandwidthReceipt;

    let mut account = PeerBandwidthAccount::new("VPeer".into());
    account.record_download(1024 * 1024 * 1024);
    account.peer_epoch = Some(account.receipt_epoch);
    let receipt = BandwidthReceipt {
        info_hash: [1u8; 20],
        window_start: 0,
        window_end: 300,
        uploaded_by_me: 1024 * 1024 * 1024,
        downloaded_by_me: 0,
        peer: "VUs".into(),
        signer: "VPeer".into(),
        settlement_id: 1,
        epoch: account.receipt_epoch,
    };
    assert!(account.record_receipt(receipt));
    account
}

#[test]
fn journal_merge_settles_receipt_backed_bytes_into_debt() {
    let account = receipt_account();
    let epoch = account.receipt_epoch;
    let journal = JournalAccount {
        info_hash: [1u8; 20],
        peer_address: "VPeer".into(),
        receipt_epoch: epoch,
        account,
    };
    let mut ledger = IncentiveLedger::default();
    ledger.merge_journal(vec![journal], 1_700_000_000);
    assert_eq!(ledger.debts.len(), 1);
    assert_eq!(
        ledger.debts[0].unpaid_satoshis,
        vtorrent_torrent::incentive::COIN / 2
    );
    assert_eq!(
        ledger.debts[0].key,
        format!("{}:VPeer:{}", hex::encode([1u8; 20]), epoch)
    );
}

#[test]
fn a_different_receipt_epoch_is_a_separate_debt() {
    let mut ledger = IncentiveLedger::default();
    let old = IncentiveDebt {
        id: 1,
        key: format!("{}:VPeer:1", hex::encode([1u8; 20])),
        peer_address: "VPeer".into(),
        unpaid_satoshis: 100,
        pending_txid: None,
        pending_satoshis: 0,
        payment_in_flight: false,
        last_error: None,
        last_attempt_at: 0,
        next_attempt_at: 0,
        ..Default::default()
    };
    ledger.debts.push(old);
    let mut account = receipt_account();
    account.receipt_epoch = 2;
    let journal = JournalAccount {
        info_hash: [1u8; 20],
        peer_address: "VPeer".into(),
        receipt_epoch: 2,
        account,
    };
    ledger.merge_journal(vec![journal], 1_700_000_000);
    assert_eq!(ledger.debts.len(), 2);
    assert!(ledger.debts.iter().any(|debt| debt.key.ends_with(":1")));
    assert!(ledger.debts.iter().any(|debt| debt.key.ends_with(":2")));
}

#[test]
fn old_ledger_json_defaults_failure_fields() {
    let json = r#"{
        "next_id": 1,
        "emitted_total": 10,
        "debts": [{
            "id": 0,
            "key": "k",
            "peer_address": "VPeer",
            "unpaid_satoshis": 100000,
            "pending_txid": null,
            "pending_satoshis": 0
        }]
    }"#;
    let ledger: IncentiveLedger = serde_json::from_str(json).unwrap();
    let debt = &ledger.debts[0];
    assert!(!debt.payment_in_flight);
    assert_eq!(debt.last_error, None);
    assert_eq!(debt.last_attempt_at, 0);
    assert_eq!(debt.next_attempt_at, 0);
}

#[test]
fn confirm_payment_clears_failure_metadata() {
    let mut debt = IncentiveDebt {
        id: 1,
        key: "key".into(),
        peer_address: "VPeer".into(),
        unpaid_satoshis: 1_000,
        pending_txid: Some([9u8; 32]),
        pending_satoshis: 400,
        payment_in_flight: true,
        last_error: Some("wallets locked".into()),
        last_attempt_at: 1_700_000_000,
        next_attempt_at: 1_700_000_300,
        ..Default::default()
    };
    debt.confirm_payment(400);
    assert_eq!(debt.last_error, None);
    assert_eq!(debt.next_attempt_at, 0);
}

#[test]
fn retry_ready_waits_for_backoff_and_resets() {
    let mut debt = IncentiveDebt {
        id: 1,
        key: "key".into(),
        peer_address: "VPeer".into(),
        unpaid_satoshis: MIN_PAYMENT_SATS,
        pending_txid: None,
        pending_satoshis: 0,
        payment_in_flight: false,
        last_error: Some("insufficient funds".into()),
        last_attempt_at: 100,
        next_attempt_at: 105,
        ..Default::default()
    };
    assert!(!debt.retry_ready(104));
    assert!(debt.retry_ready(105));
    assert!(debt.retry_ready(106));
    debt.next_attempt_at = 0;
    assert!(debt.retry_ready(0));
    debt.next_attempt_at = 200;
    debt.confirm_payment(MIN_PAYMENT_SATS);
    assert_eq!(debt.next_attempt_at, 0);
    assert!(debt.retry_ready(0));
}

#[test]
fn journal_merge_preserves_ledger_payment_progress() {
    let account = receipt_account();
    let epoch = account.receipt_epoch;
    let key = format!("{}:VPeer:{}", hex::encode([1u8; 20]), epoch);
    let mut ledger = IncentiveLedger::default();
    ledger.debts.push(IncentiveDebt {
        id: 7,
        key: key.clone(),
        peer_address: "VPeer".into(),
        unpaid_satoshis: 700,
        pending_txid: Some([9u8; 32]),
        pending_satoshis: 400,
        payment_in_flight: false,
        last_error: None,
        last_attempt_at: 0,
        next_attempt_at: 0,
        ..Default::default()
    });
    let journal = JournalAccount {
        info_hash: [1u8; 20],
        peer_address: "VPeer".into(),
        receipt_epoch: epoch,
        account,
    };
    ledger.merge_journal(vec![journal], 1_700_000_000);
    assert_eq!(ledger.debts.len(), 1);
    assert_eq!(ledger.debts[0].id, 7);
    assert_eq!(ledger.debts[0].pending_txid, Some([9u8; 32]));
    assert_eq!(ledger.debts[0].pending_satoshis, 400);
    assert_eq!(ledger.debts[0].unpaid_satoshis, 700);
}
#[test]
fn failed_ledger_payments_back_off_until_confirmed() {
    let mut debt = IncentiveDebt {
        id: 1,
        key: "key".into(),
        peer_address: "VPeer".into(),
        unpaid_satoshis: 1_000,
        pending_txid: None,
        pending_satoshis: 0,
        payment_in_flight: false,
        last_error: None,
        next_attempt_at: 0,
        failures: 0,
        ..Default::default()
    };
    debt.payment_failed_with_error(100, None);
    assert_eq!((debt.failures, debt.next_attempt_at), (1, 105));
    assert!(!debt.retry_ready(104));
    assert!(debt.retry_ready(105));
    debt.payment_failed_with_error(105, None);
    assert_eq!((debt.failures, debt.next_attempt_at), (2, 135));
    debt.confirm_payment(0);
    assert_eq!((debt.failures, debt.next_attempt_at), (0, 0));
    assert!(debt.retry_ready(135));
}

#[test]
fn daemon_ledger_failure_records_sanitized_error_and_clears_on_success() {
    let json = r#"{
        "next_id": 1,
        "emitted_total": 10,
        "debts": [{
            "id": 0,
            "key": "k",
            "peer_address": "VPeer",
            "unpaid_satoshis": 100000,
            "pending_txid": null,
            "pending_satoshis": 0
        }]
    }"#;
    let ledger: IncentiveLedger = serde_json::from_str(json).unwrap();
    let debt = &ledger.debts[0];
    assert!(!debt.payment_in_flight);
    assert_eq!(debt.last_error, None);
    assert_eq!(debt.next_attempt_at, 0);
    assert_eq!(debt.failures, 0);
    assert!(debt.has_outstanding());
    assert!(debt.blocks_removal());
    assert!(debt.retry_ready(0));

    let mut debt = IncentiveDebt {
        id: 1,
        key: "key".into(),
        peer_address: "VPeer".into(),
        unpaid_satoshis: MIN_PAYMENT_SATS,
        pending_txid: None,
        pending_satoshis: 0,
        payment_in_flight: true,
        last_error: None,
        next_attempt_at: 0,
        failures: 0,
        ..Default::default()
    };
    debt.payment_failed_with_error(100, Some("  wallet\n\tlocked\u{0000}  "));
    assert_eq!(debt.last_error.as_deref(), Some("wallet locked"));
    assert_eq!((debt.failures, debt.next_attempt_at), (1, 105));
    assert!(!debt.payment_in_flight);
    assert!(!debt.retry_ready(104));
    assert!(debt.retry_ready(105));
    assert!(debt.has_outstanding());
    assert!(debt.blocks_removal());

    debt.payment_failed_with_error(105, None);
    assert_eq!(debt.last_error.as_deref(), Some("incentive payment failed"));
    assert_eq!((debt.failures, debt.next_attempt_at), (2, 135));

    let long = format!("error\u{0001}{}", "x".repeat(1_000));
    debt.payment_failed_with_error(135, Some(&long));
    let stored = debt.last_error.as_deref().unwrap();
    assert!(stored.len() <= vtorrent_torrent::incentive::MAX_PAYMENT_ERROR_BYTES);
    assert!(stored.starts_with("error x"));
    assert!(!stored.chars().any(|ch| ch.is_control()));
    assert_eq!(debt.failures, 3);

    debt.confirm_payment(MIN_PAYMENT_SATS);
    assert_eq!(debt.last_error, None);
    assert_eq!((debt.failures, debt.next_attempt_at), (0, 0));
    assert!(debt.retry_ready(0));
    assert!(!debt.has_outstanding());
    assert!(!debt.blocks_removal());
}
