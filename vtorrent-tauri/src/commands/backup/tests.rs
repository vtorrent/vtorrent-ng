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

use base64::Engine;

fn backup_entry(name: &str, data: &[u8]) -> BackupEntry {
    BackupEntry {
        name: name.to_string(),
        sha256: hex::encode(Sha256::digest(data)),
        data_base64: base64::engine::general_purpose::STANDARD.encode(data),
    }
}

fn wallet_bytes(wallet: &Wallet) -> Vec<u8> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("wallet.vtr");
    wallet.save(&path).unwrap();
    std::fs::read(path).unwrap()
}

fn encode_entries_with_versions(
    entries: Vec<BackupEntry>,
    backup_version: u32,
    payload_version: u32,
    passphrase: &str,
) -> String {
    let bundle = BackupBundle {
        format_version: payload_version,
        created_at: 1,
        files: entries,
    };
    let encrypted = encrypt_wallet(&serde_json::to_vec(&bundle).unwrap(), passphrase).unwrap();
    let backup = BackupFile {
        format_version: backup_version,
        encrypted,
    };
    base64::engine::general_purpose::STANDARD.encode(serde_json::to_vec(&backup).unwrap())
}

fn encode_entries(entries: Vec<BackupEntry>, passphrase: &str) -> String {
    encode_entries_with_versions(
        entries,
        BACKUP_FORMAT_VERSION,
        BACKUP_FORMAT_VERSION,
        passphrase,
    )
}

fn encoded_wallet_backup(passphrase: &str) -> String {
    let wallet = Wallet::create(passphrase).unwrap();
    let bytes = wallet_bytes(&wallet);
    encode_entries(vec![backup_entry(WALLET_ENTRY, &bytes)], passphrase)
}

#[test]
fn backup_size_limits_cover_a_maximum_wallet_entry() {
    let inner_base64 = MAX_BACKUP_BYTES.div_ceil(3) * 4;
    let inner_json = inner_base64 + 1024;
    let ciphertext_hex = (inner_json + 16) * 2;
    let outer_json = ciphertext_hex + 1024;
    let encoded = outer_json.div_ceil(3) * 4;
    assert!(
        outer_json <= MAX_BACKUP_FILE_BYTES,
        "decoded backup limit {MAX_BACKUP_FILE_BYTES} must fit {outer_json}"
    );
    assert!(
        encoded <= MAX_BACKUP_ENCODED_BYTES,
        "encoded backup limit {MAX_BACKUP_ENCODED_BYTES} must fit {encoded}"
    );
}

