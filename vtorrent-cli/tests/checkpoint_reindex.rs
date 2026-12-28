use std::process::{Command, Output};
use tempfile::TempDir;
use vtorrent_store::store::BlockStore;

fn reindex(dir: &TempDir, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_vtorrent-cli"))
        .args(["reindex", "--data-dir"])
        .arg(dir.path())
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn checkpoint_cli_round_trip() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("chain.db");
    let hash = hex::encode(
        BlockStore::open(&path)
            .unwrap()
            .best_hash()
            .unwrap()
            .unwrap(),
    );
    for args in [&["--create-checkpoint"][..], &["--from-height", "0"]] {
        let output = reindex(&dir, args);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(
            text.contains(&hash)
                && text.contains("height 0")
                && text.contains("0 block(s) replayed")
        );
        assert!(String::from_utf8_lossy(&output.stderr).contains("verify"));
    }
    let full = reindex(&dir, &[]);
    assert!(full.status.success());
    assert!(String::from_utf8_lossy(&full.stderr).contains("truncate"));
}

#[test]
fn checkpoint_cli_refuses_unsafe_input() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("chain.db");
    let actions = [&["--create-checkpoint"][..], &["--from-height", "0"]];
    for args in actions {
        assert!(!reindex(&dir, args).status.success());
        assert!(!path.exists());
    }
    let store = BlockStore::open(&path).unwrap();
    for args in actions {
        let output = reindex(&dir, args);
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("offline"));
    }
    drop(store);
    assert!(
        !reindex(&dir, &["--create-checkpoint", "--from-height", "0"])
            .status
            .success()
    );
    assert!(!reindex(&dir, actions[1]).status.success());
    assert!(reindex(&dir, actions[0]).status.success());
    for args in [
        &["--from-height", "1"][..],
        &["--from-height", "0", "--regtest"],
    ] {
        let output = reindex(&dir, args);
        assert!(!output.status.success());
        assert!(!String::from_utf8_lossy(&output.stdout).contains("from genesis"));
    }
}
