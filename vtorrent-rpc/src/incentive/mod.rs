//! Durable incentive settlement shared by the desktop and daemon.

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub mod intents;
pub mod journal;
pub mod ledger;
pub mod worker;

/// With settlement disabled, check the saved state without opening it for writes.
pub(crate) fn read_only_removal_guard(path: Option<PathBuf>) -> crate::state::TorrentRemovalGuard {
    Arc::new(move |session| {
        let unavailable = || "Saved incentive state is unavailable".to_string();
        let ledger = path.as_deref().ok_or_else(unavailable)?;
        if saved_debt_blocks_removal(ledger, session.metainfo.info_hash)
            .map_err(|_| unavailable())?
        {
            return Err(
                "Session has an outstanding incentive debt; settle it before removal".into(),
            );
        }
        Ok(())
    })
}

fn saved_debt_blocks_removal(ledger_path: &Path, hash: [u8; 20]) -> io::Result<bool> {
    let ledger = ledger::IncentiveLedger::load(ledger_path)?;
    if ledger.has_outstanding_for_info_hash(&hash)
        || journal::JsonlJournal::saved_debt(
            &ledger_path.with_file_name("incentive-journal.jsonl"),
            hash,
        )?
    {
        return Ok(true);
    }
    let intents: Vec<intents::PaymentIntent> =
        read_json(&ledger_path.with_file_name("incentive-payment-intents.json"))?;
    Ok(intents.iter().any(|intent| intent.info_hash == hash))
}

fn read_json<T: serde::de::DeserializeOwned + Default>(path: &Path) -> io::Result<T> {
    match std::fs::read(path) {
        Ok(data) => serde_json::from_slice(&data).map_err(io::Error::from),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(T::default()),
        Err(e) => Err(e),
    }
}

fn write_json(path: &Path, data: &impl serde::Serialize) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("json.tmp");
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&tmp)?;
    file.write_all(&serde_json::to_vec(data)?)?;
    file.sync_all()?;
    std::fs::rename(&tmp, path)
}

fn sync_parent(_path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    if let Some(dir) = _path.parent() {
        std::fs::File::open(dir)?.sync_all()?;
    }
    Ok(())
}
