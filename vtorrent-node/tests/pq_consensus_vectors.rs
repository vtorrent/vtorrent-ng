use vtorrent_node::atomic_swap::Htlc;
use vtorrent_node::block::{AuthWitness, Transaction, TxInput, TxOutput, TxType};
use vtorrent_pq::PqKeypair;
use vtorrent_script::Script;

const MAKER_V: &str = "VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k";
const TAKER_V: &str = "VQ2BZDB3MzX5CEKVCoFJpzqw4eisdEMJHh";
const PREIMAGE: [u8; 32] = [0x05; 32];
const EXPIRY: u32 = 1_800_000_000;
const AMOUNT: u64 = 100_000_000;
const FEE: u64 = 100_000;

#[derive(serde::Serialize, serde::Deserialize)]
struct Vectors {
    preimage: String,
    hash_lock: String,
    claim_auth_public_key: String,
    claim_auth_signature: String,
    refund_auth_public_key: String,
    refund_auth_signature: String,
    transaction_serialized: String,
    transaction_txid: String,
    transaction_sighash: String,
    refund_transaction_sighash: String,
    script_p2pqh: String,
    script_p2pqcs: String,
    script_pq_htlc: String,
    claim_script_sig: String,
    refund_script_sig: String,
}

fn build_vector() -> Vectors {
    let claim_key = PqKeypair::from_seed([0x03; 32]);
    let refund_key = PqKeypair::from_seed([0x04; 32]);
    let claim_pq = claim_key.address().encode();
    let refund_pq = refund_key.address().encode();
    let hash_lock = {
        use sha2::{Digest, Sha256};
        let digest = Sha256::digest(PREIMAGE);
        let mut hash = [0u8; 32];
        hash.copy_from_slice(&digest);
        hash
    };
    let funding_txid = [0x06; 32];
    let htlc = Htlc::with_expiry_pq(
        hash_lock,
        TAKER_V.to_string(),
        MAKER_V.to_string(),
        claim_pq,
        refund_pq,
        EXPIRY,
        AMOUNT,
    )
    .unwrap();
    let script = htlc.build_script().unwrap();

    let mut claim = htlc
        .build_claim_tx_unsigned(funding_txid, &PREIMAGE, FEE)
        .unwrap();
    claim.auth = vec![AuthWitness {
        public_key: claim_key.public_key_bytes(),
        signature: Vec::new(),
    }];
    let claim_sighash = claim.sighash(0, &script);
    claim.auth[0].signature = claim_key.sign_digest(&claim_sighash);
    let mut claim_script_sig = Script::new();
    claim_script_sig.push_int(0);
    claim_script_sig.push_data(&PREIMAGE).unwrap();
    claim_script_sig.push_opcode(0x51);
    claim.inputs[0].script_sig = claim_script_sig.as_bytes().to_vec();

    let mut refund = htlc.build_refund_tx_unsigned(funding_txid, FEE).unwrap();
    refund.auth = vec![AuthWitness {
        public_key: refund_key.public_key_bytes(),
        signature: Vec::new(),
    }];
    let refund_sighash = refund.sighash(0, &script);
    refund.auth[0].signature = refund_key.sign_digest(&refund_sighash);
    let mut refund_script_sig = Script::new();
    refund_script_sig.push_int(0);
    refund_script_sig.push_opcode(0x00);
    refund.inputs[0].script_sig = refund_script_sig.as_bytes().to_vec();

    let p2pqh = vtorrent_script::standard::build_p2pqh(&[0x33; 20]).unwrap();
    let p2pqcs = vtorrent_script::standard::build_p2pqcs(
        &claim_key.address().hash,
        &refund_key.address().hash,
        EXPIRY,
    )
    .unwrap();

    Vectors {
        preimage: hex::encode(PREIMAGE),
        hash_lock: hex::encode(hash_lock),
        claim_auth_public_key: hex::encode(&claim.auth[0].public_key),
        claim_auth_signature: hex::encode(&claim.auth[0].signature),
        refund_auth_public_key: hex::encode(&refund.auth[0].public_key),
        refund_auth_signature: hex::encode(&refund.auth[0].signature),
        transaction_serialized: hex::encode(bincode::serialize(&claim).unwrap()),
        transaction_txid: hex::encode(claim.txid()),
        transaction_sighash: hex::encode(claim_sighash),
        refund_transaction_sighash: hex::encode(refund_sighash),
        script_p2pqh: hex::encode(p2pqh.as_bytes()),
        script_p2pqcs: hex::encode(p2pqcs.as_bytes()),
        script_pq_htlc: hex::encode(&script),
        claim_script_sig: hex::encode(&claim.inputs[0].script_sig),
        refund_script_sig: hex::encode(&refund.inputs[0].script_sig),
    }
}

#[test]
fn pinned_pq_consensus_bytes_are_unmoved() {
    let v: Vectors = serde_json::from_str(include_str!("vectors/pq_consensus.json")).unwrap();
    let built = build_vector();
    assert_eq!(built.transaction_serialized, v.transaction_serialized);
    assert_eq!(built.transaction_txid, v.transaction_txid);
    assert_eq!(built.transaction_sighash, v.transaction_sighash);
    assert_eq!(
        built.refund_transaction_sighash,
        v.refund_transaction_sighash
    );
    assert_eq!(built.claim_auth_public_key, v.claim_auth_public_key);
    assert_eq!(built.claim_auth_signature, v.claim_auth_signature);
    assert_eq!(built.refund_auth_public_key, v.refund_auth_public_key);
    assert_eq!(built.refund_auth_signature, v.refund_auth_signature);
    assert_eq!(built.script_p2pqh, v.script_p2pqh);
    assert_eq!(built.script_p2pqcs, v.script_p2pqcs);
    assert_eq!(built.script_pq_htlc, v.script_pq_htlc);
    assert_eq!(built.claim_script_sig, v.claim_script_sig);
    assert_eq!(built.refund_script_sig, v.refund_script_sig);
}

