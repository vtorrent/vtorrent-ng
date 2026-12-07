#![no_main]
use libfuzzer_sys::fuzz_target;
use std::sync::Arc;
use vtorrent_script::{AuthWitness, Engine, Script, ScriptEnv};

fuzz_target!(|data: &[u8]| {
    if data.len() < 22 {
        return;
    }
    let mut hash = [0u8; 20];
    hash.copy_from_slice(&data[..20]);
    let mut script_pubkey = Script::new();
    script_pubkey.push_data(&hash).unwrap();
    script_pubkey.push_opcode(0xb3);

    let witness = AuthWitness {
        public_key: data[20..].to_vec(),
        signature: data[20..].to_vec(),
    };
    let env = ScriptEnv {
        tx_hash: [0u8; 32],
        block_height: 100,
        block_time: 1_700_000_000,
        tx_lock_time: 0,
        input_sequence: 0xFFFFFFFF,
        utxo_height: 100,
        utxo_timestamp: 1_700_000_000,
        auth: Arc::new(vec![witness]),
    };
    let mut script_sig = Script::new();
    script_sig.push_int(0);
    let mut engine = Engine::new(env);
    let _ = engine.execute(&script_sig, &script_pubkey);
});
