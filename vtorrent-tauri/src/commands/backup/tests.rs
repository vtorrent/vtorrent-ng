use super::*;

#[test]
fn backup_is_wallet_only_and_restores_into_an_empty_directory() {
    use base64::Engine;
    use tauri::Manager;

    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();

    let source = std::env::temp_dir().join(format!("vtr-backup-source-{}", std::process::id()));
    let target = std::env::temp_dir().join(format!("vtr-backup-target-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&source);
    let _ = std::fs::remove_dir_all(&target);
    std::fs::create_dir_all(&source).unwrap();
    std::fs::create_dir_all(&target).unwrap();

    let wallet = Wallet::create("password").unwrap();
    let address = wallet.default_address().unwrap().to_string();
    let wallet_path = source.join(WALLET_ENTRY);
    wallet.save(&wallet_path).unwrap();
    // Recovery data is present but must not enter a wallet backup.
    std::fs::write(source.join("wallet.cold_stake.json"), b"[]").unwrap();
    std::fs::create_dir_all(source.join("wallet.swaps")).unwrap();
    std::fs::write(source.join("wallet.swaps/order.json"), b"{}").unwrap();

    *state.wallet.lock().unwrap() = Some(wallet);
    *state.wallet_path.lock().unwrap() = Some(wallet_path);
    state.set_app_data_dir(source.clone());

    let info = create_backup(state.clone(), "password".into(), None).unwrap();
    assert_eq!(info.file_count, 1);
    let backup = std::fs::read(&info.path).unwrap();
    let backup_base64 = base64::engine::general_purpose::STANDARD.encode(&backup);
    let preview = verify_backup(
        state.clone(),
        backup_base64.clone(),
        "password".into(),
        None,
    )
    .unwrap();
    assert_eq!(preview.wallet_address, address);
    assert_eq!(preview.files, vec![WALLET_ENTRY.to_string()]);

    state.set_app_data_dir(target.clone());
    state.prepared_pq_spends.lock().unwrap().insert(
        "quote".into(),
        crate::state::PreparedPqSpend {
            input: vtorrent_wallet::tx_builder::P2pqcsSpendInput {
                txid: [0; 32],
                vout: 0,
                value_satoshis: 1,
                script_pubkey: Vec::new(),
                redeem_script: None,
            },
            to_address: "VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k".into(),
            amount_satoshis: 1,
            fee_satoshis: 1_000,
            change_address: None,
            lock_time: 0,
            created_at: std::time::Instant::now(),
        },
    );
    restore_backup(
        state.clone(),
        backup_base64,
        "password".into(),
        None,
        false,
        None,
        None,
    )
    .unwrap();
    assert!(state.prepared_pq_spends.lock().unwrap().is_empty());
    assert!(target.join(WALLET_ENTRY).exists());
    assert!(!target.join("wallet.swaps/order.json").exists());
    assert!(!target.join("wallet.cold_stake.json").exists());

    let _ = std::fs::remove_dir_all(&source);
    let _ = std::fs::remove_dir_all(&target);
}

#[test]
fn restore_over_a_2fa_wallet_requires_the_current_credentials() {
    use base64::Engine;
    use tauri::Manager;

    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let root = std::env::temp_dir().join(format!("vtr-restore-2fa-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();

    let backup_wallet = Wallet::create("backup-pass").unwrap();
    let backup_path = root.join("backup-wallet.vtr");
    backup_wallet.save(&backup_path).unwrap();
    let mut entries = Vec::new();
    add_entry(&mut entries, WALLET_ENTRY, &backup_path).unwrap();
    let bundle = BackupBundle {
        format_version: BACKUP_FORMAT_VERSION,
        created_at: unix_now(),
        files: entries,
    };
    let encrypted = encrypt_wallet(&serde_json::to_vec(&bundle).unwrap(), "backup-pass").unwrap();
    let backup = BackupFile {
        format_version: BACKUP_FORMAT_VERSION,
        encrypted,
    };
    let encoded =
        base64::engine::general_purpose::STANDARD.encode(serde_json::to_vec(&backup).unwrap());

    // A live wallet with 2FA enabled is the restore target.
    let live = Wallet::create("live-pass").unwrap();
    let live_path = root.join(WALLET_ENTRY);
    live.save(&live_path).unwrap();
    let mut live = Wallet::load(&live_path, "live-pass", None).unwrap();
    let pending = live.enable_2fa().unwrap();
    let code = vtorrent_wallet::otp::TotpSecret::from_base32(&pending.secret_base32)
        .unwrap()
        .current_code()
        .unwrap();
    assert!(live.confirm_pending_2fa(&code).unwrap());
    live.save(&live_path).unwrap();

    *state.wallet_path.lock().unwrap() = Some(live_path.clone());
    *state.wallet.lock().unwrap() = Some(live);
    state.set_app_data_dir(root.clone());

    let error = restore_backup(
        state.clone(),
        encoded.clone(),
        "backup-pass".into(),
        None,
        true,
        None,
        None,
    )
    .expect_err("restoring over 2FA needs the current passphrase");
    assert!(error.to_string().contains("2FA"), "{error}");
    assert!(
        Wallet::load(&live_path, "live-pass", None).is_err(),
        "wallet must be untouched"
    );

    let error = restore_backup(
        state.clone(),
        encoded,
        "backup-pass".into(),
        None,
        true,
        Some("wrong".into()),
        None,
    )
    .expect_err("a wrong current passphrase must not authorize the restore");
    assert!(error.to_string().contains("invalid"), "{error}");

    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn wallet_only_backup_can_still_be_restored() {
    use tauri::Manager;

    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let dir = tempfile::TempDir::new()
        .unwrap()
        .keep()
        .join("vtr-wallet-only-backup");
    let source = dir.join("source");
    let target = dir.join("target");
    std::fs::create_dir_all(&source).unwrap();
    std::fs::create_dir_all(&target).unwrap();
    let wallet = Wallet::create("password").unwrap();
    let address = wallet.default_address().unwrap().to_string();
    let wallet_path = source.join(WALLET_ENTRY);
    wallet.save(&wallet_path).unwrap();
    *state.wallet.lock().unwrap() = Some(wallet);
    *state.wallet_path.lock().unwrap() = Some(wallet_path);
    state.set_app_data_dir(source);
    let info = create_backup(state.clone(), "password".into(), None).unwrap();
    let encoded =
        base64::engine::general_purpose::STANDARD.encode(std::fs::read(info.path).unwrap());
    state.set_app_data_dir(target.clone());
    let existing_registry = target.join("wallet.cold_stake.json");
    std::fs::write(&existing_registry, b"[\"existing\"]").unwrap();
    restore_backup(
        state.clone(),
        encoded.clone(),
        "password".into(),
        None,
        false,
        None,
        None,
    )
    .expect_err("a wallet restore must not inherit another registry");
    assert!(!target.join(WALLET_ENTRY).exists());
    std::fs::remove_file(existing_registry).unwrap();
    let existing_swaps = target.join("wallet.swaps");
    std::fs::create_dir(&existing_swaps).unwrap();
    std::fs::write(existing_swaps.join("order.json"), b"existing swap").unwrap();
    restore_backup(
        state.clone(),
        encoded.clone(),
        "password".into(),
        None,
        false,
        None,
        None,
    )
    .expect_err("a wallet restore must not inherit existing swap state");
    assert!(!target.join(WALLET_ENTRY).exists());
    std::fs::remove_file(existing_swaps.join("order.json")).unwrap();
    std::fs::remove_dir(existing_swaps).unwrap();
    let restored = restore_backup(
        state.clone(),
        encoded,
        "password".into(),
        None,
        false,
        None,
        None,
    )
    .unwrap();
    assert_eq!(restored.wallet_address, address);
    assert!(target.join(WALLET_ENTRY).exists());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn restore_does_not_replace_newer_swap_recovery_records() {
    use tauri::Manager;

    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let dir = tempfile::TempDir::new()
        .unwrap()
        .keep()
        .join("vtr-backup-stale-swap");
    let source = dir.join("source");
    let target = dir.join("target");
    std::fs::create_dir_all(source.join("wallet.swaps")).unwrap();
    std::fs::create_dir_all(target.join("wallet.swaps")).unwrap();
    let wallet = Wallet::create("password").unwrap();
    let wallet_path = source.join(WALLET_ENTRY);
    wallet.save(&wallet_path).unwrap();
    std::fs::write(source.join("wallet.swaps/order.json"), b"old swap").unwrap();
    std::fs::write(target.join("wallet.swaps/order.json"), b"new swap").unwrap();
    *state.wallet_path.lock().unwrap() = Some(wallet_path);
    state.set_app_data_dir(source);
    let info = create_backup(state.clone(), "password".into(), None).unwrap();
    let encoded =
        base64::engine::general_purpose::STANDARD.encode(std::fs::read(info.path).unwrap());
    state.set_app_data_dir(target.clone());
    restore_backup(state, encoded, "password".into(), None, false, None, None)
        .expect_err("older recovery records must not replace newer swap state");
    assert_eq!(
        std::fs::read(target.join("wallet.swaps/order.json")).unwrap(),
        b"new swap"
    );
    assert!(!target.join(WALLET_ENTRY).exists());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn restore_rejects_unrecognized_backup_entries() {
    use tauri::Manager;

    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let dir = tempfile::TempDir::new()
        .unwrap()
        .keep()
        .join("vtr-backup-unknown");
    let source = dir.join("source");
    let target = dir.join("target");
    std::fs::create_dir_all(&source).unwrap();
    std::fs::create_dir_all(&target).unwrap();
    let wallet = Wallet::create("password").unwrap();
    let wallet_path = source.join(WALLET_ENTRY);
    wallet.save(&wallet_path).unwrap();
    *state.wallet_path.lock().unwrap() = Some(wallet_path);
    state.set_app_data_dir(source);
    let info = create_backup(state.clone(), "password".into(), None).unwrap();
    let mut backup: BackupFile =
        serde_json::from_slice(&std::fs::read(info.path).unwrap()).unwrap();
    let plaintext = decrypt_wallet(&backup.encrypted, "password").unwrap();
    let mut bundle: BackupBundle = serde_json::from_slice(&plaintext).unwrap();
    let data = b"replacement";
    bundle.files.push(BackupEntry {
        name: "other-state.json".into(),
        sha256: hex::encode(Sha256::digest(data)),
        data_base64: base64::engine::general_purpose::STANDARD.encode(data),
    });
    backup.encrypted = encrypt_wallet(&serde_json::to_vec(&bundle).unwrap(), "password").unwrap();
    let encoded =
        base64::engine::general_purpose::STANDARD.encode(serde_json::to_vec(&backup).unwrap());
    std::fs::write(target.join("other-state.json"), b"existing").unwrap();
    state.set_app_data_dir(target.clone());
    restore_backup(state, encoded, "password".into(), None, true, None, None)
        .expect_err("unknown backup entries must not write arbitrary files");
    assert_eq!(
        std::fs::read(target.join("other-state.json")).unwrap(),
        b"existing"
    );
    assert!(!target.join(WALLET_ENTRY).exists());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn restore_does_not_replace_newer_cold_stake_registry() {
    use tauri::Manager;

    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let dir = tempfile::TempDir::new()
        .unwrap()
        .keep()
        .join("vtr-backup-stale-cold");
    let source = dir.join("source");
    let target = dir.join("target");
    std::fs::create_dir_all(&source).unwrap();
    std::fs::create_dir_all(&target).unwrap();
    let wallet = Wallet::create("password").unwrap();
    let wallet_path = source.join(WALLET_ENTRY);
    wallet.save(&wallet_path).unwrap();
    std::fs::write(source.join("wallet.cold_stake.json"), b"[\"old\"]").unwrap();
    std::fs::write(target.join("wallet.cold_stake.json"), b"[\"new\"]").unwrap();
    *state.wallet_path.lock().unwrap() = Some(wallet_path);
    state.set_app_data_dir(source);
    let info = create_backup(state.clone(), "password".into(), None).unwrap();
    let encoded =
        base64::engine::general_purpose::STANDARD.encode(std::fs::read(info.path).unwrap());
    state.set_app_data_dir(target.clone());
    restore_backup(state, encoded, "password".into(), None, true, None, None)
        .expect_err("older backup must not overwrite the cold-stake registry");
    assert_eq!(
        std::fs::read(target.join("wallet.cold_stake.json")).unwrap(),
        b"[\"new\"]"
    );
    assert!(!target.join(WALLET_ENTRY).exists());
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[test]
fn safe_relative_path_rejects_traversal() {
    assert!(safe_relative_path("../wallet.vtr").is_err());
    assert!(safe_relative_path("/wallet.vtr").is_err());
    assert!(safe_relative_path("swaps/../../wallet.vtr").is_err());
    assert!(safe_relative_path("wallet.vtr").is_ok());
    assert!(safe_relative_path("swaps/order.json").is_ok());
}
