use super::*;

pub(super) static START_NODE_TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[test]
fn history_addresses_include_v_and_pq_wallet_keys() {
    let wallet = vtorrent_wallet::wallet::Wallet::create("test-pass").unwrap();
    let addresses = wallet_history_addresses(&wallet);
    assert_eq!(
        addresses.len(),
        wallet.list_addresses().len() + wallet.list_pq_addresses().len()
    );
    assert!(addresses.contains(&wallet.default_address().unwrap().to_string()));
    assert!(addresses.contains(&wallet.default_pq_address().unwrap().to_string()));
}

#[test]
fn history_scripts_include_stored_cold_stake_scripts() {
    let mut wallet = vtorrent_wallet::wallet::Wallet::create("test-pass").unwrap();
    let ecdsa = wallet.generate_cold_stake_keys(0, None).unwrap();
    let pq = wallet.generate_pq_cold_stake_keys(0, None).unwrap();
    wallet.record_cold_stake(&ecdsa);
    wallet.record_pq_cold_stake(&pq);
    let scripts = wallet_history_scripts(&wallet);
    assert_eq!(scripts.len(), 2);
    assert!(scripts.contains(&ecdsa.script_pubkey));
    assert!(scripts.contains(&pq.script_pubkey));
}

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
async fn wallet_statement_command_uses_desktop_wallet_addresses() {
    use crate::state::{NodeHandle, NodeTasks};
    use tauri::Manager;

    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let dir = tempfile::TempDir::new().unwrap();
    let wallet_path = dir.path().join("wallet.json");
    let wallet = vtorrent_wallet::wallet::Wallet::create("test-pass").unwrap();
    let address = wallet.default_address().unwrap().to_string();
    wallet.save(&wallet_path).unwrap();
    *state.wallet.lock().unwrap() = Some(wallet);
    *state.wallet_path.lock().unwrap() = Some(wallet_path.clone());

    let rpc = vtorrent_rpc::state::AppState::new();
    let txid = {
        let mut chain = rpc.chain.lock().await;
        *chain = vtorrent_node::chain::Chain::new_regtest().unwrap();
        chain
            .mint_to_address(&address, 5 * vtorrent_node::consensus::COIN)
            .unwrap()
    };
    std::fs::write(
        wallet_path.with_file_name("wallet_meta.json"),
        serde_json::json!({"notes": {hex::encode(txid): "desktop note"}}).to_string(),
    )
    .unwrap();
    let (stop, _stop_rx) = tokio::sync::watch::channel(false);
    *state.node.lock().await = Some(NodeHandle {
        rpc_state: rpc,
        network: "vtorrent-regtest".into(),
        start_time: std::time::Instant::now(),
        mempool_path: None,
        stop,
        tasks: NodeTasks::default(),
    });

    let statement = get_wallet_statement(state.clone(), None, None, Some(true))
        .await
        .unwrap();
    assert_eq!(statement.transactions.len(), 1);
    assert_eq!(statement.transactions[0].txid, hex::encode(txid));
    assert_eq!(
        statement.transactions[0].note.as_deref(),
        Some("desktop note")
    );
    assert_eq!(statement.total_in_sats, 5 * vtorrent_node::consensus::COIN);

    let csv = export_wallet_statement(state.clone(), None, None, Some(true), "csv".into())
        .await
        .unwrap();
    assert!(csv.starts_with(
        "date,txid,direction,counterparty,amount_vtr,fee_vtr,confirmations,block_height,category,note\n"
    ));
    assert!(csv.contains("desktop note"));
    let json = export_wallet_statement(state, None, None, Some(false), "json".into())
        .await
        .unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(parsed["transactions"][0]["txid"], hex::encode(txid));
    assert!(parsed["transactions"][0].get("note").is_none());
}

#[tokio::test]
async fn save_wallet_statement_file_writes_private_export() {
    use crate::state::{NodeHandle, NodeTasks};
    use tauri::Manager;

    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let dir = tempfile::TempDir::new().unwrap();
    let wallet_path = dir.path().join("wallet.json");
    let wallet = vtorrent_wallet::wallet::Wallet::create("test-pass").unwrap();
    let address = wallet.default_address().unwrap().to_string();
    wallet.save(&wallet_path).unwrap();
    *state.wallet.lock().unwrap() = Some(wallet);
    *state.wallet_path.lock().unwrap() = Some(wallet_path);

    let rpc = vtorrent_rpc::state::AppState::new();
    let txid = {
        let mut chain = rpc.chain.lock().await;
        *chain = vtorrent_node::chain::Chain::new_regtest().unwrap();
        chain
            .mint_to_address(&address, 3 * vtorrent_node::consensus::COIN)
            .unwrap()
    };
    std::fs::write(
        dir.path().join("wallet_meta.json"),
        serde_json::json!({"notes": {hex::encode(txid): "private note"}}).to_string(),
    )
    .unwrap();
    let (stop, _stop_rx) = tokio::sync::watch::channel(false);
    *state.node.lock().await = Some(NodeHandle {
        rpc_state: rpc,
        network: "vtorrent-regtest".into(),
        start_time: std::time::Instant::now(),
        mempool_path: None,
        stop,
        tasks: NodeTasks::default(),
    });

    let csv_path = dir.path().join("statement.csv");
    let saved = save_wallet_statement_file(
        state.clone(),
        csv_path.to_string_lossy().into_owned(),
        None,
        None,
        Some(true),
        "csv".into(),
    )
    .await
    .unwrap();
    assert_eq!(saved, csv_path.to_string_lossy());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&csv_path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    let csv = std::fs::read_to_string(&csv_path).unwrap();
    assert!(csv.starts_with(
        "date,txid,direction,counterparty,amount_vtr,fee_vtr,confirmations,block_height,category,note\n"
    ));
    assert!(csv.contains("private note"));

    let json_path = dir.path().join("statement.json");
    save_wallet_statement_file(
        state,
        json_path.to_string_lossy().into_owned(),
        None,
        None,
        Some(false),
        "json".into(),
    )
    .await
    .unwrap();
    let parsed: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&json_path).unwrap()).unwrap();
    assert_eq!(parsed["transactions"][0]["txid"], hex::encode(txid));
    assert!(parsed["transactions"][0].get("note").is_none());
}

#[tokio::test]
async fn stake_health_command_reports_immature_wallet_utxo() {
    use crate::state::{NodeHandle, NodeTasks};
    use tauri::Manager;

    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let wallet = vtorrent_wallet::wallet::Wallet::create("test-pass").unwrap();
    let address = wallet.default_address().unwrap().to_string();
    *state.wallet.lock().unwrap() = Some(wallet);

    let rpc = vtorrent_rpc::state::AppState::new();
    {
        let mut chain = rpc.chain.lock().await;
        *chain = vtorrent_node::chain::Chain::new_regtest().unwrap();
        chain
            .mint_to_address(&address, 2 * vtorrent_node::consensus::COIN)
            .unwrap();
    }
    *rpc.wallet_change_address.write().await = Some(address.clone());
    let (stop, _stop_rx) = tokio::sync::watch::channel(false);
    *state.node.lock().await = Some(NodeHandle {
        rpc_state: rpc,
        network: "vtorrent-regtest".into(),
        start_time: std::time::Instant::now(),
        mempool_path: None,
        stop,
        tasks: NodeTasks::default(),
    });

    let health = crate::commands::desktop::get_stake_health(state, None)
        .await
        .unwrap();
    assert_eq!(health.address.as_deref(), Some(address.as_str()));
    assert_eq!(health.immature_utxos, 1);
    assert_eq!(health.utxos[0].status, "immature");
}

