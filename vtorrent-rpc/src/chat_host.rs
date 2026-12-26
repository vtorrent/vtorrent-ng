use std::path::{Path, PathBuf};
use std::sync::Arc;

use tokio::sync::RwLock;
use vtorrent_chat::{
    existing_profiles, ChatError, ChatIdentity, ChatNetwork, ChatService, ChatStore,
};
use vtorrent_chat_runtime::{
    BoxFuture, ChatAccess, ChatAccessState, ChatHost, ChatRuntimeError, ChatStatus, WalletSnapshot,
};

use crate::chat_wallet::ensure_chat_secrets;
use crate::error::RpcError;
use crate::handlers::wallet::{qualifying_vtr_balance, require_vtr_holding};
use crate::state::AppState;

type ChatRuntimeResult<T> = vtorrent_chat_runtime::Result<T>;

/// Adapter that exposes the RPC/daemon [`AppState`] to the shared chat runtime.
#[derive(Clone)]
pub struct RpcChatHost {
    state: AppState,
}

impl RpcChatHost {
    /// Clone the shared state but detach the runtime slot so the host never
    /// owns the handle that drives it.
    pub fn new(state: &AppState) -> Self {
        let mut state = state.clone();
        state.chat_runtime = Arc::new(RwLock::new(None));
        Self { state }
    }

    fn chat_config(&self) -> ChatRuntimeResult<(PathBuf, ChatNetwork)> {
        let data_dir = self.state.chat_data_dir.clone().ok_or_else(|| {
            ChatRuntimeError::Internal("chat data directory is not configured".into())
        })?;
        let network = self
            .state
            .chat_network
            .ok_or_else(|| ChatRuntimeError::Internal("chat network is not configured".into()))?;
        Ok((data_dir, network))
    }

    fn orphan_message(data_dir: &Path, network: ChatNetwork) -> String {
        ChatError::OrphanedStore(
            data_dir
                .join("chat")
                .join(network.as_str())
                .display()
                .to_string(),
        )
        .to_string()
    }

    fn orphan_error(data_dir: &Path, network: ChatNetwork) -> ChatRuntimeError {
        ChatError::OrphanedStore(
            data_dir
                .join("chat")
                .join(network.as_str())
                .display()
                .to_string(),
        )
        .into()
    }
}

fn profiles_match(existing: &[String], known: &std::collections::BTreeSet<String>) -> bool {
    existing.is_empty() || existing.iter().all(|profile| known.contains(profile))
}

async fn known_profiles(
    state: &AppState,
    network: ChatNetwork,
) -> std::collections::BTreeSet<String> {
    let mut profiles = std::collections::BTreeSet::new();
    if let Some(secret) = state.chat_secrets.read().await.get(network.as_str()) {
        profiles.insert(secret.profile_id.clone());
    }
    for key in state.wallet_extra_keys.read().await.iter() {
        if let Some(secret) = key.chat_secrets.get(network.as_str()) {
            profiles.insert(secret.profile_id.clone());
        }
    }
    profiles
}

async fn selected_chat_secrets(
    state: &AppState,
    network: ChatNetwork,
) -> Option<vtorrent_chat::ChatSecrets> {
    let selected = state.chat_identity.read().await.clone();
    let primary_address = state.wallet_change_address.read().await.clone();
    match selected
        .as_deref()
        .map(str::trim)
        .filter(|address| !address.is_empty())
    {
        None => state
            .chat_secrets
            .read()
            .await
            .get(network.as_str())
            .cloned(),
        Some(address) if primary_address.as_deref() == Some(address) => state
            .chat_secrets
            .read()
            .await
            .get(network.as_str())
            .cloned(),
        Some(address) => state
            .wallet_extra_keys
            .read()
            .await
            .iter()
            .find(|key| key.address == address)
            .and_then(|key| key.chat_secrets.get(network.as_str()))
            .cloned(),
    }
}

