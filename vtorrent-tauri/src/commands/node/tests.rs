use super::*;

#[test]
fn rejects_legacy_desktop_btc_state() {
    let dir = std::env::temp_dir().join(format!("vtr-tauri-legacy-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let wallet = dir.join("wallet.vtr");
    std::fs::write(&wallet, b"wallet").unwrap();
    std::fs::write(dir.join("btc_utxos.json"), b"legacy").unwrap();
    assert!(ensure_no_legacy_btc_wallet(Some(&wallet)).is_err());
    std::fs::remove_file(dir.join("btc_utxos.json")).unwrap();
    assert!(ensure_no_legacy_btc_wallet(Some(&wallet)).is_ok());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn startup_refuses_a_pending_repair_for_both_networks() {
    let dir = tempfile::TempDir::new()
        .unwrap()
        .keep()
        .join("vtr-tauri-pending-repair");
    std::fs::create_dir_all(&dir).unwrap();
    let wallet_path = dir.join("wallet.vtr");
    std::fs::write(&wallet_path, b"wallet").unwrap();
    let seed = [9u8; 64];
    create_initial_btc_states(&wallet_path, &seed).unwrap();
    let mainnet = btc_utxo_path(Some(&wallet_path), bitcoin::Network::Bitcoin, &seed);
    let regtest = btc_utxo_path(Some(&wallet_path), bitcoin::Network::Regtest, &seed);
    let before = [
        std::fs::read(&mainnet).unwrap(),
        std::fs::read(&regtest).unwrap(),
    ];
    let pending = mainnet.with_extension("repair-pending");
    std::fs::write(&pending, b"pending").unwrap();

    for network in [bitcoin::Network::Bitcoin, bitcoin::Network::Regtest] {
        let error = open_btc_wallet_for_startup(&wallet_path, &seed, network)
            .err()
            .expect("startup must refuse a pending repair");
        assert!(
            matches!(error, TauriError::BtcRepairPending(_)),
            "{error:?}"
        );
        let message = error.to_string();
        assert!(
            message.contains("retry the authenticated repair"),
            "{message}"
        );
        assert!(message.contains("assisted recovery"), "{message}");
    }
    assert_eq!(
        [
            std::fs::read(&mainnet).unwrap(),
            std::fs::read(&regtest).unwrap()
        ],
        before,
        "refused startup must not change either network's state"
    );

    let held = vtorrent_btc::utxo::lock_state_path(&mainnet).unwrap();
    let error = open_btc_wallet_for_startup(&wallet_path, &seed, bitcoin::Network::Bitcoin)
        .err()
        .expect("an active writer must refuse startup");
    assert!(matches!(error, TauriError::Wallet(_)), "{error:?}");
    assert!(
        error
            .to_string()
            .contains("close other app instances or quit"),
        "{error}"
    );
    drop(held);

    std::fs::remove_file(&pending).unwrap();
    for network in [bitcoin::Network::Bitcoin, bitcoin::Network::Regtest] {
        drop(open_btc_wallet_for_startup(&wallet_path, &seed, network).unwrap());
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn startup_refuses_pending_before_missing_state_and_classifies_missing_state() {
    let dir = tempfile::TempDir::new()
        .unwrap()
        .keep()
        .join("vtr-tauri-pending-missing");
    std::fs::create_dir_all(&dir).unwrap();
    let wallet_path = dir.join("wallet.vtr");
    std::fs::write(&wallet_path, b"wallet").unwrap();
    let seed = [11u8; 64];
    let mainnet = btc_utxo_path(Some(&wallet_path), bitcoin::Network::Bitcoin, &seed);
    let pending = mainnet.with_extension("repair-pending");
    std::fs::write(&pending, b"pending").unwrap();

    for network in [bitcoin::Network::Bitcoin, bitcoin::Network::Regtest] {
        let error = open_btc_wallet_for_startup(&wallet_path, &seed, network)
            .err()
            .expect("a pending repair must win over a missing state");
        assert!(
            matches!(error, TauriError::BtcRepairPending(_)),
            "{error:?}"
        );
        let state_path = btc_utxo_path(Some(&wallet_path), network, &seed);
        assert!(
            !state_path.exists(),
            "startup created {}",
            state_path.display()
        );
    }

    std::fs::remove_file(&pending).unwrap();
    for network in [bitcoin::Network::Bitcoin, bitcoin::Network::Regtest] {
        let error = open_btc_wallet_for_startup(&wallet_path, &seed, network)
            .err()
            .expect("missing state must be classified");
        assert!(matches!(error, TauriError::BtcStateMissing(_)), "{error:?}");
        assert!(error.to_string().contains("authorize a repair"), "{error}");
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn startup_error_classes_use_wrapper_text_and_variants() {
    let dir = tempfile::TempDir::new()
        .unwrap()
        .keep()
        .join("vtr-tauri-startup-classes");
    std::fs::create_dir_all(&dir).unwrap();

    let state_path = dir.join("state.json");
    std::fs::write(&state_path, b"{}").unwrap();
    let held = vtorrent_btc::utxo::lock_state_path(&state_path).unwrap();
    let contended = vtorrent_btc::utxo::lock_state_path(&state_path).unwrap_err();
    drop(held);
    let error = btc_startup_error(contended);
    assert!(matches!(error, TauriError::Wallet(_)), "{error:?}");
    assert!(
        error
            .to_string()
            .contains("close other app instances or quit"),
        "{error}"
    );

    let invalid_path = dir.join("directory-state.json");
    std::fs::create_dir(&invalid_path).unwrap();
    let invalid = vtorrent_btc::utxo::lock_state_path(&invalid_path).unwrap_err();
    let error = btc_startup_error(invalid);
    assert!(
        matches!(error, TauriError::BtcAssistedRecovery(_)),
        "{error:?}"
    );
    assert!(error.to_string().contains("preserve all files"), "{error}");

    let missing =
        vtorrent_btc::utxo::UtxoSet::validate_wallet_state(&dir.join("missing.json")).unwrap_err();
    let error = btc_startup_error(missing);
    assert!(matches!(error, TauriError::BtcStateMissing(_)), "{error:?}");
    assert!(error.to_string().contains("authorize a repair"), "{error}");

    let assisted_dir = dir.join("assisted");
    std::fs::create_dir(&assisted_dir).unwrap();
    let paths = vtorrent_btc::repair::RepairPaths::new(
        assisted_dir.join("btc_utxos-mainnet-0000000000000000.json"),
        assisted_dir.join("btc_utxos-regtest-0000000000000000.json"),
    )
    .unwrap();
    std::fs::write(assisted_dir.join("btc_utxos.json"), b"legacy").unwrap();
    let assisted = paths.run(&[0u8; 32]).unwrap_err();
    assert!(vtorrent_btc::repair::requires_assisted_recovery(&assisted));
    let error = btc_startup_error(assisted);
    assert!(
        matches!(error, TauriError::BtcAssistedRecovery(_)),
        "{error:?}"
    );
    assert!(error.to_string().contains("preserve all files"), "{error}");

    // Unrelated errors must not advertise an unusable repair.
    let unrelated_input = std::io::Error::new(std::io::ErrorKind::InvalidInput, "parse");
    assert!(matches!(
        btc_startup_error(unrelated_input),
        TauriError::Io(_)
    ));
    let unrelated_missing = std::io::Error::from(std::io::ErrorKind::NotFound);
    assert!(matches!(
        btc_startup_error(unrelated_missing),
        TauriError::Io(_)
    ));
    let unix_edom = std::io::Error::from_raw_os_error(33);
    assert!(matches!(btc_startup_error(unix_edom), TauriError::Io(_)));

    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn node_wallet_loader_refuses_a_pending_repair_before_loading_state() {
    use tauri::Manager;

    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let dir = tempfile::TempDir::new()
        .unwrap()
        .keep()
        .join("vtr-tauri-node-loader");
    std::fs::create_dir_all(&dir).unwrap();
    let wallet_path = dir.join("wallet.vtr");
    let wallet = vtorrent_wallet::wallet::Wallet::create("test-pass").unwrap();
    wallet.save(&wallet_path).unwrap();
    let seed = wallet_btc_seed(&wallet).unwrap();
    *state.wallet.lock().unwrap() = Some(wallet);
    *state.wallet_path.lock().unwrap() = Some(wallet_path.clone());
    let pending = btc_utxo_path(Some(&wallet_path), bitcoin::Network::Bitcoin, &seed)
        .with_extension("repair-pending");
    std::fs::write(&pending, b"pending").unwrap();

    let error = load_btc_wallet_for_node(state.inner(), bitcoin::Network::Bitcoin)
        .err()
        .expect("the node's wallet loader must refuse a pending repair");
    assert!(
        matches!(error, TauriError::BtcRepairPending(_)),
        "{error:?}"
    );
    let state_path = btc_utxo_path(Some(&wallet_path), bitcoin::Network::Bitcoin, &seed);
    assert!(
        !state_path.exists(),
        "the loader must not create {}",
        state_path.display()
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn node_wallet_loader_reports_a_missing_wallet_path() {
    use tauri::Manager;

    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    *state.wallet.lock().unwrap() = Some(vtorrent_wallet::wallet::Wallet::create("pw").unwrap());
    *state.wallet_path.lock().unwrap() = None;

    let error = load_btc_wallet_for_node(state.inner(), bitcoin::Network::Bitcoin)
        .err()
        .expect("a wallet with a seed but no path must fail");
    assert!(matches!(error, TauriError::InvalidInput(_)), "{error:?}");
    assert!(error.to_string().contains("no wallet path"), "{error}");
}

#[cfg(unix)]
#[test]
fn startup_classifies_a_symlinked_state_as_assisted_recovery() {
    let dir = tempfile::TempDir::new()
        .unwrap()
        .keep()
        .join("vtr-tauri-symlink-startup");
    std::fs::create_dir_all(&dir).unwrap();
    let wallet_path = dir.join("wallet.vtr");
    std::fs::write(&wallet_path, b"wallet").unwrap();
    let seed = [13u8; 64];
    create_initial_btc_states(&wallet_path, &seed).unwrap();
    let mainnet = btc_utxo_path(Some(&wallet_path), bitcoin::Network::Bitcoin, &seed);
    let real = dir.join("real-btc-state.json");
    std::fs::rename(&mainnet, &real).unwrap();
    std::os::unix::fs::symlink(&real, &mainnet).unwrap();

    let error = open_btc_wallet_for_startup(&wallet_path, &seed, bitcoin::Network::Bitcoin)
        .err()
        .expect("a symlinked state must be refused");
    assert!(
        matches!(error, TauriError::BtcAssistedRecovery(_)),
        "{error:?}"
    );
    assert!(error.to_string().contains("preserve all files"), "{error}");
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn start_node_refuses_pending_repair_through_the_guarded_loader() {
    use std::sync::atomic::Ordering;
    use tauri::Manager;

    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let dir = tempfile::TempDir::new()
        .unwrap()
        .keep()
        .join("vtr-tauri-start-node-repair");
    std::fs::create_dir_all(&dir).unwrap();
    let wallet_path = dir.join("wallet.vtr");
    let wallet = vtorrent_wallet::wallet::Wallet::create("test-pass").unwrap();
    wallet.save(&wallet_path).unwrap();
    let seed = wallet_btc_seed(&wallet).unwrap();
    *state.wallet.lock().unwrap() = Some(wallet);
    *state.wallet_path.lock().unwrap() = Some(wallet_path.clone());
    let mainnet = btc_utxo_path(Some(&wallet_path), bitcoin::Network::Bitcoin, &seed);
    let pending = mainnet.with_extension("repair-pending");
    std::fs::write(&pending, b"pending").unwrap();

    START_NODE_BTC_ONLY.store(true, Ordering::SeqCst);
    let error = start_node(state.clone(), Some("testnet".into()), None, None)
        .await
        .expect_err("start_node must refuse a pending repair");
    assert!(
        matches!(error, TauriError::BtcRepairPending(_)),
        "{error:?}"
    );
    assert!(
        error.to_string().contains("retry the authenticated repair"),
        "{error}"
    );
    assert!(
        state.node.try_lock().unwrap().is_none(),
        "a refused start must not publish a node handle"
    );

    std::fs::remove_file(&pending).unwrap();
    crate::commands::wallet::repair_btc_state(state.clone(), "test-pass".into(), None, true)
        .unwrap();
    START_NODE_BTC_ONLY.store(true, Ordering::SeqCst);
    let info = start_node(state.clone(), Some("testnet".into()), None, None)
        .await
        .unwrap();
    assert!(!info.running);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn btc_utxo_path_is_scoped_by_wallet_seed() {
    let first = [1u8; 64];
    let second = [2u8; 64];
    let path = std::path::Path::new("/tmp/wallet.vtr");
    let first_path = btc_utxo_path(Some(path), bitcoin::Network::Regtest, &first);
    let second_path = btc_utxo_path(Some(path), bitcoin::Network::Regtest, &second);
    assert_ne!(first_path, second_path);
    assert!(first_path.to_string_lossy().contains("btc_utxos-regtest-"));
    assert_eq!(
        first_path.parent(),
        Some(std::path::Path::new("/tmp")),
        "the scoped file must stay next to the wallet"
    );
}

#[test]
fn created_wallet_gets_openable_state_for_both_networks() {
    let dir = tempfile::TempDir::new()
        .unwrap()
        .keep()
        .join("vtr-tauri-initial-btc");
    std::fs::create_dir_all(&dir).unwrap();
    let wallet = dir.join("wallet.vtr");
    let seed = [5u8; 64];
    create_initial_btc_states(&wallet, &seed).unwrap();
    for network in [bitcoin::Network::Bitcoin, bitcoin::Network::Regtest] {
        let path = btc_utxo_path(Some(&wallet), network, &seed);
        assert!(path.exists());
        let opened =
            vtorrent_btc::wallet::BtcWallet::with_persistence(seed, network, path).unwrap();
        drop(opened);
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn imported_wallet_rebind_keeps_openable_btc_state() {
    use vtorrent_wallet::wallet::Wallet;

    let dir = tempfile::TempDir::new()
        .unwrap()
        .keep()
        .join("vtr-tauri-import-btc");
    std::fs::create_dir_all(&dir).unwrap();
    let wallet_path = dir.join("wallet.vtr");
    let mut wallet = Wallet::create("test-pass").unwrap();
    let seed_before = wallet_btc_seed(&wallet).unwrap();

    let other = Wallet::create("other-pass").unwrap();
    let imported = wallet
        .import_wif(
            other.get_default_wif().unwrap(),
            Some(other.default_address().unwrap()),
        )
        .unwrap();
    wallet.set_default_address(&imported).unwrap();

    let seed_after = wallet_btc_seed(&wallet).unwrap();
    assert_eq!(
        seed_after, seed_before,
        "rebinding the VTR default must not move the BTC state"
    );
    create_initial_btc_states(&wallet_path, &seed_after).unwrap();
    for network in [bitcoin::Network::Bitcoin, bitcoin::Network::Regtest] {
        let path = btc_utxo_path(Some(&wallet_path), network, &seed_after);
        assert!(path.exists());
        vtorrent_btc::wallet::BtcWallet::with_persistence(seed_after, network, path).unwrap();
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn test_resolve_network() {
    assert_eq!(resolve_network(None), "vtorrent-mainnet");
    assert_eq!(resolve_network(Some("mainnet")), "vtorrent-mainnet");
    assert_eq!(resolve_network(Some("testnet")), "vtorrent-regtest");
    assert_eq!(resolve_network(Some("bogus")), "vtorrent-mainnet");
}

#[tokio::test]
async fn test_probe_seed_peers_rejects_loopback() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let found = probe_seed_peers(vec![addr]).await.unwrap();
    assert!(found.is_empty(), "loopback probes must be filtered");
}

#[tokio::test]
async fn resume_pq_staking_uses_a_stored_cold_stake_hot_seed() {
    use std::sync::Arc;
    use vtorrent_node::chain::Chain;
    use vtorrent_node::mempool::Mempool;
    use vtorrent_node::staking::StakingCommand;
    use vtorrent_rpc::state::AppState as RpcAppState;
    use vtorrent_wallet::wallet::Wallet;

    let dir = tempfile::TempDir::new().unwrap().keep();
    let staking_path = dir.join("staking.json");
    let wallet = {
        let mut wallet = Wallet::create("pw").unwrap();
        let keys = wallet.generate_pq_cold_stake_keys(0, None).unwrap();
        wallet.record_pq_cold_stake(&keys);
        (wallet, keys.staking_address)
    };
    let (wallet, address) = wallet;
    std::fs::write(
        &staking_path,
        serde_json::json!({ "enabled": true, "address": address }).to_string(),
    )
    .unwrap();

    let state = AppState::new();
    *state.wallet.lock().unwrap() = Some(wallet);
    let chain = Arc::new(tokio::sync::Mutex::new(Chain::new_regtest().unwrap()));
    let mempool = Arc::new(tokio::sync::Mutex::new(Mempool::new(1_000)));
    let mut rpc = RpcAppState::new_with_shared(chain, mempool);
    let (sender, mut commands) = tokio::sync::mpsc::channel(4);
    rpc.staking_control = Some(sender);
    rpc.staking_state_path = Some(staking_path);

    resume_pq_staking(&state, &rpc).await;

    match commands.try_recv().unwrap() {
        StakingCommand::Start {
            address: command_address,
            wif,
            pq_key,
        } => {
            assert_eq!(command_address, address);
            assert!(wif.is_none());
            assert_eq!(pq_key.unwrap().address().encode(), address);
        }
        StakingCommand::Stop => panic!("expected Start"),
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn testnet_profile_uses_vtrp_and_is_unisolated() {
    let mut config = vtorrent_node::node::NodeConfig::default();
    let base = config.data_dir.clone();
    apply_testnet_profile(&mut config, vec!["seed.example:22526".into()]);
    assert!(config.public_testnet);
    assert!(!config.testnet);
    assert!(config.regtest);
    assert!(config.regtest_fast_stake);
    assert!(!config.isolated);
    assert!(!config.use_dht);
    assert!(!config.bootstrap_enabled);
    assert!(!config.use_overlay);
    assert_eq!(config.data_dir, base.join("testnet"));
    assert_eq!(config.extra_seeds, vec!["seed.example:22526"]);
}

#[test]
fn testnet_epoch_archives_stale_or_missing_markers() {
    let dir = tempfile::tempdir().unwrap();
    let testnet = dir.path().join("testnet");
    std::fs::create_dir_all(&testnet).unwrap();
    std::fs::write(testnet.join("old-chain.db"), b"old chain").unwrap();

    prepare_testnet_data_dir(&testnet, Some("epoch-1")).unwrap();
    assert_eq!(
        std::fs::read_to_string(testnet.join("chain-epoch")).unwrap(),
        "epoch-1"
    );
    let notice = read_testnet_reset_notice(dir.path()).expect("reset notice");
    assert!(notice["backup"]
        .as_str()
        .unwrap()
        .contains("testnet-backup-"));
    let backups: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .filter_map(|entry| entry.ok())
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with("testnet-backup-")
        })
        .collect();
    assert_eq!(backups.len(), 1);
    assert_eq!(
        std::fs::read(backups[0].path().join("old-chain.db")).unwrap(),
        b"old chain"
    );

    prepare_testnet_data_dir(&testnet, Some("epoch-1")).unwrap();
    let backups: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .filter_map(|entry| entry.ok())
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with("testnet-backup-")
        })
        .collect();
    assert_eq!(backups.len(), 1, "the same epoch must not archive again");

    prepare_testnet_data_dir(&testnet, Some("epoch-2")).unwrap();
    let backups: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .filter_map(|entry| entry.ok())
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with("testnet-backup-")
        })
        .collect();
    assert_eq!(
        backups.len(),
        2,
        "a changed epoch must archive the old chain"
    );
    assert_eq!(
        std::fs::read_to_string(testnet.join("chain-epoch")).unwrap(),
        "epoch-2"
    );
}

#[test]
fn testnet_epoch_without_a_configured_epoch_archives_the_old_chain_once() {
    let dir = tempfile::tempdir().unwrap();
    let testnet = dir.path().join("testnet");
    std::fs::create_dir_all(&testnet).unwrap();
    std::fs::write(testnet.join("old-chain.db"), b"old chain").unwrap();

    prepare_testnet_data_dir(&testnet, None).unwrap();
    let backups = || {
        std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|entry| entry.ok())
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("testnet-backup-")
            })
            .count()
    };
    assert_eq!(backups(), 1, "an unmarked old chain must be archived");
    assert_eq!(
        std::fs::read_to_string(testnet.join("chain-epoch")).unwrap(),
        "v1"
    );
    prepare_testnet_data_dir(&testnet, None).unwrap();
    assert_eq!(backups(), 1, "the default epoch must not archive again");
}

#[test]
fn faucet_error_uses_the_rpc_message_not_the_json_wrapper() {
    let error = faucet_error(
        reqwest::StatusCode::BAD_REQUEST,
        &serde_json::json!({
            "code": 400,
            "error": true,
            "message": "Faucet cooldown: wait 10 more seconds",
        }),
    );
    let text = error.to_string();
    assert!(text.contains("Faucet cooldown"), "{text}");
    assert!(!text.contains("\"code\""), "{text}");
}