#[tokio::test]
async fn desktop_cpfp_session_and_exact_fee() {
    use crate::commands::wallet::{confirm_cpfp, cpfp_outputs, open_wallet, quote_cpfp};
    use crate::state::{NodeHandle, NodeTasks};
    use tauri::Manager;
    use vtorrent_rpc::cpfp::{Confirmation, Selection};
    use vtorrent_wallet::tx_builder::{output_script_for_address, sign_custom_transaction};
    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("wallet.vtr");
    let pass = "test-pass";
    let mut wallet = vtorrent_wallet::wallet::Wallet::create(pass).unwrap();
    let primary = wallet.default_address().unwrap().to_string();
    let extra = wallet.generate_key(None).unwrap();
    wallet.save(&path).unwrap();
    *state.app_data_dir.lock().unwrap() = Some(dir.path().to_owned());
    *state.wallet_path.lock().unwrap() = Some(path.clone());
    let mut chain = vtorrent_node::chain::Chain::new_regtest_fast().unwrap();
    chain.mint_to_address(&primary, 1_000_000).unwrap();
    let utxo = chain.get_utxos_for_address(&primary).pop().unwrap();
    let mut tx = chain.get_block_at_height(utxo.height).unwrap().transactions[0].clone();
    tx.tx_type = vtorrent_node::block::TxType::Standard;
    tx.inputs[0].prev_txid = utxo.txid;
    tx.inputs[0].prev_vout = utxo.vout;
    tx.inputs[0].script_sig.clear();
    let foreign = vtorrent_wallet::wallet::Wallet::create(pass)
        .unwrap()
        .default_address()
        .unwrap()
        .to_owned();
    tx.outputs = [
        (&primary, 398_000),
        (&extra, 500_000),
        (&primary, 1000),
        (&foreign, 100_000),
    ]
    .into_iter()
    .map(|(addr, value)| vtorrent_node::block::TxOutput {
        value,
        script_pubkey: output_script_for_address(addr).unwrap(),
    })
    .collect();
    let p =
        sign_custom_transaction(tx, &[utxo], wallet.wif_for_address(&primary).unwrap()).unwrap();
    *state.wallet.lock().unwrap() = Some(wallet);
    let rpc = vtorrent_rpc::state::AppState::new();
    rpc.mempool
        .lock()
        .await
        .admit_with_chain_fee(&chain, p.clone())
        .unwrap();
    *rpc.chain.lock().await = chain;
    let (stop, _rx) = tokio::sync::watch::channel(false);
    *state.node.lock().await = Some(NodeHandle {
        rpc_state: rpc.clone(),
        network: "vtorrent-regtest".into(),
        start_time: std::time::Instant::now(),
        mempool_path: None,
        stop,
        tasks: NodeTasks::default(),
    });
    let txid = hex::encode(p.txid());
    let outputs = cpfp_outputs(state.clone(), txid.clone()).await.unwrap();
    assert_eq!(outputs.len(), 2);
    assert_eq!(outputs[1].address, extra);
    rpc.chain
        .lock()
        .await
        .mint_to_address(&primary, 10000)
        .unwrap();
    let mixed: Selection = serde_json::from_value(
        serde_json::json!({"txid":txid,"vout":2,"fee_sats":9000,"allow_confirmed_input":true}),
    )
    .unwrap();
    let single = Selection {
        vout: 0,
        ..mixed.clone()
    };
    let single_quote = quote_cpfp(state.clone(), single).await.unwrap();
    assert_eq!(
        serde_json::to_value(single_quote).unwrap()["total_input_sats"],
        398000
    );
    let preview = quote_cpfp(state.clone(), mixed).await.unwrap();
    assert_eq!(
        serde_json::to_value(preview).unwrap()["confirmed_input"]["value_sats"],
        10000
    );
    let selection = Selection {
        allow_confirmed_input: false,
        txid: txid.clone(),
        vout: 1,
        fee_sats: 9000,
    };
    let submit = |id: String, password: &str| {
        confirm_cpfp(
            state.clone(),
            Confirmation {
                selection: selection.clone(),
                quote_id: id,
                confirm: true,
                passphrase: zeroize::Zeroizing::new(password.to_owned()),
                otp_code: None,
            },
        )
    };
    let quote = || quote_cpfp(state.clone(), selection.clone());
    {
        use axum::{body::Body, extract::ConnectInfo, http::Request};
        use tower::ServiceExt;
        *rpc.wallet_unlock_expiry.write().await = Some(0);
        *rpc.wallet_change_address.write().await = Some(extra.clone());
        let request = Request::post("/api/v1/wallet/cpfp/quote")
            .header("content-type", "application/json")
            .extension(ConnectInfo(std::net::SocketAddr::from((
                [127, 0, 0, 1],
                12345,
            ))))
            .body(Body::from(serde_json::to_vec(&selection).unwrap()))
            .unwrap();
        let response = vtorrent_rpc::server::build_router(rpc.clone())
            .oneshot(request)
            .await
            .unwrap();
        assert!(response.status().is_success());
        let bytes = axum::body::to_bytes(response.into_body(), 8192)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert!(submit(body["quote_id"].as_str().unwrap().to_owned(), pass)
            .await
            .is_err());
    }
    let old = quote().await.unwrap();
    open_wallet(
        state.clone(),
        path.to_string_lossy().into_owned(),
        pass.into(),
        None,
    )
    .await
    .unwrap();
    assert!(submit(old.quote_id, pass).await.is_err());
    let previous = quote().await.unwrap();
    state.node.lock().await.as_mut().unwrap().start_time = std::time::Instant::now();
    assert!(submit(previous.quote_id, pass).await.is_err());
    let first = quote().await.unwrap();
    let second = quote().await.unwrap();
    assert!(submit(first.quote_id.clone(), "wrong").await.is_err());
    assert_eq!(rpc.mempool.lock().await.size(), 1);
    let receipt = submit(first.quote_id.clone(), pass).await.unwrap();
    assert!(!receipt.relay_queued);
    assert!(cpfp_outputs(state.clone(), txid).await.unwrap().is_empty());
    assert!(submit(second.quote_id, pass).await.is_err());
    let mut pool = rpc.mempool.lock().await;
    let id = pool.spender_of(&p.txid(), 1).unwrap();
    let child = pool.get_transaction(&id).unwrap();
    assert_eq!(child.outputs[0].value, 491_000);
    assert_eq!(child.outputs[0].script_pubkey, p.outputs[1].script_pubkey);
    pool.remove_transaction(&id);
    drop(pool);
    assert!(submit(first.quote_id, pass).await.is_err());
    let stale = quote().await.unwrap();
    rpc.mempool.lock().await.remove_transaction(&p.txid());
    assert!(submit(stale.quote_id, pass).await.is_err());
    {
        let chain = rpc.chain.lock().await;
        rpc.mempool
            .lock()
            .await
            .admit_with_chain_fee(&chain, p)
            .unwrap();
    }
    let authenticator = {
        let mut guard = state.wallet.lock().unwrap();
        let wallet = guard.as_mut().unwrap();
        let config = wallet.enable_2fa().unwrap();
        let secret =
            vtorrent_wallet::otp::TotpSecret::from_base32(&config.secret_base32()).unwrap();
        assert!(wallet
            .confirm_pending_2fa(&secret.current_code().unwrap())
            .unwrap());
        totp_rs::TOTP::new(
            totp_rs::Algorithm::SHA1,
            6,
            1,
            30,
            secret.as_bytes().to_vec(),
            Some("vTorrent".into()),
            "test".into(),
        )
        .unwrap()
    };
    let protected = quote().await.unwrap();
    assert!(matches!(
        submit(protected.quote_id, pass).await,
        Err(TauriError::TwoFAFailed)
    ));
    let locked = quote().await.unwrap();
    let chain_guard = rpc.chain.lock().await;
    let id = locked.quote_id.clone();
    let pending = confirm_cpfp(
        state.clone(),
        Confirmation {
            selection: selection.clone(),
            quote_id: id.clone(),
            confirm: true,
            passphrase: zeroize::Zeroizing::new(pass.into()),
            otp_code: Some(zeroize::Zeroizing::new(
                authenticator.generate(vtorrent_core::time::now_secs() + 30),
            )),
        },
    );
    tokio::pin!(pending);
    tokio::select! {
        biased;
        _ = &mut pending => panic!("confirmation finished while chain was locked"),
        _ = std::future::ready(()) => {}
    }
    assert!(!state.cpfp.lock().unwrap().quotes.contains_key(&id));
    state.revoke_wallet().unwrap();
    drop(chain_guard);
    assert!(matches!(pending.await, Err(TauriError::WalletLocked)));
    assert_eq!(rpc.mempool.lock().await.size(), 1);
    assert!(submit(locked.quote_id, pass).await.is_err());
}

