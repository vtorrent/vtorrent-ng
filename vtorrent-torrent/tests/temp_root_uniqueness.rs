// The adoption tests failed in CI for a reason that is not obvious from the
// assertion: `adopt_existing_torrent` returned Ok over bytes that were `bad!`,
// which is only possible if another test had already replaced the file. Two
// tests were sharing one root directory.
//
// The cause is that `SystemTime::now().as_nanos()` is not unique across
// concurrent calls on this host — measured duplicates in this very test — so
// generation like `temp_dir()/prefix-<pid>-<nanos>` can hand two concurrent
// tests the same path.
//
// This test pins the fix: the generator must be unique across threads, and it
// also demonstrates that the previous scheme was not, so nobody reintroduces it.

use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

/// The scheme the adoption tests use now: pid plus a per-process counter.
fn generated_root() -> std::path::PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    std::env::temp_dir().join(format!(
        "vtr-adoption-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ))
}

/// The previous scheme, kept to show why it was replaced.
fn timestamped_root() -> std::path::PathBuf {
    std::env::temp_dir().join(format!(
        "vtr-adoption-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ))
}

fn collect<F>(generate: F) -> Vec<std::path::PathBuf>
where
    F: Fn() -> std::path::PathBuf + Send + Sync + 'static,
{
    let generate = std::sync::Arc::new(generate);
    let mut handles = Vec::new();
    for _ in 0..32 {
        let generate = generate.clone();
        handles.push(std::thread::spawn(move || {
            (0..500).map(|_| generate()).collect::<Vec<_>>()
        }));
    }
    handles
        .into_iter()
        .flat_map(|handle| handle.join().unwrap())
        .collect()
}

#[test]
fn counter_scheme_is_unique_across_threads() {
    let seen = Mutex::new(HashSet::new());
    for path in collect(generated_root) {
        assert!(
            seen.lock().unwrap().insert(path.clone()),
            "root generator produced a duplicate path: {}",
            path.display()
        );
    }
}

#[test]
fn timestamp_scheme_was_not_unique() {
    let paths = collect(timestamped_root);
    let unique: HashSet<_> = paths.iter().collect();
    assert!(
        unique.len() < paths.len(),
        "timestamp scheme no longer collides on this host; the counter is still \
         the right choice, but this test's premise needs rechecking"
    );
}
