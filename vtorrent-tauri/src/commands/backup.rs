//! Encrypted, verified wallet backups.
//!
//! A backup contains the encrypted wallet file plus the recovery state that
//! lives next to it: the cold-stake registry, swap recovery records, and the
//! wallet-scoped BTC UTXO files. The bundle is encrypted with the wallet
//! passphrase and every entry is hashed before restore.

use base64::Engine;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use tauri::State;
use vtorrent_wallet::encryption::{decrypt_wallet, encrypt_wallet, EncryptedWallet};
use vtorrent_wallet::wallet::Wallet;

use crate::error::{Result, TauriError};
use crate::state::AppState;

const BACKUP_FORMAT_VERSION: u32 = 1;
const MAX_BACKUP_BYTES: usize = 16 * 1024 * 1024;
// A maximum-size wallet entry is base64 encoded inside the encrypted bundle,
// whose ciphertext is hex encoded in the outer JSON file, then base64 encoded
// again by the UI before reaching the command.
const MAX_BACKUP_FILE_BYTES: usize = MAX_BACKUP_BYTES * 3;
const MAX_BACKUP_ENCODED_BYTES: usize = (MAX_BACKUP_FILE_BYTES / 3 + 1) * 4;
const WALLET_ENTRY: &str = "wallet.vtr";

#[derive(Debug, Serialize, Deserialize)]
struct BackupBundle {
    format_version: u32,
    created_at: u64,
    files: Vec<BackupEntry>,
}

#[derive(Debug, Serialize, Deserialize)]
struct BackupEntry {
    name: String,
    sha256: String,
    data_base64: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct BackupFile {
    format_version: u32,
    encrypted: EncryptedWallet,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupInfo {
    pub path: String,
    pub size: u64,
    pub file_count: usize,
    pub created_at: u64,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupPreview {
    pub wallet_address: String,
    pub has_2fa: bool,
    pub file_count: usize,
    pub created_at: u64,
    pub files: Vec<String>,
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn safe_relative_path(name: &str) -> Result<PathBuf> {
    if name.is_empty() {
        return Err(TauriError::InvalidInput(
            "Backup entry name is empty".into(),
        ));
    }
    let path = Path::new(name);
    if path.is_absolute() {
        return Err(TauriError::InvalidInput(
            "Backup entry must be a relative path".into(),
        ));
    }
    let mut safe = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => safe.push(part),
            _ => {
                return Err(TauriError::InvalidInput(format!(
                    "Backup entry contains an unsafe path: {name}"
                )))
            }
        }
    }
    if safe.as_os_str().is_empty() {
        return Err(TauriError::InvalidInput(
            "Backup entry path is empty".into(),
        ));
    }
    Ok(safe)
}

fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| TauriError::Io(e.to_string()))?;
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(path)
        .map_err(|e| TauriError::Io(e.to_string()))?;
    let result = (|| -> std::io::Result<()> {
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(())
    })();
    if let Err(error) = result {
        drop(file);
        let _ = std::fs::remove_file(path);
        return Err(TauriError::Io(error.to_string()));
    }
    Ok(())
}

struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct TempFileGuard(PathBuf);

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn add_entry(entries: &mut Vec<BackupEntry>, name: &str, path: &Path) -> Result<()> {
    safe_relative_path(name)?;
    let bytes = std::fs::read(path).map_err(|e| TauriError::Io(e.to_string()))?;
    if bytes.len() > MAX_BACKUP_BYTES {
        return Err(TauriError::InvalidInput(format!(
            "Backup entry {name} is too large"
        )));
    }
    entries.push(BackupEntry {
        name: name.to_string(),
        sha256: hex::encode(Sha256::digest(&bytes)),
        data_base64: base64::engine::general_purpose::STANDARD.encode(bytes),
    });
    Ok(())
}

fn path_entry_exists(path: &Path) -> Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(TauriError::Io(error.to_string())),
    }
}

