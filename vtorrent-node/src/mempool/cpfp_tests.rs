use super::*;
use crate::block::{TxInput, TxOutput, TxType};
use crate::chain::Chain;
use secp256k1::{Message, PublicKey, Secp256k1, SecretKey};
use vtorrent_core::address::Address;

fn address() -> Address {
    let key = SecretKey::from_slice(&[7; 32]).unwrap();
    Address::from_pubkey(
        &PublicKey::from_secret_key(&Secp256k1::new(), &key),
        true,
        70,
    )
}

fn sign(tx: &mut Transaction) {
    sign_at(tx, 0, 7);
}

fn sign_at(tx: &mut Transaction, index: usize, byte: u8) {
    let secp = Secp256k1::new();
    let key = SecretKey::from_slice(&[byte; 32]).unwrap();
    let owner = Address::from_pubkey(&PublicKey::from_secret_key(&secp, &key), true, 70);
    let msg = Message::from_digest(tx.sighash(index, &owner.p2pkh_script_pubkey()));
    let mut sig = secp.sign_ecdsa(&msg, &key).serialize_der().to_vec();
    sig.push(1);
    let mut script = vtorrent_script::Script::new();
    script.push_data(&sig).unwrap();
    script
        .push_data(&PublicKey::from_secret_key(&secp, &key).serialize())
        .unwrap();
    tx.inputs[index].script_sig = script.as_bytes().to_vec();
}

fn mixed(parent: &Transaction, extra: [u8; 32], reverse: bool, value: u64) -> Transaction {
    let mut tx = spend(parent.txid(), value);
    tx.inputs.push(spend(extra, 1000).inputs.remove(0));
    if reverse {
        tx.inputs.reverse();
    }
    sign(&mut tx);
    sign_at(&mut tx, 1, 7);
    tx
}

fn mixed_pair(chain: &mut Chain, reverse: bool) -> (Transaction, Transaction, [u8; 32]) {
    let parent = funded(chain, 1_000);
    let extra = chain
        .mint_to_address(&address().to_string(), 100_000)
        .unwrap();
    let child = mixed(&parent, extra, reverse, 180_000);
    (parent, child, extra)
}

fn assert_mixed_pool(pool: &Mempool, parent: &Transaction, child: &Transaction) {
    assert_eq!(ids(pool), [parent.txid(), child.txid()]);
    assert_eq!(pool.total_fees(), 20_000);
    for tx in [parent, child] {
        for input in &tx.inputs {
            assert_eq!(
                pool.spender_of(&input.prev_txid, input.prev_vout),
                Some(tx.txid())
            );
        }
    }
}

#[test]
fn mixed_persisted_reload() {
    for reverse in [true, false] {
        let mut chain = Chain::new_regtest_fast().unwrap();
        let (parent, child, _) = mixed_pair(&mut chain, reverse);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mempool.json");
        let mut original = Mempool::new(2);
        admit(&mut original, &chain, &[&parent, &child]);
        original.save_to(&path).unwrap();
        drop(original);

        for child_first in [false, true] {
            if child_first {
                let entries = [(&child, 1), (&parent, 2)];
                std::fs::write(&path, serde_json::to_vec(&entries).unwrap()).unwrap();
            }
            let saved = Mempool::load_saved(&path);
            assert_eq!(saved.len(), 2);
            let mut pool = Mempool::new(2);
            for ((tx, _), (expected, fee)) in
                saved.into_iter().zip([(&parent, 1_000), (&child, 19_000)])
            {
                assert_eq!(tx.txid(), expected.txid());
                assert_eq!(pool.readmit(&chain, tx).unwrap(), fee);
            }
            assert_mixed_pool(&pool, &parent, &child);
            pool.handle_reorg(&chain, &[]);
            assert_mixed_pool(&pool, &parent, &child);
        }
    }
}

