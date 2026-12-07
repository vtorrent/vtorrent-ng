#![no_main]
use libfuzzer_sys::fuzz_target;
use std::sync::Arc;
use vtorrent_pq::PqKeypair;
use vtorrent_script::{AuthWitness, Engine, Script, ScriptEnv};

fuzz_target!(|data: &[u8]| {
    if data.len() < 2 {
        return;
    }

    // Keep the generic script-engine path: arbitrary scriptSig/scriptPubKey.
    if data[0] & 1 == 0 {
        let mid = data.len() / 2;
        let script_sig = Script::from_bytes(data[..mid].to_vec()).unwrap_or_default();
        let script_pubkey = Script::from_bytes(data[mid..].to_vec()).unwrap_or_default();
        let env = ScriptEnv {
            tx_hash: [0u8; 32],
            block_height: 100,
            block_time: 1_700_000_000,
            tx_lock_time: 0,
            input_sequence: 0xFFFFFFFF,
            utxo_height: 100,
            utxo_timestamp: 1_700_000_000,
            auth: Default::default(),
        };
        let _ = Engine::new(env).execute(&script_sig, &script_pubkey);
        return;
    }

    // PQ path: a real key and a valid/mutated signature reach verify_digest.
    let mut seed = [0u8; 32];
    let seed_len = data.len().min(32);
    seed[..seed_len].copy_from_slice(&data[..seed_len]);
    let key = PqKeypair::from_seed(seed);
    let tx_hash = [0x42u8; 32];
    let mut signature = key.sign_digest(&tx_hash);
    if data.get(32).copied().unwrap_or(0) & 1 == 1 && !signature.is_empty() {
        signature[0] ^= 0xff;
    }
    let witness = AuthWitness {
        public_key: key.public_key_bytes(),
        signature,
    };
    let witnesses = match data.get(33).copied().unwrap_or(0) % 3 {
        0 => vec![witness.clone()],
        1 => vec![witness.clone(), witness],
        _ => Vec::new(),
    };
    let index = data.get(34).copied().unwrap_or(0) % 3;
    let mut script_sig = Script::new();
    script_sig.push_int(index);
    let mut script_pubkey = Script::new();
    script_pubkey.push_data(&key.address().hash).unwrap();
    script_pubkey.push_opcode(0xb3);
    let env = ScriptEnv {
        tx_hash,
        block_height: 100,
        block_time: 1_700_000_000,
        tx_lock_time: 0,
        input_sequence: 0xFFFFFFFF,
        utxo_height: 100,
        utxo_timestamp: 1_700_000_000,
        auth: Arc::new(witnesses),
    };
    let _ = Engine::new(env).execute(&script_sig, &script_pubkey);
});
