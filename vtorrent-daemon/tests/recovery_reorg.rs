#![cfg(unix)]

mod common;

use common::*;

#[path = "interrupted_reorg/mod.rs"]
mod interrupted_reorg;

async fn reorg_recovery(crash: bool) {
    let _scenario = RECOVERY_SCENARIO.lock().await;
    let directory = tempfile::tempdir().unwrap();
    let a_dir = directory.path().join("a");
    let b_dir = directory.path().join("b");
    let a = Daemon::start(&a_dir, "initial.log", None).await;
    let b = Daemon::start(&b_dir, "initial.log", None).await;
    let orphaned = a.mint(1).await;
    a.persisted(1).await;
    let winning_first = b.mint(2).await;
    b.mint(3).await;
    b.persisted(2).await;
    let expected_fork = b.get("/api/v1/info").await["best_block_hash"]
        .as_str()
        .unwrap()
        .to_owned();
    b.stop(false).await;
    let b = Daemon::start(&b_dir, "connected.log", Some(&a.p2p)).await;
    a.wait_tip(&expected_fork).await;
    a.mint(4).await;
    a.persisted(3).await;
    let expected_tip = a.get("/api/v1/info").await["best_block_hash"]
        .as_str()
        .unwrap()
        .to_owned();
    b.stop(false).await;
    a.stop(crash).await;
    {
        let store = BlockStore::open(a_dir.join("chain.db")).unwrap();
        assert_eq!(store.best_height().unwrap(), 3);
        let losing_txid: [u8; 32] = hex::decode(orphaned["txid"].as_str().unwrap())
            .unwrap()
            .try_into()
            .unwrap();
        let winning_txid: [u8; 32] = hex::decode(winning_first["txid"].as_str().unwrap())
            .unwrap()
            .try_into()
            .unwrap();
        assert_eq!(
            hex::encode(store.best_hash().unwrap().unwrap()),
            expected_tip
        );
        assert!(!store.has_utxo(&losing_txid, 0).unwrap());
        assert!(store.has_utxo(&winning_txid, 0).unwrap());
        let chain = store.load_into_regtest_chain().unwrap();
        assert_eq!(hex::encode(chain.best_hash().unwrap()), expected_tip);
        assert!(chain.get_transaction(&losing_txid).is_none());
        assert!(chain.get_utxo(&losing_txid, 0).is_none());
        assert!(chain.get_utxo(&winning_txid, 0).is_some());
    }
    let restarted = Daemon::start(&a_dir, "restarted.log", None).await;
    let info = restarted.get("/api/v1/info").await;
    assert_eq!(info["block_height"], 3);
    assert_eq!(info["best_block_hash"], expected_tip);
    assert_eq!(restarted.mint(5).await["block_height"], 4);
    restarted.persisted(4).await;
    restarted.stop(false).await;
}

#[tokio::test]
async fn daemon_reorg_survives_sigterm_restart() {
    reorg_recovery(false).await;
}

#[tokio::test]
async fn daemon_reorg_survives_sigkill_restart() {
    reorg_recovery(true).await;
}