#[test]
fn mixed_parent_rollback() {
    for reverse in [true, false] {
        let mut chain = Chain::new_regtest_fast().unwrap();
        let (parent, child, extra) = mixed_pair(&mut chain, reverse);
        let funding = parent.inputs[0].prev_txid;
        let tip = chain.best_hash().unwrap();
        let mut pool = Mempool::new(2);
        admit(&mut pool, &chain, &[&parent, &child]);
        let mut miner = Mempool::new(1);
        admit(&mut miner, &chain, &[&parent]);
        let (block, _) =
            crate::testnet::build_testnet_block(&mut chain, &mut miner, &[0x51], 1).unwrap();
        assert_eq!(block.transactions.len(), 2);
        assert_eq!(block.transactions[1].txid(), parent.txid());
        pool.observe_block(&block, false, &[parent.txid()]);
        pool.handle_confirmed_block(&[parent.txid()], &[(funding, 0)]);
        assert_eq!(ids(&pool), [child.txid()]);
        assert_eq!(pool.total_fees(), 19_000);
        assert_eq!(chain.compute_tx_fee(&child), Some(19_000));
        assert_eq!(pool.spender_of(&extra, 0), Some(child.txid()));
        assert_eq!(pool.spender_of(&parent.txid(), 0), Some(child.txid()));
        assert!(!pool.is_outpoint_spent(&funding, 0));

        let (disconnected, _) = crate::chain::chain_reorg::rollback_one_block(&mut chain).unwrap();
        assert_eq!(chain.best_hash(), Some(tip));
        assert!(chain.get_utxo(&parent.txid(), 0).is_none());
        assert_eq!(chain.compute_tx_fee(&parent), Some(1_000));
        pool.handle_reorg(&chain, &disconnected);
        assert_mixed_pool(&pool, &parent, &child);

        let (block, _) =
            crate::testnet::build_testnet_block(&mut chain, &mut pool, &[0x51], 1).unwrap();
        assert_eq!(block.transactions.len(), 3);
        assert_eq!(block.transactions[1].txid(), parent.txid());
        assert_eq!(block.transactions[2].txid(), child.txid());
        assert_eq!(chain.get_utxo(&child.txid(), 0).unwrap().value, 180_000);
        assert_eq!(pool.size(), 0);
        assert_eq!(pool.total_fees(), 0);
        for id in [funding, parent.txid(), extra] {
            assert!(chain.get_utxo(&id, 0).is_none());
            assert!(!pool.is_outpoint_spent(&id, 0));
        }
    }
}

#[test]
fn mixed_cpfp_expiring_coin() {
    let mut chain = Chain::new_regtest_fast().unwrap().with_test_rent(2);
    let extra = funded(&mut chain, 2000).inputs[0].prev_txid;
    let p = funded(&mut chain, 1000);
    let mut pool = Mempool::new(3);
    admit(&mut pool, &chain, &[&p]);
    assert!(pool
        .admit_with_chain_fee(&chain, mixed(&p, extra, false, 180000))
        .is_err());
}

#[test]
fn mixed_conflicts_and_eviction() {
    let mut chain = Chain::new_regtest_fast().unwrap();
    let (p, c) = pair(&mut chain);
    let unrelated = funded(&mut chain, 2000);
    let extra = unrelated.inputs[0].prev_txid;
    let bump = mixed(&p, extra, true, 50000);
    let mut pool = Mempool::new(4);
    admit(&mut pool, &chain, &[&p, &unrelated]);
    for sibling in [false, true] {
        if sibling {
            admit(&mut pool, &chain, &[&c]);
        }
        let before = ids(&pool);
        assert!(pool.admit_with_chain_fee(&chain, bump.clone()).is_err());
        assert_eq!(ids(&pool), before);
    }
    let mut pool = Mempool::new(2);
    admit(
        &mut pool,
        &chain,
        &[&p, &mixed(&p, extra, false, 180000), &bump],
    );
    assert_eq!(pool.spender_of(&extra, 0), Some(bump.txid()));
    pool.handle_confirmed_block(&[], &[(extra, 0)]);
    assert_eq!(ids(&pool), [p.txid()]);
    admit(&mut pool, &chain, &[&bump]);
    pool.remove_transaction(&p.txid());
    assert!(!pool.is_outpoint_spent(&extra, 0));
}

