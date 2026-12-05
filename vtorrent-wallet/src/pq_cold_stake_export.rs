//! Encrypted export of a PQ cold-staking spending seed.
//!
//! The spending seed is never returned over IPC or HTTP. The backend writes it
//! to a separate encrypted file protected by a dedicated passphrase.

use std::io::Write;
use std::path::Path;

use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::encryption::{decrypt_wallet, encrypt_wallet, EncryptedWallet};
use crate::error::{Result, WalletError};
use crate::wallet::validate_new_passphrase;

pub const PQ_SPENDING_KEY_FORMAT_VERSION: u32 = 1;

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PqSpendingKeyFile {
    format_version: u32,
    created_at: u64,
    spending_address: String,
    encrypted: EncryptedWallet,
}

#[derive(Serialize)]
struct PqSpendingKeyPlaintextRef<'a> {
    seed: &'a str,
    address: &'a str,
    staking_address: &'a str,
    locktime: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PqSpendingKeyPlaintext {
    seed: Zeroizing<String>,
    address: String,
    staking_address: String,
    locktime: u32,
}

/// A decrypted PQ spending-key export.
pub struct PqSpendingKeyExport {
    pub seed: Zeroizing<String>,
    pub spending_address: String,
    pub staking_address: String,
    pub locktime: u32,
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// Encrypt and atomically write the spending seed to `path` with mode 0600.
pub fn export_pq_spending_key(
    path: &Path,
    spending_seed_hex: &str,
    spending_address: &str,
    staking_address: &str,
    locktime: u32,
    passphrase: &str,
) -> Result<()> {
    validate_new_passphrase(passphrase)?;
    let plaintext = Zeroizing::new(
        serde_json::to_vec(&PqSpendingKeyPlaintextRef {
            seed: spending_seed_hex,
            address: spending_address,
            staking_address,
            locktime,
        })
        .map_err(|error| WalletError::Serialization(error.to_string()))?,
    );
    let encrypted = encrypt_wallet(&plaintext, passphrase)?;
    let file = PqSpendingKeyFile {
        format_version: PQ_SPENDING_KEY_FORMAT_VERSION,
        created_at: now(),
        spending_address: spending_address.to_string(),
        encrypted,
    };
    let bytes = Zeroizing::new(
        serde_json::to_vec_pretty(&file)
            .map_err(|error| WalletError::Serialization(error.to_string()))?,
    );

    let temp = crate::atomic_file::temp_path(path, "pq-spending-key.tmp");
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut output = options
        .open(&temp)
        .map_err(|error| WalletError::Io(error.to_string()))?;
    if let Err(error) = output.write_all(&bytes).and_then(|()| output.sync_all()) {
        drop(output);
        let _ = std::fs::remove_file(&temp);
        return Err(WalletError::Io(error.to_string()));
    }
    drop(output);
    if let Err(error) = std::fs::hard_link(&temp, path) {
        let _ = std::fs::remove_file(&temp);
        return Err(WalletError::Io(error.to_string()));
    }
    std::fs::remove_file(&temp).map_err(|error| WalletError::Io(error.to_string()))?;
    if let Some(parent) = path.parent() {
        if let Ok(directory) = std::fs::File::open(parent) {
            let _ = directory.sync_all();
        }
    }
    Ok(())
}

/// Decrypt a PQ spending-key export for offline use.
pub fn load_pq_spending_key(path: &Path, passphrase: &str) -> Result<PqSpendingKeyExport> {
    let bytes = std::fs::read(path).map_err(|error| WalletError::Io(error.to_string()))?;
    let file: PqSpendingKeyFile = serde_json::from_slice(&bytes)
        .map_err(|error| WalletError::Serialization(error.to_string()))?;
    if file.format_version == 0 || file.format_version > PQ_SPENDING_KEY_FORMAT_VERSION {
        return Err(WalletError::Serialization(
            "unsupported PQ spending-key format".into(),
        ));
    }
    let plaintext = decrypt_wallet(&file.encrypted, passphrase)?;
    let key: PqSpendingKeyPlaintext = serde_json::from_slice(&plaintext)
        .map_err(|error| WalletError::Serialization(error.to_string()))?;
    Ok(PqSpendingKeyExport {
        seed: key.seed,
        spending_address: key.address,
        staking_address: key.staking_address,
        locktime: key.locktime,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    struct DebugProbe<T>(std::marker::PhantomData<T>);
    trait NotDebug {
        const IS_DEBUG: bool = false;
    }
    impl<T> NotDebug for DebugProbe<T> {}
    impl<T: std::fmt::Debug> DebugProbe<T> {
        const IS_DEBUG: bool = true;
    }

    macro_rules! probe_is_debug {
        ($ty:ty) => {
            DebugProbe::<$ty>::IS_DEBUG
        };
    }

    #[test]
    fn plaintext_does_not_implement_debug() {
        #[derive(Debug)]
        struct DebugType;
        struct PlainType;
        assert!(std::hint::black_box(probe_is_debug!(DebugType)));
        assert!(!std::hint::black_box(probe_is_debug!(PlainType)));
        assert!(!std::hint::black_box(probe_is_debug!(
            PqSpendingKeyPlaintext
        )));
        assert!(!std::hint::black_box(probe_is_debug!(
            PqSpendingKeyPlaintextRef<'_>
        )));
    }

    fn temp_path(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "vtr-pq-cold-{}-{}-{}",
            name,
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("spending-key")
    }

    #[test]
    fn pq_export_round_trips_and_rejects_a_wrong_passphrase() {
        let path = temp_path("roundtrip");
        let seed = hex::encode([7u8; 32]);
        export_pq_spending_key(&path, &seed, "Qspending", "Qstaking", 42, "strong-pass").unwrap();
        let export = load_pq_spending_key(&path, "strong-pass").unwrap();
        assert_eq!(export.seed.as_str(), seed);
        assert_eq!(export.spending_address, "Qspending");
        assert_eq!(export.staking_address, "Qstaking");
        assert_eq!(export.locktime, 42);
        assert!(load_pq_spending_key(&path, "wrong-pass").is_err());
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn pq_export_does_not_replace_existing_file() {
        let path = temp_path("collision");
        export_pq_spending_key(&path, &hex::encode([1u8; 32]), "a", "s", 0, "strong-pass").unwrap();
        let original = std::fs::read(&path).unwrap();
        assert!(
            export_pq_spending_key(&path, &hex::encode([2u8; 32]), "b", "s", 0, "strong-pass")
                .is_err()
        );
        assert_eq!(std::fs::read(&path).unwrap(), original);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn pq_export_rejects_a_short_export_passphrase() {
        let path = temp_path("short");
        assert!(
            export_pq_spending_key(&path, &hex::encode([3u8; 32]), "a", "s", 0, "short").is_err()
        );
        assert!(!path.exists());
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn pq_export_sets_0600_on_unix() {
        use std::os::unix::fs::PermissionsExt;
        let path = temp_path("mode");
        export_pq_spending_key(&path, &hex::encode([4u8; 32]), "a", "s", 0, "strong-pass").unwrap();
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }
}