#[test]
fn claim_requires_a_32_byte_preimage() {
    use std::sync::Arc;
    use vtorrent_script::{Engine, ScriptEnv};

    let built = build_vector();
    let preimage = hex::decode(&built.preimage).unwrap();
    let mut long = preimage.clone();
    long.push(0);
    let script = Script::from_bytes(hex::decode(&built.script_pq_htlc).unwrap()).unwrap();
    let sighash: [u8; 32] = hex::decode(&built.transaction_sighash)
        .unwrap()
        .try_into()
        .unwrap();
    let auth = AuthWitness {
        public_key: hex::decode(&built.claim_auth_public_key).unwrap(),
        signature: hex::decode(&built.claim_auth_signature).unwrap(),
    };
    let run = |preimage: &[u8]| {
        let mut script_sig = Script::new();
        script_sig.push_int(0);
        script_sig.push_data(preimage).unwrap();
        script_sig.push_opcode(0x51);
        let env = ScriptEnv {
            tx_hash: sighash,
            block_height: 100,
            block_time: EXPIRY,
            tx_lock_time: 0,
            input_sequence: 0xFFFF_FFFF,
            utxo_height: 100,
            utxo_timestamp: 1_700_000_000,
            auth: Arc::new(vec![auth.clone()]),
        };
        Engine::new(env).execute(&script_sig, &script)
    };
    assert!(run(&preimage[..31]).is_err());
    assert!(run(&long).is_err());
    assert!(run(&preimage).is_ok());
}

#[test]
fn claim_rejects_a_31_byte_preimage_even_when_its_hash_matches() {
    use std::sync::Arc;
    use vtorrent_script::{Engine, ScriptEnv};

    let claim_key = PqKeypair::from_seed([0x03; 32]);
    let refund_key = PqKeypair::from_seed([0x04; 32]);
    let preimage = [0x07u8; 31];
    let hash_lock = {
        use sha2::{Digest, Sha256};
        let digest = Sha256::digest(preimage);
        let mut hash = [0u8; 32];
        hash.copy_from_slice(&digest);
        hash
    };
    let htlc = Htlc::with_expiry_pq(
        hash_lock,
        TAKER_V.to_string(),
        MAKER_V.to_string(),
        claim_key.address().encode(),
        refund_key.address().encode(),
        EXPIRY,
        AMOUNT,
    )
    .unwrap();
    let script_bytes = htlc.build_script().unwrap();
    let script = Script::from_bytes(script_bytes.clone()).unwrap();
    let mut claim = Transaction {
        version: 2,
        tx_type: TxType::AtomicSwap,
        inputs: vec![TxInput {
            prev_txid: [0x06; 32],
            prev_vout: 0,
            script_sig: Vec::new(),
            sequence: u32::MAX - 2,
        }],
        outputs: vec![TxOutput {
            value: AMOUNT - FEE,
            script_pubkey: vec![0x51],
        }],
        lock_time: 0,
        claim_address: Some(TAKER_V.to_string()),
        claim_signature: None,
        auth: vec![AuthWitness {
            public_key: claim_key.public_key_bytes(),
            signature: Vec::new(),
        }],
    };
    let sighash = claim.sighash(0, &script_bytes);
    claim.auth[0].signature = claim_key.sign_digest(&sighash);

    let mut script_sig = Script::new();
    script_sig.push_int(0);
    script_sig.push_data(&preimage).unwrap();
    script_sig.push_opcode(0x51);
    let env = ScriptEnv {
        tx_hash: sighash,
        block_height: 100,
        block_time: EXPIRY,
        tx_lock_time: 0,
        input_sequence: 0xFFFF_FFFF,
        utxo_height: 100,
        utxo_timestamp: 1_700_000_000,
        auth: Arc::new(claim.auth.clone()),
    };
    assert!(
        Engine::new(env).execute(&script_sig, &script).is_err(),
        "the 31-byte preimage must fail OP_SIZE even though its hash matches"
    );
}

#[test]
fn refund_respects_the_cltv_boundary() {
    use std::sync::Arc;
    use vtorrent_script::{Engine, ScriptEnv};

    let built = build_vector();
    let script = Script::from_bytes(hex::decode(&built.script_pq_htlc).unwrap()).unwrap();
    let sighash: [u8; 32] = hex::decode(&built.refund_transaction_sighash)
        .unwrap()
        .try_into()
        .unwrap();
    let auth = AuthWitness {
        public_key: hex::decode(&built.refund_auth_public_key).unwrap(),
        signature: hex::decode(&built.refund_auth_signature).unwrap(),
    };
    let run = |lock_time: u32| {
        let mut script_sig = Script::new();
        script_sig.push_int(0);
        script_sig.push_opcode(0x00);
        let env = ScriptEnv {
            tx_hash: sighash,
            block_height: 100,
            block_time: EXPIRY,
            tx_lock_time: lock_time,
            input_sequence: 0,
            utxo_height: 100,
            utxo_timestamp: 1_700_000_000,
            auth: Arc::new(vec![auth.clone()]),
        };
        Engine::new(env).execute(&script_sig, &script)
    };
    assert!(run(EXPIRY - 1).is_err());
    assert!(run(EXPIRY).is_ok());
}

#[test]
#[ignore]
fn generate_pq_consensus_vectors() {
    std::fs::write(
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/vectors/pq_consensus.json"
        ),
        serde_json::to_vec_pretty(&build_vector()).unwrap(),
    )
    .unwrap();
}
