#![cfg(target_os = "linux")]

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;
use vtorrent_core::attestation::{FundingAttestation, ATTESTATION_VERSION};
use vtorrent_node::block::{Transaction, TxOutput, TxType};
use vtorrent_script::{Engine, Script, ScriptEnv};

fn write_attestation(dir: &Path, funding: &Transaction) -> (std::path::PathBuf, String) {
    let key = secp256k1::SecretKey::from_slice(&[7u8; 32]).unwrap();
    let secp = secp256k1::Secp256k1::new();
    let pinned = hex::encode(secp256k1::PublicKey::from_secret_key(&secp, &key).serialize());
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let mut attestation = FundingAttestation {
        version: ATTESTATION_VERSION,
        network: "vtorrent-regtest".into(),
        txid: hex::encode(funding.txid()),
        vout: 0,
        value_satoshis: funding.outputs[0].value,
        script_pubkey: hex::encode(&funding.outputs[0].script_pubkey),
        block_hash: "33".repeat(32),
        block_height: 100,
        confirmations: 6,
        tip_hash: "44".repeat(32),
        tip_height: 105,
        mempool_spend: false,
        issued_at: now,
        expires_at: now + 3_600,
        attestor_pubkey: String::new(),
        signature: String::new(),
    };
    attestation.sign(&key).unwrap();
    let path = dir.join("attestation.json");
    std::fs::write(&path, serde_json::to_vec(&attestation).unwrap()).unwrap();
    (path, pinned)
}

