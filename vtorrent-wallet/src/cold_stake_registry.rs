//! Durable registry of cold-stake script hashes and public scriptPubKeys.
//!
//! Only the public script hash and optional scriptPubKey bytes are persisted,
//! never the spending key. The registry lets `fund_cold_stake` and wallet
//! history recognize a script generated before a node restart without keeping
//! the cold key on the node.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

static REGISTRY_LOCK: Mutex<()> = Mutex::new(());
static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);
const MAX_SCRIPT_LEN: u64 = 1024;

/// Registry file next to the encrypted wallet.
pub fn registry_path(wallet_path: &Path) -> PathBuf {
    wallet_path.with_extension("cold_stake.json")
}

/// Append-only directory that makes concurrent registrations safe across
/// processes. Each hash is a separate file, so one writer cannot overwrite
/// another writer's read-modify-write of the JSON snapshot.
pub fn registry_dir(wallet_path: &Path) -> PathBuf {
    wallet_path.with_extension("cold_stake.d")
}

fn open_nofollow(path: &Path) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    options.open(path)
}

fn read_regular_nofollow(path: &Path) -> std::io::Result<Vec<u8>> {
    let mut file = open_nofollow(path)?;
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "cold-stake registry file is not a regular file",
        ));
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn load_strict(wallet_path: &Path) -> std::io::Result<Vec<String>> {
    let mut hashes = match read_regular_nofollow(&registry_path(wallet_path)) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(error),
    }?;
    for hash in load_dir(wallet_path)? {
        if !hashes.iter().any(|existing| existing == &hash) {
            hashes.push(hash);
        }
    }
    Ok(hashes)
}

fn load_dir(wallet_path: &Path) -> std::io::Result<Vec<String>> {
    let dir = registry_dir(wallet_path);
    match std::fs::symlink_metadata(&dir) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "cold-stake registry path is not a directory",
            ));
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    }
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut hashes = Vec::new();
    for entry in entries {
        let entry = entry?;
        let file_type = entry.file_type()?;
        if !file_type.is_file() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if name.len() != 40 || !name.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            continue;
        }
        hashes.push(name);
    }
    hashes.sort();
    Ok(hashes)
}

/// Load the registered script hashes.
///
/// A malformed registry is treated as empty for read-only checks; `add`
/// refuses to overwrite it so a corrupt file cannot silently discard hashes.
pub fn load(wallet_path: &Path) -> Vec<String> {
    load_strict(wallet_path).unwrap_or_default()
}

fn ensure_registry_dir(wallet_path: &Path) -> std::io::Result<PathBuf> {
    let dir = registry_dir(wallet_path);
    std::fs::create_dir_all(&dir)?;
    match std::fs::symlink_metadata(&dir) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "cold-stake registry path is not a directory",
            ));
        }
        Ok(_) => {}
        Err(error) => return Err(error),
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(dir)
}

/// Register a script hash (idempotent, atomic, 0600 on Unix).
pub fn add(wallet_path: &Path, script_hash: &str) -> std::io::Result<()> {
    let _guard = REGISTRY_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    add_locked(wallet_path, script_hash)
}

