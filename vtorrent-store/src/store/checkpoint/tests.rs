use super::checkpoint::{run, Action, ReplayMode};
use super::*;
use tempfile::tempdir;
use vtorrent_node::chain::Chain;

const ADDRESS: &str = "VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k";
const SAVED: TableDefinition<u64, &[u8]> = TableDefinition::new("offline_checkpoint");

fn edit(path: &Path, change: impl FnOnce(&redb::WriteTransaction)) {
    let db = Database::open(path).unwrap();
    let tx = db.begin_write().unwrap();
    change(&tx);
    tx.commit().unwrap();
}

type TableRows = Vec<(Vec<u8>, Vec<u8>)>;
fn tables(path: &Path, include_checkpoint: bool) -> Vec<TableRows> {
    let db = Database::open(path).unwrap();
    let tx = db.begin_read().unwrap();
    macro_rules! rows {
        ($def:expr) => {{
            tx.open_table($def)
                .unwrap()
                .iter()
                .unwrap()
                .map(|row| {
                    let (k, v) = row.unwrap();
                    (
                        bincode::serialize(&k.value()).unwrap(),
                        bincode::serialize(&v.value()).unwrap(),
                    )
                })
                .collect()
        }};
    }
    let mut all = vec![
        rows!(BLOCKS),
        rows!(HEIGHT_INDEX),
        rows!(META),
        rows!(UTXOS),
        rows!(CLAIMED_ADDRS),
    ];
    if include_checkpoint {
        all.push(rows!(SAVED));
    }
    all
}

fn poison(path: &Path) {
    edit(path, |tx| {
        tx.open_table(UTXOS)
            .unwrap()
            .insert("junk", &b"invalid"[..])
            .unwrap();
        tx.open_table(CLAIMED_ADDRS)
            .unwrap()
            .insert("junk", 1)
            .unwrap();
    });
}

#[test]
fn maintenance_store_replays_both_modes() {
    use checkpoint::MaintenanceStore;
    let dir = tempdir().unwrap();
    let path = dir.path().join("chain.db");
    let mode = ReplayMode::Regtest;
    let open = || MaintenanceStore::open(&path, mode);
    assert!(open().is_err());
    assert!(!path.exists());
    let mut chain = Chain::new_regtest().unwrap();
    for h in 1..=2 {
        chain.mint_to_address(ADDRESS, 1_000_000).unwrap();
        BlockStore::open(&path)
            .unwrap()
            .append_block(chain.get_block_at_height(h).unwrap(), h, &[], &[], &[])
            .unwrap();
        if h == 1 {
            run(&path, mode, Action::Create, |_, _| {}).unwrap();
        }
    }
    poison(&path);
    let before = tables(&path, true);
    let session = open().unwrap();
    assert!(Database::open(&path).is_err());
    assert_eq!(session.tip(), (2, chain.best_hash().unwrap()));
    assert!(session.reindex(Some(2), |_, _| {}).is_err());
    let mut staged = false;
    assert!(session
        .execute(
            None,
            |_, _| {},
            |_| {
                staged = true;
                Err(StoreError::Corrupted("abort".into()))
            }
        )
        .is_err());
    assert!(staged);
    drop(session);
    assert!(before == tables(&path, true));
    let full = open().unwrap().reindex(None, |_, _| {}).unwrap();
    assert_eq!(full.replayed, 2);
    let after = tables(&path, true);
    assert!(before.last() == after.last());
    assert_eq!(after[3].len(), 2);
    assert!(after[4].is_empty());
    poison(&path);
    let partial = open().unwrap().reindex(Some(1), |_, _| {}).unwrap();
    assert_eq!(partial.replayed, 1);
    assert!(after == tables(&path, true));
    edit(&path, |tx| {
        tx.open_table(BLOCKS)
            .unwrap()
            .insert(hex::encode(full.hash).as_str(), &b"bad"[..])
            .unwrap();
    });
    let damaged = tables(&path, true);
    assert!(open().unwrap().reindex(None, |_, _| {}).is_err());
    assert!(damaged == tables(&path, true));
}

#[test]
fn checkpoint_create_and_replace() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("chain.db");
    drop(BlockStore::open(&path).unwrap());
    poison(&path);
    let before = tables(&path, false);
    let report = run(&path, ReplayMode::Normal, Action::Create, |_, _| {}).unwrap();
    assert_eq!(report.height, 0);
    assert_eq!(tables(&path, false), before);
    let genesis = run(&path, ReplayMode::Normal, Action::Recover(0), |_, _| {}).unwrap();
    assert_eq!(genesis.replayed, 0);
    assert!(tables(&path, false)[3..].iter().all(Vec::is_empty));
    let mut c = Chain::new_regtest().unwrap();
    c.mint_to_address(ADDRESS, 1_000_000).unwrap();
    BlockStore::open(&path)
        .unwrap()
        .append_block(c.get_block_at_height(1).unwrap(), 1, &[], &[], &[])
        .unwrap();
    let before = tables(&path, false);
    let report = run(&path, ReplayMode::Regtest, Action::Create, |_, _| {}).unwrap();
    assert_eq!(report.height, 1);
    assert_eq!(Some(report.hash), c.best_hash());
    assert_eq!(report.replayed, 1);
    assert_eq!(tables(&path, false), before);
    assert!(tables(&path, true).last().unwrap().len() > 1);
}