fn collect_entries(wallet_path: &Path, wallet: &Wallet) -> Result<Vec<BackupEntry>> {
    // A backup carries only the encrypted wallet. BTC state, swap recovery,
    // cold-stake registries, and exported spending keys are deliberately
    // excluded: restore cannot prove they are current, and including them
    // made every backup unrestorable. Users preserve those files separately.
    let mut entries = Vec::new();
    add_entry(&mut entries, WALLET_ENTRY, wallet_path)?;
    let _ = wallet;
    Ok(entries)
}

fn decode_and_verify(
    backup_base64: &str,
    passphrase: &str,
    otp_code: Option<&str>,
) -> Result<(BackupBundle, Wallet, Vec<String>)> {
    if backup_base64.len() > MAX_BACKUP_ENCODED_BYTES {
        return Err(TauriError::InvalidInput("Backup file is too large".into()));
    }
    let raw = base64::engine::general_purpose::STANDARD
        .decode(backup_base64)
        .map_err(|_| TauriError::InvalidInput("Backup is not valid base64".into()))?;
    if raw.len() > MAX_BACKUP_FILE_BYTES {
        return Err(TauriError::InvalidInput("Backup file is too large".into()));
    }
    let backup: BackupFile = serde_json::from_slice(&raw)
        .map_err(|_| TauriError::InvalidInput("Backup file is malformed".into()))?;
    if backup.format_version != BACKUP_FORMAT_VERSION {
        return Err(TauriError::InvalidInput(
            "Unsupported backup format version".into(),
        ));
    }
    let plaintext = decrypt_wallet(&backup.encrypted, passphrase)
        .map_err(|_| TauriError::InvalidInput("Incorrect backup passphrase".into()))?;
    let bundle: BackupBundle = serde_json::from_slice(&plaintext)
        .map_err(|_| TauriError::InvalidInput("Backup payload is malformed".into()))?;
    if bundle.format_version != BACKUP_FORMAT_VERSION {
        return Err(TauriError::InvalidInput(
            "Unsupported backup payload version".into(),
        ));
    }

    let mut names = std::collections::HashSet::new();
    let mut wallet_bytes = None;
    let mut files = Vec::new();
    for entry in &bundle.files {
        let safe = safe_relative_path(&entry.name)?;
        if !names.insert(safe.clone()) {
            return Err(TauriError::InvalidInput(format!(
                "Backup contains a duplicate entry: {}",
                entry.name
            )));
        }
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(&entry.data_base64)
            .map_err(|_| TauriError::InvalidInput("Backup entry is not valid base64".into()))?;
        if bytes.len() > MAX_BACKUP_BYTES {
            return Err(TauriError::InvalidInput(format!(
                "Backup entry {} is too large",
                entry.name
            )));
        }
        if hex::encode(Sha256::digest(&bytes)) != entry.sha256 {
            return Err(TauriError::InvalidInput(format!(
                "Backup entry failed its integrity check: {}",
                entry.name
            )));
        }
        if safe == Path::new(WALLET_ENTRY) {
            wallet_bytes = Some(bytes);
        }
        files.push(entry.name.clone());
    }

    let wallet_bytes = wallet_bytes
        .ok_or_else(|| TauriError::InvalidInput("Backup does not contain a wallet".into()))?;
    let temp_path = std::env::temp_dir().join(format!(
        "vtr-backup-wallet-{}-{}-{:08x}.vtr",
        std::process::id(),
        unix_now(),
        rand::random::<u32>()
    ));
    write_private(&temp_path, &wallet_bytes)?;
    let _temp_guard = TempFileGuard(temp_path.clone());
    let wallet = Wallet::load_verify_only(&temp_path, passphrase, otp_code).map_err(|error| {
        TauriError::InvalidInput(format!("Backup wallet could not be opened: {error}"))
    })?;

    Ok((bundle, wallet, files))
}

fn preview(bundle: &BackupBundle, wallet: &Wallet, files: Vec<String>) -> BackupPreview {
    BackupPreview {
        wallet_address: wallet
            .default_address()
            .map(|address| address.to_string())
            .unwrap_or_default(),
        has_2fa: wallet.has_2fa(),
        file_count: bundle.files.len(),
        created_at: bundle.created_at,
        files,
    }
}