#[test]
fn backup_decode_rejects_malformed_tampered_and_wrong_passphrase_payloads() {
    let passphrase = "backup-pass";
    let wallet = Wallet::create(passphrase).unwrap();
    let bytes = wallet_bytes(&wallet);
    let valid = encode_entries(vec![backup_entry(WALLET_ENTRY, &bytes)], passphrase);
    assert!(decode_and_verify(&valid, passphrase, None).is_ok());

    let error = decode_and_verify(&valid, "wrong-pass", None)
        .err()
        .expect("expected backup decode failure");
    assert!(
        error.to_string().contains("Incorrect backup passphrase"),
        "{error}"
    );

    let error = decode_and_verify("not base64!!!", passphrase, None)
        .err()
        .expect("expected backup decode failure");
    assert!(error.to_string().contains("not valid base64"), "{error}");

    let malformed = base64::engine::general_purpose::STANDARD
        .encode(serde_json::to_vec(&serde_json::json!({"not": "a backup"})).unwrap());
    let error = decode_and_verify(&malformed, passphrase, None)
        .err()
        .expect("expected backup decode failure");
    assert!(error.to_string().contains("malformed"), "{error}");

    let wrong_file_version =
        encode_entries_with_versions(vec![backup_entry(WALLET_ENTRY, &bytes)], 99, 1, passphrase);
    let error = decode_and_verify(&wrong_file_version, passphrase, None)
        .err()
        .expect("expected backup decode failure");
    assert!(
        error
            .to_string()
            .contains("Unsupported backup format version"),
        "{error}"
    );

    let wrong_payload_version =
        encode_entries_with_versions(vec![backup_entry(WALLET_ENTRY, &bytes)], 1, 99, passphrase);
    let error = decode_and_verify(&wrong_payload_version, passphrase, None)
        .err()
        .expect("expected backup decode failure");
    assert!(
        error
            .to_string()
            .contains("Unsupported backup payload version"),
        "{error}"
    );

    let tampered = encode_entries(
        vec![BackupEntry {
            name: WALLET_ENTRY.into(),
            sha256: "00".repeat(32),
            data_base64: base64::engine::general_purpose::STANDARD.encode(&bytes),
        }],
        passphrase,
    );
    let error = decode_and_verify(&tampered, passphrase, None)
        .err()
        .expect("expected backup decode failure");
    assert!(
        error.to_string().contains("failed its integrity check"),
        "{error}"
    );

    let duplicate = encode_entries(
        vec![
            backup_entry(WALLET_ENTRY, &bytes),
            backup_entry(WALLET_ENTRY, &bytes),
        ],
        passphrase,
    );
    let error = decode_and_verify(&duplicate, passphrase, None)
        .err()
        .expect("expected backup decode failure");
    assert!(error.to_string().contains("duplicate entry"), "{error}");

    let missing_wallet = encode_entries(vec![backup_entry("other.vtr", b"x")], passphrase);
    let error = decode_and_verify(&missing_wallet, passphrase, None)
        .err()
        .expect("expected backup decode failure");
    assert!(
        error.to_string().contains("does not contain a wallet"),
        "{error}"
    );

    let unsafe_path = encode_entries(vec![backup_entry("../wallet.vtr", &bytes)], passphrase);
    let error = decode_and_verify(&unsafe_path, passphrase, None)
        .err()
        .expect("expected backup decode failure");
    assert!(error.to_string().contains("unsafe path"), "{error}");

    let bad_entry = encode_entries(
        vec![BackupEntry {
            name: WALLET_ENTRY.into(),
            sha256: hex::encode(Sha256::digest(b"x")),
            data_base64: "not base64!!!".into(),
        }],
        passphrase,
    );
    let error = decode_and_verify(&bad_entry, passphrase, None)
        .err()
        .expect("expected backup decode failure");
    assert!(
        error.to_string().contains("entry is not valid base64"),
        "{error}"
    );

    let bad_wallet = encode_entries(
        vec![backup_entry(WALLET_ENTRY, b"not a wallet")],
        passphrase,
    );
    let error = decode_and_verify(&bad_wallet, passphrase, None)
        .err()
        .expect("expected backup decode failure");
    assert!(
        error
            .to_string()
            .contains("Backup wallet could not be opened"),
        "{error}"
    );
}

