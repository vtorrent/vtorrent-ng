use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;

use vtorrent_chat::{
    existing_profiles, ChatError, ChatIdentity, ChatNetwork, ChatProfile, ChatService, ChatStore,
};
use vtorrent_rpc::handlers::wallet::{qualifying_vtr_balance, require_vtr_holding};
use vtorrent_rpc::state::AppState as RpcAppState;

use crate::error::{Result, TauriError};
use crate::state::AppState;

/// Chat access state shown by the desktop.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatAccessState {
    Locked,
    Offline,
    Ineligible,
    Disabled,
    Enabled,
}

/// Chat status without any contact or message content.
#[derive(Debug, Clone, Serialize)]
pub struct ChatStatusResult {
    pub state: ChatAccessState,
    pub message: String,
    pub required_sats: u64,
    pub balance_sats: u64,
}

#[tauri::command]
pub async fn get_chat_status(state: tauri::State<'_, AppState>) -> Result<ChatStatusResult> {
    get_chat_status_impl(state.inner()).await
}

#[tauri::command]
pub async fn enable_chat(state: tauri::State<'_, AppState>) -> Result<ChatProfile> {
    enable_chat_impl(state.inner(), unix_now()).await
}

#[tauri::command]
pub async fn disable_chat(state: tauri::State<'_, AppState>) -> Result<()> {
    disable_chat_impl(state.inner(), unix_now()).await
}

#[tauri::command]
pub async fn get_chat_profile(state: tauri::State<'_, AppState>) -> Result<ChatProfile> {
    get_chat_profile_impl(state.inner(), unix_now()).await
}

#[tauri::command]
pub async fn rotate_chat_invitation(state: tauri::State<'_, AppState>) -> Result<ChatProfile> {
    rotate_chat_invitation_impl(state.inner(), unix_now()).await
}

#[tauri::command]
pub async fn import_chat_contact(
    state: tauri::State<'_, AppState>,
    qr: String,
    alias: Option<String>,
    replace: bool,
) -> Result<ChatProfile> {
    import_chat_contact_impl(state.inner(), &qr, alias.as_deref(), replace, unix_now()).await
}

#[tauri::command]
pub async fn remove_chat_contact(
    state: tauri::State<'_, AppState>,
    signing_key: String,
) -> Result<ChatProfile> {
    remove_chat_contact_impl(state.inner(), &signing_key, unix_now()).await
}

#[tauri::command]
pub async fn block_chat_identity(
    state: tauri::State<'_, AppState>,
    signing_key: String,
) -> Result<ChatProfile> {
    block_chat_identity_impl(state.inner(), &signing_key, unix_now()).await
}

#[tauri::command]
pub async fn unblock_chat_identity(
    state: tauri::State<'_, AppState>,
    signing_key: String,
) -> Result<ChatProfile> {
    unblock_chat_identity_impl(state.inner(), &signing_key, unix_now()).await
}