#[test]
fn mixed_verify_both_and_reject_invalid_funding() {
    let mut chain = Chain::new_regtest_fast().unwrap();
    let p = funded(&mut chain, 1000);
    let other = funded(&mut chain, 2000);
    let extra = funded(&mut chain, 2000).inputs[0].prev_txid;
    let foreign = Address::from_pubkey(
        &PublicKey::from_secret_key(&Secp256k1::new(), &SecretKey::from_slice(&[8; 32]).unwrap()),
        true,
        70,
    );
    let mut wrong = mixed(
        &p,
        chain.mint_to_address(&foreign.to_string(), 100000).unwrap(),
        false,
        180000,
    );
    sign_at(&mut wrong, 1, 8);
    let mut pool = Mempool::new(10);
    admit(&mut pool, &chain, &[&p, &other]);
    let valid = mixed(&p, extra, false, 180000);
    for index in 0..2 {
        let mut bad = valid.clone();
        bad.inputs[index].script_sig.clear();
        assert!(pool.admit_with_chain_fee(&chain, bad).is_err());
    }
    let mut overflow = valid.clone();
    overflow.outputs.push(overflow.outputs[0].clone());
    overflow.outputs[1].value = u64::MAX;
    sign(&mut overflow);
    sign_at(&mut overflow, 1, 7);
    for tx in [
        wrong,
        overflow,
        mixed(&p, p.txid(), false, 90000),
        mixed(&p, other.txid(), false, 90000),
        mixed(&p, p.inputs[0].prev_txid, false, 90000),
    ] {
        assert!(pool.admit_with_chain_fee(&chain, tx).is_err());
    }
    chain.set_governance_test_activation(1);
    chain.governance.locked_utxos.insert(
        (extra, 0),
        crate::governance::VoteLock {
            txid: extra,
            vout: 0,
            unlock_height: 100,
            voter: address().to_string(),
            proposal_id: [0; 8],
            voting_origin: (extra, 0),
            voting_value: 100000,
            voting_origin_height: 1,
        },
    );
    assert!(pool.admit_with_chain_fee(&chain, valid.clone()).is_err());
    chain.governance.locked_utxos.clear();
    admit(&mut pool, &chain, &[&valid]);
}

fn spend(prev_txid: [u8; 32], value: u64) -> Transaction {
    let mut tx = Transaction {
        version: 1,
        tx_type: TxType::Standard,
        inputs: vec![TxInput {
            prev_txid,
            prev_vout: 0,
            script_sig: vec![],
            sequence: u32::MAX - 2,
        }],
        outputs: vec![TxOutput {
            value,
            script_pubkey: address().p2pkh_script_pubkey(),
        }],
        lock_time: 0,
        claim_address: None,
        claim_signature: None,
        auth: vec![],
    };
    sign(&mut tx);
    tx
}

fn funded(chain: &mut Chain, fee: u64) -> Transaction {
    let id = chain
        .mint_to_address(&address().to_string(), 100_000)
        .unwrap();
    spend(id, 100_000 - fee)
}

fn pair(chain: &mut Chain) -> (Transaction, Transaction) {
    let parent = funded(chain, 1_000);
    let child = spend(parent.txid(), 90_000);
    (parent, child)
}

fn ids(pool: &Mempool) -> Vec<[u8; 32]> {
    pool.get_transactions()
        .iter()
        .map(Transaction::txid)
        .collect()
}

