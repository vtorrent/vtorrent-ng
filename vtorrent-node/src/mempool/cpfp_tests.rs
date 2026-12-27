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
    let secp = Secp256k1::new();
    let key = SecretKey::from_slice(&[7; 32]).unwrap();
    let msg = Message::from_digest(tx.sighash(0, &address().p2pkh_script_pubkey()));
    let mut sig = secp.sign_ecdsa(&msg, &key).serialize_der().to_vec();
    sig.push(1);
    let mut script = vtorrent_script::Script::new();
    script.push_data(&sig).unwrap();
    script
        .push_data(&PublicKey::from_secret_key(&secp, &key).serialize())
        .unwrap();
    tx.inputs[0].script_sig = script.as_bytes().to_vec();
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