#[tokio::test]
async fn consolidation_command_sweeps_dust_utxos() {
    use crate::state::{NodeHandle, NodeTasks};
    use tauri::Manager;

    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let wallet = vtorrent_wallet::wallet::Wallet::create("test-pass").unwrap();
    let address = wallet.default_address().unwrap().to_string();
    *state.wallet.lock().unwrap() = Some(wallet);

    let rpc = vtorrent_rpc::state::AppState::new();
    let rpc_probe = rpc.clone();
    {
        let mut chain = rpc.chain.lock().await;
        *chain = vtorrent_node::chain::Chain::new_regtest().unwrap();
        chain.mint_to_address(&address, 60_000_000).unwrap();
        chain.mint_to_address(&address, 60_000_000).unwrap();
    }
    let (stop, _stop_rx) = tokio::sync::watch::channel(false);
    *state.node.lock().await = Some(NodeHandle {
        rpc_state: rpc,
        network: "vtorrent-regtest".into(),
        start_time: std::time::Instant::now(),
        mempool_path: None,
        stop,
        tasks: NodeTasks::default(),
    });

    let quote = crate::commands::wallet::quote_consolidation(state.clone(), None)
        .await
        .unwrap();
    assert_eq!(quote.input_count, 2);
    assert_eq!(quote.input_sats, 120_000_000);
    assert!(quote.meets_minimum);
    assert!(!quote.quote_id.is_empty());
    assert!(quote.expires_at > vtorrent_core::time::now_secs());
    let no_confirm = crate::commands::wallet::consolidate_dust(
        state.clone(),
        quote.quote_id.clone(),
        "test-pass".into(),
        None,
        false,
    )
    .await
    .unwrap_err();
    assert!(matches!(no_confirm, TauriError::InvalidInput(_)));
    let wrong = crate::commands::wallet::consolidate_dust(
        state.clone(),
        quote.quote_id.clone(),
        "wrong-pass".into(),
        None,
        true,
    )
    .await
    .unwrap_err();
    assert!(matches!(wrong, TauriError::Unauthorized(_)));
    let result = crate::commands::wallet::consolidate_dust(
        state,
        quote.quote_id,
        "test-pass".into(),
        None,
        true,
    )
    .await
    .unwrap();
    assert_eq!(result.input_count, 2);
    assert_eq!(result.output_sats, quote.output_sats);
    let txid: [u8; 32] = hex::decode(&result.txid).unwrap().try_into().unwrap();
    assert!(rpc_probe
        .mempool
        .lock()
        .await
        .get_transaction(&txid)
        .is_some());
}

#[tokio::test]
async fn consolidation_fresh_address_and_policy_commands() {
    use crate::state::{NodeHandle, NodeTasks};
    use tauri::Manager;

    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let dir = tempfile::tempdir().unwrap();
    let wallet_path = dir.path().join("wallet.vtr");
    let wallet = vtorrent_wallet::wallet::Wallet::create("test-pass").unwrap();
    let default = wallet.default_address().unwrap().to_string();
    wallet.save(&wallet_path).unwrap();
    *state.wallet.lock().unwrap() = Some(wallet);
    *state.wallet_path.lock().unwrap() = Some(wallet_path.clone());

    let rpc = vtorrent_rpc::state::AppState::new();
    {
        let mut chain = rpc.chain.lock().await;
        *chain = vtorrent_node::chain::Chain::new_regtest().unwrap();
        chain.mint_to_address(&default, 60_000_000).unwrap();
        chain.mint_to_address(&default, 60_000_000).unwrap();
    }
    let (stop, _stop_rx) = tokio::sync::watch::channel(false);
    *state.node.lock().await = Some(NodeHandle {
        rpc_state: rpc,
        network: "vtorrent-regtest".into(),
        start_time: std::time::Instant::now(),
        mempool_path: None,
        stop,
        tasks: NodeTasks::default(),
    });

    let quote = crate::commands::wallet::quote_consolidation(state.clone(), Some(true))
        .await
        .unwrap();
    assert_ne!(quote.destination, default);
    assert!(quote.meets_minimum);
    {
        let guard = state.wallet.lock().unwrap();
        let wallet = guard.as_ref().unwrap();
        assert!(wallet.wif_for_address(&quote.destination).is_some());
        assert!(wallet.addresses().contains(&quote.destination.as_str()));
    }
    let result = crate::commands::wallet::consolidate_dust(
        state.clone(),
        quote.quote_id,
        "test-pass".into(),
        None,
        true,
    )
    .await
    .unwrap();
    assert_eq!(result.destination, quote.destination);
    let reloaded = vtorrent_wallet::wallet::Wallet::load(&wallet_path, "test-pass", None).unwrap();
    assert!(reloaded.wif_for_address(&quote.destination).is_some());

    let policy = vtorrent_rpc::consolidation::ConsolidationPolicy {
        enabled: true,
        min_dust_utxos: 4,
        max_fee_rate: 3,
        fresh_address: true,
    };
    let saved =
        crate::commands::wallet::set_consolidation_policy(state.clone(), policy.clone()).unwrap();
    assert_eq!(saved, policy);
    assert_eq!(
        crate::commands::wallet::get_consolidation_policy(state.clone()).unwrap(),
        policy
    );
    assert_eq!(
        vtorrent_rpc::consolidation::load_consolidation_policy(Some(&wallet_path)),
        policy
    );
}

#[tokio::test]
async fn consolidation_command_rejects_below_minimum_quote() {
    use crate::state::{NodeHandle, NodeTasks};
    use tauri::Manager;

    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let wallet = vtorrent_wallet::wallet::Wallet::create("test-pass").unwrap();
    let address = wallet.default_address().unwrap().to_string();
    *state.wallet.lock().unwrap() = Some(wallet);

    let rpc = vtorrent_rpc::state::AppState::new();
    {
        let mut chain = rpc.chain.lock().await;
        *chain = vtorrent_node::chain::Chain::new_regtest().unwrap();
        chain.mint_to_address(&address, 60_000_000).unwrap();
    }
    let (stop, _stop_rx) = tokio::sync::watch::channel(false);
    *state.node.lock().await = Some(NodeHandle {
        rpc_state: rpc,
        network: "vtorrent-regtest".into(),
        start_time: std::time::Instant::now(),
        mempool_path: None,
        stop,
        tasks: NodeTasks::default(),
    });
    let quote = crate::commands::wallet::quote_consolidation(state.clone(), None)
        .await
        .unwrap();
    assert!(!quote.meets_minimum);
    let error = crate::commands::wallet::consolidate_dust(
        state,
        quote.quote_id,
        "test-pass".into(),
        None,
        true,
    )
    .await
    .unwrap_err();
    assert!(matches!(error, TauriError::InvalidInput(_)));
    assert!(error.to_string().contains("minimum stake amount"));
}

#[tokio::test]
async fn consolidation_fresh_quote_does_not_persist_when_node_stopped() {
    use tauri::Manager;

    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let dir = tempfile::TempDir::new().unwrap();
    let wallet_path = dir.path().join("wallet.vtr");
    let wallet = vtorrent_wallet::wallet::Wallet::create("test-pass").unwrap();
    let original_count = wallet.addresses().len();
    wallet.save(&wallet_path).unwrap();
    *state.wallet.lock().unwrap() = Some(wallet);
    *state.wallet_path.lock().unwrap() = Some(wallet_path.clone());

    let error = crate::commands::wallet::quote_consolidation(state.clone(), Some(true))
        .await
        .unwrap_err();
    assert!(matches!(error, TauriError::NodeError(_)), "got: {error}");
    {
        let guard = state.wallet.lock().unwrap();
        let wallet = guard.as_ref().unwrap();
        assert_eq!(wallet.addresses().len(), original_count);
    }
    let reloaded = vtorrent_wallet::wallet::Wallet::load(&wallet_path, "test-pass", None).unwrap();
    assert_eq!(reloaded.addresses().len(), original_count);
}