#[test]
fn history_cpfp_unseen_child_excludes_parent() {
    let mut chain = Chain::new_regtest_fast().unwrap();
    let (p, c) = pair(&mut chain);
    let mut observer = Mempool::new(10);
    let mut miner = Mempool::new(10);
    observer.admit_with_chain_fee(&chain, p.clone()).unwrap();
    miner.admit_with_chain_fee(&chain, p.clone()).unwrap();
    miner.admit_with_chain_fee(&chain, c.clone()).unwrap();
    let (block, _) =
        crate::testnet::build_testnet_block(&mut chain, &mut miner, &[0x51], 1).unwrap();
    let confirmed: Vec<_> = block.transactions.iter().map(Transaction::txid).collect();
    assert!(confirmed.contains(&p.txid()) && confirmed.contains(&c.txid()));
    observer.observe_block(&block, false, &confirmed);
    observer.handle_confirmed_block(&confirmed, &[]);
    for _ in 0..5 {
        crate::testnet::build_testnet_block(&mut chain, &mut observer, &[0x51], 1).unwrap();
    }
    assert_eq!(observer.history.outcomes(), (0, 0));
}

#[test]
fn history_cpfp_preserves_eviction_miss() {
    let mut chain = Chain::new_regtest_fast().unwrap();
    let (p, c) = pair(&mut chain);
    let mut pool = Mempool::new(10);
    pool.admit_with_chain_fee(&chain, p.clone()).unwrap();
    pool.remove_transaction(&p.txid());
    pool.admit_with_chain_fee(&chain, p).unwrap();
    pool.admit_with_chain_fee(&chain, c).unwrap();
    for _ in 0..6 {
        crate::testnet::build_testnet_block(&mut chain, &mut pool, &[0x51], 1).unwrap();
    }
    assert_eq!(pool.history.outcomes(), (0, 1));
}

#[test]
fn history_restart_pending() {
    let mut chain = Chain::new_regtest_fast().unwrap();
    let tx = funded(&mut chain, 2000);
    let mut original = Mempool::new(10);
    original.admit_with_chain_fee(&chain, tx.clone()).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history");
    original.history_snapshot().save(&path, "local").unwrap();
    let mut pool = Mempool::new(10);
    pool.readmit(&chain, tx).unwrap();
    pool.restore_history(&path, "local", &chain);
    for _ in 0..6 {
        crate::testnet::build_testnet_block(&mut chain, &mut pool, &[0x51], 1).unwrap();
    }
    assert_eq!(pool.history.outcomes(), (1, 0));
}

#[test]
fn history_signed_payments() {
    let mut chain = Chain::new_regtest_fast().unwrap();
    let (p, c) = pair(&mut chain);
    let original = funded(&mut chain, 2000);
    let replacement = spend(original.inputs[0].prev_txid, 90000);
    let mut pool = Mempool::new(100);
    for tx in [p.clone(), p, c, original, replacement] {
        pool.admit_with_chain_fee(&chain, tx).unwrap();
    }
    for _ in 0..6 {
        crate::testnet::build_testnet_block(&mut chain, &mut pool, &[0x51], 1).unwrap();
    }
    assert_eq!(pool.history.outcomes(), (1, 1));
    pool.handle_reorg(&chain, &[]);
    assert_eq!(pool.history.outcomes(), (0, 0));
}

#[test]
fn cpfp_activity() {
    let mut chain = Chain::new_regtest_fast().unwrap();
    let (p, c) = pair(&mut chain);
    let mut pool = Mempool::new(10);
    pool.admit_with_chain_fee(&chain, p.clone()).unwrap();
    pool.admit_with_chain_fee(&chain, c.clone()).unwrap();
    let check = |chain: &Chain, pool: &Mempool| {
        let rows = crate::activity::wallet_activity(chain, pool, &[address().to_string()], 10, 1);
        let row = rows
            .iter()
            .find(|row| row.txid == hex::encode(c.txid()))
            .unwrap();
        assert_eq!((row.amount_satoshis, row.fee_satoshis), (9000, 9000));
        assert_eq!(row.tx_type, "send");
    };
    check(&chain, &pool);
    let mut miner = Mempool::new(10);
    miner.admit_with_chain_fee(&chain, p.clone()).unwrap();
    crate::testnet::build_testnet_block(&mut chain, &mut miner, &[0x51], 1).unwrap();
    pool.handle_confirmed_block(&[p.txid()], &[(p.inputs[0].prev_txid, 0)]);
    check(&chain, &pool);
}

