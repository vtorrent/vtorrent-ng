use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};

use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(about = "Stage or archive an isolated, independently verified legacy BTC wallet copy")]
struct Args {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Copy exact legacy bytes to the verified seed-scoped path.
    Stage {
        /// The daemon data directory that contains both wallet paths.
        #[arg(long)]
        data_dir: PathBuf,
        #[arg(long)]
        source: PathBuf,
        #[arg(long)]
        output: PathBuf,
        /// 0600 file containing the 128-hex-character BTC seed.
        #[arg(long)]
        seed_file: PathBuf,
        /// Required when the source is the unlabelled btc_utxos.json.
        #[arg(long)]
        network: Option<String>,
        /// Assert all wallet writers are stopped and both directories are isolated.
        #[arg(long, required = true)]
        confirm_isolated: bool,
        /// Assert seed ownership, network, and outstanding swaps were verified independently.
        #[arg(long, required = true)]
        confirm_owner: bool,
    },
    /// Copy the legacy file to a durable archive, then retire its active filename.
    Archive {
        /// The daemon data directory that contains both wallet paths.
        #[arg(long)]
        data_dir: PathBuf,
        #[arg(long)]
        source: PathBuf,
        #[arg(long)]
        archive: PathBuf,
        /// The seed-scoped destination that must already hold identical bytes.
        #[arg(long)]
        output: PathBuf,
        /// 0600 file containing the 128-hex-character BTC seed.
        #[arg(long)]
        seed_file: PathBuf,
        /// Required when the source is the unlabelled btc_utxos.json.
        #[arg(long)]
        network: Option<String>,
        /// Assert all wallet writers are stopped and both directories are isolated.
        #[arg(long, required = true)]
        confirm_isolated: bool,
        /// Assert seed ownership, network, and outstanding swaps were verified independently.
        #[arg(long, required = true)]
        confirm_owner: bool,
    },
    /// Mark an archived, operator-verified legacy copy as openable by the
    /// wallet. This does not verify the operator's assertions.
    Promote {
        #[arg(long)]
        data_dir: PathBuf,
        /// The archive that must still contain the exact legacy bytes.
        #[arg(long)]
        archive: PathBuf,
        /// The seed-scoped destination to convert in place.
        #[arg(long)]
        output: PathBuf,
        #[arg(long)]
        seed_file: PathBuf,
        #[arg(long)]
        network: String,
        /// Assert all wallet writers are stopped and both directories are isolated.
        #[arg(long, required = true)]
        confirm_isolated: bool,
        /// Assert seed ownership and outstanding swaps were verified independently.
        #[arg(long, required = true)]
        confirm_owner: bool,
        /// Assert you verified ownership, that no BTC sends or swaps are
        /// outstanding, and that this archived copy is complete.
        #[arg(long, required = true)]
        confirm_recovery_preconditions: bool,
        /// SHA-256 of the exact archived file you reviewed.
        #[arg(long)]
        confirm_archive_sha256: String,
        /// Assert the independent review of the mainnet migration procedure
        /// and tests is recorded. Required for --network mainnet.
        #[arg(long)]
        confirm_mainnet_review: bool,
    },
}

fn source_label(source: &Path, network: Option<&str>) -> anyhow::Result<&'static str> {
    let label = match source.file_name().and_then(|s| s.to_str()).unwrap_or("") {
        "btc_utxos-mainnet.json" => "mainnet",
        "btc_utxos-regtest.json" => "regtest",
        "btc_utxos.json" => match network {
            Some("mainnet") => "mainnet",
            Some("regtest") => "regtest",
            _ => anyhow::bail!(
                "btc_utxos.json is unlabelled; pass --network mainnet or --network regtest"
            ),
        },
        _ => anyhow::bail!("source must be a legacy BTC wallet filename"),
    };
    if let Some(requested) = network {
        if requested != label {
            anyhow::bail!(
                "--network {} does not match the source label {}",
                requested,
                label
            );
        }
    }
    Ok(label)
}

fn read_seed(path: &Path) -> anyhow::Result<[u8; 64]> {
    require_private_file(path)?;
    let raw = zeroize::Zeroizing::new(fs::read(path)?);
    let text = trim_ascii(&raw);
    if text.len() != 128 {
        anyhow::bail!("seed file must contain exactly 128 hex characters");
    }
    let mut seed = [0u8; 64];
    hex::decode_to_slice(text, &mut seed)
        .map_err(|_| anyhow::anyhow!("seed file must contain exactly 128 hex characters"))?;
    Ok(seed)
}

fn trim_ascii(bytes: &[u8]) -> &[u8] {
    let start = bytes
        .iter()
        .position(|byte| !byte.is_ascii_whitespace())
        .unwrap_or(bytes.len());
    let end = bytes
        .iter()
        .rposition(|byte| !byte.is_ascii_whitespace())
        .map(|index| index + 1)
        .unwrap_or(start);
    &bytes[start..end]
}

