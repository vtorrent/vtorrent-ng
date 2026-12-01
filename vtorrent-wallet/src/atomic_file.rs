//! Helpers for atomic file replacement.
//!
//! Writes go to a sibling temporary file, are flushed and synced, then renamed
//! over the target. `create_new` plus `O_NOFOLLOW` keeps a pre-created symlink
//! from redirecting the write.
//!
//! The temporary name must be unique per call. A pid plus timestamp is not
//! enough: `SystemTime::now()` returns identical values for concurrent calls on
//! this host (pinned by `vtorrent-torrent/tests/temp_root_uniqueness.rs`), and a
//! collision makes `create_new` fail with `AlreadyExists`, turning a routine
//! wallet save into an error. A per-process counter cannot collide.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

/// A unique sibling path for `target`, tagged so a leftover file is
/// identifiable. Stays in the target's directory so the final rename does not
/// cross a filesystem boundary.
pub fn temp_path(target: &Path, tag: &str) -> PathBuf {
    let sequence = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
    target.with_extension(format!("{tag}.{}.{}", std::process::id(), sequence))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extensions_are_tagged_and_unique() {
        let target = Path::new("/tmp/wallet.json");
        let a = temp_path(target, "json.tmp");
        let b = temp_path(target, "json.tmp");
        assert_ne!(a, b);
        assert_eq!(a.parent(), target.parent());
        let name = a.file_name().unwrap().to_string_lossy();
        assert!(name.starts_with("wallet.json.tmp."), "{name}");
    }
}