#[test]
fn restore_over_existing_wallet_requires_confirmation_and_creates_rollback() {
    use tauri::Manager;

    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let dir = tempfile::tempdir().unwrap();
    let app_data = dir.path().join("app");
    std::fs::create_dir_all(&app_data).unwrap();
    let old_wallet = Wallet::create("old-pass").unwrap();
    let old_address = old_wallet.default_address().unwrap().to_string();
    let old_path = app_data.join(WALLET_ENTRY);
    old_wallet.save(&old_path).unwrap();
    let old_bytes = std::fs::read(&old_path).unwrap();
    *state.wallet.lock().unwrap() = Some(Wallet::load(&old_path, "old-pass", None).unwrap());
    *state.wallet_path.lock().unwrap() = Some(old_path.clone());
    state.set_app_data_dir(app_data.clone());

    let new_wallet = Wallet::create("new-pass").unwrap();
    let new_address = new_wallet.default_address().unwrap().to_string();
    let encoded = encode_entries(
        vec![backup_entry(WALLET_ENTRY, &wallet_bytes(&new_wallet))],
        "new-pass",
    );

    let error = restore_backup(
        state.clone(),
        encoded.clone(),
        "new-pass".into(),
        None,
        false,
        None,
        None,
    )
    .expect_err("existing wallet requires overwrite confirmation");
    assert!(error.to_string().contains("confirm overwrite"), "{error}");
    assert_eq!(std::fs::read(&old_path).unwrap(), old_bytes);
    assert!(!app_data.join("backups").exists());

    let preview = restore_backup(
        state.clone(),
        encoded,
        "new-pass".into(),
        None,
        true,
        None,
        None,
    )
    .unwrap();
    assert_eq!(preview.wallet_address, new_address);
    let restored = Wallet::load(&old_path, "new-pass", None).unwrap();
    assert_eq!(restored.default_address().unwrap().to_string(), new_address);
    assert!(state.wallet.lock().unwrap().is_none());
    assert!(state.wallet_path.lock().unwrap().is_none());
    let rollback_dir = app_data.join("backups");
    let rollbacks: Vec<_> = std::fs::read_dir(&rollback_dir)
        .unwrap()
        .filter_map(|entry| entry.ok())
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with("pre-restore-")
        })
        .collect();
    assert_eq!(rollbacks.len(), 1);
    let rollback_wallet = Wallet::load(&rollbacks[0].path(), "old-pass", None).unwrap();
    assert_eq!(
        rollback_wallet.default_address().unwrap().to_string(),
        old_address
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = rollbacks[0].metadata().unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "rollback copy must be private");
    }
}

#[test]
fn locked_existing_wallet_requires_current_credentials_for_restore() {
    use tauri::Manager;

    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path();
    let old_wallet = Wallet::create("old-pass").unwrap();
    let old_path = target.join(WALLET_ENTRY);
    old_wallet.save(&old_path).unwrap();
    let old_bytes = std::fs::read(&old_path).unwrap();
    state.set_app_data_dir(target.to_path_buf());
    let new_wallet = Wallet::create("new-pass").unwrap();
    let new_address = new_wallet.default_address().unwrap().to_string();
    let encoded = encode_entries(
        vec![backup_entry(WALLET_ENTRY, &wallet_bytes(&new_wallet))],
        "new-pass",
    );

    let error = restore_backup(
        state.clone(),
        encoded.clone(),
        "new-pass".into(),
        None,
        true,
        None,
        None,
    )
    .expect_err("locked existing wallet requires current credentials");
    assert!(
        error.to_string().contains("current wallet passphrase"),
        "{error}"
    );
    assert_eq!(std::fs::read(&old_path).unwrap(), old_bytes);

    let error = restore_backup(
        state.clone(),
        encoded.clone(),
        "new-pass".into(),
        None,
        true,
        Some("wrong-current".into()),
        None,
    )
    .expect_err("wrong current passphrase must be refused");
    assert!(error.to_string().contains("invalid"), "{error}");
    assert_eq!(std::fs::read(&old_path).unwrap(), old_bytes);

    restore_backup(
        state.clone(),
        encoded,
        "new-pass".into(),
        None,
        true,
        Some("old-pass".into()),
        None,
    )
    .unwrap();
    assert_eq!(
        Wallet::load(&old_path, "new-pass", None)
            .unwrap()
            .default_address()
            .unwrap()
            .to_string(),
        new_address,
        "restored wallet must open with the backup passphrase"
    );
}