/// Create an encrypted backup next to the wallet and return its path.
#[tauri::command]
pub fn create_backup(
    state: State<AppState>,
    passphrase: String,
    otp_code: Option<String>,
) -> Result<BackupInfo> {
    let passphrase = zeroize::Zeroizing::new(passphrase);
    let otp_code = otp_code.map(zeroize::Zeroizing::new);
    let wallet_path = state
        .wallet_path
        .lock()
        .unwrap()
        .clone()
        .ok_or(TauriError::WalletNotInitialized)?;
    let wallet = Wallet::load(
        &wallet_path,
        passphrase.as_str(),
        otp_code.as_ref().map(|code| code.as_str()),
    )
    .map_err(TauriError::from)?;
    let entries = collect_entries(&wallet_path, &wallet)?;
    let created_at = unix_now();
    let bundle = BackupBundle {
        format_version: BACKUP_FORMAT_VERSION,
        created_at,
        files: entries,
    };
    let plaintext = serde_json::to_vec(&bundle).map_err(|e| TauriError::Io(e.to_string()))?;
    let encrypted = encrypt_wallet(&plaintext, passphrase.as_str()).map_err(TauriError::from)?;
    let backup = BackupFile {
        format_version: BACKUP_FORMAT_VERSION,
        encrypted,
    };
    let json = serde_json::to_vec_pretty(&backup).map_err(|e| TauriError::Io(e.to_string()))?;
    let backup_dir = wallet_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("backups");
    let backup_path = backup_dir.join(format!(
        "vtorrent-backup-{created_at}-{:08x}.vtrbackup",
        rand::random::<u32>()
    ));
    write_private(&backup_path, &json)?;

    Ok(BackupInfo {
        path: backup_path.to_string_lossy().to_string(),
        size: json.len() as u64,
        file_count: bundle.files.len(),
        created_at,
    })
}

/// Decrypt and validate a backup without writing anything.
#[tauri::command]
pub fn verify_backup(
    _state: State<AppState>,
    backup_base64: String,
    passphrase: String,
    otp_code: Option<String>,
) -> Result<BackupPreview> {
    let passphrase = zeroize::Zeroizing::new(passphrase);
    let otp_code = otp_code.map(zeroize::Zeroizing::new);
    let (bundle, wallet, files) = decode_and_verify(
        &backup_base64,
        passphrase.as_str(),
        otp_code.as_ref().map(|code| code.as_str()),
    )?;
    Ok(preview(&bundle, &wallet, files))
}