async fn get_chat_status_impl(state: &AppState) -> Result<ChatStatusResult> {
    let rpc = {
        let guard = state.node.lock().await;
        match guard.as_ref() {
            Some(handle) => handle.rpc_state.clone(),
            None => {
                return Ok(ChatStatusResult {
                    state: ChatAccessState::Offline,
                    message: "Start the node to use chat.".into(),
                    required_sats: 0,
                    balance_sats: 0,
                });
            }
        }
    };
    let required = rpc.vtr_min_holding_sats;
    let wallet_present = state
        .wallet
        .lock()
        .map(|wallet| wallet.is_some())
        .unwrap_or(false)
        && state
            .wallet_path
            .lock()
            .map(|path| path.is_some())
            .unwrap_or(false);
    if !wallet_present || !rpc.is_wallet_unlocked().await {
        return Ok(ChatStatusResult {
            state: ChatAccessState::Locked,
            message: "Unlock your wallet to use chat.".into(),
            required_sats: required,
            balance_sats: 0,
        });
    }
    let balance = qualifying_vtr_balance(&rpc).await;
    if balance < required {
        return Ok(ChatStatusResult {
            state: ChatAccessState::Ineligible,
            message: format!(
                "Using chat requires holding at least {:.2} VTR; this wallet has {:.2} VTR. Staked and delegated VTR count.",
                required as f64 / 100_000_000.0,
                balance as f64 / 100_000_000.0,
            ),
            required_sats: required,
            balance_sats: balance,
        });
    }
    let network = chat_network(&rpc);
    let app_data_dir = state
        .app_data_dir
        .lock()
        .unwrap()
        .clone()
        .ok_or_else(|| TauriError::Internal("app data directory is not set".into()))?;
    let secrets = {
        let wallet = state
            .wallet
            .lock()
            .map_err(|_| TauriError::Internal("wallet lock poisoned".into()))?;
        wallet
            .as_ref()
            .ok_or(TauriError::WalletLocked)?
            .chat_secrets(network)
            .cloned()
    };
    let Some(secrets) = secrets else {
        let profiles = existing_profiles(&app_data_dir, network)?;
        let message = if profiles.is_empty() {
            "Chat is not enabled.".to_string()
        } else {
            "Chat data exists but this wallet has no matching chat keys. Restore the matching wallet backup or move the chat directory aside.".to_string()
        };
        return Ok(ChatStatusResult {
            state: ChatAccessState::Disabled,
            message,
            required_sats: required,
            balance_sats: balance,
        });
    };
    let store = ChatStore::new(&app_data_dir, network, &secrets)?;
    if !store.exists() {
        return Ok(ChatStatusResult {
            state: ChatAccessState::Disabled,
            message: "Chat is not enabled.".into(),
            required_sats: required,
            balance_sats: balance,
        });
    }
    let chat_state = store.load(unix_now())?;
    let (state, message) = if chat_state.enabled {
        (ChatAccessState::Enabled, "Chat is enabled.")
    } else {
        (ChatAccessState::Disabled, "Chat is not enabled.")
    };
    Ok(ChatStatusResult {
        state,
        message: message.into(),
        required_sats: required,
        balance_sats: balance,
    })
}

async fn enable_chat_impl(state: &AppState, now: u64) -> Result<ChatProfile> {
    let _guard = state.chat_lock.lock().await;
    let service = chat_service(state, now, true).await?;
    service.enable(now).map_err(TauriError::from)
}

async fn disable_chat_impl(state: &AppState, _now: u64) -> Result<()> {
    let _guard = state.chat_lock.lock().await;
    let service = chat_service(state, unix_now(), false).await?;
    service.disable().map_err(TauriError::from)
}

async fn get_chat_profile_impl(state: &AppState, now: u64) -> Result<ChatProfile> {
    let _guard = state.chat_lock.lock().await;
    let service = chat_service(state, now, false).await?;
    service.profile(now).map_err(TauriError::from)
}

async fn rotate_chat_invitation_impl(state: &AppState, now: u64) -> Result<ChatProfile> {
    let _guard = state.chat_lock.lock().await;
    let service = chat_service(state, now, false).await?;
    service.rotate_invitation(now).map_err(TauriError::from)
}

async fn import_chat_contact_impl(
    state: &AppState,
    qr: &str,
    alias: Option<&str>,
    replace: bool,
    now: u64,
) -> Result<ChatProfile> {
    let _guard = state.chat_lock.lock().await;
    let service = chat_service(state, now, false).await?;
    service
        .import_contact(qr, alias, replace, now)
        .map_err(TauriError::from)
}

async fn remove_chat_contact_impl(
    state: &AppState,
    signing_key: &str,
    now: u64,
) -> Result<ChatProfile> {
    let _guard = state.chat_lock.lock().await;
    let service = chat_service(state, now, false).await?;
    service
        .remove_contact(signing_key, now)
        .map_err(TauriError::from)
}

async fn block_chat_identity_impl(
    state: &AppState,
    signing_key: &str,
    now: u64,
) -> Result<ChatProfile> {
    let _guard = state.chat_lock.lock().await;
    let service = chat_service(state, now, false).await?;
    service.block(signing_key, now).map_err(TauriError::from)
}

async fn unblock_chat_identity_impl(
    state: &AppState,
    signing_key: &str,
    now: u64,
) -> Result<ChatProfile> {
    let _guard = state.chat_lock.lock().await;
    let service = chat_service(state, now, false).await?;
    service.unblock(signing_key, now).map_err(TauriError::from)
}

