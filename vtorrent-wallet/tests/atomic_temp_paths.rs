// Atomic writes name their temporary file with pid plus a timestamp. We proved
// that `SystemTime::now().as_nanos()` is not unique across concurrent calls on
// this host (vtorrent-torrent/tests/temp_root_uniqueness.rs), so two concurrent
// saves in one process can pick the same temporary name. `create_new` then fails
// the second save with `AlreadyExists` — a spurious failure on a wallet write.
//
// These tests pin the property that has to hold: the temp path helper returns a
// different name on every call, under concurrency, and still stays next to the
// target so the final rename is atomic on the same filesystem.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Mutex;

#[test]
fn temp_paths_are_unique_across_threads() {
    let target = PathBuf::from("/tmp/wallet.json");
    let seen = Mutex::new(HashSet::new());
    let mut handles = Vec::new();
    for _ in 0..32 {
        let target = target.clone();
        handles.push(std::thread::spawn(move || {
            (0..500)
                .map(|_| vtorrent_wallet::atomic_file::temp_path(&target, "json.tmp"))
                .collect::<Vec<_>>()
        }));
    }
    for handle in handles {
        for path in handle.join().unwrap() {
            assert!(
                seen.lock().unwrap().insert(path.clone()),
                "temp_path produced a duplicate: {}",
                path.display()
            );
        }
    }
}

#[test]
fn temp_path_stays_beside_the_target() {
    let target = PathBuf::from("/var/lib/vtorrent/wallet.json");
    let temp = vtorrent_wallet::atomic_file::temp_path(&target, "json.tmp");
    assert_eq!(
        temp.parent(),
        target.parent(),
        "the rename must stay on one filesystem"
    );
    assert_ne!(temp, target);
    let name = temp.file_name().unwrap().to_string_lossy().into_owned();
    assert!(name.contains("json.tmp"), "unexpected temp name: {name}");
}