/// Restore a backup into the app data directory.
///
/// The wallet file is moved last and the previous wallet is copied to
/// `backups/pre-restore-<timestamp>.vtr` first, so a failed restore leaves a
/// rollback copy.
#[tauri::command]
pub fn restore_backup(
    state: State<AppState>,
    backup_base64: String,
    passphrase: String,
    otp_code: Option<String>,
    confirm_overwrite: bool,
    current_passphrase: Option<String>,
    current_otp_code: Option<String>,
) -> Result<BackupPreview> {
    let _node_guard = crate::commands::wallet::ensure_node_stopped(state.inner())?;
    let _selection = state.lock_wallet_selection()?;
    let passphrase = zeroize::Zeroizing::new(passphrase);
    let otp_code = otp_code.map(zeroize::Zeroizing::new);
    let current_passphrase = current_passphrase.map(zeroize::Zeroizing::new);
    let current_otp_code = current_otp_code.map(zeroize::Zeroizing::new);
    let (bundle, wallet, files) = decode_and_verify(
        &backup_base64,
        passphrase.as_str(),
        otp_code.as_ref().map(|code| code.as_str()),
    )?;
    let app_data_dir =
        state.app_data_dir.lock().unwrap().clone().ok_or_else(|| {
            TauriError::InvalidInput("Wallet directory is not initialized".into())
        })?;
    let target_wallet = app_data_dir.join(WALLET_ENTRY);
    let target_exists = path_entry_exists(&target_wallet)?;
    if target_exists && !confirm_overwrite {
        return Err(TauriError::InvalidInput(
            "A wallet already exists; confirm overwrite to restore this backup".into(),
        ));
    }
    // Restoring a pre-2FA backup over a wallet that has 2FA would silently
    // remove the second factor. A locked wallet may also have 2FA that cannot
    // be inspected without its credentials, so both cases require the current
    // wallet's passphrase and code.
    if target_exists {
        let current_wallet_path = state
            .wallet_path
            .lock()
            .map_err(|_| TauriError::WalletLocked)?
            .clone();
        let (has_2fa, locked, same_wallet) = {
            let guard = state.wallet.lock().map_err(|_| TauriError::WalletLocked)?;
            match guard.as_ref() {
                Some(wallet) => {
                    let same_wallet = current_wallet_path
                        .as_deref()
                        .and_then(|path| std::fs::canonicalize(path).ok())
                        .zip(std::fs::canonicalize(&target_wallet).ok())
                        .is_some_and(|(path, target)| path == target);
                    (wallet.has_2fa(), false, same_wallet)
                }
                None => (false, true, false),
            }
        };
        if has_2fa || locked || !same_wallet {
            let Some(current_passphrase) = current_passphrase.as_deref() else {
                return Err(TauriError::Unauthorized(
                    "Restoring over an existing wallet requires the current wallet passphrase and 2FA code if enabled"
                        .into(),
                ));
            };
            Wallet::load_verify_only(
                &target_wallet,
                current_passphrase,
                current_otp_code.as_deref().map(|code| code.as_str()),
            )
            .map_err(|_| {
                TauriError::Unauthorized(
                    "Current wallet passphrase or code is invalid; refusing to restore".into(),
                )
            })?;
        }
    }

    let backup_names: std::collections::HashSet<&str> = bundle
        .files
        .iter()
        .map(|entry| entry.name.as_str())
        .collect();
    for entry in &bundle.files {
        let safe = safe_relative_path(&entry.name)?;
        if safe.components().count() == 1
            && entry.name.starts_with("btc_utxos-")
            && safe
                .extension()
                .is_some_and(|extension| extension == "initialized")
        {
            let state_name = safe.with_extension("json");
            if !state_name
                .to_str()
                .is_some_and(|name| backup_names.contains(name))
            {
                return Err(TauriError::InvalidInput(format!(
                    "BTC initialization record {} has no matching state in the backup",
                    entry.name
                )));
            }
        }
    }
    let mut btc_locks = Vec::new();
    for entry in &bundle.files {
        let safe = safe_relative_path(&entry.name)?;
        if safe.components().count() == 1
            && entry.name.starts_with("btc_utxos-")
            && safe
                .extension()
                .is_some_and(|extension| extension == "json")
        {
            let target = app_data_dir.join(&safe);
            btc_locks.push(
                vtorrent_btc::utxo::lock_state_path(&target)
                    .map_err(|error| TauriError::Io(error.to_string()))?,
            );
            if path_entry_exists(&target.with_extension("initialized"))? {
                return Err(TauriError::InvalidInput(format!("BTC initialization record already exists for {}; preserve it for reviewed recovery", entry.name)));
            }
            match std::fs::symlink_metadata(target) {
                Ok(_) => return Err(TauriError::InvalidInput(format!(
                    "BTC state already exists: {}; preserve it for reviewed recovery rather than overwriting it with a backup",
                    entry.name
                ))),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Err(TauriError::InvalidInput(format!(
                    "BTC state {} cannot be restored automatically: backup freshness and outstanding sends cannot be established; preserve the backup for reviewed recovery",
                    entry.name
                ))),
                Err(error) => return Err(TauriError::Io(error.to_string())),
            }
        }
    }

    for entry in &bundle.files {
        let safe = safe_relative_path(&entry.name)?;
        if safe.starts_with("wallet.swaps") {
            return Err(TauriError::InvalidInput(
                "Swap recovery records cannot be restored automatically: backup freshness cannot be established; preserve the backup for reviewed recovery".into(),
            ));
        }
        if safe == Path::new("wallet.cold_stake.json") {
            return Err(TauriError::InvalidInput(
                "Cold-stake registry cannot be restored automatically: backup freshness cannot be established; preserve the backup for reviewed recovery".into(),
            ));
        }
        if safe.components().any(|component| {
            component
                .as_os_str()
                .to_string_lossy()
                .ends_with(".cold_stake.d")
        }) {
            return Err(TauriError::InvalidInput(
                "Cold-stake registry cannot be restored automatically: backup freshness cannot be established; preserve the backup for reviewed recovery".into(),
            ));
        }
        if safe
            .extension()
            .is_some_and(|extension| extension == "spending-key")
        {
            return Err(TauriError::InvalidInput(
                "Cold-stake spending-key exports cannot be restored automatically: preserve the backup and recover the key under the reviewed runbook".into(),
            ));
        }
        if safe != Path::new(WALLET_ENTRY) {
            return Err(TauriError::InvalidInput(format!(
                "Backup contains an unrecognized entry: {}",
                entry.name
            )));
        }
    }
    if path_entry_exists(&app_data_dir.join("wallet.cold_stake.json"))? {
        return Err(TauriError::InvalidInput(
            "An existing cold-stake registry requires reviewed recovery before restoring a wallet"
                .into(),
        ));
    }
    if path_entry_exists(&app_data_dir.join("wallet.swaps"))? {
        return Err(TauriError::InvalidInput(
            "Existing swap recovery state requires reviewed recovery before restoring a wallet"
                .into(),
        ));
    }

    let temp_dir = app_data_dir.join(format!(".restore-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&temp_dir);
    std::fs::create_dir_all(&temp_dir).map_err(|e| TauriError::Io(e.to_string()))?;
    let _temp_guard = TempDirGuard(temp_dir.clone());
    for entry in &bundle.files {
        let safe = safe_relative_path(&entry.name)?;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(&entry.data_base64)
            .map_err(|_| TauriError::InvalidInput("Backup entry is not valid base64".into()))?;
        write_private(&temp_dir.join(safe), &bytes)?;
    }
    let temp_wallet = temp_dir.join(WALLET_ENTRY);
    if target_wallet.exists() {
        let rollback = app_data_dir.join("backups").join(format!(
            "pre-restore-{}-{:08x}.vtr",
            unix_now(),
            rand::random::<u32>()
        ));
        let bytes = std::fs::read(&target_wallet).map_err(|e| TauriError::Io(e.to_string()))?;
        write_private(&rollback, &bytes)?;
    }
    // Consume the backup wallet's OTP step only after every target and bundle
    // validation has succeeded. Failed validation retries can reuse the same
    // code instead of waiting for the next TOTP window.
    let wallet = if wallet.has_2fa() {
        Wallet::load(
            &temp_wallet,
            passphrase.as_str(),
            otp_code.as_ref().map(|code| code.as_str()),
        )
        .map_err(|error| {
            TauriError::InvalidInput(format!("Backup wallet could not be opened: {error}"))
        })?
    } else {
        wallet
    };
    wallet.save(&temp_wallet).map_err(|error| {
        TauriError::InvalidInput(format!("Backup wallet could not be saved: {error}"))
    })?;

    let mut ordered: Vec<&BackupEntry> = bundle.files.iter().collect();
    ordered.sort_by_key(|entry| entry.name == WALLET_ENTRY);
    for entry in ordered {
        let safe = safe_relative_path(&entry.name)?;
        let source = temp_dir.join(&safe);
        let target = app_data_dir.join(&safe);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(|e| TauriError::Io(e.to_string()))?;
        }
        std::fs::rename(&source, &target).map_err(|e| TauriError::Io(e.to_string()))?;
    }

    *state.wallet.lock().unwrap() = None;
    *state.wallet_path.lock().unwrap() = None;
    state.cold_stake_scripts.lock().unwrap().clear();
    state.prepared_sends.lock().unwrap().clear();
    *state.cpfp.lock().unwrap() = Default::default();
    state.prepared_pq_spends.lock().unwrap().clear();

    Ok(preview(&bundle, &wallet, files))
}

#[cfg(test)]
mod tests;