fn run_spend(command: &str) -> std::process::Output {
    let mut child = Command::new("script")
        .args(["-q", "-e", "-c", command, "/dev/null"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"YES\ntest-passphrase\n")
        .unwrap();
    child.wait_with_output().unwrap()
}

#[test]
fn offline_pq_spend_signs_the_cold_branch_and_verifies() {
    let dir = std::env::temp_dir().join(format!(
        "vtr-cli-pq-spend-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();

    let keys = vtorrent_wallet::wallet::generate_pq_cold_stake_keys(0, None).unwrap();
    let key_path = dir.join("pq-spending-key");
    vtorrent_wallet::pq_cold_stake_export::export_pq_spending_key(
        &key_path,
        keys.spending_seed.as_str(),
        &keys.spending_address,
        &keys.staking_address,
        keys.locktime,
        "test-passphrase",
    )
    .unwrap();

    let funding = Transaction {
        version: 1,
        tx_type: TxType::Standard,
        inputs: vec![],
        outputs: vec![TxOutput {
            value: 100_000,
            script_pubkey: keys.script_pubkey.clone(),
        }],
        lock_time: 0,
        claim_address: None,
        claim_signature: None,
        auth: Vec::new(),
    };
    let (attestation_path, pinned) = write_attestation(&dir, &funding);

    let command = format!(
        "{} cold-stake spend-pq --key-file {} --script {} --funding-txid {} --vout 0 \
         --funding-tx {} --attestation {} --attestor-pubkey {} --network vtorrent-regtest \
         --min-confirmations 6 --to {} --amount-sat 99000 --fee-sat 1000 --max-fee-sat 1000",
        env!("CARGO_BIN_EXE_vtorrent-cli"),
        key_path.display(),
        hex::encode(&keys.script_pubkey),
        hex::encode(funding.txid()),
        hex::encode(bincode::serialize(&funding).unwrap()),
        attestation_path.display(),
        pinned,
        keys.spending_address,
    );

    let mut child = Command::new("script")
        .args(["-q", "-e", "-c", &command, "/dev/null"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"YES\ntest-passphrase\n")
        .unwrap();
    let result = child.wait_with_output().unwrap();
    let output = String::from_utf8_lossy(&result.stdout);
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(result.status.success(), "{output} {stderr}");
    assert!(
        output.contains("100000 sat") || stderr.contains("100000 sat"),
        "the CLI did not report the transaction-derived value: {output} {stderr}"
    );

    let raw = output
        .lines()
        .find_map(|line| line.trim().strip_prefix("raw_tx: "))
        .unwrap_or_else(|| panic!("no raw_tx in CLI output: {output} {stderr}"));
    let spend: Transaction = bincode::deserialize(&hex::decode(raw).unwrap()).unwrap();
    assert_eq!(spend.inputs[0].prev_txid, funding.txid());
    assert_eq!(spend.outputs.iter().map(|o| o.value).sum::<u64>(), 99_000);

    let env = ScriptEnv {
        tx_hash: spend.sighash(0, &keys.script_pubkey),
        tx_lock_time: spend.lock_time,
        input_sequence: spend.inputs[0].sequence,
        auth: Arc::new(spend.auth.clone()),
        ..Default::default()
    };
    Engine::new(env)
        .execute(
            &Script::from_bytes(spend.inputs[0].script_sig.clone()).unwrap(),
            &Script::from_bytes(keys.script_pubkey.clone()).unwrap(),
        )
        .expect("the offline PQ spend must satisfy the cold branch");
}

#[test]
fn offline_pq_spend_supports_a_p2sh_wrapped_contract() {
    let dir = std::env::temp_dir().join(format!(
        "vtr-cli-pq-p2sh-spend-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();

    let keys = vtorrent_wallet::wallet::generate_pq_cold_stake_keys(0, None).unwrap();
    let key_path = dir.join("pq-spending-key");
    vtorrent_wallet::pq_cold_stake_export::export_pq_spending_key(
        &key_path,
        keys.spending_seed.as_str(),
        &keys.spending_address,
        &keys.staking_address,
        keys.locktime,
        "test-passphrase",
    )
    .unwrap();

    let redeem_script = keys.script_pubkey.clone();
    let p2sh = vtorrent_wallet::tx_builder::p2sh_p2pqcs_script_pubkey(&redeem_script).unwrap();
    let funding = Transaction {
        version: 1,
        tx_type: TxType::Standard,
        inputs: vec![],
        outputs: vec![TxOutput {
            value: 100_000,
            script_pubkey: p2sh.clone(),
        }],
        lock_time: 0,
        claim_address: None,
        claim_signature: None,
        auth: Vec::new(),
    };
    let (attestation_path, pinned) = write_attestation(&dir, &funding);

    let command = format!(
        "{} cold-stake spend-pq --key-file {} --script {} --redeem-script {} \
         --funding-txid {} --vout 0 --funding-tx {} --attestation {} --attestor-pubkey {} \
         --network vtorrent-regtest --min-confirmations 6 --to {} --amount-sat 99000 \
         --fee-sat 1000 --max-fee-sat 1000",
        env!("CARGO_BIN_EXE_vtorrent-cli"),
        key_path.display(),
        hex::encode(&p2sh),
        hex::encode(&redeem_script),
        hex::encode(funding.txid()),
        hex::encode(bincode::serialize(&funding).unwrap()),
        attestation_path.display(),
        pinned,
        keys.spending_address,
    );
    let result = run_spend(&command);
    let output = String::from_utf8_lossy(&result.stdout);
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(result.status.success(), "{output} {stderr}");

    let raw = output
        .lines()
        .find_map(|line| line.trim().strip_prefix("raw_tx: "))
        .unwrap_or_else(|| panic!("no raw_tx in CLI output: {output} {stderr}"));
    let spend: Transaction = bincode::deserialize(&hex::decode(raw).unwrap()).unwrap();
    assert_eq!(spend.inputs[0].prev_txid, funding.txid());
    assert_eq!(spend.outputs.iter().map(|o| o.value).sum::<u64>(), 99_000);

    let env = ScriptEnv {
        tx_hash: spend.sighash(0, &p2sh),
        tx_lock_time: spend.lock_time,
        input_sequence: spend.inputs[0].sequence,
        auth: Arc::new(spend.auth.clone()),
        ..Default::default()
    };
    Engine::new(env)
        .execute(
            &Script::from_bytes(spend.inputs[0].script_sig.clone()).unwrap(),
            &Script::from_bytes(p2sh).unwrap(),
        )
        .expect("the P2SH-wrapped PQ spend must satisfy the cold branch");
}

#[test]
fn pq_spend_refuses_a_key_that_does_not_match_the_exported_address() {
    let dir = std::env::temp_dir().join(format!(
        "vtr-cli-pq-spend-mismatch-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();

    let keys = vtorrent_wallet::wallet::generate_pq_cold_stake_keys(0, None).unwrap();
    let other = vtorrent_wallet::wallet::generate_pq_cold_stake_keys(0, None).unwrap();
    let key_path = dir.join("pq-spending-key");
    // Export one key's seed but label it with the other's spending address, so
    // the CLI's seed/address cross-check is the only thing that can refuse it.
    vtorrent_wallet::pq_cold_stake_export::export_pq_spending_key(
        &key_path,
        keys.spending_seed.as_str(),
        &other.spending_address,
        &other.staking_address,
        other.locktime,
        "test-passphrase",
    )
    .unwrap();

    let funding = Transaction {
        version: 1,
        tx_type: TxType::Standard,
        inputs: vec![],
        outputs: vec![TxOutput {
            value: 100_000,
            script_pubkey: keys.script_pubkey.clone(),
        }],
        lock_time: 0,
        claim_address: None,
        claim_signature: None,
        auth: Vec::new(),
    };
    let (attestation_path, pinned) = write_attestation(&dir, &funding);
    let command = format!(
        "{} cold-stake spend-pq --key-file {} --script {} --funding-txid {} --vout 0 \
         --funding-tx {} --attestation {} --attestor-pubkey {} --network vtorrent-regtest \
         --min-confirmations 6 --to {} --amount-sat 99000 --fee-sat 1000 --max-fee-sat 1000",
        env!("CARGO_BIN_EXE_vtorrent-cli"),
        key_path.display(),
        hex::encode(&keys.script_pubkey),
        hex::encode(funding.txid()),
        hex::encode(bincode::serialize(&funding).unwrap()),
        attestation_path.display(),
        pinned,
        keys.spending_address,
    );
    let mut child = Command::new("script")
        .args(["-q", "-e", "-c", &command, "/dev/null"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"YES\ntest-passphrase\n")
        .unwrap();
    let result = child.wait_with_output().unwrap();
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(
        !result.status.success(),
        "mismatched PQ key must be refused"
    );
    assert!(
        combined.contains("does not match the exported spending address"),
        "the refusal must name the key/address mismatch: {combined}"
    );
}