#[test]
fn cpfp_recovery() {
    let mut chain = Chain::new_regtest_fast().unwrap();
    let (p, c) = pair(&mut chain);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mempool.json");
    std::fs::write(&path, serde_json::to_vec(&[(&c, 1), (&p, 2)]).unwrap()).unwrap();
    let mut pool = Mempool::new(10);
    for (tx, _) in Mempool::load_saved(&path) {
        pool.admit_with_chain_fee(&chain, tx).unwrap();
    }
    assert_eq!(ids(&pool), [p.txid(), c.txid()]);
    assert_eq!(pool.total_fees(), 10_000);
    pool.entries.get_mut(&c.txid()).unwrap().received_at = 123;
    pool.handle_reorg(&chain, &[]);
    assert_eq!(ids(&pool), [p.txid(), c.txid()]);
    assert_eq!(pool.entries[&c.txid()].received_at, 123);
    let empty = Chain::new_regtest_fast().unwrap();
    pool.handle_reorg(&empty, &[c, p]);
    assert_eq!(pool.size(), 0);
}

#[test]
fn cpfp_reorg_competitors_face_the_intact_pair() {
    let mut chain = Chain::new_regtest_fast().unwrap();
    let (p, c) = pair(&mut chain);
    let competitors = [funded(&mut chain, 3_000), funded(&mut chain, 3_000)];
    let mut pool = Mempool::new(2);
    admit(&mut pool, &chain, &[&p, &c]);
    pool.handle_reorg(&chain, &competitors);
    assert_eq!(ids(&pool), [p.txid(), c.txid()]);
    assert_eq!(pool.total_fees(), 10_000);
}

#[test]
fn cpfp_reorg_preserves_valid_child_below_new_floor() {
    let mut chain = Chain::new_regtest_fast().unwrap();
    let p = funded(&mut chain, 9_000);
    let c = spend(p.txid(), 90_000);
    let mut pool = Mempool::new(2);
    admit(&mut pool, &chain, &[&p, &c]);
    pool.entries.get_mut(&c.txid()).unwrap().received_at = 123;
    pool.min_fee_rate = pool.entries[&c.txid()].fee_rate() + 1;
    pool.handle_reorg(&chain, &[]);
    assert_eq!(ids(&pool), [p.txid(), c.txid()]);
    assert_eq!(pool.entries[&c.txid()].received_at, 123);
}

#[test]
fn cpfp_parent_rollback() {
    let mut chain = Chain::new_regtest_fast().unwrap();
    let (p, c) = pair(&mut chain);
    let mut pool = Mempool::new(10);
    pool.handle_reorg(&chain, &[c.clone(), p.clone()]);
    assert_eq!(ids(&pool), [p.txid(), c.txid()]);
    let funding = chain.get_block_at_height(1).unwrap().clone();
    let mut before = Chain::new_regtest_fast().unwrap();
    before.add_block(funding).unwrap();
    let mut miner = Mempool::new(10);
    admit(&mut miner, &chain, &[&p]);
    crate::testnet::build_testnet_block(&mut chain, &mut miner, &[0x51], 1).unwrap();
    pool.handle_reorg(&chain, &[]);
    assert_eq!(ids(&pool), [c.txid()]);
    pool.handle_reorg(&before, std::slice::from_ref(&p));
    assert_eq!(ids(&pool), [p.txid(), c.txid()]);
    assert_eq!(pool.total_fees(), 10_000);
}