async fn chat_service(state: &AppState, now: u64, create: bool) -> Result<ChatService> {
    let rpc = {
        let guard = state.node.lock().await;
        guard
            .as_ref()
            .ok_or_else(|| TauriError::NodeError("Node not running".into()))?
            .rpc_state
            .clone()
    };
    if !rpc.is_wallet_unlocked().await {
        return Err(TauriError::WalletLocked);
    }
    require_vtr_holding(&rpc, "Using chat")
        .await
        .map_err(TauriError::Chat)?;
    let network = chat_network(&rpc);
    let app_data_dir = state
        .app_data_dir
        .lock()
        .unwrap()
        .clone()
        .ok_or_else(|| TauriError::Internal("app data directory is not set".into()))?;
    let wallet_path = state
        .wallet_path
        .lock()
        .unwrap()
        .clone()
        .ok_or(TauriError::WalletLocked)?;
    let (secrets, created) = {
        let mut wallet = state
            .wallet
            .lock()
            .map_err(|_| TauriError::Internal("wallet lock poisoned".into()))?;
        let wallet = wallet.as_mut().ok_or(TauriError::WalletLocked)?;
        match wallet.chat_secrets(network) {
            Some(secrets) => (secrets.clone(), false),
            None if create => {
                let profiles = existing_profiles(&app_data_dir, network)?;
                if !profiles.is_empty() {
                    return Err(TauriError::from(ChatError::OrphanedStore(format!(
                        "chat data exists at {}",
                        app_data_dir.join("chat").join(network.as_str()).display()
                    ))));
                }
                wallet.ensure_chat_secrets(network, now)?
            }
            None => return Err(TauriError::from(ChatError::Disabled)),
        }
    };
    if created {
        let save_result = {
            let wallet = state
                .wallet
                .lock()
                .map_err(|_| TauriError::Internal("wallet lock poisoned".into()))?;
            wallet
                .as_ref()
                .ok_or(TauriError::WalletLocked)?
                .save(&wallet_path)
        };
        if let Err(error) = save_result {
            if let Ok(mut wallet) = state.wallet.lock() {
                if let Some(wallet) = wallet.as_mut() {
                    wallet.remove_chat_secrets(network);
                }
            }
            return Err(error.into());
        }
    }
    let identity = ChatIdentity::from_secrets(&secrets)?;
    let store = ChatStore::new(&app_data_dir, network, &secrets)?;
    Ok(ChatService::new(identity, store))
}

