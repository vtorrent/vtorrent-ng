//! Durable incentive settlement shared by the desktop and daemon.

use std::io::{self, Write};
use std::path::Path;

pub mod intents;
pub mod journal;
pub mod ledger;
pub mod worker;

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