#[tokio::test]
async fn consolidation_fresh_quote_does_not_persist_without_dust() {
    use crate::state::{NodeHandle, NodeTasks};
    use tauri::Manager;

    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let dir = tempfile::TempDir::new().unwrap();
    let wallet_path = dir.path().join("wallet.vtr");
    let wallet = vtorrent_wallet::wallet::Wallet::create("test-pass").unwrap();
    let original_count = wallet.addresses().len();
    wallet.save(&wallet_path).unwrap();
    *state.wallet.lock().unwrap() = Some(wallet);
    *state.wallet_path.lock().unwrap() = Some(wallet_path.clone());

    let rpc = vtorrent_rpc::state::AppState::new();
    *rpc.chain.lock().await = vtorrent_node::chain::Chain::new_regtest().unwrap();
    let (stop, _stop_rx) = tokio::sync::watch::channel(false);
    *state.node.lock().await = Some(NodeHandle {
        rpc_state: rpc,
        network: "vtorrent-regtest".into(),
        start_time: std::time::Instant::now(),
        mempool_path: None,
        stop,
        tasks: NodeTasks::default(),
    });

    let error = crate::commands::wallet::quote_consolidation(state.clone(), Some(true))
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("no spendable dust UTXOs"),
        "got: {error}"
    );
    {
        let guard = state.wallet.lock().unwrap();
        let wallet = guard.as_ref().unwrap();
        assert_eq!(wallet.addresses().len(), original_count);
    }
    let reloaded = vtorrent_wallet::wallet::Wallet::load(&wallet_path, "test-pass", None).unwrap();
    assert_eq!(reloaded.addresses().len(), original_count);
}

#[tokio::test]
async fn consolidation_fresh_quote_does_not_advance_hd_index_without_dust() {
    use crate::state::{NodeHandle, NodeTasks};
    use tauri::Manager;

    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let dir = tempfile::TempDir::new().unwrap();
    let wallet_path = dir.path().join("wallet.vtr");
    let mut wallet = vtorrent_wallet::wallet::Wallet::create("test-pass").unwrap();
    wallet
        .restore_hd_mnemonic(
            "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about",
        )
        .unwrap();
    let original_count = wallet.addresses().len();
    assert_eq!(wallet.hd_status().receive_next, 0);
    wallet.save(&wallet_path).unwrap();
    *state.wallet.lock().unwrap() = Some(wallet);
    *state.wallet_path.lock().unwrap() = Some(wallet_path.clone());

    let rpc = vtorrent_rpc::state::AppState::new();
    *rpc.chain.lock().await = vtorrent_node::chain::Chain::new_regtest().unwrap();
    let (stop, _stop_rx) = tokio::sync::watch::channel(false);
    *state.node.lock().await = Some(NodeHandle {
        rpc_state: rpc,
        network: "vtorrent-regtest".into(),
        start_time: std::time::Instant::now(),
        mempool_path: None,
        stop,
        tasks: NodeTasks::default(),
    });

    let error = crate::commands::wallet::quote_consolidation(state.clone(), Some(true))
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("no spendable dust UTXOs"),
        "got: {error}"
    );
    {
        let guard = state.wallet.lock().unwrap();
        let wallet = guard.as_ref().unwrap();
        assert_eq!(wallet.addresses().len(), original_count);
        assert_eq!(wallet.hd_status().receive_next, 0);
    }
    let reloaded = vtorrent_wallet::wallet::Wallet::load(&wallet_path, "test-pass", None).unwrap();
    assert_eq!(reloaded.addresses().len(), original_count);
    assert_eq!(reloaded.hd_status().receive_next, 0);
}

#[tokio::test]
async fn consolidation_command_requires_and_accepts_2fa() {
    use crate::state::{NodeHandle, NodeTasks};
    use tauri::Manager;

    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let dir = tempfile::TempDir::new().unwrap();
    let wallet_path = dir.path().join("wallet.vtr");
    let mut wallet = vtorrent_wallet::wallet::Wallet::create("test-pass").unwrap();
    let address = wallet.default_address().unwrap().to_string();
    let config = wallet.enable_2fa().unwrap();
    let secret = vtorrent_wallet::otp::TotpSecret::from_base32(&config.secret_base32()).unwrap();
    let code = secret.current_code().unwrap();
    assert!(wallet.confirm_pending_2fa(&code).unwrap());
    let totp = totp_rs::TOTP::new(
        totp_rs::Algorithm::SHA1,
        6,
        1,
        30,
        secret.as_bytes().to_vec(),
        Some("vTorrent".into()),
        "test".into(),
    )
    .unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let next_code = totp.generate(now + 30);
    wallet.save(&wallet_path).unwrap();
    *state.wallet.lock().unwrap() = Some(wallet);
    *state.wallet_path.lock().unwrap() = Some(wallet_path);

    let rpc = vtorrent_rpc::state::AppState::new();
    {
        let mut chain = rpc.chain.lock().await;
        *chain = vtorrent_node::chain::Chain::new_regtest().unwrap();
        chain.mint_to_address(&address, 60_000_000).unwrap();
        chain.mint_to_address(&address, 60_000_000).unwrap();
    }
    let (stop, _stop_rx) = tokio::sync::watch::channel(false);
    *state.node.lock().await = Some(NodeHandle {
        rpc_state: rpc,
        network: "vtorrent-regtest".into(),
        start_time: std::time::Instant::now(),
        mempool_path: None,
        stop,
        tasks: NodeTasks::default(),
    });
    let quote = crate::commands::wallet::quote_consolidation(state.clone(), None)
        .await
        .unwrap();
    let missing = crate::commands::wallet::consolidate_dust(
        state.clone(),
        quote.quote_id.clone(),
        "test-pass".into(),
        None,
        true,
    )
    .await
    .unwrap_err();
    assert!(matches!(missing, TauriError::TwoFAFailed));
    let result = crate::commands::wallet::consolidate_dust(
        state,
        quote.quote_id,
        "test-pass".into(),
        Some(next_code),
        true,
    )
    .await
    .unwrap();
    assert_eq!(result.input_count, 2);
}

#[test]
fn hd_wallet_enable_refuses_existing_btc_history() {
    use tauri::Manager;

    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let dir = tempfile::TempDir::new().unwrap();
    let wallet_path = dir.path().join("wallet.vtr");
    let wallet = vtorrent_wallet::wallet::Wallet::create("test-pass").unwrap();
    let old_seed = wallet_btc_seed(&wallet).unwrap();
    wallet.save(&wallet_path).unwrap();
    create_initial_btc_states(&wallet_path, &old_seed).unwrap();
    let state_path = btc_utxo_path(Some(&wallet_path), bitcoin::Network::Bitcoin, &old_seed);
    let mut utxos = vtorrent_btc::utxo::UtxoSet::load(&state_path).unwrap();
    utxos.set_last_scanned_height(42);
    utxos.save(&state_path).unwrap();
    *state.wallet.lock().unwrap() = Some(wallet);
    *state.wallet_path.lock().unwrap() = Some(wallet_path);

    let error = crate::commands::wallet::enable_hd_wallet(state.clone()).unwrap_err();
    assert!(matches!(error, TauriError::InvalidInput(_)), "{error:?}");
    let guard = state.wallet.lock().unwrap();
    assert!(!guard.as_ref().unwrap().has_hd());
}

#[test]
fn hd_wallet_enable_refuses_unverifiable_btc_state() {
    use tauri::Manager;

    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let dir = tempfile::TempDir::new().unwrap();
    let wallet_path = dir.path().join("wallet.vtr");
    let wallet = vtorrent_wallet::wallet::Wallet::create("test-pass").unwrap();
    let old_seed = wallet_btc_seed(&wallet).unwrap();
    wallet.save(&wallet_path).unwrap();
    *state.wallet.lock().unwrap() = Some(wallet);
    *state.wallet_path.lock().unwrap() = Some(wallet_path.clone());

    let missing = crate::commands::wallet::enable_hd_wallet(state.clone()).unwrap_err();
    assert!(
        matches!(missing, TauriError::InvalidInput(_)),
        "{missing:?}"
    );

    create_initial_btc_states(&wallet_path, &old_seed).unwrap();
    let legacy = dir.path().join("btc_utxos.json");
    std::fs::write(&legacy, b"legacy").unwrap();
    let legacy_error = crate::commands::wallet::enable_hd_wallet(state.clone()).unwrap_err();
    assert!(
        matches!(legacy_error, TauriError::BtcAssistedRecovery(_)),
        "{legacy_error:?}"
    );
    std::fs::remove_file(&legacy).unwrap();

    let mainnet = btc_utxo_path(Some(&wallet_path), bitcoin::Network::Bitcoin, &old_seed);
    let mut value: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&mainnet).unwrap()).unwrap();
    value["rescan_required"] = serde_json::json!(true);
    std::fs::write(&mainnet, serde_json::to_vec(&value).unwrap()).unwrap();
    let rescan = crate::commands::wallet::enable_hd_wallet(state.clone()).unwrap_err();
    assert!(matches!(rescan, TauriError::InvalidInput(_)), "{rescan:?}");
    assert!(!state.wallet.lock().unwrap().as_ref().unwrap().has_hd());
}

