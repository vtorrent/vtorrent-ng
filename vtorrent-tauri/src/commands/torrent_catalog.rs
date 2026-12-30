use crate::{
    error::{Result, TauriError},
    state::AppState,
};
use vtorrent_rpc::handlers::torrent_catalog::CatalogSelection;

#[tauri::command]
pub async fn validate_discover_tracker(tracker: String) -> bool {
    tracker.len() <= 512
        && matches!(
            tokio::time::timeout(
                std::time::Duration::from_secs(5),
                vtorrent_torrent::tracker::validate_public_http_tracker_url(&tracker),
            )
            .await,
            Ok(Ok(()))
        )
}

#[tauri::command]
pub async fn list_torrent_catalog(
    state: tauri::State<'_, AppState>,
) -> Result<Vec<vtorrent_rpc::state::CatalogEntry>> {
    let guard = state.node.lock().await;
    let handle = guard
        .as_ref()
        .ok_or_else(|| TauriError::NodeError("Node not running".into()))?;
    let entries = handle
        .rpc_state
        .torrent_catalog
        .read()
        .await
        .entries
        .clone();
    Ok(entries)
}

#[tauri::command]
pub async fn get_torrent_catalog_availability(
    state: tauri::State<'_, AppState>,
    info_hash: String,
    tracker: String,
) -> Result<vtorrent_rpc::state::CatalogAvailability> {
    let guard = state.node.lock().await;
    let handle = guard
        .as_ref()
        .ok_or_else(|| TauriError::NodeError("Node not running".into()))?;
    vtorrent_rpc::handlers::torrent_catalog::catalog_availability_inner(
        &handle.rpc_state,
        &info_hash,
        &tracker,
    )
    .await
    .map_err(|error| TauriError::Torrent(error.to_string()))
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn announce_torrent_catalog(
    state: tauri::State<'_, AppState>,
    selection: CatalogSelection,
    info_hash: String,
    name: String,
    total_size: u64,
    category: Option<String>,
    passphrase: String,
    otp_code: Option<String>,
) -> Result<vtorrent_rpc::handlers::torrent_catalog::AnnounceCatalogResponse> {
    let passphrase = zeroize::Zeroizing::new(passphrase);
    let otp_code = otp_code.map(zeroize::Zeroizing::new);
    let guard = state.node.lock().await;
    let Some(handle) = guard.as_ref() else {
        if state
            .wallet
            .lock()
            .map_err(|_| TauriError::WalletLocked)?
            .is_none()
        {
            return Err(TauriError::WalletLocked);
        }
        return Err(TauriError::NodeError("Node not running".into()));
    };
    let rpc = &handle.rpc_state;
    if !rpc.is_wallet_unlocked().await {
        return Err(TauriError::WalletLocked);
    }
    let wif = crate::commands::wallet::authorize_wallet(
        state.inner(),
        &passphrase,
        otp_code.as_deref().map(String::as_str),
    )?;
    if rpc.wallet_wif.read().await.as_ref() != Some(&wif) {
        return Err(TauriError::WalletLocked);
    }
    vtorrent_rpc::handlers::torrent_catalog::announce_catalog_with_wif(
        rpc,
        &info_hash,
        name,
        total_size,
        category.as_deref(),
        Some(&selection),
        &wif,
    )
    .await
    .map_err(|error| TauriError::Torrent(error.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use tauri::Manager;
    use tokio::sync::Mutex;
    use vtorrent_node::{chain::Chain, consensus::COIN, mempool::Mempool};
    use vtorrent_rpc::handlers::torrent_catalog::{
        decode_announcement, decode_tracker, op_return_payload,
    };
    use vtorrent_torrent::{
        metainfo::Metainfo,
        session::{SessionState, TorrentSession},
    };

    #[tokio::test]
    async fn discover_override_requires_a_plain_public_http_tracker() {
        for endpoint in ["http://9.9.9.9:8080/announce", "https://9.9.9.9/"] {
            assert!(validate_discover_tracker(endpoint.into()).await);
        }
        for endpoint in [
            "http://127.0.0.1/announce",
            "http://[::1]/announce",
            "http://192.168.0.1/announce",
            "http://localhost/announce",
            "udp://9.9.9.9:1337/announce",
            "https://user@9.9.9.9/announce",
            "https://9.9.9.9/announce?token=example",
            "https://9.9.9.9/passkey/../announce",
            "https://9.9.9.9/announce#fragment",
            "https://9.9.9.9:0/announce",
            "not a URL",
        ] {
            assert!(!validate_discover_tracker(endpoint.into()).await);
        }
    }

    #[tokio::test]
    async fn catalog_announcement_authenticates_the_desktop_wallet_before_signing() {
        let app = tauri::test::mock_builder()
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .unwrap();
        app.manage(AppState::new());
        let state = app.state::<AppState>();
        let dir = tempfile::tempdir().unwrap();
        state.set_app_data_dir(dir.path().to_owned());
        let path = dir.path().join("wallet.vtr");
        let pass = "catalog-test-pass";
        let wallet = crate::commands::wallet::create_wallet(
            state.clone(),
            pass.into(),
            path.to_string_lossy().into_owned(),
        )
        .unwrap();
        let address = wallet.default_address.unwrap();
        let script = vtorrent_wallet::tx_builder::output_script_for_address(&address).unwrap();
        let mut chain = Chain::new_regtest().unwrap();
        let mut pool = Mempool::new(100);
        vtorrent_node::testnet::build_testnet_block(&mut chain, &mut pool, &script, COIN).unwrap();
        let mempool = Arc::new(Mutex::new(pool));
        let mut rpc = vtorrent_rpc::state::AppState::new_with_shared(
            Arc::new(Mutex::new(chain)),
            mempool.clone(),
        );
        let (tx, mut submitted) = tokio::sync::mpsc::channel(2);
        rpc.tx_submit = Some(tx);
        state.sync_swap_wallet(&rpc).await.unwrap();
        let active_key = rpc.wallet_wif.clone();
        let sessions = rpc.torrent_sessions.clone();
        let cooldowns = rpc.catalog_announce_cooldowns.clone();
        let registry = Arc::new(vtorrent_torrent::seed::SeederRegistry::new());
        rpc.torrent_seeder = Arc::new(tokio::sync::RwLock::new(Some(registry.clone())));
        let mut meta = Metainfo::from_bytes(
            b"d4:infod6:lengthi4096e4:name6:sample12:piece lengthi4096e6:pieces20:12345678901234567890ee",
        ).unwrap();
        let hash = meta.info_hash;
        let tracker = "https://8.8.8.8/announce";
        meta.announce = Some("https://8.8.8.8/announce?token=synthetic".into());
        meta.announce_list = vec![vec![tracker.into()]];
        let mut seed = TorrentSession::new(meta, address.clone());
        seed.state = SessionState::Seeding;
        seed.bytes_downloaded = 4096;
        seed.selected_bytes_done = 4096;
        let id = seed.id.clone();
        *state.node.lock().await = Some(crate::state::NodeHandle {
            rpc_state: rpc,
            network: "vtorrent-testnet".into(),
            start_time: std::time::Instant::now(),
            mempool_path: None,
            stop: tokio::sync::watch::channel(false).0,
            tasks: Default::default(),
        });
        let submit = |password: &str, otp, selection| {
            announce_torrent_catalog(
                state.clone(),
                selection,
                hex::encode(hash),
                "sample".into(),
                4096,
                Some("software".into()),
                password.into(),
                otp,
            )
        };
        let publish = |password: &str, otp| {
            submit(
                password,
                otp,
                CatalogSelection {
                    session_id: id.clone(),
                    tracker: Some(tracker.into()),
                },
            )
        };
        let wallet = state.wallet.lock().unwrap().take();
        assert!(matches!(
            publish(pass, None).await,
            Err(TauriError::WalletNotInitialized)
        ));
        *state.wallet.lock().unwrap() = wallet;
        assert!(matches!(
            publish("incorrect", None).await,
            Err(TauriError::Unauthorized(_))
        ));
        let original = active_key.write().await.replace(zeroize::Zeroizing::new(
            vtorrent_core::keys::PrivateKey::from_bytes([7; 32], true)
                .unwrap()
                .to_wif(198),
        ));
        assert!(matches!(
            publish(pass, None).await,
            Err(TauriError::WalletLocked)
        ));
        *active_key.write().await = original;

        assert!(matches!(
            publish(pass, None).await,
            Err(TauriError::Torrent(_))
        ));
        seed.metainfo.is_private = true;
        registry
            .register(id.clone(), seed.metainfo.clone(), dir.path().into(), None)
            .await;
        sessions.write().await.add_session(seed).unwrap();
        assert!(matches!(
            publish(pass, None).await,
            Err(TauriError::Torrent(_))
        ));
        sessions
            .write()
            .await
            .get_session_mut(&id)
            .unwrap()
            .metainfo
            .is_private = false;
        registry
            .register(
                id.clone(),
                sessions
                    .read()
                    .await
                    .get_session(&id)
                    .unwrap()
                    .metainfo
                    .clone(),
                dir.path().into(),
                None,
            )
            .await;
        for selection in [
            CatalogSelection {
                session_id: "removed".into(),
                tracker: Some(tracker.into()),
            },
            CatalogSelection {
                session_id: id.clone(),
                tracker: None,
            },
        ] {
            assert!(matches!(
                submit(pass, None, selection).await,
                Err(TauriError::Torrent(_))
            ));
        }
        assert!(cooldowns.lock().unwrap().is_empty());

        let (used_code, secret) = {
            let mut guard = state.wallet.lock().unwrap();
            let wallet = guard.as_mut().unwrap();
            let config = wallet.enable_2fa().unwrap();
            let secret =
                vtorrent_wallet::otp::TotpSecret::from_base32(&config.secret_base32()).unwrap();
            let code = secret.current_code().unwrap();
            assert!(wallet.confirm_pending_2fa(&code).unwrap());
            wallet.save(&path).unwrap();
            (code, secret)
        };
        for otp in [None, Some("invalid".into()), Some(used_code)] {
            assert!(matches!(
                publish(pass, otp).await,
                Err(TauriError::TwoFAFailed | TauriError::Unauthorized(_))
            ));
        }
        assert!(submitted.try_recv().is_err());
        assert_eq!(mempool.lock().await.size(), 0);

        let totp = totp_rs::TOTP::new(
            totp_rs::Algorithm::SHA1,
            6,
            1,
            30,
            secret.as_bytes().to_vec(),
            Some("vTorrent".into()),
            "vTorrent-Wallet".into(),
        )
        .unwrap();
        let fresh = totp.generate(vtorrent_core::time::now_secs() + 30);
        let response = publish(pass, Some(fresh.clone())).await.unwrap();
        let transaction = submitted.try_recv().unwrap();
        assert_eq!(response.txid, hex::encode(transaction.txid()));
        assert!(mempool
            .lock()
            .await
            .get_transaction(&transaction.txid())
            .is_some());
        let announcement = transaction
            .outputs
            .iter()
            .find_map(|output| decode_announcement(op_return_payload(&output.script_pubkey)?));
        assert_eq!(announcement, Some((hash, "sample".into(), 4096, 5)));
        let published = transaction
            .outputs
            .iter()
            .find_map(|o| decode_tracker(op_return_payload(&o.script_pubkey)?));
        assert_eq!(published.as_deref(), Some(tracker));
        assert_eq!(response.tracker, published);
        assert!(transaction
            .outputs
            .iter()
            .any(|output| output.script_pubkey == script
                && output.value + response.fee_satoshis + 2 == COIN));

        assert!(matches!(
            publish(pass, Some(fresh)).await,
            Err(TauriError::TwoFAFailed | TauriError::Unauthorized(_))
        ));
        crate::commands::wallet::lock_wallet(state.clone())
            .await
            .unwrap();
        assert!(matches!(
            publish(pass, None).await,
            Err(TauriError::WalletLocked)
        ));
        assert!(submitted.try_recv().is_err());
        assert_eq!(mempool.lock().await.size(), 1);
    }
}