fn chat_network(rpc: &RpcAppState) -> ChatNetwork {
    if rpc.public_testnet {
        ChatNetwork::Testnet
    } else if rpc.regtest {
        ChatNetwork::Regtest
    } else {
        ChatNetwork::Mainnet
    }
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::time::{SystemTime, UNIX_EPOCH};

    use tauri::Manager;

    use super::*;
    use crate::state::NodeHandle;

    fn unix_now() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs()
    }

    fn mock_app() -> tauri::App<tauri::test::MockRuntime> {
        let app = tauri::test::mock_builder()
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .unwrap();
        app.manage(AppState::new());
        app
    }

    fn install_wallet(state: &AppState, dir: &Path) {
        let path = dir.join("wallet.json");
        let wallet = vtorrent_wallet::wallet::Wallet::create("test-passphrase").unwrap();
        wallet.save(&path).unwrap();
        *state.wallet.lock().unwrap() = Some(wallet);
        *state.wallet_path.lock().unwrap() = Some(path);
    }

    async fn install_node(
        state: &AppState,
        holding_sats: u64,
        unlocked: bool,
    ) -> vtorrent_rpc::state::AppState {
        let mut rpc = vtorrent_rpc::state::AppState::new();
        rpc.vtr_min_holding_sats = holding_sats;
        rpc.vtr_min_holding_age_secs = 0;
        rpc.public_testnet = true;
        rpc.regtest = true;
        if unlocked {
            *rpc.wallet_unlock_expiry.write().await = Some(0);
        }
        *state.node.lock().await = Some(NodeHandle {
            rpc_state: rpc.clone(),
            network: "vtorrent-testnet".into(),
            start_time: std::time::Instant::now(),
            mempool_path: None,
            stop: tokio::sync::watch::channel(false).0,
            incentive_shutdown: None,
        });
        rpc
    }

    async fn unlocked_test_app(
        holding_sats: u64,
    ) -> (
        tauri::App<tauri::test::MockRuntime>,
        tempfile::TempDir,
        vtorrent_rpc::state::AppState,
    ) {
        let app = mock_app();
        let dir = tempfile::tempdir().unwrap();
        let state = app.state::<AppState>();
        state.set_app_data_dir(dir.path().to_path_buf());
        install_wallet(state.inner(), dir.path());
        let rpc = install_node(state.inner(), holding_sats, true).await;
        (app, dir, rpc)
    }

    fn valid_qr(seed: u8, network: vtorrent_chat::ChatNetwork) -> String {
        let secrets = vtorrent_chat::ChatSecrets::from_parts(
            [seed; 16],
            [seed.wrapping_add(1); 32],
            [seed.wrapping_add(2); 32],
            [seed.wrapping_add(3); 32],
            1,
        );
        let identity = vtorrent_chat::ChatIdentity::from_secrets(&secrets).unwrap();
        identity
            .contact_qr(network, None, None, unix_now())
            .unwrap()
    }

    #[tokio::test]
    async fn status_is_locked_without_an_unlocked_wallet() {
        let app = mock_app();
        let dir = tempfile::tempdir().unwrap();
        let state = app.state::<AppState>();
        state.set_app_data_dir(dir.path().to_path_buf());
        install_node(state.inner(), 0, false).await;
        let status = get_chat_status(app.state::<AppState>()).await.unwrap();
        assert!(matches!(status.state, ChatAccessState::Locked));
    }

    #[tokio::test]
    async fn zero_threshold_still_requires_an_unlocked_wallet() {
        let app = mock_app();
        let dir = tempfile::tempdir().unwrap();
        let state = app.state::<AppState>();
        state.set_app_data_dir(dir.path().to_path_buf());
        install_wallet(state.inner(), dir.path());
        install_node(state.inner(), 0, false).await;
        let status = get_chat_status(app.state::<AppState>()).await.unwrap();
        assert!(matches!(status.state, ChatAccessState::Locked));
    }

    #[tokio::test]
    async fn enable_persists_and_profile_returns_a_qr() {
        let (app, _dir, _rpc) = unlocked_test_app(0).await;
        let profile = enable_chat(app.state::<AppState>()).await.unwrap();
        assert!(profile.enabled);
        assert!(profile.qr.unwrap().starts_with("vtrchat1:"));
        let status = get_chat_status(app.state::<AppState>()).await.unwrap();
        assert!(matches!(status.state, ChatAccessState::Enabled));
    }

    #[tokio::test]
    async fn below_holding_is_rejected_before_the_store_is_created() {
        let (app, dir, _rpc) = unlocked_test_app(1).await;
        let error = enable_chat(app.state::<AppState>()).await.unwrap_err();
        assert!(error.to_string().contains("requires holding at least"));
        assert!(!dir.path().join("chat").exists());
    }

    #[tokio::test]
    async fn import_rejects_a_tampered_qr() {
        use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};

        let (app, _dir, _rpc) = unlocked_test_app(0).await;
        enable_chat(app.state::<AppState>()).await.unwrap();
        let qr = valid_qr(0x55, vtorrent_chat::ChatNetwork::Testnet);
        let mut payload = URL_SAFE_NO_PAD
            .decode(qr.trim_start_matches("vtrchat1:"))
            .unwrap();
        payload[2] ^= 0x01;
        let tampered = format!("vtrchat1:{}", URL_SAFE_NO_PAD.encode(payload));
        let error = import_chat_contact(app.state::<AppState>(), tampered, None, false)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("Chat error"));
        let profile = get_chat_profile(app.state::<AppState>()).await.unwrap();
        assert!(profile.contacts.is_empty());
    }

    #[tokio::test]
    async fn block_then_unblock_round_trip() {
        let (app, _dir, _rpc) = unlocked_test_app(0).await;
        enable_chat(app.state::<AppState>()).await.unwrap();
        let qr = valid_qr(0x55, vtorrent_chat::ChatNetwork::Testnet);
        let profile = import_chat_contact(
            app.state::<AppState>(),
            qr.clone(),
            Some("Bob".into()),
            false,
        )
        .await
        .unwrap();
        let key = profile.contacts[0].signing_key.clone();
        let profile = block_chat_identity(app.state::<AppState>(), key.clone())
            .await
            .unwrap();
        assert!(profile.contacts.is_empty());
        assert_eq!(profile.blocks.len(), 1);
        let profile = unblock_chat_identity(app.state::<AppState>(), key)
            .await
            .unwrap();
        assert!(profile.blocks.is_empty());
        let profile = import_chat_contact(app.state::<AppState>(), qr, None, false)
            .await
            .unwrap();
        assert_eq!(profile.contacts.len(), 1);
    }

    #[tokio::test]
    async fn profile_has_no_seed_fields() {
        let (app, _dir, _rpc) = unlocked_test_app(0).await;
        let profile = enable_chat(app.state::<AppState>()).await.unwrap();
        let json = serde_json::to_string(&profile).unwrap();
        assert!(!json.contains("signing_seed"));
        assert!(!json.contains("noise_seed"));
        assert!(!json.contains("history_key"));
    }

    #[tokio::test]
    async fn missing_wallet_keys_with_existing_chat_data_fail_closed() {
        let (app, dir, _rpc) = unlocked_test_app(0).await;
        enable_chat(app.state::<AppState>()).await.unwrap();
        let chat_root = dir
            .path()
            .join("chat")
            .join(vtorrent_chat::ChatNetwork::Testnet.as_str());
        let before = std::fs::read_dir(&chat_root).unwrap().count();
        let state = app.state::<AppState>();
        *state.wallet.lock().unwrap() =
            Some(vtorrent_wallet::wallet::Wallet::create("test-passphrase").unwrap());
        let error = enable_chat(app.state::<AppState>()).await.unwrap_err();
        assert!(error.to_string().contains("chat data exists"));
        assert_eq!(std::fs::read_dir(&chat_root).unwrap().count(), before);
    }

    #[tokio::test]
    async fn failed_wallet_save_rolls_back_chat_keys_before_store_creation() {
        let (app, dir, _rpc) = unlocked_test_app(0).await;
        let state = app.state::<AppState>();
        let real_wallet_path = state.wallet_path.lock().unwrap().clone().unwrap();
        let blocker = dir.path().join("not-a-directory");
        std::fs::write(&blocker, b"x").unwrap();
        *state.wallet_path.lock().unwrap() = Some(blocker.join("wallet.json"));

        assert!(enable_chat(app.state::<AppState>()).await.is_err());
        assert!(!dir.path().join("chat").exists());

        let qr = valid_qr(0x55, vtorrent_chat::ChatNetwork::Testnet);
        let before = import_chat_contact_impl(state.inner(), &qr, None, false, unix_now()).await;
        assert!(before.is_err());
        assert!(!dir.path().join("chat").exists());

        *state.wallet_path.lock().unwrap() = Some(real_wallet_path.clone());
        let profile = enable_chat(app.state::<AppState>()).await.unwrap();
        assert!(profile.qr.is_some());
        let restored =
            vtorrent_wallet::wallet::Wallet::load(&real_wallet_path, "test-passphrase", None)
                .unwrap();
        assert!(restored
            .chat_secrets(vtorrent_chat::ChatNetwork::Testnet)
            .is_some());
    }

    #[tokio::test]
    async fn concurrent_imports_are_serialized() {
        let (app, _dir, _rpc) = unlocked_test_app(0).await;
        enable_chat(app.state::<AppState>()).await.unwrap();
        let first = valid_qr(0x55, vtorrent_chat::ChatNetwork::Testnet);
        let second = valid_qr(0x66, vtorrent_chat::ChatNetwork::Testnet);
        let state = app.state::<AppState>();
        let now = unix_now();
        let (left, right) = tokio::join!(
            import_chat_contact_impl(state.inner(), &first, None, false, now),
            import_chat_contact_impl(state.inner(), &second, None, false, now),
        );
        left.unwrap();
        right.unwrap();
        let profile = get_chat_profile(app.state::<AppState>()).await.unwrap();
        assert_eq!(profile.contacts.len(), 2);
    }

    #[tokio::test]
    async fn mutation_rechecks_access_after_a_status_change() {
        let (app, _dir, rpc) = unlocked_test_app(0).await;
        enable_chat(app.state::<AppState>()).await.unwrap();
        let status = get_chat_status(app.state::<AppState>()).await.unwrap();
        assert!(matches!(status.state, ChatAccessState::Enabled));

        *rpc.wallet_unlock_expiry.write().await = None;
        let qr = valid_qr(0x55, vtorrent_chat::ChatNetwork::Testnet);
        let now = unix_now();
        let error =
            import_chat_contact_impl(app.state::<AppState>().inner(), &qr, None, false, now)
                .await
                .unwrap_err();
        assert!(error.to_string().contains("locked"));

        *rpc.wallet_unlock_expiry.write().await = Some(0);
        let profile = get_chat_profile(app.state::<AppState>()).await.unwrap();
        assert!(profile.contacts.is_empty());
    }
}