#[tokio::test]
async fn hd_wallet_enable_and_restore_require_the_node_stopped() {
    use crate::state::{NodeHandle, NodeTasks};
    use tauri::Manager;

    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let dir = tempfile::TempDir::new().unwrap();
    let wallet_path = dir.path().join("wallet.vtr");
    let wallet = vtorrent_wallet::wallet::Wallet::create("test-pass").unwrap();
    wallet.save(&wallet_path).unwrap();
    *state.wallet.lock().unwrap() = Some(wallet);
    *state.wallet_path.lock().unwrap() = Some(wallet_path);
    let (stop, _stop_rx) = tokio::sync::watch::channel(false);
    *state.node.lock().await = Some(NodeHandle {
        rpc_state: vtorrent_rpc::state::AppState::new(),
        network: "vtorrent-regtest".into(),
        start_time: std::time::Instant::now(),
        mempool_path: None,
        stop,
        tasks: NodeTasks::default(),
    });

    let enable_error = crate::commands::wallet::enable_hd_wallet(state.clone()).unwrap_err();
    assert!(
        matches!(enable_error, TauriError::NodeError(_)),
        "{enable_error:?}"
    );
    let phrase = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
    let restore_error =
        crate::commands::wallet::restore_hd_wallet(state.clone(), phrase.into()).unwrap_err();
    assert!(
        matches!(restore_error, TauriError::NodeError(_)),
        "{restore_error:?}"
    );
    assert!(!state.wallet.lock().unwrap().as_ref().unwrap().has_hd());
}

#[test]
fn hd_wallet_enable_creates_receive_address_and_status() {
    use tauri::Manager;

    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let dir = tempfile::TempDir::new().unwrap();
    let wallet_path = dir.path().join("wallet.vtr");
    let wallet = vtorrent_wallet::wallet::Wallet::create("test-pass").unwrap();
    let old_seed = wallet_btc_seed(&wallet).unwrap();
    wallet.save(&wallet_path).unwrap();
    create_initial_btc_states(&wallet_path, &old_seed).unwrap();
    *state.wallet.lock().unwrap() = Some(wallet);
    *state.wallet_path.lock().unwrap() = Some(wallet_path.clone());

    let before = crate::commands::wallet::get_hd_status(state.clone()).unwrap();
    assert!(!before.enabled);
    let result = crate::commands::wallet::enable_hd_wallet(state.clone()).unwrap();
    assert_eq!(result.mnemonic.split_whitespace().count(), 24);
    assert!(result.address.address.starts_with('V'));
    assert_eq!(result.address.label, "HD Receive #0");
    assert!(!result.address.watch_only);
    let debug = format!("{result:?}");
    assert!(!debug.contains(&result.mnemonic));
    assert!(debug.contains("REDACTED"));
    let status = crate::commands::wallet::get_hd_status(state.clone()).unwrap();
    assert!(status.enabled);
    assert_eq!(status.receive_next, 1);
    assert_eq!(status.change_next, 0);
    assert!(crate::commands::wallet::enable_hd_wallet(state.clone()).is_err());

    let next_receive =
        crate::commands::wallet::generate_hd_address(state.clone(), Some(false)).unwrap();
    assert_eq!(next_receive.label, "HD Receive #1");
    let next_change =
        crate::commands::wallet::generate_hd_address(state.clone(), Some(true)).unwrap();
    assert_eq!(next_change.label, "HD Change #0");
    let status = crate::commands::wallet::get_hd_status(state.clone()).unwrap();
    assert_eq!(status.receive_next, 2);
    assert_eq!(status.change_next, 1);

    let reloaded = vtorrent_wallet::wallet::Wallet::load(&wallet_path, "test-pass", None).unwrap();
    assert_eq!(reloaded.mnemonic(), Some(result.mnemonic.as_str()));
    assert!(reloaded
        .addresses()
        .contains(&result.address.address.as_str()));
    assert!(reloaded
        .addresses()
        .contains(&next_receive.address.as_str()));
    assert!(reloaded.addresses().contains(&next_change.address.as_str()));
    let new_seed = wallet_btc_seed(&reloaded).unwrap();
    assert_ne!(new_seed, old_seed);
    for network in [bitcoin::Network::Bitcoin, bitcoin::Network::Regtest] {
        assert!(
            btc_utxo_path(Some(&wallet_path), network, &new_seed).exists(),
            "new HD seed must have its own BTC state file"
        );
    }
}

#[tokio::test]
async fn hd_export_and_watch_only_xpub_commands_stay_public_and_persist() {
    use crate::state::{NodeHandle, NodeTasks};
    use tauri::Manager;

    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let dir = tempfile::TempDir::new().unwrap();
    let phrase = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
    let mnemonic = vtorrent_wallet::hd::Mnemonic::from_phrase(phrase).unwrap();
    let xpub = "xpub6CtjAbob73tijYg9GjXukXKoUeF4ciuS1Adr7YucbJGKJUrGr3EjaZTrMfnRRBjGQ2DzaLpURxWuSf3YWhNoWPEHvwtewFfDdYDvazkSBpf";

    let hd_path = dir.path().join("hd.vtr");
    let mut hd_wallet = vtorrent_wallet::wallet::Wallet::create("test-pass").unwrap();
    hd_wallet.restore_hd_mnemonic(phrase).unwrap();
    hd_wallet.save(&hd_path).unwrap();
    *state.wallet.lock().unwrap() = Some(hd_wallet);
    *state.wallet_path.lock().unwrap() = Some(hd_path);
    assert_eq!(
        crate::commands::wallet::export_hd_xpub(state.clone()).unwrap(),
        xpub
    );

    let watch_path = dir.path().join("watch.vtr");
    let watch_wallet = vtorrent_wallet::wallet::Wallet::create("test-pass").unwrap();
    watch_wallet.save(&watch_path).unwrap();
    *state.wallet.lock().unwrap() = Some(watch_wallet);
    *state.wallet_path.lock().unwrap() = Some(watch_path.clone());
    assert!(crate::commands::wallet::get_watch_only_xpubs(state.clone())
        .unwrap()
        .is_empty());
    assert!(crate::commands::wallet::add_watch_only_xpub(
        state.clone(),
        "not-an-xpub".into(),
        None
    )
    .is_err());
    let account = crate::commands::wallet::add_watch_only_xpub(
        state.clone(),
        xpub.into(),
        Some("Treasury".into()),
    )
    .unwrap();
    assert_eq!(account.xpub, xpub);
    assert_eq!(account.label.as_deref(), Some("Treasury"));
    assert_eq!(account.receive_next, 0);

    let rpc = vtorrent_rpc::state::AppState::new();
    {
        let mut chain = rpc.chain.lock().await;
        *chain = vtorrent_node::chain::Chain::new_regtest().unwrap();
        for (hd_chain, index) in [
            (vtorrent_wallet::hd::HdChain::Receive, 0),
            (vtorrent_wallet::hd::HdChain::Receive, 5),
            (vtorrent_wallet::hd::HdChain::Change, 1),
        ] {
            let address = mnemonic.derive_vtr_key(hd_chain, index).unwrap().address;
            chain.mint_to_address(&address, 10_000_000).unwrap();
        }
    }
    let (stop, _stop_rx) = tokio::sync::watch::channel(false);
    *state.node.lock().await = Some(NodeHandle {
        rpc_state: rpc,
        network: "vtorrent-regtest".into(),
        start_time: std::time::Instant::now(),
        mempool_path: None,
        stop,
        tasks: NodeTasks::default(),
    });

    let scanned = crate::commands::wallet::scan_watch_only_xpub(state.clone(), xpub.into(), None)
        .await
        .unwrap();
    assert_eq!(scanned.receive_used, vec![0, 5]);
    assert_eq!(scanned.change_used, vec![1]);
    assert_eq!(scanned.receive_next, 6);
    assert_eq!(scanned.change_next, 2);
    let addresses = crate::commands::wallet::get_addresses(state.clone())
        .await
        .unwrap();
    let watched: Vec<_> = addresses.iter().filter(|entry| entry.watch_only).collect();
    assert_eq!(watched.len(), 3);
    assert!(watched.iter().all(|entry| entry.balance == 10_000_000));
    assert!(watched.iter().all(|entry| entry.kind == "watch-only"));
    assert!(watched
        .iter()
        .any(|entry| entry.label == "Treasury Receive #5"));

    let next_receive = crate::commands::wallet::generate_watch_only_xpub_address(
        state.clone(),
        xpub.into(),
        Some(false),
    )
    .unwrap();
    assert_eq!(next_receive.label, "Treasury Receive #6");
    assert!(next_receive.watch_only);
    assert_eq!(next_receive.kind, "watch-only");
    assert_eq!(
        next_receive.address,
        mnemonic
            .derive_vtr_key(vtorrent_wallet::hd::HdChain::Receive, 6)
            .unwrap()
            .address
    );
    let next_change = crate::commands::wallet::generate_watch_only_xpub_address(
        state.clone(),
        xpub.into(),
        Some(true),
    )
    .unwrap();
    assert_eq!(next_change.label, "Treasury Change #2");
    let xpubs = crate::commands::wallet::get_watch_only_xpubs(state.clone()).unwrap();
    assert_eq!(xpubs.len(), 1);
    assert_eq!(xpubs[0].receive_next, 7);
    assert_eq!(xpubs[0].change_next, 3);

    let reloaded = vtorrent_wallet::wallet::Wallet::load(&watch_path, "test-pass", None).unwrap();
    assert_eq!(reloaded.watch_only_xpubs().len(), 1);
    assert_eq!(reloaded.watch_only_xpubs()[0].receive_next, 7);
    assert_eq!(reloaded.watch_only_xpubs()[0].change_next, 3);
    assert_eq!(reloaded.watch_only_entries().len(), 5);
    assert_eq!(reloaded.all_wifs().len(), reloaded.key_count());

    assert!(crate::commands::wallet::remove_watch_only_xpub(state.clone(), xpub.into()).unwrap());
    assert!(crate::commands::wallet::get_watch_only_xpubs(state.clone())
        .unwrap()
        .is_empty());
    let addresses = crate::commands::wallet::get_addresses(state).await.unwrap();
    assert!(addresses.iter().all(|entry| !entry.watch_only));
    let reloaded = vtorrent_wallet::wallet::Wallet::load(&watch_path, "test-pass", None).unwrap();
    assert!(reloaded.watch_only_xpubs().is_empty());
    assert!(reloaded.watch_only_entries().is_empty());
}

