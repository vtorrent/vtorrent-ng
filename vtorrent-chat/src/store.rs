use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use chacha20poly1305::{
    aead::{Aead, KeyInit, Payload},
    ChaCha20Poly1305, Key, Nonce,
};
use rand::rngs::OsRng;
use rand::RngCore;
use zeroize::Zeroizing;

use crate::error::{ChatError, Result};
use crate::identity::{ChatNetwork, ChatSecrets};
use crate::model::{ChatState, CHAT_STATE_VERSION};

const MAGIC: &[u8; 8] = b"VTRCHAT1";
const NONCE_LEN: usize = 12;
const TAG_LEN: usize = 16;
const STATE_FILE: &str = "state.enc";

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

/// An encrypted per-profile chat store.
pub struct ChatStore {
    state_path: PathBuf,
    network: ChatNetwork,
    profile_id: String,
    key: Zeroizing<[u8; 32]>,
}

impl ChatStore {
    /// Build a store handle for one network and profile. Does not write.
    pub fn new(data_dir: &Path, network: ChatNetwork, secrets: &ChatSecrets) -> Result<Self> {
        secrets.validate()?;
        let profile_id = secrets.profile_id.clone();
        let key = secrets.history_key_bytes()?;
        let state_path = data_dir
            .join("chat")
            .join(network.as_str())
            .join(&profile_id)
            .join(STATE_FILE);
        Ok(Self {
            state_path,
            network,
            profile_id,
            key,
        })
    }

    /// Network this store belongs to.
    pub fn network(&self) -> ChatNetwork {
        self.network
    }

    /// Path of the encrypted state file.
    pub fn path(&self) -> &Path {
        &self.state_path
    }

    /// Whether an encrypted state file exists.
    pub fn exists(&self) -> bool {
        self.state_path.is_file()
    }

    /// Load state, or return a fresh disabled state when the file is missing.
    pub fn load(&self, now: u64) -> Result<ChatState> {
        let bytes = match fs::read(&self.state_path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(ChatState::new(&self.profile_id, now));
            }
            Err(error) => return Err(error.into()),
        };
        if bytes.len() < MAGIC.len() + NONCE_LEN + TAG_LEN {
            return Err(ChatError::Corrupt("chat store is too short".into()));
        }
        if &bytes[..MAGIC.len()] != MAGIC {
            return Err(ChatError::Corrupt("chat store has a bad header".into()));
        }
        let nonce_start = MAGIC.len();
        let ciphertext_start = nonce_start + NONCE_LEN;
        let nonce = Nonce::from_slice(&bytes[nonce_start..ciphertext_start]);
        let cipher = ChaCha20Poly1305::new(Key::from_slice(&*self.key));
        let aad = self.aad();
        let plaintext = Zeroizing::new(
            cipher
                .decrypt(
                    nonce,
                    Payload {
                        msg: &bytes[ciphertext_start..],
                        aad: &aad,
                    },
                )
                .map_err(|_| ChatError::Corrupt("chat store authentication failed".into()))?,
        );
        let mut state: ChatState = serde_json::from_slice(&plaintext)?;
        if state.version == 1 {
            state.migrate_v1();
        } else if state.version == 2 {
            state.migrate_v2();
        }
        state.validate()?;
        if state.profile_id != self.profile_id {
            return Err(ChatError::Corrupt("chat profile id mismatch".into()));
        }
        Ok(state)
    }

    /// Encrypt and atomically replace the state file.
    pub fn save(&self, state: &ChatState) -> Result<()> {
        if state.profile_id != self.profile_id {
            return Err(ChatError::Corrupt("chat profile id mismatch".into()));
        }
        if state.version != CHAT_STATE_VERSION {
            return Err(ChatError::Corrupt(format!(
                "unsupported chat state version {}",
                state.version
            )));
        }
        let mut state = state.clone();
        state.enforce_retention();
        state.validate()?;
        let plaintext = Zeroizing::new(serde_json::to_vec(&state)?);
        let mut nonce_bytes = [0u8; NONCE_LEN];
        OsRng.fill_bytes(&mut nonce_bytes);
        let nonce = Nonce::from_slice(&nonce_bytes);
        let cipher = ChaCha20Poly1305::new(Key::from_slice(&*self.key));
        let aad = self.aad();
        let ciphertext = cipher
            .encrypt(
                nonce,
                Payload {
                    msg: &plaintext,
                    aad: &aad,
                },
            )
            .map_err(|_| ChatError::Corrupt("chat store encryption failed".into()))?;

        let profile_dir = self
            .state_path
            .parent()
            .ok_or_else(|| ChatError::Corrupt("chat store has no parent".into()))?;
        let network_dir = profile_dir
            .parent()
            .ok_or_else(|| ChatError::Corrupt("chat network directory is missing".into()))?;
        let chat_dir = network_dir
            .parent()
            .ok_or_else(|| ChatError::Corrupt("chat root directory is missing".into()))?;
        ensure_private_dir(chat_dir, true)?;
        ensure_private_dir(network_dir, true)?;
        ensure_private_dir(profile_dir, false)?;

        let temp_path = self.state_path.with_extension(format!(
            "tmp.{}.{}",
            std::process::id(),
            NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
        ));
        let result = (|| -> Result<()> {
            let mut options = OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let mut file = options.open(&temp_path)?;
            file.write_all(MAGIC)?;
            file.write_all(&nonce_bytes)?;
            file.write_all(&ciphertext)?;
            file.sync_all()?;
            fs::rename(&temp_path, &self.state_path)?;
            set_file_permissions(&self.state_path)?;
            #[cfg(unix)]
            {
                File::open(profile_dir)?.sync_all()?;
            }
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(&temp_path);
        }
        result
    }

    fn aad(&self) -> Vec<u8> {
        format!(
            "vtorrent-chat-store-v1\n{}\n{}",
            self.network.as_str(),
            self.profile_id
        )
        .into_bytes()
    }
}

