//! Encrypted export of the cold-staking spending key.
//!
//! The spending key is never returned over IPC or HTTP. The backend writes it
//! to a separate encrypted file protected by a dedicated passphrase.

use std::io::Write;
use std::path::Path;

use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::encryption::{decrypt_wallet, encrypt_wallet, EncryptedWallet};
use crate::error::{Result, WalletError};
use crate::wallet::validate_new_passphrase;

pub const SPENDING_KEY_FORMAT_VERSION: u32 = 2;

#[derive(Debug, Serialize, Deserialize)]
struct SpendingKeyFile {
    format_version: u32,
    created_at: u64,
    spending_address: String,
    encrypted: EncryptedWallet,
}

#[derive(Debug, Serialize, Deserialize)]
struct SpendingKeyPlaintext {
    wif: String,
    address: String,
    /// Staking address of the P2CS pair. Absent in format 1.
    #[serde(default)]
    staking_address: Option<String>,
    /// Spend-path locktime. Absent in format 1.
    #[serde(default)]
    locktime: Option<u32>,
}

#[derive(Serialize)]
struct SpendingKeyPlaintextRef<'a> {
    wif: &'a str,
    address: &'a str,
    staking_address: &'a str,
    locktime: u32,
}

/// A decrypted spending-key export.
pub struct SpendingKeyExport {
    pub wif: Zeroizing<String>,
    pub spending_address: String,
    pub staking_address: Option<String>,
    pub locktime: Option<u32>,
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// Encrypt and atomically write the spending key to `path` with mode 0600.
pub fn export_spending_key(
    path: &Path,
    spending_wif: &str,
    spending_address: &str,
    staking_address: &str,
    locktime: u32,
    passphrase: &str,
) -> Result<()> {
    validate_new_passphrase(passphrase)?;
    let plaintext = Zeroizing::new(
        serde_json::to_vec(&SpendingKeyPlaintextRef {
            wif: spending_wif,
            address: spending_address,
            staking_address,
            locktime,
        })
        .map_err(|error| WalletError::Serialization(error.to_string()))?,
    );
    let encrypted = encrypt_wallet(&plaintext, passphrase)?;
    let file = SpendingKeyFile {
        format_version: SPENDING_KEY_FORMAT_VERSION,
        created_at: now(),
        spending_address: spending_address.to_string(),
        encrypted,
    };
    let bytes = Zeroizing::new(
        serde_json::to_vec_pretty(&file)
            .map_err(|error| WalletError::Serialization(error.to_string()))?,
    );

    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let temp = path.with_extension(format!("spending-key.tmp.{}.{}", std::process::id(), nanos));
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

/// Decrypt a spending-key export for offline use.
///
/// Format 1 exports carry only the WIF and spending address; format 2 also
/// carries the staking address and locktime so the P2CS script can be rebuilt.
pub fn load_spending_key(path: &Path, passphrase: &str) -> Result<SpendingKeyExport> {
    let bytes = std::fs::read(path).map_err(|error| WalletError::Io(error.to_string()))?;
    let file: SpendingKeyFile = serde_json::from_slice(&bytes)
        .map_err(|error| WalletError::Serialization(error.to_string()))?;
    if file.format_version == 0 || file.format_version > SPENDING_KEY_FORMAT_VERSION {
        return Err(WalletError::Serialization(
            "unsupported spending-key format".into(),
        ));
    }
    let plaintext = decrypt_wallet(&file.encrypted, passphrase)?;
    let mut key: SpendingKeyPlaintext = serde_json::from_slice(&plaintext)
        .map_err(|error| WalletError::Serialization(error.to_string()))?;
    let wif = Zeroizing::new(std::mem::take(&mut key.wif));
    Ok(SpendingKeyExport {
        wif,
        spending_address: key.address,
        staking_address: key.staking_address,
        locktime: key.locktime,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn export_does_not_replace_existing_file() {
        let dir = std::env::temp_dir().join(format!(
            "vtr-cold-collision-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("key");
        export_spending_key(&path, "first", "address", "staking", 0, "strong-pass").unwrap();
        let original = std::fs::read(&path).unwrap();
        assert!(
            export_spending_key(&path, "second", "address", "staking", 0, "strong-pass").is_err()
        );
        assert_eq!(std::fs::read(&path).unwrap(), original);
        assert_eq!(
            load_spending_key(&path, "strong-pass")
                .unwrap()
                .wif
                .as_str(),
            "first"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn concurrent_exports_do_not_replace_each_other() {
        let dir = std::env::temp_dir().join(format!(
            "vtr-cold-race-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("key");
        let results = std::thread::scope(|scope| {
            let a = scope
                .spawn(|| export_spending_key(&path, "first", "a", "staking", 0, "strong-pass"));
            let b = scope
                .spawn(|| export_spending_key(&path, "second", "b", "staking", 0, "strong-pass"));
            (a.join().unwrap(), b.join().unwrap())
        });
        assert_ne!(results.0.is_ok(), results.1.is_ok());
        let export = load_spending_key(&path, "strong-pass").unwrap();
        let (wif, address) = (&export.wif, &export.spending_address);
        if results.0.is_ok() {
            assert_eq!((wif.as_str(), address.as_str()), ("first", "a"));
        } else {
            assert_eq!((wif.as_str(), address.as_str()), ("second", "b"));
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn export_round_trips_and_rejects_a_wrong_passphrase() {
        let dir = std::env::temp_dir().join(format!(
            "vtr-cold-export-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("wallet.spending-key");
        export_spending_key(
            &path,
            "wif-value",
            "spending-address",
            "staking",
            0,
            "strong-pass",
        )
        .unwrap();
        let export = load_spending_key(&path, "strong-pass").unwrap();
        let (wif, address) = (&export.wif, &export.spending_address);
        assert_eq!(wif.as_str(), "wif-value");
        assert_eq!(address, "spending-address");
        assert!(load_spending_key(&path, "wrong-pass").is_err());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_a_short_export_passphrase() {
        let path = std::env::temp_dir().join("vtr-cold-export-short");
        assert!(export_spending_key(&path, "wif", "address", "staking", 0, "short").is_err());
        assert!(!path.exists());
    }
}