#[tokio::test]
async fn hd_wallet_restore_persists_and_scan_discovers_addresses() {
    use crate::state::{NodeHandle, NodeTasks};
    use tauri::Manager;

    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let dir = tempfile::TempDir::new().unwrap();
    let wallet_path = dir.path().join("wallet.vtr");
    let wallet = vtorrent_wallet::wallet::Wallet::create("test-pass").unwrap();
    let old_seed = wallet_btc_seed(&wallet).unwrap();
    wallet.save(&wallet_path).unwrap();
    create_initial_btc_states(&wallet_path, &old_seed).unwrap();
    *state.wallet.lock().unwrap() = Some(wallet);
    *state.wallet_path.lock().unwrap() = Some(wallet_path.clone());
    let phrase = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";

    let status = crate::commands::wallet::restore_hd_wallet(state.clone(), phrase.into()).unwrap();
    assert!(status.enabled);
    assert_eq!(status.receive_next, 0);
    assert_eq!(status.change_next, 0);
    let reloaded = vtorrent_wallet::wallet::Wallet::load(&wallet_path, "test-pass", None).unwrap();
    assert_eq!(reloaded.mnemonic(), Some(phrase));
    assert!(crate::commands::wallet::restore_hd_wallet(state.clone(), phrase.into()).is_err());

    let mnemonic = vtorrent_wallet::hd::Mnemonic::from_phrase(phrase).unwrap();
    let rpc = vtorrent_rpc::state::AppState::new();
    {
        let mut chain = rpc.chain.lock().await;
        *chain = vtorrent_node::chain::Chain::new_regtest().unwrap();
        for (hd_chain, index) in [
            (vtorrent_wallet::hd::HdChain::Receive, 0),
            (vtorrent_wallet::hd::HdChain::Receive, 2),
            (vtorrent_wallet::hd::HdChain::Change, 1),
        ] {
            let address = mnemonic.derive_vtr_key(hd_chain, index).unwrap().address;
            chain.mint_to_address(&address, 10_000_000).unwrap();
        }
    }
    let (stop, _stop_rx) = tokio::sync::watch::channel(false);
    *state.node.lock().await = Some(NodeHandle {
        rpc_state: rpc,
        network: "vtorrent-regtest".into(),
        start_time: std::time::Instant::now(),
        mempool_path: None,
        stop,
        tasks: NodeTasks::default(),
    });
    let scanned = crate::commands::wallet::scan_hd_wallet(state.clone(), None)
        .await
        .unwrap();
    assert_eq!(scanned.receive_used, vec![0, 2]);
    assert_eq!(scanned.change_used, vec![1]);
    assert_eq!(scanned.receive_next, 3);
    assert_eq!(scanned.change_next, 2);
    let reloaded = vtorrent_wallet::wallet::Wallet::load(&wallet_path, "test-pass", None).unwrap();
    let status = reloaded.hd_status();
    assert!(status.enabled);
    assert_eq!(status.receive_next, 3);
    assert_eq!(status.change_next, 2);
}

#[tokio::test]
async fn hd_scan_and_watch_only_commands_keep_watch_entries_public() {
    use crate::state::{NodeHandle, NodeTasks};
    use tauri::Manager;

    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let dir = tempfile::TempDir::new().unwrap();
    let wallet_path = dir.path().join("wallet.vtr");
    let phrase = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
    let mnemonic = vtorrent_wallet::hd::Mnemonic::from_phrase(phrase).unwrap();
    let mut wallet = vtorrent_wallet::wallet::Wallet::create("test-pass").unwrap();
    wallet.restore_hd_mnemonic(phrase).unwrap();
    wallet.save(&wallet_path).unwrap();
    *state.wallet.lock().unwrap() = Some(wallet);
    *state.wallet_path.lock().unwrap() = Some(wallet_path);

    let rpc = vtorrent_rpc::state::AppState::new();
    {
        let mut chain = rpc.chain.lock().await;
        *chain = vtorrent_node::chain::Chain::new_regtest().unwrap();
        for (hd_chain, index) in [
            (vtorrent_wallet::hd::HdChain::Receive, 0),
            (vtorrent_wallet::hd::HdChain::Receive, 3),
            (vtorrent_wallet::hd::HdChain::Change, 1),
            (vtorrent_wallet::hd::HdChain::Receive, 50),
        ] {
            let address = mnemonic.derive_vtr_key(hd_chain, index).unwrap().address;
            chain.mint_to_address(&address, 10_000_000).unwrap();
        }
    }
    let (stop, _stop_rx) = tokio::sync::watch::channel(false);
    *state.node.lock().await = Some(NodeHandle {
        rpc_state: rpc,
        network: "vtorrent-regtest".into(),
        start_time: std::time::Instant::now(),
        mempool_path: None,
        stop,
        tasks: NodeTasks::default(),
    });

    let scanned = crate::commands::wallet::scan_hd_wallet(state.clone(), None)
        .await
        .unwrap();
    assert_eq!(scanned.receive_used, vec![0, 3]);
    assert_eq!(scanned.change_used, vec![1]);
    assert_eq!(scanned.receive_next, 4);
    assert_eq!(scanned.change_next, 2);

    let watch_address = mnemonic
        .derive_vtr_key(vtorrent_wallet::hd::HdChain::Receive, 50)
        .unwrap()
        .address;
    let added = crate::commands::wallet::add_watch_only_address(
        state.clone(),
        watch_address.clone(),
        Some("Treasury".into()),
        None,
    )
    .unwrap();
    assert!(added.watch_only);
    let addresses = crate::commands::wallet::get_addresses(state.clone())
        .await
        .unwrap();
    let watched = addresses
        .iter()
        .find(|entry| entry.address == watch_address)
        .unwrap();
    assert!(watched.watch_only);
    assert_eq!(watched.balance, 10_000_000);
    assert_eq!(watched.label, "Treasury");
    assert!(addresses
        .iter()
        .filter(|entry| entry.address != watch_address)
        .all(|entry| !entry.watch_only));
    assert!(crate::commands::wallet::remove_watch_only_address(
        state.clone(),
        watch_address.clone()
    )
    .unwrap());
    let addresses = crate::commands::wallet::get_addresses(state).await.unwrap();
    assert!(addresses.iter().all(|entry| entry.address != watch_address));
}

