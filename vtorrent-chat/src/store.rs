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
use crate::model::ChatState;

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
        let state: ChatState = serde_json::from_slice(&plaintext)?;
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
        state.validate()?;
        let plaintext = Zeroizing::new(serde_json::to_vec(state)?);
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
}
