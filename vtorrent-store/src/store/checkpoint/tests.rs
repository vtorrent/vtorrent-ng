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

fn tables(path: &Path, include_checkpoint: bool) -> Vec<Vec<(Vec<u8>, Vec<u8>)>> {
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
fn checkpoint_create_and_replace() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("chain.db");
    drop(BlockStore::open(&path).unwrap());
    poison(&path);
    let before = tables(&path, false);
    let report = run(&path, ReplayMode::Normal, Action::Create, |_, _| {}).unwrap();
    assert_eq!(report.height, 0);
    assert_eq!(tables(&path, false), before);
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