#[test]
fn checkpoint_matches_full_rebuild() {
    use vtorrent_node::chain::replay::Replay;
    use vtorrent_wallet::{tx_builder::sign_custom_transaction, wallet::Wallet};
    let dir = tempdir().unwrap();
    let path = dir.path().join("chain.db");
    let reference = dir.path().join("full.db");
    let wallet = Wallet::create("fixture").unwrap();
    let addr = wallet.default_address().unwrap();
    let mut chain = Chain::new_regtest_fast().unwrap();
    chain.mint_to_address(addr, 1_000_000).unwrap();
    let u = chain.get_utxos_for_address(addr).pop().unwrap();
    let first = chain.get_block_at_height(1).unwrap().clone();
    BlockStore::open(&path)
        .unwrap()
        .append_block(&first, 1, &[], &[], &[])
        .unwrap();
    let mode = ReplayMode::FastRegtest;
    run(&path, mode, Action::Create, |_, _| {}).unwrap();
    chain.mint_to_address(ADDRESS, 2_000_000).unwrap();
    let mut second = chain.get_block_at_height(2).unwrap().clone();
    let mut spend = first.transactions[0].clone();
    spend.tx_type = vtorrent_node::block::TxType::Standard;
    spend.inputs[0].prev_txid = u.txid;
    spend.inputs[0].prev_vout = u.vout;
    spend.inputs[0].script_sig.clear();
    spend.outputs[0].value -= 1000;
    let signed = sign_custom_transaction(spend, &[u], wallet.get_default_wif().unwrap()).unwrap();
    second.transactions.push(signed);
    second.header.merkle_root = second.compute_merkle_root();
    let blocks = [chain.genesis_block().clone(), first, second.clone()];
    BlockStore::open(&reference)
        .unwrap()
        .rebuild_from_fast_regtest_blocks(&blocks)
        .unwrap();
    let mut full = Replay::new(mode).unwrap();
    for b in &blocks[1..] {
        full.extend(b.clone()).unwrap();
    }
    let expected = full.snapshot().unwrap();
    BlockStore::open(&path)
        .unwrap()
        .append_block(&second, 2, &[], &[], &[])
        .unwrap();
    poison(&path);
    let mut heights = vec![];
    let report = checkpoint::run_checked(
        &path,
        mode,
        Action::Recover(1),
        |phase, h| {
            if phase == "replay" {
                heights.push(h)
            }
        },
        |state| {
            assert!(state == &expected);
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(heights, [2]);
    assert_eq!(report.replayed, 1);
    assert_eq!(report.hash, second.hash());
    assert!(tables(&path, false) == tables(&reference, false));
    let store = BlockStore::open(&path).unwrap();
    store.truncate_above(1).unwrap();
    second.transactions.pop();
    second.header.merkle_root = second.compute_merkle_root();
    store.append_block(&second, 2, &[], &[], &[]).unwrap();
    drop(store);
    assert_eq!(
        run(&path, mode, Action::Recover(1), |_, _| {})
            .unwrap()
            .hash,
        second.hash()
    );
    assert_eq!(
        BlockStore::open(&path).unwrap().all_utxos().unwrap().len(),
        2
    );
}

#[test]
fn checkpoint_recovery_failure_is_atomic() {
    let dir = tempdir().unwrap();
    let base = dir.path().join("base.db");
    let path = dir.path().join("chain.db");
    let mode = ReplayMode::Regtest;
    let mut c = Chain::new_regtest().unwrap();
    c.mint_to_address(ADDRESS, 1_000_000).unwrap();
    let mut first = c.get_block_at_height(1).unwrap().clone();
    BlockStore::open(&base)
        .unwrap()
        .append_block(&first, 1, &[], &[], &[])
        .unwrap();
    poison(&base);
    let missing = tables(&base, false);
    assert!(run(&base, mode, Action::Recover(1), |_, _| {}).is_err());
    assert!(missing == tables(&base, false));
    run(&base, mode, Action::Create, |_, _| {}).unwrap();
    let before = tables(&base, true);
    for (m, h) in [(mode, 0), (mode, 2), (ReplayMode::FastRegtest, 1)] {
        assert!(run(&base, m, Action::Recover(h), |_, _| {}).is_err());
        assert!(before == tables(&base, true));
    }
    std::fs::copy(&base, &path).unwrap();
    c.mint_to_address(ADDRESS, 2_000_000).unwrap();
    BlockStore::open(&path)
        .unwrap()
        .append_block(c.get_block_at_height(2).unwrap(), 2, &[], &[], &[])
        .unwrap();
    let advanced = tables(&path, true);
    for action in [Action::Create, Action::Recover(1)] {
        let error = checkpoint::run_checked(
            &path,
            mode,
            action,
            |_, _| {},
            |state| {
                assert_eq!(
                    state.height, 2,
                    "replacement must differ from checkpoint at 1"
                );
                Err(StoreError::Corrupted("abort staged write".into()))
            },
        )
        .err()
        .unwrap();
        assert!(error.to_string().contains("abort staged write"));
        assert!(advanced == tables(&path, true));
    }
    let recovered = run(&path, mode, Action::Recover(1), |_, _| {}).unwrap();
    assert_eq!((recovered.height, recovered.replayed), (2, 1));
    assert_eq!(Some(recovered.hash), c.best_hash());
    for chunk in [0, 1, 2] {
        std::fs::copy(&base, &path).unwrap();
        edit(&path, |tx| {
            let mut t = tx.open_table(SAVED).unwrap();
            if chunk == 2 {
                assert!(t.remove(chunk).unwrap().is_some());
            } else {
                t.insert(chunk, &[0u8][..]).unwrap();
            }
        });
        let damaged = tables(&path, true);
        assert!(run(&path, mode, Action::Recover(1), |_, _| {}).is_err());
        assert!(damaged == tables(&path, true));
    }
    std::fs::copy(&base, &path).unwrap();
    first.transactions[0].outputs[0].value += 1;
    first.header.merkle_root = first.compute_merkle_root();
    let store = BlockStore::open(&path).unwrap();
    store.truncate_above(0).unwrap();
    store.append_block(&first, 1, &[], &[], &[]).unwrap();
    drop(store);
    let changed = tables(&path, true);
    assert!(run(&path, mode, Action::Recover(1), |_, _| {}).is_err());
    assert!(changed == tables(&path, true));
    let mut invalid = c.get_block_at_height(2).unwrap().clone();
    invalid.header.timestamp = 0;
    BlockStore::open(&base)
        .unwrap()
        .append_block(&invalid, 2, &[], &[], &[])
        .unwrap();
    let changed = tables(&base, true);
    assert!(run(&base, mode, Action::Recover(1), |_, _| {}).is_err());
    assert!(changed == tables(&base, true));
}

#[test]
fn checkpoint_bad_history() {
    let dir = tempdir().unwrap();
    let base = dir.path().join("base.db");
    let path = dir.path().join("chain.db");
    let mut c = Chain::new_regtest().unwrap();
    c.mint_to_address(ADDRESS, 1_000_000).unwrap();
    let mut b = c.get_block_at_height(1).unwrap().clone();
    BlockStore::open(&base)
        .unwrap()
        .append_block(&b, 1, &[], &[], &[])
        .unwrap();
    run(&base, ReplayMode::Regtest, Action::Create, |_, _| {}).unwrap();
    let hash = hex::encode(b.hash());
    b.transactions[0].outputs[0].value += 1;
    for fault in 0..7 {
        std::fs::copy(&base, &path).unwrap();
        edit(&path, |tx| match fault {
            0 => {
                tx.open_table(BLOCKS)
                    .unwrap()
                    .insert(hash.as_str(), serde_json::to_vec(&b).unwrap().as_slice())
                    .unwrap();
            }
            1 => {
                tx.open_table(BLOCKS)
                    .unwrap()
                    .remove(hash.as_str())
                    .unwrap();
            }
            2 => {
                tx.open_table(HEIGHT_INDEX).unwrap().remove(1).unwrap();
            }
            3 => {
                tx.open_table(HEIGHT_INDEX)
                    .unwrap()
                    .insert(2, hash.as_str())
                    .unwrap();
            }
            4 => {
                tx.open_table(HEIGHT_INDEX)
                    .unwrap()
                    .insert(0, hash.as_str())
                    .unwrap();
            }
            5 => {
                tx.open_table(META)
                    .unwrap()
                    .insert("protocol_version", "2")
                    .unwrap();
            }
            _ => {
                tx.open_table(META)
                    .unwrap()
                    .insert("best_height", "0")
                    .unwrap();
            }
        });
        let before = tables(&path, true);
        assert!(
            run(&path, ReplayMode::Regtest, Action::Create, |_, _| {}).is_err(),
            "fault {fault}"
        );
        assert!(tables(&path, true) == before);
    }
}