#[tokio::test]
async fn start_node_refuses_pending_repair_through_the_guarded_loader() {
    use std::sync::atomic::Ordering;
    use tauri::Manager;

    let _guard = START_NODE_TEST_LOCK.lock().await;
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
    let error = start_node_with_app(
        app.handle().clone(),
        state.clone(),
        Some("testnet".into()),
        None,
        None,
        None,
    )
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
    let info = start_node_with_app(
        app.handle().clone(),
        state.clone(),
        Some("testnet".into()),
        None,
        None,
        None,
    )
    .await
    .unwrap();
    assert!(!info.running);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn start_node_rejects_invalid_btc_peer_before_starting() {
    use tauri::Manager;

    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();

    let error = start_node_with_app(
        app.handle().clone(),
        state.clone(),
        Some("testnet".into()),
        None,
        None,
        Some("bad-peer".into()),
    )
    .await
    .expect_err("an invalid BTC peer must be rejected");
    assert!(matches!(error, TauriError::InvalidInput(_)), "{error:?}");
    assert!(
        state.node.try_lock().unwrap().is_none(),
        "a rejected start must not publish a node handle"
    );
}

/// Open a BTC wallet state, retrying only writer contention. Concurrent tests
/// can fork a child while another thread holds the state lock; the child keeps
/// the inherited descriptor until it execs. The retry is bounded so a real
/// second writer still fails the test.
fn open_btc_state(
    seed: [u8; 64],
    network: bitcoin::Network,
    path: std::path::PathBuf,
) -> vtorrent_btc::wallet::BtcWallet {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        match vtorrent_btc::wallet::BtcWallet::with_persistence(seed, network, path.clone()) {
            Ok(wallet) => return wallet,
            Err(error)
                if vtorrent_btc::utxo::is_writer_contention(&error)
                    && std::time::Instant::now() < deadline =>
            {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(error) => panic!("opening the BTC wallet state failed: {error}"),
        }
    }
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
        let opened = open_btc_state(seed, network, path);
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
        // Drop the wallet before the next network opens its own state file.
        let opened = open_btc_state(seed_after, network, path);
        drop(opened);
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

#[test]
fn select_start_btc_peer_prefers_env_validates_configured_and_ignores_blank() {
    assert_eq!(
        select_start_btc_peer(None, Some("cfg.example:18448".into())).unwrap(),
        Some("cfg.example:18448".into())
    );
    assert_eq!(
        select_start_btc_peer(None, Some("   ".into())).unwrap(),
        None
    );
    assert_eq!(select_start_btc_peer(None, None).unwrap(), None);
    assert_eq!(
        select_start_btc_peer(Some("  ".into()), Some(String::new())).unwrap(),
        None
    );
    assert_eq!(
        select_start_btc_peer(
            Some("env.example:18448".into()),
            Some("cfg.example:18448".into())
        )
        .unwrap(),
        Some("env.example:18448".into())
    );
    let error = select_start_btc_peer(None, Some("bad-peer".into()))
        .expect_err("an invalid configured peer must be rejected");
    assert!(matches!(error, TauriError::InvalidInput(_)), "{error:?}");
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
    assert!(config.use_overlay);
    assert_eq!(config.data_dir, base.join("testnet"));
    assert_eq!(config.extra_seeds, vec!["seed.example:22526"]);
}

#[test]
fn public_testnet_profile_enables_overlay() {
    let mut config = vtorrent_node::node::NodeConfig::default();
    apply_testnet_profile(&mut config, Vec::new());
    assert!(config.public_testnet);
    assert!(!config.isolated);
    assert!(config.use_overlay);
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

async fn start_testnet_node<R: tauri::Runtime + 'static>(
    app: &tauri::AppHandle<R>,
    dir: &std::path::Path,
) -> Result<NodeInfoResult> {
    start_testnet_node_at(app, dir, "127.0.0.1:0").await
}

async fn start_testnet_node_at<R: tauri::Runtime + 'static>(
    app: &tauri::AppHandle<R>,
    dir: &std::path::Path,
    listen: &str,
) -> Result<NodeInfoResult> {
    use tauri::Manager;

    let _guard = START_NODE_TEST_LOCK.lock().await;
    std::env::set_var("VTORRENT_TEST_NODE_DATA_DIR", dir.join("node"));
    std::env::set_var("VTORRENT_TEST_NODE_LISTEN", listen);
    let result = start_node_with_app(
        app.clone(),
        app.state::<AppState>(),
        Some("testnet".into()),
        Some(vec!["127.0.0.1:9".into()]),
        Some("journey-epoch".into()),
        Some("127.0.0.1:9".into()),
    )
    .await;
    std::env::remove_var("VTORRENT_TEST_NODE_DATA_DIR");
    std::env::remove_var("VTORRENT_TEST_NODE_LISTEN");
    result
}

#[tokio::test]
async fn occupied_listener_never_publishes_a_running_node() {
    use tauri::Manager;
    use tokio::net::TcpListener;
    use vtorrent_node::events::{channel, NodeEvent};
    use vtorrent_node::node::{Node, NodeConfig};

    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let dir = tempfile::tempdir().unwrap();
    state.set_app_data_dir(dir.path().to_owned());
    let held = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = held.local_addr().unwrap();
    let listen = addr.to_string();
    let start = || start_testnet_node_at(app.handle(), dir.path(), &listen);
    let first = start().await;
    let status = get_node_info(state.clone()).await.unwrap();
    assert!(first.is_err() && !status.running && state.node.lock().await.is_none());
    assert!(state.chat_worker.lock().await.is_none());
    drop(held);
    assert!(start().await.unwrap().running);
    let mut config = NodeConfig {
        listen_addr: "127.0.0.1:0".into(),
        data_dir: dir.path().join("peer"),
        ..NodeConfig::default()
    };
    apply_testnet_profile(&mut config, vec![listen]);
    config.use_overlay = false;
    let mut peer = Node::new(config).unwrap();
    let (tx, mut rx) = channel(32);
    peer.set_event_sender(tx);
    let stop = peer.stop_handle();
    let other = tokio::spawn(async move { peer.start().await });
    tokio::time::timeout(std::time::Duration::from_secs(15), async {
        loop {
            if let NodeEvent::PeerConnected {
                addr: remote,
                version,
                ..
            } = &*rx.recv().await.unwrap()
            {
                assert_eq!((*remote, *version), (addr, 5));
                break;
            }
        }
        while get_node_info(state.clone()).await.unwrap().connections == 0 {
            tokio::task::yield_now().await;
        }
        assert_eq!(get_node_info(state.clone()).await.unwrap().connections, 1);
        crate::commands::wallet::lock_wallet(state.clone())
            .await
            .unwrap();
        let _rebound = TcpListener::bind(addr).await.unwrap();
        stop.send(true).unwrap();
        other.await.unwrap().unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn desktop_reopens_wallet_and_chain_after_stop() {
    use crate::commands::wallet::{create_wallet, lock_wallet, open_wallet};
    use tauri::Manager;

    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let dir = tempfile::tempdir().unwrap();
    state.set_app_data_dir(dir.path().to_owned());
    let path = dir.path().join("wallet.vtr").to_string_lossy().into_owned();
    let pass = "restart-test-pass";
    let wallet = create_wallet(state.clone(), pass.into(), path.clone()).unwrap();
    let first = start_testnet_node(app.handle(), dir.path()).await.unwrap();
    assert!(first.running);
    assert!(matches!(
        load_btc_wallet_for_node(&state, bitcoin::Network::Regtest),
        Err(TauriError::Wallet(message)) if message.contains("in use")
    ));
    let mempool = {
        let node = state.node.lock().await;
        Arc::downgrade(&node.as_ref().unwrap().rpc_state.mempool)
    };
    let access = state
        .node
        .lock()
        .await
        .as_ref()
        .unwrap()
        .rpc_state
        .incentive_cancel
        .clone();
    lock_wallet(state.clone()).await.unwrap();
    assert!(access.is_cancelled());
    let reopened = open_wallet(state.clone(), path, pass.into(), None)
        .await
        .unwrap();
    assert_eq!(reopened.default_address, wallet.default_address);
    let second = start_testnet_node(app.handle(), dir.path()).await.unwrap();
    assert!(second.running);
    assert!(!state
        .node
        .lock()
        .await
        .as_ref()
        .unwrap()
        .rpc_state
        .incentive_cancel
        .is_cancelled());
    assert_eq!(second.best_block_hash, first.best_block_hash);
    assert!(
        mempool.upgrade().is_none(),
        "old mempool saver survived stop"
    );
    stop_node(state).await.unwrap();
}

#[tokio::test]
async fn failed_desktop_start_releases_chain_for_retry() {
    use tauri::Manager;

    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let dir = tempfile::tempdir().unwrap();
    app.state::<AppState>()
        .set_app_data_dir(dir.path().to_owned());
    let data = dir.path().join("node/testnet");
    prepare_testnet_data_dir(&data, Some("journey-epoch")).unwrap();
    let legacy = data.join("incentive-live.json");
    std::fs::write(&legacy, b"{}").unwrap();
    let error = start_testnet_node(app.handle(), dir.path())
        .await
        .unwrap_err();
    assert!(error.to_string().contains("legacy incentive-live.json"));
    std::fs::remove_file(legacy).unwrap();
    assert!(
        start_testnet_node(app.handle(), dir.path())
            .await
            .unwrap()
            .running
    );
    stop_node(app.state::<AppState>()).await.unwrap();
}

/// Backend journey for the testnet card: create the wallet, start the public
/// testnet node, claim the faucet over HTTP, quote/send, and confirm the send.
///
/// The faucet is a local HTTP endpoint that mints into the embedded node's
/// chain, mirroring the seed's behavior without a second daemon. The node
/// binds an ephemeral P2P port and a temporary data directory.
///
/// The journey stops at a confirmed send: staking needs the 60-second regtest
/// fast maturity, so staking and cold-stake keep their dedicated tests.
#[tokio::test]
async fn desktop_journey_create_join_faucet_send() {
    use crate::commands::wallet::{create_wallet, quote_vtr, send_vtr};
    use axum::{extract::State as AxumState, http::StatusCode, routing::get, Json, Router};
    use serde_json::json;
    use std::sync::Arc;
    use tauri::Manager;
    use tokio::sync::Mutex;
    use vtorrent_node::chain::Chain;
    use vtorrent_node::consensus::COIN;
    use vtorrent_node::mempool::Mempool;

    #[derive(Clone)]
    struct FaucetState {
        chain: Arc<Mutex<Chain>>,
        mempool: Arc<Mutex<Mempool>>,
    }

    async fn faucet_status() -> Json<serde_json::Value> {
        Json(json!({
            "enabled": true,
            "drip_satoshis": 100u64 * COIN,
            "address_cooldown_secs": 21_600,
            "ip_cooldown_secs": 86_400,
            "global_limit": 200,
            "global_remaining": 199,
        }))
    }

    async fn faucet_claim(
        AxumState(state): AxumState<FaucetState>,
        Json(request): Json<serde_json::Value>,
    ) -> (StatusCode, Json<serde_json::Value>) {
        let address = request["address"].as_str().unwrap_or_default().to_string();
        let script = match vtorrent_wallet::tx_builder::output_script_for_address(&address) {
            Ok(script) => script,
            Err(error) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "message": error.to_string() })),
                )
            }
        };
        let mut chain = state.chain.lock().await;
        let mut mempool = state.mempool.lock().await;
        match vtorrent_node::testnet::build_testnet_block(
            &mut chain,
            &mut mempool,
            &script,
            100 * COIN,
        ) {
            Ok((block, height)) => {
                let txid = hex::encode(block.transactions[0].txid());
                (
                    StatusCode::OK,
                    Json(json!({
                        "address": address,
                        "amount_satoshis": 100u64 * COIN,
                        "txid": txid,
                        "block_height": height,
                        "cooldown_secs": 21_600,
                    })),
                )
            }
            Err(error) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "message": error.to_string() })),
            ),
        }
    }

    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let dir = tempfile::TempDir::new().unwrap().keep();
    state.set_app_data_dir(dir.clone());
    let passphrase = "journey-passphrase";
    let info = create_wallet(
        state.clone(),
        passphrase.into(),
        dir.join("wallet.vtr").to_string_lossy().into_owned(),
    )
    .unwrap();
    let address = info.default_address.expect("wallet address");

    let node = start_testnet_node(app.handle(), &dir)
        .await
        .expect("testnet node starts");
    assert!(node.running);

    let (chain, mempool, rpc_state) = {
        let guard = state.node.lock().await;
        let handle = guard.as_ref().expect("node handle");
        assert_eq!(
            handle.rpc_state.chat_network,
            Some(vtorrent_chat::ChatNetwork::Testnet)
        );
        assert_eq!(
            handle.rpc_state.chat_data_dir.as_deref(),
            Some(dir.as_path())
        );
        assert!(
            handle.rpc_state.chat_runtime.read().await.is_some(),
            "chat runtime must be installed in the shared RPC state"
        );
        assert_eq!(
            handle.rpc_state.btc_peer.read().await.clone(),
            Some("127.0.0.1:9".into()),
            "the configured BTC peer must be applied before the sync loop"
        );
        assert_eq!(
            *handle.rpc_state.btc_network.read().await,
            bitcoin::Network::Regtest
        );
        (
            handle.rpc_state.chain.clone(),
            handle.rpc_state.mempool.clone(),
            handle.rpc_state.clone(),
        )
    };

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let faucet_addr = listener.local_addr().unwrap();
    let router = Router::new()
        .route(
            "/api/v1/testnet/faucet",
            get(faucet_status).post(faucet_claim),
        )
        .with_state(FaucetState {
            chain: chain.clone(),
            mempool: mempool.clone(),
        });
    let faucet = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    let faucet_url = format!("http://{faucet_addr}/api/v1/testnet/faucet");

    let status = testnet_faucet_status(faucet_url.clone()).await.unwrap();
    assert_eq!(status["enabled"].as_bool(), Some(true));
    let claim = request_testnet_faucet(faucet_url, address.clone())
        .await
        .unwrap();
    assert_eq!(claim["amount_satoshis"].as_u64().unwrap(), 100 * COIN);

    let recipient = vtorrent_wallet::wallet::Wallet::create("recipient-pass")
        .unwrap()
        .default_address()
        .unwrap()
        .to_string();
    let amount = 10 * COIN;
    let quote = quote_vtr(state.clone(), recipient.clone(), amount)
        .await
        .expect("quote builds against the faucet output");
    let txid = send_vtr(
        state.clone(),
        recipient,
        amount,
        Some(quote.quote_id),
        passphrase.into(),
        None,
    )
    .await
    .expect("reviewed send broadcasts");
    assert_eq!(txid.len(), 64);
    {
        let mempool = mempool.lock().await;
        assert!(
            mempool
                .get_transactions()
                .iter()
                .any(|tx| hex::encode(tx.txid()) == txid),
            "the send must enter the node mempool"
        );
    }

    let producer_script = vtorrent_wallet::tx_builder::output_script_for_address(&address).unwrap();
    let height = {
        let mut chain = chain.lock().await;
        let mut mempool = mempool.lock().await;
        vtorrent_node::testnet::build_testnet_block(
            &mut chain,
            &mut mempool,
            &producer_script,
            COIN,
        )
        .unwrap()
        .1
    };
    {
        let chain = chain.lock().await;
        let txid_bytes: [u8; 32] = hex::decode(&txid).unwrap().try_into().unwrap();
        assert!(
            chain.get_transaction_owned(&txid_bytes).is_some(),
            "the producer block must confirm the send at height {height}"
        );
    }

    stop_node(state.clone()).await.unwrap();
    assert!(
        rpc_state.chat_runtime.read().await.is_none(),
        "stopping the node must clear the chat runtime slot"
    );
    faucet.abort();
    let _ = std::fs::remove_dir_all(dir);
}