#[test]
fn locked_2fa_wallet_refuses_restore_without_current_credentials() {
    use tauri::Manager;

    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path();
    let live = Wallet::create("live-pass").unwrap();
    let live_path = target.join(WALLET_ENTRY);
    live.save(&live_path).unwrap();
    let mut live = Wallet::load(&live_path, "live-pass", None).unwrap();
    let pending = live.enable_2fa().unwrap();
    let code = vtorrent_wallet::otp::TotpSecret::from_base32(&pending.secret_base32)
        .unwrap()
        .current_code()
        .unwrap();
    assert!(live.confirm_pending_2fa(&code).unwrap());
    live.save(&live_path).unwrap();
    let live_bytes = std::fs::read(&live_path).unwrap();
    state.set_app_data_dir(target.to_path_buf());
    let encoded = encoded_wallet_backup("new-pass");

    let error = restore_backup(
        state.clone(),
        encoded.clone(),
        "new-pass".into(),
        None,
        true,
        None,
        None,
    )
    .expect_err("locked 2FA wallet requires current credentials");
    assert!(error.to_string().contains("2FA"), "{error}");
    assert_eq!(std::fs::read(&live_path).unwrap(), live_bytes);

    let error = restore_backup(
        state.clone(),
        encoded,
        "new-pass".into(),
        None,
        true,
        Some("wrong-live-pass".into()),
        Some(code),
    )
    .expect_err("wrong current credentials must be refused");
    assert!(error.to_string().contains("invalid"), "{error}");
    assert_eq!(std::fs::read(&live_path).unwrap(), live_bytes);
}

#[test]
fn restore_rejects_legacy_recovery_entries_with_specific_reasons() {
    use tauri::Manager;

    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path();
    state.set_app_data_dir(target.to_path_buf());
    let wallet = Wallet::create("pass").unwrap();
    let bytes = wallet_bytes(&wallet);

    let cases: Vec<(BackupEntry, &str)> = vec![
        (
            backup_entry("btc_utxos-abc.initialized", b"1"),
            "has no matching state",
        ),
        (backup_entry("btc_utxos-abc.json", b"{}"), "BTC state"),
        (
            backup_entry("wallet.swaps/order.json", b"{}"),
            "Swap recovery records",
        ),
        (
            backup_entry("wallet.cold_stake.json", b"[]"),
            "Cold-stake registry",
        ),
        (
            backup_entry("wallet.cold_stake.d/key", b"x"),
            "Cold-stake registry",
        ),
        (
            backup_entry("cold.spending-key", b"x"),
            "Cold-stake spending-key exports",
        ),
    ];
    for (legacy, expected) in cases {
        let encoded = encode_entries(vec![backup_entry(WALLET_ENTRY, &bytes), legacy], "pass");
        let error = restore_backup(
            state.clone(),
            encoded,
            "pass".into(),
            None,
            true,
            None,
            None,
        )
        .expect_err("legacy recovery state must never be restored automatically");
        assert!(error.to_string().contains(expected), "{error}");
        assert!(!target.join(WALLET_ENTRY).exists());
    }
}

#[test]
fn restore_failure_leaves_existing_wallet_and_ignores_legacy_state() {
    use tauri::Manager;

    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path();
    let old_wallet = Wallet::create("old-pass").unwrap();
    let wallet_path = target.join(WALLET_ENTRY);
    old_wallet.save(&wallet_path).unwrap();
    let old_bytes = std::fs::read(&wallet_path).unwrap();
    *state.wallet.lock().unwrap() = Some(Wallet::load(&wallet_path, "old-pass", None).unwrap());
    *state.wallet_path.lock().unwrap() = Some(wallet_path.clone());
    std::fs::write(target.join("wallet.cold_stake.json"), b"[\"existing\"]").unwrap();
    state.set_app_data_dir(target.to_path_buf());
    let encoded = encoded_wallet_backup("new-pass");

    let error = restore_backup(
        state.clone(),
        encoded,
        "new-pass".into(),
        None,
        true,
        None,
        None,
    )
    .expect_err("existing cold-stake registry must block restore");
    assert!(error.to_string().contains("cold-stake registry"), "{error}");
    assert_eq!(std::fs::read(&wallet_path).unwrap(), old_bytes);
    assert!(!target.join("backups").exists());
}

#[cfg(unix)]
#[test]
fn private_backup_writes_refuse_overwrite_and_use_owner_only_permissions() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("nested/backup.vtrbackup");
    write_private(&path, b"first").unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"first");
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert!(write_private(&path, b"second").is_err());
    assert_eq!(std::fs::read(&path).unwrap(), b"first");
}