fn admit(pool: &mut Mempool, chain: &Chain, txs: &[&Transaction]) {
    for tx in txs {
        pool.admit_with_chain_fee(chain, (*tx).clone()).unwrap();
    }
}

#[test]
fn cpfp_priority() {
    let mut chain = Chain::new_regtest_fast().unwrap();
    let (p, c) = pair(&mut chain);
    let other = funded(&mut chain, 3_000);
    let mut pool = Mempool::new(10);
    admit(&mut pool, &chain, &[&p, &other, &c]);
    let expected = [p.txid(), c.txid(), other.txid()];
    assert_eq!(ids(&pool), expected);
    let (block, _) =
        crate::testnet::build_testnet_block(&mut chain, &mut pool, &[0x51], 1).unwrap();
    assert_eq!(
        block.transactions[1..]
            .iter()
            .map(Transaction::txid)
            .collect::<Vec<_>>(),
        expected
    );
    assert_eq!(pool.size(), 0);
}

#[test]
fn cpfp_lower_rate_child_does_not_demote_parent() {
    let mut chain = Chain::new_regtest_fast().unwrap();
    let p = funded(&mut chain, 9_000);
    let c = spend(p.txid(), 90_000);
    let other = funded(&mut chain, 7_000);
    let mut pool = Mempool::new(10);
    admit(&mut pool, &chain, &[&p, &other, &c]);
    assert_eq!(ids(&pool), [p.txid(), other.txid(), c.txid()]);
    let mut tied = Mempool::new(10);
    for tx in [&p, &other] {
        tied.add_transaction_with_fee(tx.clone(), tx.serialized_size() as u64 * 10)
            .unwrap();
    }
    let mut expected = [p.txid(), other.txid()];
    expected.sort();
    assert_eq!(ids(&tied), expected);
}

#[test]
fn cpfp_capacity() {
    let mut chain = Chain::new_regtest_fast().unwrap();
    let (p, c) = pair(&mut chain);
    let other = funded(&mut chain, 3_000);
    let high = funded(&mut chain, 20_000);
    let mut one = Mempool::new(1);
    admit(&mut one, &chain, &[&p]);
    assert!(one.admit_with_chain_fee(&chain, c.clone()).is_err());
    assert_eq!(ids(&one), [p.txid()]);
    for mut pool in [
        Mempool::new(2),
        Mempool::with_byte_limit(10, (p.serialized_size() + c.serialized_size()) as u64 + 5),
    ] {
        admit(&mut pool, &chain, &[&p, &other, &c]);
        assert_eq!(ids(&pool), [p.txid(), c.txid()]);
        assert!(pool.admit_with_chain_fee(&chain, other.clone()).is_err());
        assert_eq!(ids(&pool), [p.txid(), c.txid()]);
        admit(&mut pool, &chain, &[&high]);
        assert_eq!(ids(&pool), [high.txid()]);
    }
}

#[test]
fn cpfp_replacement_is_atomic() {
    let mut chain = Chain::new_regtest_fast().unwrap();
    let (p, c) = pair(&mut chain);
    let mut pool = Mempool::with_byte_limit(10, 500);
    admit(&mut pool, &chain, &[&p, &c]);
    let mut replacement = spend(p.inputs[0].prev_txid, 50_000);
    let mut large = replacement.clone();
    large.outputs.extend(vec![
        TxOutput {
            value: 600,
            script_pubkey: address().p2pkh_script_pubkey()
        };
        12
    ]);
    sign(&mut large);
    assert!(pool.admit_with_chain_fee(&chain, large).is_err());
    assert_eq!(ids(&pool), [p.txid(), c.txid()]);
    replacement.inputs[0].sequence = u32::MAX;
    sign(&mut replacement);
    assert!(pool.admit_with_chain_fee(&chain, replacement).is_err());
    let rbf = spend(p.inputs[0].prev_txid, 50_000);
    admit(&mut pool, &chain, &[&rbf]);
    assert_eq!(ids(&pool), [rbf.txid()]);
}