fn add_locked(wallet_path: &Path, script_hash: &str) -> std::io::Result<()> {
    let mut hashes = load_strict(wallet_path)?;
    if hashes.iter().any(|hash| hash == script_hash) {
        return Ok(());
    }
    let dir = ensure_registry_dir(wallet_path)?;
    let entry = dir.join(script_hash);
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&entry)
    {
        Ok(file) => {
            file.sync_all()?;
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }

    // Keep the JSON snapshot for older readers and backups. It is no longer
    // the source of truth: a concurrent writer may make it stale, and
    // `load_strict` merges the per-hash files back in.
    hashes.push(script_hash.to_string());
    let path = registry_path(wallet_path);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let bytes = serde_json::to_vec_pretty(&hashes).map_err(std::io::Error::other)?;
    let tmp = path.with_extension(format!(
        "tmp-{}-{}",
        std::process::id(),
        TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
    }
    #[cfg(not(unix))]
    {
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
    }
    if let Err(error) = std::fs::rename(&tmp, &path) {
        // The append-only entry is already durable; report the snapshot
        // failure without losing the registration.
        tracing::warn!("Could not update cold-stake registry snapshot: {}", error);
        let _ = std::fs::remove_file(&tmp);
        return Ok(());
    }
    #[cfg(unix)]
    if let Some(parent) = path.parent() {
        std::fs::File::open(parent)?.sync_all()?;
    }
    Ok(())
}

/// Register a script hash and persist its scriptPubKey bytes in the
/// append-only registry directory as `<hash>.script`.
pub fn add_script(wallet_path: &Path, script_pubkey: &[u8]) -> std::io::Result<()> {
    if script_pubkey.is_empty() || script_pubkey.len() as u64 > MAX_SCRIPT_LEN {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "cold-stake script length is out of bounds",
        ));
    }
    let script_hash = hex::encode(vtorrent_core::crypto::hash160(script_pubkey));
    let _guard = REGISTRY_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    add_locked(wallet_path, &script_hash)?;
    let dir = ensure_registry_dir(wallet_path)?;
    let path = dir.join(format!("{script_hash}.script"));
    let tmp = dir.join(format!(
        ".script-tmp-{}-{}-{}",
        std::process::id(),
        TEMP_COUNTER.fetch_add(1, Ordering::Relaxed),
        script_hash
    ));
    let write_result: std::io::Result<()> = {
        #[cfg(unix)]
        {
            use std::io::Write;
            use std::os::unix::fs::OpenOptionsExt;
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&tmp)
                .and_then(|mut file| {
                    file.write_all(script_pubkey)?;
                    file.sync_all()
                })
        }
        #[cfg(not(unix))]
        {
            use std::io::Write;
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&tmp)
                .and_then(|mut file| {
                    file.write_all(script_pubkey)?;
                    file.sync_all()
                })
        }
    };
    if let Err(error) = write_result {
        let _ = std::fs::remove_file(&tmp);
        return Err(error);
    }
    let link_result = std::fs::hard_link(&tmp, &path);
    let _ = std::fs::remove_file(&tmp);
    match link_result {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            let metadata = std::fs::symlink_metadata(&path)?;
            if !metadata.file_type().is_file() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "existing cold-stake script is not a regular file",
                ));
            }
            let existing = read_regular_nofollow(&path)?;
            if existing != script_pubkey {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "existing cold-stake script does not match its hash",
                ));
            }
        }
        Err(error) => return Err(error),
    }
    #[cfg(unix)]
    std::fs::File::open(&dir)?.sync_all()?;
    Ok(())
}

/// Load persisted cold-stake scripts whose bytes still match a registered hash.
pub fn load_scripts(wallet_path: &Path) -> Vec<Vec<u8>> {
    let mut scripts = Vec::new();
    for script_hash in load(wallet_path) {
        if script_hash.len() != 40 || !script_hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            continue;
        }
        let path = registry_dir(wallet_path).join(format!("{script_hash}.script"));
        let Ok(mut file) = open_nofollow(&path) else {
            continue;
        };
        let Ok(metadata) = file.metadata() else {
            continue;
        };
        if !metadata.is_file() || metadata.len() == 0 || metadata.len() > MAX_SCRIPT_LEN {
            continue;
        }
        let mut bytes = Vec::with_capacity(metadata.len() as usize);
        if file
            .by_ref()
            .take(MAX_SCRIPT_LEN + 1)
            .read_to_end(&mut bytes)
            .is_err()
            || bytes.len() as u64 > MAX_SCRIPT_LEN
        {
            continue;
        }
        if hex::encode(vtorrent_core::crypto::hash160(&bytes)).eq_ignore_ascii_case(&script_hash) {
            scripts.push(bytes);
        }
    }
    scripts
}

/// Whether a script hash is registered.
pub fn contains(wallet_path: &Path, script_hash: &str) -> bool {
    load(wallet_path).iter().any(|hash| hash == script_hash)
}