fn require_private_file(path: &Path) -> anyhow::Result<()> {
    require_regular_file(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::symlink_metadata(path)?.permissions().mode() & 0o777;
        if mode & 0o077 != 0 {
            anyhow::bail!(
                "{} must not be accessible by group or others (expected 0600, found {:04o})",
                path.display(),
                mode
            );
        }
    }
    Ok(())
}

fn wallet_id(seed: &[u8; 64]) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(b"vtorrent-btc-wallet-id-v1");
    hasher.update(seed);
    hex::encode(&hasher.finalize()[..8])
}

fn require_regular_file(path: &Path) -> anyhow::Result<()> {
    if !fs::symlink_metadata(path)?.file_type().is_file() {
        anyhow::bail!("{} must be a regular file, not a symlink", path.display());
    }
    Ok(())
}

fn provenance_path(path: &Path) -> PathBuf {
    path.with_extension("json.provenance")
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(bytes))
}

fn write_provenance(
    path: &Path,
    label: &str,
    wallet_id: &str,
    source_sha256: &str,
) -> anyhow::Result<()> {
    let target = provenance_path(path);
    let data = serde_json::to_vec(&serde_json::json!({
        "label": label,
        "wallet_id": wallet_id,
        "source_sha256": source_sha256,
    }))?;
    let mut file = open_private_new(&target)?;
    file.write_all(&data)?;
    file.sync_all()?;
    fsync_parent(&target)?;
    Ok(())
}

fn require_provenance(
    path: &Path,
    label: &str,
    wallet_id: &str,
    source_sha256: &str,
) -> anyhow::Result<()> {
    let target = provenance_path(path);
    require_private_file(&target)?;
    let value: serde_json::Value = serde_json::from_slice(&fs::read(&target)?)?;
    if value.get("label").and_then(|v| v.as_str()) != Some(label)
        || value.get("wallet_id").and_then(|v| v.as_str()) != Some(wallet_id)
        || value.get("source_sha256").and_then(|v| v.as_str()) != Some(source_sha256)
    {
        anyhow::bail!(
            "{} does not bind this file to network {label}, wallet {wallet_id}, and digest {source_sha256}",
            target.display()
        );
    }
    Ok(())
}

fn validate_in_data_dir(data_dir: &Path, path: &Path) -> anyhow::Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    if fs::canonicalize(parent)? != fs::canonicalize(data_dir)? {
        anyhow::bail!(
            "{} must be directly inside --data-dir {}",
            path.display(),
            data_dir.display()
        );
    }
    Ok(())
}

fn open_private_new(path: &std::path::Path) -> anyhow::Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    Ok(options.open(path)?)
}

fn fsync_parent(path: &std::path::Path) -> anyhow::Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(std::path::Path::new("."));
    fs::File::open(parent)?.sync_all()?;
    Ok(())
}