#[test]
fn cpfp_cleanup() {
    let mut chain = Chain::new_regtest_fast().unwrap();
    let (p, c) = pair(&mut chain);
    let mut pool = Mempool::new(10);
    admit(&mut pool, &chain, &[&p, &c]);
    let mut removed = pool.clone();
    removed.remove_transaction(&p.txid());
    assert_eq!(removed.size(), 0);
    let mut conflict = pool.clone();
    conflict.handle_confirmed_block(&[], &[(p.inputs[0].prev_txid, 0)]);
    assert_eq!(conflict.size(), 0);
    for (id, count) in [(p.txid(), 2), (c.txid(), 1)] {
        let mut stale = pool.clone();
        stale.entries.get_mut(&id).unwrap().received_at = 0;
        assert_eq!(stale.evict_stale(Mempool::STALE_TX_TTL_SECS + 1), count);
        assert_eq!(stale.size(), 2 - count);
    }
    pool.handle_confirmed_block(&[p.txid()], &[(p.inputs[0].prev_txid, 0)]);
    assert_eq!(ids(&pool), [c.txid()]);
}

#[test]
fn cpfp_signed_admission() {
    let mut chain = Chain::new_regtest_fast().unwrap();
    let (parent, child) = pair(&mut chain);
    let mut pool = Mempool::new(10);
    assert!(pool.admit_with_chain_fee(&chain, child.clone()).is_err());
    assert_eq!(
        pool.admit_with_chain_fee(&chain, parent.clone()).unwrap(),
        1_000
    );
    let mut forged = child.clone();
    forged.outputs[0].value -= 1;
    let mut missing = child.clone();
    missing.inputs[0].prev_vout = 3;
    sign(&mut missing);
    let mut mixed = child.clone();
    mixed
        .inputs
        .push(funded(&mut chain, 2_000).inputs.remove(0));
    sign(&mut mixed);
    for bad in [
        forged,
        missing,
        mixed,
        spend(parent.txid(), 98_001),
        spend(parent.txid(), 100_000),
    ] {
        assert!(pool.admit_with_chain_fee(&chain, bad).is_err());
    }
    assert_eq!(pool.size(), 1);
    assert!(chain.compute_tx_fee(&child).is_none());
    assert_eq!(
        pool.admit_with_chain_fee(&chain, child.clone()).unwrap(),
        9_000
    );
    assert!(pool
        .admit_with_chain_fee(&chain, spend(child.txid(), 70_000))
        .is_err());
    assert_eq!(pool.size(), 2);
}

#[test]
fn cpfp_one_standard_output_only() {
    let mut chain = Chain::new_regtest_fast().unwrap();
    let mut parent = funded(&mut chain, 1_000);
    parent.outputs[0].value = 33_000;
    parent.outputs.push(parent.outputs[0].clone());
    parent.outputs.push(TxOutput {
        value: 33_000,
        script_pubkey: vec![0x51],
    });
    sign(&mut parent);
    let mut pool = Mempool::new(10);
    pool.admit_with_chain_fee(&chain, parent.clone()).unwrap();
    let mut child = spend(parent.txid(), 25_000);
    child.inputs[0].prev_vout = 2;
    child.inputs[0].script_sig.clear();
    assert!(pool.admit_with_chain_fee(&chain, child.clone()).is_err());
    child.inputs[0].prev_vout = 1;
    sign(&mut child);
    assert_eq!(pool.admit_with_chain_fee(&chain, child).unwrap(), 8_000);
    assert!(pool
        .admit_with_chain_fee(&chain, spend(parent.txid(), 25_000))
        .is_err());
}
