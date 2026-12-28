#![cfg(unix)]
mod common;

#[tokio::test]
async fn history_daemon_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fee-history.json");
    std::fs::write(&path, b"broken").unwrap();
    let daemon = common::Daemon::start(dir.path(), "first.log", None).await;
    daemon.mint(47).await;
    daemon.persisted(1).await;
    daemon.stop(false).await;
    let read =
        || serde_json::from_slice::<serde_json::Value>(&std::fs::read(&path).unwrap()).unwrap();
    let first = read();
    assert_eq!(first["version"], 1);
    assert_eq!(first["tip"][0], 1);
    let daemon = common::Daemon::start(dir.path(), "second.log", None).await;
    daemon.stop(false).await;
    assert_eq!(read(), first);
}