/// Debug-build failpoint for real process-kill tests. The marker file is
/// written before the process parks, so the test knows the exact publication
/// step to interrupt. Release builds compile this away.
#[cfg(debug_assertions)]
fn test_pause(point: &str) -> anyhow::Result<()> {
    if std::env::var("VTORRENT_BTC_STAGE_TEST_PAUSE")
        .ok()
        .as_deref()
        != Some(point)
    {
        return Ok(());
    }
    let marker = std::env::var("VTORRENT_BTC_STAGE_TEST_MARKER")?;
    fs::write(&marker, point.as_bytes())?;
    loop {
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
}

#[cfg(not(debug_assertions))]
fn test_pause(_point: &str) -> anyhow::Result<()> {
    Ok(())
}

fn validate_scoped_output(
    path: &std::path::Path,
    label: &str,
    expected_id: &str,
) -> anyhow::Result<()> {
    let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
    let prefix = format!("btc_utxos-{label}-");
    let id = name
        .strip_prefix(&prefix)
        .and_then(|s| s.strip_suffix(".json"));
    if id != Some(expected_id) {
        anyhow::bail!(
            "output must be btc_utxos-{}-{}.json for this seed",
            label,
            expected_id
        );
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn stage(
    data_dir: PathBuf,
    source: PathBuf,
    output: PathBuf,
    seed_file: PathBuf,
    network: Option<String>,
    isolated: bool,
    owner: bool,
) -> anyhow::Result<()> {
    if !isolated || !owner {
        anyhow::bail!("--confirm-isolated and --confirm-owner must both be true");
    }
    let seed = zeroize::Zeroizing::new(read_seed(&seed_file)?);
    let expected_id = wallet_id(&seed);
    let label = source_label(&source, network.as_deref())?;
    validate_in_data_dir(&data_dir, &source)?;
    validate_in_data_dir(&data_dir, &output)?;
    validate_scoped_output(&output, label, &expected_id)?;
    require_regular_file(&source)?;
    let _source_lock = vtorrent_btc::utxo::lock_state_path(&source)
        .map_err(|error| anyhow::anyhow!("legacy state is in use: {error}"))?;
    let _output_lock = vtorrent_btc::utxo::lock_state_path(&output)
        .map_err(|error| anyhow::anyhow!("destination state is in use: {error}"))?;
    let original = fs::read(&source)?;
    let _: vtorrent_btc::utxo::UtxoSet = serde_json::from_slice(&original)?;
    let stage_path = output.with_extension("json.recovery-stage");
    let mut file = open_private_new(&stage_path)?;
    file.write_all(&original)?;
    file.sync_all()?;
    test_pause("stage-before-publish")?;
    if fs::read(&stage_path)? != original || fs::read(&source)? != original {
        anyhow::bail!("source or staged bytes changed; inspect the retained stage file");
    }
    fs::hard_link(&stage_path, &output)?;
    fsync_parent(&output)?;
    test_pause("stage-after-publish")?;
    if fs::read(&source)? != original {
        anyhow::bail!("source changed during publication; do not use the staged output");
    }
    fs::remove_file(&stage_path)?;
    fsync_parent(&output)?;
    test_pause("stage-before-provenance")?;
    write_provenance(&output, label, &expected_id, &sha256_hex(&original))?;
    eprintln!("Staged bytes only. The original remains in place; the operator must verify ownership, isolation, backups, and recovery before use.");
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn archive_legacy(
    data_dir: PathBuf,
    source: PathBuf,
    archive: PathBuf,
    output: PathBuf,
    seed_file: PathBuf,
    network: Option<String>,
    isolated: bool,
    owner: bool,
) -> anyhow::Result<()> {
    if !isolated || !owner {
        anyhow::bail!("--confirm-isolated and --confirm-owner must both be true");
    }
    let seed = zeroize::Zeroizing::new(read_seed(&seed_file)?);
    let expected_id = wallet_id(&seed);
    let label = source_label(&source, network.as_deref())?;
    validate_in_data_dir(&data_dir, &source)?;
    validate_in_data_dir(&data_dir, &output)?;
    validate_in_data_dir(&data_dir, &archive)?;
    if archive == source || archive == output {
        anyhow::bail!("--archive must differ from --source and --output");
    }
    require_regular_file(&source)?;
    let _source_lock = vtorrent_btc::utxo::lock_state_path(&source)
        .map_err(|error| anyhow::anyhow!("legacy state is in use: {error}"))?;
    let _output_lock = vtorrent_btc::utxo::lock_state_path(&output)
        .map_err(|error| anyhow::anyhow!("staged state is in use: {error}"))?;
    let original = fs::read(&source)?;
    let _: vtorrent_btc::utxo::UtxoSet = serde_json::from_slice(&original)?;
    validate_scoped_output(&output, label, &expected_id)?;
    require_regular_file(&output)?;
    if fs::read(&output)? != original {
        anyhow::bail!("staged output does not match the legacy bytes; re-stage before archiving");
    }
    let digest = sha256_hex(&original);
    require_provenance(&output, label, &expected_id, &digest)?;
    let stage_path = archive.with_extension("json.archive-stage");
    let mut file = open_private_new(&stage_path)?;
    file.write_all(&original)?;
    file.sync_all()?;
    test_pause("archive-before-publish")?;
    if fs::read(&stage_path)? != original {
        anyhow::bail!("archived copy changed before publication; inspect the stage file");
    }
    fs::hard_link(&stage_path, &archive)?;
    fsync_parent(&archive)?;
    test_pause("archive-after-publish")?;
    if fs::read(&archive)? != original || fs::read(&output)? != original {
        anyhow::bail!(
            "verification failed after archive publication; the legacy filename was not removed"
        );
    }
    if fs::read(&source)? != original {
        anyhow::bail!(
            "source changed after archive publication; the legacy filename was not removed"
        );
    }
    fs::remove_file(&stage_path)?;
    fsync_parent(&archive)?;
    write_provenance(&archive, label, &expected_id, &digest)?;
    test_pause("archive-before-source-removal")?;
    fs::remove_file(&source)?;
    fsync_parent(&source)?;
    test_pause("archive-before-finish")?;
    eprintln!("Archived exact legacy bytes. The active legacy filename is gone; verify the archive before starting the wallet.");
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn promote(
    data_dir: PathBuf,
    archive: PathBuf,
    output: PathBuf,
    seed_file: PathBuf,
    network: String,
    isolated: bool,
    owner: bool,
    recovery_preconditions: bool,
    confirm_archive_sha256: String,
    mainnet_review: bool,
) -> anyhow::Result<()> {
    if !isolated || !owner || !recovery_preconditions {
        anyhow::bail!(
            "--confirm-isolated, --confirm-owner, and --confirm-recovery-preconditions must all be true"
        );
    }
    let seed = zeroize::Zeroizing::new(read_seed(&seed_file)?);
    let expected_id = wallet_id(&seed);
    let label = match network.as_str() {
        "mainnet" => "mainnet",
        "regtest" => "regtest",
        _ => anyhow::bail!("--network must be mainnet or regtest"),
    };
    if label == "mainnet" && !mainnet_review {
        anyhow::bail!(
            "mainnet legacy promotion requires --confirm-mainnet-review after the independent review of this procedure and its tests is recorded"
        );
    }
    validate_in_data_dir(&data_dir, &archive)?;
    validate_in_data_dir(&data_dir, &output)?;
    validate_scoped_output(&output, label, &expected_id)?;
    require_regular_file(&archive)?;
    require_regular_file(&output)?;
    let _archive_lock = vtorrent_btc::utxo::lock_state_path(&archive)
        .map_err(|error| anyhow::anyhow!("archive is in use: {error}"))?;
    let _output_lock = vtorrent_btc::utxo::lock_state_path(&output)
        .map_err(|error| anyhow::anyhow!("wallet state is in use: {error}"))?;
    let original = fs::read(&output)?;
    if fs::read(&archive)? != original {
        anyhow::bail!("archive does not match the staged copy; do not promote either file");
    }
    let digest = sha256_hex(&original);
    if !digest.eq_ignore_ascii_case(&confirm_archive_sha256) {
        anyhow::bail!(
            "archive digest {digest} does not match --confirm-archive-sha256; review the exact archive before promoting"
        );
    }
    require_provenance(&archive, label, &expected_id, &digest)?;
    let version = serde_json::from_slice::<serde_json::Value>(&original)?
        .get("journal_version")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    if version >= 3 {
        anyhow::bail!("staged copy is already in wallet format {version}; nothing to promote");
    }
    let set = vtorrent_btc::utxo::UtxoSet::from_verified_legacy_bytes(&original)?;
    test_pause("promote-before-replace")?;
    set.replace_for_confirmed_promotion(&output)?;
    test_pause("promote-after-replace")?;
    vtorrent_btc::utxo::UtxoSet::validate_wallet_state(&output)
        .map_err(|error| anyhow::anyhow!("promoted copy did not pass the wallet guard: {error}"))?;
    if fs::read(&archive)? != original {
        anyhow::bail!("archive changed during promotion; inspect both files before use");
    }
    test_pause("promote-before-finish")?;
    eprintln!("Promoted the staged copy to wallet format (sha256 {digest}). The archive still holds the exact legacy bytes. The operator assertions were not verified by this tool; independent review of the wallet and swaps is still required.");
    Ok(())
}

fn main() -> anyhow::Result<()> {
    match Args::parse().command {
        Command::Stage {
            data_dir,
            source,
            output,
            seed_file,
            network,
            confirm_isolated,
            confirm_owner,
        } => stage(
            data_dir,
            source,
            output,
            seed_file,
            network,
            confirm_isolated,
            confirm_owner,
        ),
        Command::Archive {
            data_dir,
            source,
            archive,
            output,
            seed_file,
            network,
            confirm_isolated,
            confirm_owner,
        } => archive_legacy(
            data_dir,
            source,
            archive,
            output,
            seed_file,
            network,
            confirm_isolated,
            confirm_owner,
        ),
        Command::Promote {
            data_dir,
            archive,
            output,
            seed_file,
            network,
            confirm_isolated,
            confirm_owner,
            confirm_recovery_preconditions,
            confirm_archive_sha256,
            confirm_mainnet_review,
        } => promote(
            data_dir,
            archive,
            output,
            seed_file,
            network,
            confirm_isolated,
            confirm_owner,
            confirm_recovery_preconditions,
            confirm_archive_sha256,
            confirm_mainnet_review,
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provenance_binds_the_label_wallet_and_digest() {
        let dir = std::env::temp_dir().join(format!(
            "vtr-btc-stage-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("btc_utxos-regtest-abc.json");
        write_provenance(&path, "regtest", "abc", "deadbeef").unwrap();

        require_provenance(&path, "regtest", "abc", "deadbeef").unwrap();
        assert!(require_provenance(&path, "mainnet", "abc", "deadbeef").is_err());
        assert!(require_provenance(&path, "regtest", "other", "deadbeef").is_err());
        assert!(require_provenance(&path, "regtest", "abc", "beef").is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