/// List profile IDs with an encrypted state file for a network.
pub fn existing_profiles(data_dir: &Path, network: ChatNetwork) -> Result<Vec<String>> {
    let root = data_dir.join("chat").join(network.as_str());
    let entries = match fs::read_dir(&root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    let mut profiles = Vec::new();
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        let metadata = fs::symlink_metadata(&path)?;
        if !metadata.file_type().is_dir() {
            continue;
        }
        let state_path = path.join(STATE_FILE);
        let state_metadata = match fs::symlink_metadata(&state_path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        if !state_metadata.file_type().is_file() {
            continue;
        }
        if let Some(name) = entry.file_name().to_str() {
            profiles.push(name.to_string());
        }
    }
    profiles.sort();
    Ok(profiles)
}

fn ensure_private_dir(path: &Path, enforce_existing: bool) -> Result<()> {
    if !path.exists() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            fs::DirBuilder::new().mode(0o700).create(path)?;
        }
        #[cfg(not(unix))]
        {
            fs::create_dir_all(path)?;
        }
    }
    if enforce_existing {
        set_dir_permissions(path)?;
    }
    Ok(())
}

#[cfg(unix)]
fn set_dir_permissions(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

#[cfg(not(unix))]
fn set_dir_permissions(_path: &Path) -> Result<()> {
    Ok(())
}

#[cfg(unix)]
fn set_file_permissions(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    Ok(())
}

#[cfg(not(unix))]
fn set_file_permissions(_path: &Path) -> Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::tests::test_secrets;
    use crate::model::{
        ChatContact, ChatState, DeliveryState, Direction, StoredMessage, CHAT_STATE_VERSION,
        MAX_MESSAGES_PER_CONTACT, MAX_STORED_BODY_BYTES,
    };
    use crate::structured::MagnetCard;

    fn stored_contact(signing_key_byte: u8) -> ChatContact {
        ChatContact {
            signing_key: hex::encode([signing_key_byte; 33]),
            noise_key: hex::encode([0x33; 32]),
            overlay_node_id: None,
            endpoint: None,
            endpoint_confirmed: true,
            alias: Some("Alice".into()),
            invitation_digest: hex::encode([0x44; 32]),
            added_at: 1,
            invitation_token: None,
            outgoing_request: false,
            incoming_request: false,
            accepted_incoming: false,
            accepted_outgoing: false,
            request_id: None,
            outgoing_request_id: None,
            muted: false,
            presence_enabled: false,
            last_seen_at: None,
            verified_address: None,
            verified_at: None,
        }
    }

    fn stored_message(contact_key: &str, index: u64, body: &str, timestamp: u64) -> StoredMessage {
        let mut id = [0u8; 16];
        id[..8].copy_from_slice(&index.to_be_bytes());
        StoredMessage {
            message_id: hex::encode(id),
            contact_signing_key: contact_key.to_string(),
            direction: Direction::Outgoing,
            body: body.to_string(),
            timestamp,
            state: DeliveryState::Pending,
            attempts: 0,
            next_retry_at: None,
            created_at: timestamp,
            updated_at: timestamp,
            thread: None,
            magnet: None,
        }
    }

    fn write_v1_state_file(store: &ChatStore, secrets: &ChatSecrets, plaintext: &[u8]) {
        let key = secrets.history_key_bytes().unwrap();
        let cipher = ChaCha20Poly1305::new(Key::from_slice(&*key));
        let mut nonce_bytes = [0u8; NONCE_LEN];
        OsRng.fill_bytes(&mut nonce_bytes);
        let nonce = Nonce::from_slice(&nonce_bytes);
        let aad = store.aad();
        let ciphertext = cipher
            .encrypt(
                nonce,
                Payload {
                    msg: plaintext,
                    aad: &aad,
                },
            )
            .unwrap();
        fs::create_dir_all(store.path().parent().unwrap()).unwrap();
        let mut bytes = Vec::new();
        bytes.extend_from_slice(MAGIC);
        bytes.extend_from_slice(&nonce_bytes);
        bytes.extend_from_slice(&ciphertext);
        fs::write(store.path(), bytes).unwrap();
        set_file_permissions(store.path()).unwrap();
    }

    fn decrypt_state_json(store: &ChatStore, secrets: &ChatSecrets) -> serde_json::Value {
        let bytes = fs::read(store.path()).unwrap();
        assert_eq!(&bytes[..MAGIC.len()], MAGIC);
        let nonce_start = MAGIC.len();
        let ciphertext_start = nonce_start + NONCE_LEN;
        let nonce = Nonce::from_slice(&bytes[nonce_start..ciphertext_start]);
        let key = secrets.history_key_bytes().unwrap();
        let cipher = ChaCha20Poly1305::new(Key::from_slice(&*key));
        let aad = store.aad();
        let plaintext = cipher
            .decrypt(
                nonce,
                Payload {
                    msg: &bytes[ciphertext_start..],
                    aad: &aad,
                },
            )
            .unwrap();
        serde_json::from_slice(&plaintext).unwrap()
    }

    #[test]
    fn store_round_trips_and_rejects_a_wrong_key() {
        let dir = tempfile::tempdir().unwrap();
        let secrets = test_secrets();
        let store = ChatStore::new(dir.path(), ChatNetwork::Testnet, &secrets).unwrap();
        let mut state = ChatState::new(&secrets.profile_id, 100);
        state.enabled = true;
        store.save(&state).unwrap();
        assert!(store.load(101).unwrap().enabled);

        let wrong = ChatSecrets::from_parts([0x11; 16], [9; 32], [9; 32], [9; 32], 100);
        let wrong_store = ChatStore::new(dir.path(), ChatNetwork::Testnet, &wrong).unwrap();
        assert!(wrong_store.load(101).is_err());
    }

    #[test]
    fn store_is_isolated_by_network_and_profile() {
        let dir = tempfile::tempdir().unwrap();
        let secrets = test_secrets();
        let testnet = ChatStore::new(dir.path(), ChatNetwork::Testnet, &secrets).unwrap();
        testnet
            .save(&ChatState::new(&secrets.profile_id, 1))
            .unwrap();
        let mainnet = ChatStore::new(dir.path(), ChatNetwork::Mainnet, &secrets).unwrap();
        assert!(!mainnet.exists());
        assert_eq!(
            existing_profiles(dir.path(), ChatNetwork::Testnet).unwrap(),
            vec![secrets.profile_id.clone()]
        );
        assert!(existing_profiles(dir.path(), ChatNetwork::Mainnet)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn store_rejects_truncated_and_corrupt_files() {
        let dir = tempfile::tempdir().unwrap();
        let secrets = test_secrets();
        let store = ChatStore::new(dir.path(), ChatNetwork::Testnet, &secrets).unwrap();
        store.save(&ChatState::new(&secrets.profile_id, 1)).unwrap();

        let path = store.path().to_path_buf();
        let original = std::fs::read(&path).unwrap();
        std::fs::write(&path, &original[..original.len() - 1]).unwrap();
        assert!(store.load(2).is_err());

        let mut corrupt = original.clone();
        let last = corrupt.len() - 1;
        corrupt[last] ^= 0xff;
        std::fs::write(&path, &corrupt).unwrap();
        assert!(store.load(2).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn store_files_are_owner_only() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let secrets = test_secrets();
        let store = ChatStore::new(dir.path(), ChatNetwork::Testnet, &secrets).unwrap();
        store.save(&ChatState::new(&secrets.profile_id, 1)).unwrap();
        let profile_dir = store.path().parent().unwrap();
        let network_dir = profile_dir.parent().unwrap();
        let chat_dir = network_dir.parent().unwrap();
        let file_mode = std::fs::metadata(store.path())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        let profile_mode = std::fs::metadata(profile_dir).unwrap().permissions().mode() & 0o777;
        let network_mode = std::fs::metadata(network_dir).unwrap().permissions().mode() & 0o777;
        let chat_mode = std::fs::metadata(chat_dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(file_mode, 0o600);
        assert_eq!(profile_mode, 0o700);
        assert_eq!(network_mode, 0o700);
        assert_eq!(chat_mode, 0o700);
    }

    #[cfg(unix)]
    #[test]
    fn failed_save_keeps_the_previous_state() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let secrets = test_secrets();
        let store = ChatStore::new(dir.path(), ChatNetwork::Testnet, &secrets).unwrap();
        let mut state = ChatState::new(&secrets.profile_id, 1);
        state.enabled = true;
        store.save(&state).unwrap();

        let profile_dir = store.path().parent().unwrap().to_path_buf();
        std::fs::set_permissions(&profile_dir, std::fs::Permissions::from_mode(0o500)).unwrap();
        state.enabled = false;
        assert!(store.save(&state).is_err());
        std::fs::set_permissions(&profile_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(store.load(2).unwrap().enabled);
    }

    #[test]
    fn existing_profiles_lists_only_store_directories() {
        let dir = tempfile::tempdir().unwrap();
        let secrets = test_secrets();
        let store = ChatStore::new(dir.path(), ChatNetwork::Testnet, &secrets).unwrap();
        store.save(&ChatState::new(&secrets.profile_id, 1)).unwrap();

        let stray = dir
            .path()
            .join("chat")
            .join(ChatNetwork::Testnet.as_str())
            .join("stray");
        std::fs::create_dir_all(&stray).unwrap();
        assert_eq!(
            existing_profiles(dir.path(), ChatNetwork::Testnet).unwrap(),
            vec![secrets.profile_id]
        );
        assert!(existing_profiles(dir.path(), ChatNetwork::Regtest)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn v1_state_migrates_to_v3_preserving_contacts_blocks_and_invitation() {
        let dir = tempfile::tempdir().unwrap();
        let secrets = test_secrets();
        let store = ChatStore::new(dir.path(), ChatNetwork::Testnet, &secrets).unwrap();
        let token = "ab".repeat(32);
        let contact_key = hex::encode([0x55u8; 33]);
        let noise_key = hex::encode([0x33u8; 32]);
        let overlay_node_id = hex::encode([0x77u8; 32]);
        let invitation_digest = hex::encode([0x44u8; 32]);
        let block_key = hex::encode([0x66u8; 33]);
        let v1 = serde_json::json!({
            "version": 1,
            "enabled": true,
            "profile_id": secrets.profile_id.clone(),
            "invitation": {
                "token": token.clone(),
                "issued_at": 1_000,
                "expires_at": 4_600,
            },
            "contacts": [{
                "signing_key": contact_key.clone(),
                "noise_key": noise_key.clone(),
                "overlay_node_id": overlay_node_id.clone(),
                "endpoint": "127.0.0.1:22526",
                "alias": "Alice",
                "invitation_digest": invitation_digest.clone(),
                "added_at": 1_500,
            }],
            "blocks": [{
                "signing_key": block_key.clone(),
                "blocked_at": 1_600,
            }],
            "created_at": 900,
            "updated_at": 1_700,
        });
        let plaintext = serde_json::to_vec(&v1).unwrap();
        write_v1_state_file(&store, &secrets, &plaintext);
        let before = fs::read(store.path()).unwrap();

        let state = store.load(2_000).unwrap();
        assert_eq!(fs::read(store.path()).unwrap(), before);
        assert_eq!(state.version, CHAT_STATE_VERSION);
        assert_eq!(state.version, 3);
        assert!(state.enabled);
        assert_eq!(state.profile_id, secrets.profile_id);
        let invitation = state.invitation.as_ref().unwrap();
        assert_eq!(invitation.token, token);
        assert_eq!(invitation.issued_at, 1_000);
        assert_eq!(invitation.expires_at, 4_600);
        assert_eq!(invitation.redeemed_by, None);
        assert_eq!(invitation.redeemed_at, None);
        assert_eq!(state.contacts.len(), 1);
        let contact = &state.contacts[0];
        assert_eq!(contact.signing_key, contact_key);
        assert_eq!(contact.noise_key, noise_key);
        assert_eq!(
            contact.overlay_node_id.as_deref(),
            Some(overlay_node_id.as_str())
        );
        assert_eq!(contact.endpoint.as_deref(), Some("127.0.0.1:22526"));
        assert_eq!(contact.alias.as_deref(), Some("Alice"));
        assert_eq!(contact.invitation_digest, invitation_digest);
        assert_eq!(contact.added_at, 1_500);
        assert_eq!(contact.invitation_token, None);
        assert!(!contact.outgoing_request);
        assert!(!contact.incoming_request);
        assert!(!contact.accepted_incoming);
        assert!(!contact.accepted_outgoing);
        assert_eq!(contact.request_id, None);
        assert!(!contact.muted);
        assert!(!contact.presence_enabled);
        assert_eq!(contact.last_seen_at, None);
        assert_eq!(contact.verified_address, None);
        assert_eq!(contact.verified_at, None);
        assert_eq!(state.blocks.len(), 1);
        assert_eq!(state.blocks[0].signing_key, block_key);
        assert_eq!(state.blocks[0].blocked_at, 1_600);
        assert!(state.messages.is_empty());
        assert!(state.seen.is_empty());

        store.save(&state).unwrap();
        let persisted = decrypt_state_json(&store, &secrets);
        assert_eq!(persisted["version"].as_u64(), Some(3));
        let reloaded = store.load(2_001).unwrap();
        assert_eq!(reloaded.version, 3);
        assert_eq!(reloaded.contacts[0].signing_key, contact_key);
        assert_eq!(reloaded.blocks[0].signing_key, block_key);
        assert_eq!(reloaded.invitation.as_ref().unwrap().token, token);
    }

    #[test]
    fn invitation_token_is_encrypted_and_redacted() {
        let dir = tempfile::tempdir().unwrap();
        let secrets = test_secrets();
        let store = ChatStore::new(dir.path(), ChatNetwork::Testnet, &secrets).unwrap();
        let token = "cd".repeat(32);
        let mut state = ChatState::new(&secrets.profile_id, 100);
        let mut contact = stored_contact(0x55);
        contact.invitation_token = Some(token.clone());
        state.contacts.push(contact);
        store.save(&state).unwrap();

        let raw = fs::read(store.path()).unwrap();
        assert!(!raw
            .windows(token.len())
            .any(|window| window == token.as_bytes()));
        let token_bytes = hex::decode(&token).unwrap();
        assert!(!raw
            .windows(token_bytes.len())
            .any(|window| window == token_bytes.as_slice()));

        let decrypted = decrypt_state_json(&store, &secrets);
        assert_eq!(decrypted["contacts"][0]["invitation_token"], token);

        let debug = format!("{state:?}");
        assert!(!debug.contains(&token));
        assert!(debug.contains("\"[REDACTED]\""));
        let contact_debug = format!("{:?}", state.contacts[0]);
        assert!(!contact_debug.contains(&token));
        assert!(contact_debug.contains("\"[REDACTED]\""));

        let loaded = store.load(101).unwrap();
        assert_eq!(
            loaded.contacts[0].invitation_token.as_deref(),
            Some(token.as_str())
        );
    }

    #[test]
    fn save_requires_version_three_and_applies_retention() {
        let dir = tempfile::tempdir().unwrap();
        let secrets = test_secrets();
        let store = ChatStore::new(dir.path(), ChatNetwork::Testnet, &secrets).unwrap();

        let mut v2 = ChatState::new(&secrets.profile_id, 100);
        v2.version = 2;
        assert!(store.save(&v2).is_err());
        assert!(!store.exists());

        let mut state = ChatState::new(&secrets.profile_id, 100);
        state.updated_at = 1_000_000;
        let contact_key = hex::encode([0x55u8; 33]);
        for index in 0..(MAX_MESSAGES_PER_CONTACT + 10) {
            state.messages.push(stored_message(
                &contact_key,
                index as u64,
                "x",
                index as u64,
            ));
        }
        store.save(&state).unwrap();
        assert_eq!(state.messages.len(), MAX_MESSAGES_PER_CONTACT + 10);
        let loaded = store.load(101).unwrap();
        assert_eq!(loaded.messages.len(), MAX_MESSAGES_PER_CONTACT);
        assert_eq!(loaded.messages.first().unwrap().timestamp, 10);
    }

    #[test]
    fn migration_rejects_unknown_store_version() {
        let dir = tempfile::tempdir().unwrap();
        let secrets = test_secrets();
        let store = ChatStore::new(dir.path(), ChatNetwork::Testnet, &secrets).unwrap();
        let mut state = ChatState::new(&secrets.profile_id, 1_000);
        state.version = 4;
        let plaintext = serde_json::to_vec(&state).unwrap();
        write_v1_state_file(&store, &secrets, &plaintext);
        assert!(store.load(1_001).is_err());
    }

    #[test]
    fn v2_state_migrates_to_v3_preserving_data() {
        let dir = tempfile::tempdir().unwrap();
        let secrets = test_secrets();
        let store = ChatStore::new(dir.path(), ChatNetwork::Testnet, &secrets).unwrap();
        let contact_key = hex::encode([0x55u8; 33]);
        let noise_key = hex::encode([0x33u8; 32]);
        let invitation_digest = hex::encode([0x44u8; 32]);
        let message_id = hex::encode([0x01u8; 16]);
        let body = "hello v2";

        let v2 = serde_json::json!({
            "version": 2,
            "enabled": true,
            "profile_id": secrets.profile_id.clone(),
            "contacts": [{
                "signing_key": contact_key.clone(),
                "noise_key": noise_key.clone(),
                "overlay_node_id": null,
                "endpoint": null,
                "endpoint_confirmed": true,
                "alias": "Alice",
                "invitation_digest": invitation_digest.clone(),
                "added_at": 1,
                "invitation_token": null,
                "outgoing_request": false,
                "incoming_request": false,
                "accepted_incoming": false,
                "accepted_outgoing": false,
                "request_id": null,
                "outgoing_request_id": null,
                "muted": false,
                "presence_enabled": false,
                "last_seen_at": null,
                "verified_address": null,
                "verified_at": null,
            }],
            "blocks": [],
            "messages": [{
                "message_id": message_id.clone(),
                "contact_signing_key": contact_key.clone(),
                "direction": "incoming",
                "body": body,
                "timestamp": 1_000,
                "state": "delivered",
                "attempts": 0,
                "next_retry_at": null,
                "created_at": 1_000,
                "updated_at": 1_000,
            }],
            "seen": [{
                "message_id": message_id.clone(),
                "contact_signing_key": contact_key.clone(),
                "seen_at": 1_000,
            }],
            "seen_proofs": [],
            "invitation": {
                "token": "ab".repeat(32),
                "issued_at": 1,
                "expires_at": 2,
                "redeemed_by": null,
                "redeemed_at": null,
            },
            "created_at": 900,
            "updated_at": 1_000,
        });
        let plaintext = serde_json::to_vec(&v2).unwrap();
        write_v1_state_file(&store, &secrets, &plaintext);

        let state = store.load(2_000).unwrap();
        assert_eq!(state.version, CHAT_STATE_VERSION);
        assert_eq!(state.version, 3);
        assert_eq!(state.contacts.len(), 1);
        assert_eq!(state.contacts[0].signing_key, contact_key);
        assert_eq!(state.messages.len(), 1);
        let message = &state.messages[0];
        assert_eq!(message.message_id, message_id);
        assert_eq!(message.body, body);
        assert!(message.thread.is_none());
        assert!(message.magnet.is_none());
        assert_eq!(state.seen.len(), 1);
        assert_eq!(state.seen[0].message_id, message_id);

        store.save(&state).unwrap();
        let persisted = decrypt_state_json(&store, &secrets);
        assert_eq!(persisted["version"].as_u64(), Some(3));
    }

    #[test]
    fn structured_payload_bytes_count_toward_retention() {
        let dir = tempfile::tempdir().unwrap();
        let secrets = test_secrets();
        let store = ChatStore::new(dir.path(), ChatNetwork::Testnet, &secrets).unwrap();
        let hash = "ab".repeat(20);
        let magnet = MagnetCard {
            info_hash: hash.clone(),
            name: "x".to_string(),
            total_size: None,
            magnet: format!("magnet:?xt=urn:btih:{hash}&dn=x"),
        };

        let mut state = ChatState::new(&secrets.profile_id, 1);
        state.updated_at = 1_000_000;

        // Large text keeps each structured message near MAX_MESSAGE_BODY so the
        // byte cap, not the count cap, is the binding constraint.
        let text = "x".repeat(7_000);
        let mut index = 0u64;
        let mut timestamp = 0u64;
        for contact_byte in 0..3u8 {
            let contact_key = hex::encode([0x40 + contact_byte; 33]);
            for _ in 0..MAX_MESSAGES_PER_CONTACT {
                let mut message = stored_message(&contact_key, index, "", timestamp);
                message.body = text.clone();
                message.magnet = Some(magnet.clone());
                state.messages.push(message);
                index += 1;
                timestamp += 1;
            }
        }
        assert_eq!(state.messages.len(), MAX_MESSAGES_PER_CONTACT * 3);
        let total: usize = state
            .messages
            .iter()
            .map(|message| message.storage_size())
            .sum();
        assert!(total > MAX_STORED_BODY_BYTES);

        store.save(&state).unwrap();
        let loaded = store.load(1_000_001).unwrap();
        let total: usize = loaded
            .messages
            .iter()
            .map(|message| message.storage_size())
            .sum();
        assert!(total <= MAX_STORED_BODY_BYTES);
        assert!(loaded.messages.len() < MAX_MESSAGES_PER_CONTACT * 3);
        assert_eq!(loaded.messages.last().unwrap().timestamp, timestamp - 1);
        assert!(loaded.messages.first().unwrap().timestamp > 0);
    }
}