#[test]
fn restore_over_existing_wallet_from_a_different_active_path_requires_credentials() {
    use tauri::Manager;

    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("target");
    let other = dir.path().join("other");
    std::fs::create_dir_all(&target).unwrap();
    std::fs::create_dir_all(&other).unwrap();
    let target_wallet = Wallet::create("target-pass").unwrap();
    let target_path = target.join(WALLET_ENTRY);
    target_wallet.save(&target_path).unwrap();
    let target_bytes = std::fs::read(&target_path).unwrap();
    let other_wallet = Wallet::create("other-pass").unwrap();
    let other_path = other.join(WALLET_ENTRY);
    other_wallet.save(&other_path).unwrap();
    *state.wallet.lock().unwrap() = Some(Wallet::load(&other_path, "other-pass", None).unwrap());
    *state.wallet_path.lock().unwrap() = Some(other_path);
    state.set_app_data_dir(target);
    let encoded = encoded_wallet_backup("new-pass");

    let error = restore_backup(
        state.clone(),
        encoded,
        "new-pass".into(),
        None,
        true,
        None,
        None,
    )
    .expect_err("a different active wallet path must not authorize replacing the target");
    assert!(
        error.to_string().contains("current wallet passphrase"),
        "{error}"
    );
    assert_eq!(std::fs::read(&target_path).unwrap(), target_bytes);
}

#[test]
fn failed_restore_does_not_consume_backup_otp_and_retry_succeeds() {
    use tauri::Manager;

    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path();
    let old_wallet = Wallet::create("old-pass").unwrap();
    let old_path = target.join(WALLET_ENTRY);
    old_wallet.save(&old_path).unwrap();
    *state.wallet.lock().unwrap() = Some(Wallet::load(&old_path, "old-pass", None).unwrap());
    *state.wallet_path.lock().unwrap() = Some(old_path.clone());
    state.set_app_data_dir(target.to_path_buf());

    let passphrase = "otp-pass";
    let mut backup_wallet = Wallet::create(passphrase).unwrap();
    let pending = backup_wallet.enable_2fa().unwrap();
    let code = vtorrent_wallet::otp::TotpSecret::from_base32(&pending.secret_base32)
        .unwrap()
        .current_code()
        .unwrap();
    assert!(backup_wallet.confirm_pending_2fa(&code).unwrap());
    let backup_file = dir.path().join("backup-source.vtr");
    backup_wallet.save(&backup_file).unwrap();
    let mut file: vtorrent_wallet::wallet::WalletFile =
        serde_json::from_slice(&std::fs::read(&backup_file).unwrap()).unwrap();
    let plaintext = decrypt_wallet(&file.encrypted, passphrase).unwrap();
    let mut value: serde_json::Value = serde_json::from_slice(&plaintext).unwrap();
    value
        .as_object_mut()
        .unwrap()
        .insert("last_totp_step".into(), serde_json::Value::Null);
    file.encrypted = encrypt_wallet(&serde_json::to_vec(&value).unwrap(), passphrase).unwrap();
    let encoded = encode_entries(
        vec![backup_entry(
            WALLET_ENTRY,
            &serde_json::to_vec(&file).unwrap(),
        )],
        passphrase,
    );

    let error = restore_backup(
        state.clone(),
        encoded.clone(),
        passphrase.into(),
        Some(code.clone()),
        false,
        None,
        None,
    )
    .expect_err("existing wallet requires confirmation");
    assert!(error.to_string().contains("confirm overwrite"), "{error}");
    assert!(Wallet::load(&old_path, "old-pass", None).is_ok());

    let preview = restore_backup(
        state.clone(),
        encoded,
        passphrase.into(),
        Some(code),
        true,
        None,
        None,
    )
    .expect("same OTP code must remain usable after a failed restore");
    assert!(preview.has_2fa);
    assert!(old_path.exists());
}
