use crate::error::{RpcError, RpcResult};
use crate::handlers::HotWalletData;
use crate::state::AppState;
use vtorrent_chat::{ChatNetwork, ChatSecrets};

pub(crate) async fn ensure_chat_secrets(
    state: &AppState,
    network: ChatNetwork,
    now: u64,
) -> RpcResult<ChatSecrets> {
    let _wallet_operation_guard = state.wallet_operation_lock.lock().await;
    let _wallet_chat_guard = state.wallet_chat_lock.lock().await;
    if !state.wallet_unlocked_under_lock().await {
        return Err(RpcError::WalletLocked);
    }
    let passphrase = state
        .hot_wallet_passphrase
        .read()
        .await
        .clone()
        .ok_or(RpcError::WalletLocked)?;
    let selected_identity = state
        .chat_identity
        .read()
        .await
        .clone()
        .map(|address| address.trim().to_string())
        .filter(|address| !address.is_empty());
    let primary_address = state.wallet_change_address.read().await.clone();
    let extra_address = selected_identity
        .as_deref()
        .filter(|address| primary_address.as_deref() != Some(*address))
        .map(str::to_string);
    if let Some(address) = &extra_address {
        if let Some(secret) = state
            .wallet_extra_keys
            .read()
            .await
            .iter()
            .find(|key| key.address == *address)
            .and_then(|key| key.chat_secrets.get(network.as_str()))
            .cloned()
        {
            return Ok(secret);
        }
    } else if let Some(secret) = state
        .chat_secrets
        .read()
        .await
        .get(network.as_str())
        .cloned()
    {
        return Ok(secret);
    }
    let encrypted = state.wallet_encrypted.read().await.clone().ok_or_else(|| {
        RpcError::Internal("Encrypted wallet is unavailable while unlocked".into())
    })?;
    let plaintext = vtorrent_wallet::encryption::decrypt_wallet(&encrypted, passphrase.as_str())
        .map_err(|_| {
            RpcError::Unauthorized("Incorrect passphrase — wallet decryption failed".into())
        })?;
    let text = std::str::from_utf8(&plaintext).map_err(|_| {
        RpcError::Internal(
            "Wallet decryption produced invalid UTF-8 data — key may be corrupted".into(),
        )
    })?;
    let mut data = if text.starts_with('{') {
        let data: HotWalletData = serde_json::from_str(text)
            .map_err(|_| RpcError::Internal("Encrypted wallet payload is corrupted".into()))?;
        if !(1..=crate::handlers::HOT_WALLET_VERSION).contains(&data.version) {
            return Err(RpcError::Internal(
                "Unsupported hot wallet payload version".into(),
            ));
        }
        crate::handlers::validate_hot_wallet_chat_secrets(&data)?;
        data
    } else {
        let wif = zeroize::Zeroizing::new(text.to_owned());
        let pq_seed = hex::encode(crate::handlers::derive_hot_wallet_pq_seed(&wif));
        let otp_secret = state
            .wallet_totp_secret
            .read()
            .await
            .as_ref()
            .map(|secret| zeroize::Zeroizing::new(secret.to_base32()));
        HotWalletData {
            version: 1,
            wif,
            pq_seed: Some(zeroize::Zeroizing::new(pq_seed)),
            otp_secret,
            last_totp_step: None,
            chat_secrets: std::collections::BTreeMap::new(),
            watch_only: Vec::new(),
            watch_only_xpubs: Vec::new(),
            extra_keys: Vec::new(),
        }
    };
    let secret = ChatSecrets::generate(now);
    secret
        .validate()
        .map_err(|_| RpcError::Internal("Generated chat secrets are invalid".into()))?;
    if let Some(address) = extra_address {
        let entry = data
            .extra_keys
            .iter_mut()
            .find(|extra| {
                crate::handlers::derive_hot_wallet_key_material(extra.wif.as_str(), None)
                    .is_ok_and(|material| material.address == address)
            })
            .ok_or_else(|| {
                RpcError::BadRequest(
                    "selected chat identity is not owned by the unlocked wallet".into(),
                )
            })?;
        entry
            .chat_secrets
            .insert(network.as_str().to_string(), secret.clone());
        data.version = crate::handlers::HOT_WALLET_VERSION;
        crate::handlers::persist_hot_wallet_payload(state, &encrypted, &data, passphrase.as_str())
            .await?;
        if let Some(key) = state
            .wallet_extra_keys
            .write()
            .await
            .iter_mut()
            .find(|key| key.address == address)
        {
            key.chat_secrets
                .insert(network.as_str().to_string(), secret.clone());
        }
    } else {
        data.chat_secrets
            .insert(network.as_str().to_string(), secret.clone());
        data.version = crate::handlers::HOT_WALLET_VERSION;
        crate::handlers::persist_hot_wallet_payload(state, &encrypted, &data, passphrase.as_str())
            .await?;
        state
            .chat_secrets
            .write()
            .await
            .insert(network.as_str().to_string(), secret.clone());
    }
    Ok(secret)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::RpcError;
    use crate::handlers::wallet::unlock_with_passphrase;
    use crate::handlers::{HotWalletData, HotWalletExtraKey};
    use crate::state::AppState;
    use std::collections::BTreeMap;
    use vtorrent_chat::{ChatNetwork, ChatSecrets};
    use vtorrent_core::keys::PrivateKey;
    use vtorrent_wallet::encryption::{decrypt_wallet, encrypt_wallet, EncryptedWallet};

    fn test_wif(byte: u8) -> String {
        PrivateKey::from_bytes([byte; 32], true)
            .unwrap()
            .to_wif(198)
    }

    fn test_secrets(seed: u8) -> ChatSecrets {
        ChatSecrets::from_parts(
            [seed; 16],
            [seed.wrapping_add(1); 32],
            [seed.wrapping_add(2); 32],
            [seed.wrapping_add(3); 32],
            1_700_000_000,
        )
    }

    fn v3_payload(wif: &str, secrets: Option<ChatSecrets>) -> HotWalletData {
        let mut chat_secrets = BTreeMap::new();
        if let Some(secrets) = secrets {
            chat_secrets.insert(ChatNetwork::Testnet.as_str().to_string(), secrets);
        }
        HotWalletData {
            version: 6,
            wif: zeroize::Zeroizing::new(wif.to_string()),
            pq_seed: Some(zeroize::Zeroizing::new(hex::encode(
                crate::handlers::derive_hot_wallet_pq_seed(wif),
            ))),
            otp_secret: None,
            last_totp_step: None,
            chat_secrets,
            watch_only: Vec::new(),
            watch_only_xpubs: Vec::new(),
            extra_keys: Vec::new(),
        }
    }

    fn encrypt_payload(value: &serde_json::Value, pass: &str) -> EncryptedWallet {
        let plaintext = zeroize::Zeroizing::new(serde_json::to_vec(value).unwrap());
        encrypt_wallet(&plaintext, pass).unwrap()
    }

    fn read_persisted_hot_wallet(path: &std::path::Path, pass: &str) -> HotWalletData {
        let blob: serde_json::Value =
            serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        let encrypted: EncryptedWallet = serde_json::from_value(blob["wallet"].clone()).unwrap();
        let plaintext = decrypt_wallet(&encrypted, pass).unwrap();
        serde_json::from_slice(&plaintext).unwrap()
    }

    #[tokio::test]
    async fn ensure_chat_secrets_persists_encrypted_and_rolls_back_on_save_failure() {
        let dir = tempfile::tempdir().unwrap();
        let wallet_path = dir.path().join("wallet.json");
        let mut state = AppState::new();
        state.wallet_path = Some(wallet_path.clone());
        let wif = test_wif(9);
        let data = v3_payload(&wif, None);
        let plaintext = zeroize::Zeroizing::new(serde_json::to_vec(&data).unwrap());
        *state.wallet_encrypted.write().await = Some(encrypt_wallet(&plaintext, "pass").unwrap());
        unlock_with_passphrase(&state, "pass", None, 60)
            .await
            .unwrap();

        let created = ensure_chat_secrets(&state, ChatNetwork::Testnet, 1_700_000_123)
            .await
            .unwrap();
        created.validate().unwrap();
        assert_eq!(created.created_at, 1_700_000_123);
        {
            let map = state.chat_secrets.read().await;
            let held = map.get(ChatNetwork::Testnet.as_str()).unwrap();
            assert_eq!(held.profile_id, created.profile_id);
            assert_eq!(held.signing_seed.as_str(), created.signing_seed.as_str());
        }
        let persisted = read_persisted_hot_wallet(&wallet_path, "pass");
        assert_eq!(persisted.version, 6);
        let stored = persisted
            .chat_secrets
            .get(ChatNetwork::Testnet.as_str())
            .unwrap();
        assert_eq!(stored.profile_id, created.profile_id);
        assert_eq!(stored.signing_seed.as_str(), created.signing_seed.as_str());
        assert_eq!(stored.noise_seed.as_str(), created.noise_seed.as_str());
        assert_eq!(stored.history_key.as_str(), created.history_key.as_str());
        assert_eq!(stored.created_at, created.created_at);

        let before_second = state.wallet_encrypted.read().await.clone().unwrap();
        let again = ensure_chat_secrets(&state, ChatNetwork::Testnet, 1_700_000_999)
            .await
            .unwrap();
        assert_eq!(again.profile_id, created.profile_id);
        assert_eq!(again.signing_seed.as_str(), created.signing_seed.as_str());
        assert_eq!(again.created_at, created.created_at);
        let after_second = state.wallet_encrypted.read().await.clone().unwrap();
        assert_eq!(before_second.salt, after_second.salt);
        assert_eq!(before_second.ciphertext, after_second.ciphertext);

        let mut failing_state = AppState::new();
        failing_state.wallet_path = Some(dir.path().join("missing").join("wallet.json"));
        let existing = test_secrets(8);
        let data = v3_payload(&wif, Some(existing.clone()));
        let plaintext = zeroize::Zeroizing::new(serde_json::to_vec(&data).unwrap());
        *failing_state.wallet_encrypted.write().await =
            Some(encrypt_wallet(&plaintext, "pass").unwrap());
        unlock_with_passphrase(&failing_state, "pass", None, 60)
            .await
            .unwrap();
        let before_encrypted = failing_state.wallet_encrypted.read().await.clone().unwrap();
        let before_map: Vec<String> = failing_state
            .chat_secrets
            .read()
            .await
            .iter()
            .map(|(network, secret)| format!("{network}:{}", secret.profile_id))
            .collect();

        let err = ensure_chat_secrets(&failing_state, ChatNetwork::Mainnet, 1_700_000_222)
            .await
            .unwrap_err();
        assert!(matches!(err, RpcError::Internal(_)), "got: {err}");
        assert!(!err.to_string().contains(existing.signing_seed.as_str()));
        let after_map: Vec<String> = failing_state
            .chat_secrets
            .read()
            .await
            .iter()
            .map(|(network, secret)| format!("{network}:{}", secret.profile_id))
            .collect();
        assert_eq!(before_map, after_map);
        assert_eq!(before_map.len(), 1);
        let after_encrypted = failing_state.wallet_encrypted.read().await.clone().unwrap();
        assert_eq!(before_encrypted.salt, after_encrypted.salt);
        assert_eq!(before_encrypted.nonce, after_encrypted.nonce);
        assert_eq!(before_encrypted.ciphertext, after_encrypted.ciphertext);
    }

    #[tokio::test]
    async fn ensure_chat_secrets_requires_unlocked_wallet() {
        let wif = test_wif(9);
        let locked = AppState::new();
        let data = v3_payload(&wif, None);
        let plaintext = zeroize::Zeroizing::new(serde_json::to_vec(&data).unwrap());
        *locked.wallet_encrypted.write().await = Some(encrypt_wallet(&plaintext, "pass").unwrap());
        let err = ensure_chat_secrets(&locked, ChatNetwork::Testnet, 1)
            .await
            .unwrap_err();
        assert!(matches!(err, RpcError::WalletLocked));

        let no_passphrase = AppState::new();
        install_encrypted_state(&no_passphrase, &data, "pass").await;
        *no_passphrase.wallet_unlock_expiry.write().await = Some(0);
        let err = ensure_chat_secrets(&no_passphrase, ChatNetwork::Testnet, 1)
            .await
            .unwrap_err();
        assert!(matches!(err, RpcError::WalletLocked));

        let unsupported = AppState::new();
        let secret_marker = test_secrets(12);
        let value = serde_json::json!({
            "version": 7,
            "wif": wif,
            "pq_seed": null,
            "otp_secret": null,
            "last_totp_step": null,
            "chat_secrets": {
                "vtorrent-testnet": secret_marker,
            },
        });
        *unsupported.wallet_encrypted.write().await = Some(encrypt_payload(&value, "pass"));
        *unsupported.wallet_unlock_expiry.write().await = Some(0);
        *unsupported.hot_wallet_passphrase.write().await =
            Some(zeroize::Zeroizing::new("pass".to_string()));
        let err = ensure_chat_secrets(&unsupported, ChatNetwork::Mainnet, 1)
            .await
            .unwrap_err();
        assert!(matches!(err, RpcError::Internal(_)), "got: {err}");
        assert!(!err
            .to_string()
            .contains(secret_marker.signing_seed.as_str()));

        let corrupt = AppState::new();
        install_encrypted_state(&corrupt, &data, "pass").await;
        {
            let mut encrypted = corrupt.wallet_encrypted.write().await;
            encrypted.as_mut().unwrap().ciphertext = "00".repeat(32);
        }
        *corrupt.wallet_unlock_expiry.write().await = Some(0);
        *corrupt.hot_wallet_passphrase.write().await =
            Some(zeroize::Zeroizing::new("pass".to_string()));
        let err = ensure_chat_secrets(&corrupt, ChatNetwork::Testnet, 1)
            .await
            .unwrap_err();
        assert!(matches!(err, RpcError::Unauthorized(_)), "got: {err}");
    }

    #[tokio::test]
    async fn ensure_chat_secrets_after_expiry_clears_state_without_repopulating() {
        let dir = tempfile::tempdir().unwrap();
        let wallet_path = dir.path().join("wallet.json");
        let mut state = AppState::new();
        state.wallet_path = Some(wallet_path.clone());
        let wif = test_wif(9);
        let data = v3_payload(&wif, None);
        install_encrypted_state(&state, &data, "pass").await;
        unlock_with_passphrase(&state, "pass", None, 60)
            .await
            .unwrap();
        let expired = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        *state.wallet_unlock_expiry.write().await = Some(expired);

        let err = ensure_chat_secrets(&state, ChatNetwork::Testnet, 1_700_000_123)
            .await
            .unwrap_err();
        assert!(matches!(err, RpcError::WalletLocked), "got: {err}");
        assert!(state.chat_secrets.read().await.is_empty());
        assert!(state.hot_wallet_passphrase.read().await.is_none());
        assert!(state.wallet_wif.read().await.is_none());
        assert!(state.wallet_change_address.read().await.is_none());
        assert!(state.wallet_unlock_expiry.read().await.is_none());
        assert!(!wallet_path.exists());
        assert!(!state.is_wallet_unlocked().await);
    }

    #[tokio::test]
    async fn ensure_chat_secrets_upgrades_v2_payload_to_v3() {
        let dir = tempfile::tempdir().unwrap();
        let wallet_path = dir.path().join("wallet.json");
        let wif = test_wif(9);
        let pq_seed = hex::encode(crate::handlers::derive_hot_wallet_pq_seed(&wif));
        let value = serde_json::json!({
            "version": 2,
            "wif": wif,
            "pq_seed": pq_seed,
            "otp_secret": null,
            "last_totp_step": null,
        });
        let mut state = AppState::new();
        state.wallet_path = Some(wallet_path.clone());
        *state.wallet_encrypted.write().await = Some(encrypt_payload(&value, "pass"));
        *state.wallet_unlock_expiry.write().await = Some(0);
        *state.hot_wallet_passphrase.write().await =
            Some(zeroize::Zeroizing::new("pass".to_string()));

        let created = ensure_chat_secrets(&state, ChatNetwork::Testnet, 1_700_000_555)
            .await
            .unwrap();
        created.validate().unwrap();

        let persisted = read_persisted_hot_wallet(&wallet_path, "pass");
        assert_eq!(persisted.version, 6);
        let stored = persisted
            .chat_secrets
            .get(ChatNetwork::Testnet.as_str())
            .unwrap();
        assert_eq!(stored.profile_id, created.profile_id);
        assert_eq!(stored.signing_seed.as_str(), created.signing_seed.as_str());
        assert_eq!(
            state
                .chat_secrets
                .read()
                .await
                .get(ChatNetwork::Testnet.as_str())
                .map(|s| s.profile_id.clone()),
            Some(created.profile_id)
        );
    }

    #[tokio::test]
    async fn ensure_chat_secrets_separates_primary_and_extra_key_identities() {
        let dir = tempfile::tempdir().unwrap();
        let wallet_path = dir.path().join("wallet.json");
        let wif = test_wif(9);
        let extra_wif = test_wif(10);
        let extra_address = crate::handlers::derive_hot_wallet_key_material(&extra_wif, None)
            .unwrap()
            .address;
        let mut data = v3_payload(&wif, None);
        data.version = 5;
        data.extra_keys.push(HotWalletExtraKey {
            wif: zeroize::Zeroizing::new(extra_wif),
            label: Some("Extra".into()),
            chat_secrets: BTreeMap::new(),
        });
        let mut state = AppState::new();
        state.wallet_path = Some(wallet_path.clone());
        let plaintext = zeroize::Zeroizing::new(serde_json::to_vec(&data).unwrap());
        *state.wallet_encrypted.write().await = Some(encrypt_wallet(&plaintext, "pass").unwrap());
        unlock_with_passphrase(&state, "pass", None, 60)
            .await
            .unwrap();
        *state.chat_identity.write().await = Some(extra_address.clone());

        let extra_secret = ensure_chat_secrets(&state, ChatNetwork::Testnet, 1_700_000_111)
            .await
            .unwrap();
        extra_secret.validate().unwrap();
        assert!(state.chat_secrets.read().await.is_empty());
        assert_eq!(
            state.wallet_extra_keys.read().await[0]
                .chat_secrets
                .get(ChatNetwork::Testnet.as_str())
                .map(|secret| secret.profile_id.clone()),
            Some(extra_secret.profile_id.clone())
        );
        let persisted = read_persisted_hot_wallet(&wallet_path, "pass");
        assert_eq!(persisted.version, 6);
        assert!(persisted.chat_secrets.is_empty());
        assert_eq!(
            persisted.extra_keys[0]
                .chat_secrets
                .get(ChatNetwork::Testnet.as_str())
                .map(|secret| secret.profile_id.clone()),
            Some(extra_secret.profile_id.clone())
        );

        *state.chat_identity.write().await = None;
        let primary_secret = ensure_chat_secrets(&state, ChatNetwork::Testnet, 1_700_000_222)
            .await
            .unwrap();
        assert_ne!(primary_secret.profile_id, extra_secret.profile_id);
        assert_eq!(
            state
                .chat_secrets
                .read()
                .await
                .get(ChatNetwork::Testnet.as_str())
                .map(|secret| secret.profile_id.clone()),
            Some(primary_secret.profile_id.clone())
        );
        let persisted = read_persisted_hot_wallet(&wallet_path, "pass");
        assert_eq!(persisted.version, 6);
        assert_eq!(
            persisted.extra_keys[0]
                .chat_secrets
                .get(ChatNetwork::Testnet.as_str())
                .map(|secret| secret.profile_id.clone()),
            Some(extra_secret.profile_id)
        );
        assert_eq!(
            persisted
                .chat_secrets
                .get(ChatNetwork::Testnet.as_str())
                .map(|secret| secret.profile_id.clone()),
            Some(primary_secret.profile_id)
        );
    }

    async fn install_encrypted_state(state: &AppState, data: &HotWalletData, pass: &str) {
        let plaintext = zeroize::Zeroizing::new(serde_json::to_vec(data).unwrap());
        *state.wallet_encrypted.write().await = Some(encrypt_wallet(&plaintext, pass).unwrap());
    }
}