#[cfg(test)]
mod tests {
    fn temp_dir(label: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "vtr-cold-stake-registry-{}-{}",
            label,
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn registry_round_trips() {
        let dir = temp_dir("round-trip");
        let wallet = dir.join("wallet.json");
        let hash = "ab".repeat(20);
        assert!(!super::contains(&wallet, &hash));
        super::add(&wallet, &hash).unwrap();
        assert!(super::contains(&wallet, &hash));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn registry_refuses_to_overwrite_a_corrupt_file() {
        let dir = temp_dir("corrupt");
        let wallet = dir.join("wallet.json");
        let registry = super::registry_path(&wallet);
        std::fs::write(&registry, b"not json").unwrap();
        let error = super::add(&wallet, &"ab".repeat(20)).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
        assert_eq!(std::fs::read(&registry).unwrap(), b"not json");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn registry_serializes_concurrent_adds() {
        let dir = temp_dir("concurrent");
        let wallet = dir.join("wallet.json");
        let handles: Vec<_> = (0..8)
            .map(|index| {
                let wallet = wallet.clone();
                std::thread::spawn(move || {
                    super::add(&wallet, &format!("{index:040x}")).unwrap();
                })
            })
            .collect();
        for handle in handles {
            handle.join().unwrap();
        }
        let hashes = super::load(&wallet);
        assert_eq!(hashes.len(), 8);
        for index in 0..8 {
            assert!(hashes.contains(&format!("{index:040x}")));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn append_only_entries_survive_snapshot_loss() {
        let dir = temp_dir("append-only");
        let wallet = dir.join("wallet.json");
        let hash = "cd".repeat(20);
        super::add(&wallet, &hash).unwrap();
        // Simulate a concurrent writer replacing or losing the JSON snapshot.
        std::fs::remove_file(super::registry_path(&wallet)).unwrap();
        assert!(super::contains(&wallet, &hash));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn script_round_trips_and_survives_snapshot_loss() {
        let dir = temp_dir("script-round-trip");
        let wallet = dir.join("wallet.json");
        let script = vtorrent_script::standard::build_p2cs(&[1u8; 20], &[2u8; 20], 42)
            .unwrap()
            .as_bytes()
            .to_vec();
        let hash = hex::encode(vtorrent_core::crypto::hash160(&script));
        super::add_script(&wallet, &script).unwrap();
        super::add_script(&wallet, &script).unwrap();
        assert!(super::contains(&wallet, &hash));
        assert_eq!(super::load_scripts(&wallet), vec![script.clone()]);
        std::fs::remove_file(super::registry_path(&wallet)).unwrap();
        assert_eq!(super::load_scripts(&wallet), vec![script]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_scripts_rejects_mismatched_bytes() {
        let dir = temp_dir("script-mismatch");
        let wallet = dir.join("wallet.json");
        let script = vtorrent_script::standard::build_p2cs(&[3u8; 20], &[4u8; 20], 0)
            .unwrap()
            .as_bytes()
            .to_vec();
        let other = vtorrent_script::standard::build_p2cs(&[5u8; 20], &[6u8; 20], 0)
            .unwrap()
            .as_bytes()
            .to_vec();
        let hash = hex::encode(vtorrent_core::crypto::hash160(&script));
        super::add_script(&wallet, &script).unwrap();
        let path = super::registry_dir(&wallet).join(format!("{hash}.script"));
        std::fs::write(&path, &other).unwrap();
        assert!(super::load_scripts(&wallet).is_empty());
        assert_eq!(
            super::add_script(&wallet, &script).unwrap_err().kind(),
            std::io::ErrorKind::InvalidData
        );
        assert_eq!(
            super::add_script(&wallet, &[]).unwrap_err().kind(),
            std::io::ErrorKind::InvalidInput
        );
        assert_eq!(
            super::add_script(&wallet, &vec![1u8; 1025])
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::InvalidInput
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn add_script_rejects_symlinked_sidecar() {
        let dir = temp_dir("script-symlink");
        let wallet = dir.join("wallet.json");
        let script = vtorrent_script::standard::build_p2cs(&[7u8; 20], &[8u8; 20], 0)
            .unwrap()
            .as_bytes()
            .to_vec();
        let hash = hex::encode(vtorrent_core::crypto::hash160(&script));
        super::add_script(&wallet, &script).unwrap();
        let path = super::registry_dir(&wallet).join(format!("{hash}.script"));
        let target = dir.join("target-script");
        std::fs::write(&target, &script).unwrap();
        std::fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(&target, &path).unwrap();
        assert_eq!(
            super::add_script(&wallet, &script).unwrap_err().kind(),
            std::io::ErrorKind::InvalidData
        );
        assert!(super::load_scripts(&wallet).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn script_boundary_allows_exactly_1024_bytes() {
        let dir = temp_dir("script-boundary");
        let wallet = dir.join("wallet.json");
        let script = vec![0x51u8; 1024];
        super::add_script(&wallet, &script).unwrap();
        assert_eq!(super::load_scripts(&wallet), vec![script]);
        let error = super::add_script(&wallet, &vec![0x52u8; 1025]).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn registry_snapshot_symlink_is_not_followed() {
        let dir = temp_dir("snapshot-symlink");
        let wallet = dir.join("wallet.json");
        let target = dir.join("target.json");
        let hash = "ef".repeat(20);
        std::fs::write(&target, serde_json::to_vec(&vec![hash.clone()]).unwrap()).unwrap();
        let before = std::fs::read(&target).unwrap();
        std::os::unix::fs::symlink(&target, super::registry_path(&wallet)).unwrap();
        assert!(super::load(&wallet).is_empty());
        assert!(super::add(&wallet, &"ab".repeat(20)).is_err());
        assert_eq!(std::fs::read(&target).unwrap(), before);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn concurrent_add_script_is_idempotent() {
        let dir = temp_dir("script-concurrent");
        let wallet = dir.join("wallet.json");
        let script = vtorrent_script::standard::build_p2cs(&[9u8; 20], &[10u8; 20], 0)
            .unwrap()
            .as_bytes()
            .to_vec();
        let handles: Vec<_> = (0..8)
            .map(|_| {
                let wallet = wallet.clone();
                let script = script.clone();
                std::thread::spawn(move || {
                    super::add_script(&wallet, &script).unwrap();
                })
            })
            .collect();
        for handle in handles {
            handle.join().unwrap();
        }
        assert_eq!(super::load_scripts(&wallet), vec![script]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