fn map_rpc_error(error: RpcError) -> ChatRuntimeError {
    match error {
        RpcError::WalletLocked => ChatRuntimeError::Locked,
        RpcError::BadRequest(message)
        | RpcError::Forbidden(message)
        | RpcError::Unauthorized(message)
        | RpcError::NotFound(message) => ChatRuntimeError::Ineligible(message),
        RpcError::Internal(_) => ChatRuntimeError::Internal("chat wallet operation failed".into()),
        RpcError::NodeError(message) => ChatRuntimeError::Node(message),
    }
}

impl ChatHost for RpcChatHost {
    fn status<'a>(&'a self, now: u64) -> BoxFuture<'a, ChatRuntimeResult<ChatStatus>> {
        Box::pin(async move {
            let required = self.state.vtr_min_holding_sats;
            let wallet_present = self.state.wallet_encrypted.read().await.is_some();
            if !wallet_present || !self.state.is_wallet_unlocked().await {
                return Ok(ChatStatus {
                    state: ChatAccessState::Locked,
                    message: "Unlock your wallet to use chat.".into(),
                    required_sats: required,
                    balance_sats: 0,
                    restore_required: false,
                });
            }
            let balance = qualifying_vtr_balance(&self.state).await;
            if balance < required {
                return Ok(ChatStatus {
                    state: ChatAccessState::Ineligible,
                    message: format!(
                        "Using chat requires holding at least {:.2} VTR; this wallet has {:.2} VTR. Staked and delegated VTR count.",
                        required as f64 / 100_000_000.0,
                        balance as f64 / 100_000_000.0,
                    ),
                    required_sats: required,
                    balance_sats: balance,
                    restore_required: false,
                });
            }
            let (data_dir, network) = self.chat_config()?;
            let existing = existing_profiles(&data_dir, network)?;
            let known = known_profiles(&self.state, network).await;
            if !profiles_match(&existing, &known) {
                return Ok(ChatStatus {
                    state: ChatAccessState::Disabled,
                    message: Self::orphan_message(&data_dir, network),
                    required_sats: required,
                    balance_sats: balance,
                    restore_required: true,
                });
            }
            let Some(secrets) = selected_chat_secrets(&self.state, network).await else {
                return Ok(ChatStatus {
                    state: ChatAccessState::Disabled,
                    message: "Chat is not enabled.".into(),
                    required_sats: required,
                    balance_sats: balance,
                    restore_required: false,
                });
            };
            let store = ChatStore::new(&data_dir, network, &secrets)?;
            if !store.exists() {
                return Ok(ChatStatus {
                    state: ChatAccessState::Disabled,
                    message: "Chat is not enabled.".into(),
                    required_sats: required,
                    balance_sats: balance,
                    restore_required: false,
                });
            }
            let chat_state = store.load(now)?;
            let (state, message) = if chat_state.enabled {
                (ChatAccessState::Enabled, "Chat is enabled.")
            } else {
                (ChatAccessState::Disabled, "Chat is not enabled.")
            };
            Ok(ChatStatus {
                state,
                message: message.into(),
                required_sats: required,
                balance_sats: balance,
                restore_required: false,
            })
        })
    }

    fn access<'a>(&'a self, now: u64) -> BoxFuture<'a, ChatRuntimeResult<ChatAccess>> {
        Box::pin(async move {
            let _ = now;
            if !self.state.is_wallet_unlocked().await {
                return Err(ChatRuntimeError::Locked);
            }
            require_vtr_holding(&self.state, "Using chat")
                .await
                .map_err(ChatRuntimeError::Ineligible)?;
            let (_data_dir, network) = self.chat_config()?;
            Ok(ChatAccess { network })
        })
    }

    fn build_service<'a>(
        &'a self,
        access: &'a ChatAccess,
        now: u64,
        create: bool,
        route: Option<vtorrent_chat::ChatRoute>,
    ) -> BoxFuture<'a, ChatRuntimeResult<ChatService>> {
        Box::pin(async move {
            if !self.state.is_wallet_unlocked().await {
                return Err(ChatRuntimeError::Locked);
            }
            let (data_dir, network) = self.chat_config()?;
            if access.network != network {
                return Err(ChatRuntimeError::Internal(
                    "chat network does not match the configured network".into(),
                ));
            }
            let existing = existing_profiles(&data_dir, network)?;
            let known = known_profiles(&self.state, network).await;
            if !profiles_match(&existing, &known) {
                return Err(Self::orphan_error(&data_dir, network));
            }
            let secrets = match selected_chat_secrets(&self.state, network).await {
                Some(current) => current,
                None if create => {
                    require_vtr_holding(&self.state, "Using chat")
                        .await
                        .map_err(ChatRuntimeError::Ineligible)?;
                    ensure_chat_secrets(&self.state, network, now)
                        .await
                        .map_err(map_rpc_error)?
                }
                None => return Err(ChatError::Disabled.into()),
            };
            let identity = ChatIdentity::from_secrets(&secrets)?;
            let store = ChatStore::new(&data_dir, network, &secrets)?;
            Ok(match route {
                Some(route) => ChatService::with_route(identity, store, route),
                None => ChatService::new(identity, store),
            })
        })
    }

    fn disable<'a>(&'a self, now: u64) -> BoxFuture<'a, ChatRuntimeResult<()>> {
        Box::pin(async move {
            if !self.state.is_wallet_unlocked().await {
                return Err(ChatRuntimeError::Locked);
            }
            let (data_dir, network) = self.chat_config()?;
            let Some(secrets) = selected_chat_secrets(&self.state, network).await else {
                return Ok(());
            };
            let store = ChatStore::new(&data_dir, network, &secrets)?;
            if !store.exists() {
                return Ok(());
            }
            let identity = ChatIdentity::from_secrets(&secrets)?;
            ChatService::new(identity, store).disable(now)?;
            Ok(())
        })
    }

    fn wallet_snapshot<'a>(
        &'a self,
        network: ChatNetwork,
    ) -> BoxFuture<'a, ChatRuntimeResult<WalletSnapshot>> {
        Box::pin(async move {
            let _guard = self.state.wallet_chat_lock.lock().await;
            let wallet_path = self.state.wallet_path.clone();
            let profile_id = selected_chat_secrets(&self.state, network)
                .await
                .map(|secrets| secrets.profile_id);
            Ok(WalletSnapshot {
                wallet_path,
                network: Some(network),
                profile_id,
                sends: self.state.chat_sends.lock().await.clone(),
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::path::Path;

    use vtorrent_chat::{ChatNetwork, ChatRoute, ChatSecrets};
    use vtorrent_chat_runtime::ChatAccessState;
    use vtorrent_core::keys::PrivateKey;
    use zeroize::Zeroizing;

    use crate::handlers::wallet::unlock_with_passphrase;
    use crate::handlers::HotWalletData;
    use crate::state::AppState;

    const PASS: &str = "chat-host-pass";
    const NOW: u64 = 1_760_000_000;

    fn test_wif_key() -> (String, String) {
        let key = PrivateKey::from_bytes([0x41; 32], true).unwrap();
        let wif = key.to_wif(198);
        let address = vtorrent_core::message::sign_message(&key, "chat host test")
            .unwrap()
            .address;
        (wif, address)
    }

    async fn wallet_state(
        dir: &Path,
        network: ChatNetwork,
        threshold: u64,
        unlocked: bool,
    ) -> (AppState, String, String) {
        let mut state = AppState::new();
        state.chat_data_dir = Some(dir.to_path_buf());
        state.chat_network = Some(network);
        state.vtr_min_holding_sats = threshold;
        state.vtr_min_holding_age_secs = 0;
        state.wallet_path = Some(dir.join("wallet.json"));
        let (wif, address) = test_wif_key();
        let data = HotWalletData {
            version: 6,
            wif: Zeroizing::new(wif.clone()),
            pq_seed: Some(Zeroizing::new(hex::encode(
                crate::handlers::derive_hot_wallet_pq_seed(&wif),
            ))),
            otp_secret: None,
            last_totp_step: None,
            chat_secrets: BTreeMap::new(),
            watch_only: Vec::new(),
            watch_only_xpubs: Vec::new(),
            extra_keys: Vec::new(),
        };
        let plaintext = Zeroizing::new(serde_json::to_vec(&data).unwrap());
        *state.wallet_encrypted.write().await =
            Some(vtorrent_wallet::encryption::encrypt_wallet(&plaintext, PASS).unwrap());
        if unlocked {
            unlock_with_passphrase(&state, PASS, None, 0).await.unwrap();
            assert_eq!(
                state.wallet_change_address.read().await.as_deref(),
                Some(address.as_str())
            );
        }
        (state, wif, address)
    }

    fn other_secrets(seed: u8, now: u64) -> ChatSecrets {
        ChatSecrets::from_parts(
            [seed; 16],
            [seed.wrapping_add(1); 32],
            [seed.wrapping_add(2); 32],
            [seed.wrapping_add(3); 32],
            now,
        )
    }

    fn create_enabled_store(dir: &Path, network: ChatNetwork, secrets: &ChatSecrets, now: u64) {
        let identity = ChatIdentity::from_secrets(secrets).unwrap();
        let store = ChatStore::new(dir, network, secrets).unwrap();
        ChatService::new(identity, store).enable(now).unwrap();
    }

    #[tokio::test]
    async fn status_transitions_locked_ineligible_disabled_enabled_and_orphan() {
        let dir = tempfile::tempdir().unwrap();
        let now = NOW;
        let network = ChatNetwork::Testnet;

        let mut no_wallet = AppState::new();
        no_wallet.chat_data_dir = Some(dir.path().to_path_buf());
        no_wallet.chat_network = Some(network);
        no_wallet.vtr_min_holding_sats = 100;
        let status = RpcChatHost::new(&no_wallet).status(now).await.unwrap();
        assert_eq!(status.state, ChatAccessState::Locked);
        assert_eq!(status.message, "Unlock your wallet to use chat.");
        assert_eq!(status.required_sats, 100);
        assert_eq!(status.balance_sats, 0);
        assert!(!status.restore_required);

        let (locked, _, _) = wallet_state(dir.path(), network, 100, false).await;
        let status = RpcChatHost::new(&locked).status(now).await.unwrap();
        assert_eq!(status.state, ChatAccessState::Locked);
        assert_eq!(status.message, "Unlock your wallet to use chat.");
        assert!(!status.restore_required);

        let (mut state, _, _) = wallet_state(dir.path(), network, 100, true).await;
        let status = RpcChatHost::new(&state).status(now).await.unwrap();
        assert_eq!(status.state, ChatAccessState::Ineligible);
        assert!(status
            .message
            .contains("Using chat requires holding at least"));
        assert_eq!(status.required_sats, 100);
        assert_eq!(status.balance_sats, 0);
        assert!(!status.restore_required);

        state.vtr_min_holding_sats = 0;
        let host = RpcChatHost::new(&state);
        let status = host.status(now).await.unwrap();
        assert_eq!(status.state, ChatAccessState::Disabled);
        assert_eq!(status.message, "Chat is not enabled.");
        assert_eq!(status.required_sats, 0);
        assert_eq!(status.balance_sats, 0);
        assert!(!status.restore_required);

        let access = host.access(now).await.unwrap();
        assert_eq!(access.network, network);
        let service = host.build_service(&access, now, true, None).await.unwrap();
        let profile = service.enable(now).unwrap();
        assert!(profile.enabled);
        let status = host.status(now).await.unwrap();
        assert_eq!(status.state, ChatAccessState::Enabled);
        assert_eq!(status.message, "Chat is enabled.");
        assert!(!status.restore_required);
        service.disable(now).unwrap();
        let status = host.status(now).await.unwrap();
        assert_eq!(status.state, ChatAccessState::Disabled);
        assert_eq!(status.message, "Chat is not enabled.");
        assert!(!status.restore_required);

        let other = other_secrets(0x61, now);
        let orphan_dir = tempfile::tempdir().unwrap();
        create_enabled_store(orphan_dir.path(), network, &other, now);
        let (orphan_state, _, _) = wallet_state(orphan_dir.path(), network, 0, true).await;
        orphan_state
            .chat_secrets
            .write()
            .await
            .insert(network.as_str().to_string(), other_secrets(0x71, now));
        let status = RpcChatHost::new(&orphan_state).status(now).await.unwrap();
        assert_eq!(status.state, ChatAccessState::Disabled);
        assert!(status.restore_required);
        assert!(status.message.contains("chat data exists"));

        let missing_dir = tempfile::tempdir().unwrap();
        create_enabled_store(missing_dir.path(), network, &other, now);
        let (missing_state, _, _) = wallet_state(missing_dir.path(), network, 0, true).await;
        let status = RpcChatHost::new(&missing_state).status(now).await.unwrap();
        assert_eq!(status.state, ChatAccessState::Disabled);
        assert!(status.restore_required);
        assert!(status.message.contains("chat data exists"));
    }

    #[tokio::test]
    async fn access_rejects_locked_and_ineligible() {
        let dir = tempfile::tempdir().unwrap();
        let now = NOW;
        let network = ChatNetwork::Testnet;

        let (locked, _, _) = wallet_state(dir.path(), network, 0, false).await;
        let err = RpcChatHost::new(&locked).access(now).await.unwrap_err();
        assert!(matches!(err, ChatRuntimeError::Locked), "{err:?}");

        let (mut state, _, _) = wallet_state(dir.path(), network, 100, true).await;
        let host = RpcChatHost::new(&state);
        let err = host.access(now).await.unwrap_err();
        assert!(
            matches!(&err, ChatRuntimeError::Ineligible(message) if message.contains("Using chat requires holding at least")),
            "{err:?}"
        );

        state.vtr_min_holding_sats = 0;
        let host = RpcChatHost::new(&state);
        let access = host.access(now).await.unwrap();
        assert_eq!(access.network, network);
    }

    #[tokio::test]
    async fn build_service_handles_disabled_create_and_orphan() {
        let dir = tempfile::tempdir().unwrap();
        let now = NOW;
        let network = ChatNetwork::Testnet;
        let (state, _, _) = wallet_state(dir.path(), network, 0, true).await;
        let host = RpcChatHost::new(&state);
        let access = host.access(now).await.unwrap();

        let err = host
            .build_service(&access, now, false, None)
            .await
            .err()
            .unwrap();
        assert!(
            matches!(err, ChatRuntimeError::Chat(ChatError::Disabled)),
            "{err:?}"
        );

        let service = host.build_service(&access, now, true, None).await.unwrap();
        assert!(service.profile(now).is_err());
        let secret = state
            .chat_secrets
            .read()
            .await
            .get(network.as_str())
            .cloned()
            .unwrap();
        secret.validate().unwrap();
        assert!(state.wallet_path.as_ref().unwrap().is_file());

        service.enable(now).unwrap();
        let route = ChatRoute {
            overlay_node_id: [0x99; 32],
            endpoint: Some("127.0.0.1:22550".parse().unwrap()),
        };
        let routed = host
            .build_service(&access, now, false, Some(route))
            .await
            .unwrap();
        let profile = routed.profile(now).unwrap();
        assert_eq!(profile.overlay_node_id, Some(hex::encode([0x99; 32])));
        assert_eq!(profile.endpoint.as_deref(), Some("127.0.0.1:22550"));

        let mut no_dir = AppState::new();
        no_dir.chat_network = Some(network);
        *no_dir.wallet_encrypted.write().await = state.wallet_encrypted.read().await.clone();
        *no_dir.wallet_unlock_expiry.write().await = Some(0);
        let err = RpcChatHost::new(&no_dir).access(now).await.unwrap_err();
        assert!(matches!(err, ChatRuntimeError::Internal(_)), "{err:?}");

        let orphan_dir = tempfile::tempdir().unwrap();
        let other = other_secrets(0x62, now);
        create_enabled_store(orphan_dir.path(), network, &other, now);
        let (orphan_state, _, _) = wallet_state(orphan_dir.path(), network, 0, true).await;
        let orphan_host = RpcChatHost::new(&orphan_state);
        let orphan_access = orphan_host.access(now).await.unwrap();
        let err = orphan_host
            .build_service(&orphan_access, now, true, None)
            .await
            .err()
            .unwrap();
        assert!(
            matches!(err, ChatRuntimeError::Chat(ChatError::OrphanedStore(_))),
            "{err:?}"
        );
    }

    #[tokio::test]
    async fn build_service_create_enforces_holding_gate_for_direct_callers() {
        let dir = tempfile::tempdir().unwrap();
        let network = ChatNetwork::Testnet;
        let (state, _, _) = wallet_state(dir.path(), network, 1, true).await;
        let host = RpcChatHost::new(&state);
        let access = ChatAccess { network };
        let err = host
            .build_service(&access, NOW, true, None)
            .await
            .err()
            .unwrap();
        assert!(
            matches!(&err, ChatRuntimeError::Ineligible(message) if message.contains("Using chat requires holding at least")),
            "{err:?}"
        );
        assert!(state.chat_secrets.read().await.is_empty());
        assert!(!state.wallet_path.as_ref().unwrap().exists());
    }

    #[tokio::test]
    async fn disable_works_without_holding_and_snapshot_tracks_lock_and_profile() {
        let dir = tempfile::tempdir().unwrap();
        let now = NOW;
        let network = ChatNetwork::Testnet;
        let (mut state, _, _) = wallet_state(dir.path(), network, 0, true).await;
        let host = RpcChatHost::new(&state);
        let before = host.wallet_snapshot(network).await.unwrap();
        assert_eq!(before.wallet_path, Some(dir.path().join("wallet.json")));
        assert_eq!(before.network, Some(network));
        assert!(before.profile_id.is_none());

        let access = host.access(now).await.unwrap();
        let service = host.build_service(&access, now, true, None).await.unwrap();
        service.enable(now).unwrap();
        let snapshot = host.wallet_snapshot(network).await.unwrap();
        let profile_id = state
            .chat_secrets
            .read()
            .await
            .get(network.as_str())
            .unwrap()
            .profile_id
            .clone();
        assert_eq!(snapshot.profile_id.as_deref(), Some(profile_id.as_str()));

        state.vtr_min_holding_sats = 1;
        let host = RpcChatHost::new(&state);
        let err = host.access(now).await.unwrap_err();
        assert!(matches!(err, ChatRuntimeError::Ineligible(_)), "{err:?}");
        host.disable(now).await.unwrap();
        let held = state
            .chat_secrets
            .read()
            .await
            .get(network.as_str())
            .cloned()
            .unwrap();
        let identity = ChatIdentity::from_secrets(&held).unwrap();
        let store = ChatStore::new(dir.path(), network, &held).unwrap();
        assert!(!ChatService::new(identity, store).is_enabled().unwrap());

        state.lock_wallet().await;
        let snapshot = host.wallet_snapshot(network).await.unwrap();
        assert_eq!(snapshot.wallet_path, Some(dir.path().join("wallet.json")));
        assert!(snapshot.profile_id.is_none());
        let err = host.disable(now).await.unwrap_err();
        assert!(matches!(err, ChatRuntimeError::Locked), "{err:?}");
    }
}
