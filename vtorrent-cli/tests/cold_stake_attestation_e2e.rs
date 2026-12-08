// End-to-end coverage for the cold-stake funding attestation.
//
// The existing coverage tests the two halves separately: the daemon's
// attestation builder in unit tests, and the CLI's verifier against a
// *synthesized* attestation. Neither proves the artefact the daemon actually
// emits is the artefact the CLI accepts. This test closes that link:
//
//   fund a P2CS output on a real regtest daemon
//     -> POST /api/v1/cold-stake/funding-attestation (signed by the daemon)
//     -> `vtorrent-cli cold-stake spend` verifies it against the pinned pubkey
//        and signs the withdrawal offline
//     -> broadcast the CLI's raw transaction
//     -> mine, and assert the P2CS output is spent on chain
//
// Requires the daemon binary. `cargo test -p vtorrent-cli` does not build it,
// so the test fails with an instruction rather than skipping: a silently
// skipped attestation test is worse than none.

#![cfg(target_os = "linux")]

use std::io::Write;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use tokio::process::{Child, Command as TokioCommand};

use serde_json::{json, Value};

const WIF: &str = "WKDp3QTHd1wVakAcMe3MgHo4zz791x3x34awrvUpY5ojoqPWdFfS";
const ADDRESS: &str = "VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k";
const PASS: &str = "testpass";
const SPEND_PASS: &str = "cold-spend-pass";
const COIN: u64 = 100_000_000;

fn profile() -> &'static str {
    if cfg!(debug_assertions) {
        "debug"
    } else {
        "release"
    }
}

fn daemon_binary() -> PathBuf {
    if let Some(path) = option_env!("CARGO_BIN_EXE_vtorrent-daemon") {
        return PathBuf::from(path);
    }
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("target")
        .join(profile())
        .join("vtorrent-daemon");
    assert!(
        path.exists(),
        "daemon binary missing at {}; build it first with \
         `cargo build -p vtorrent-daemon --features test-util`",
        path.display()
    );
    path
}

struct Daemon {
    child: Child,
    rpc: String,
    log: PathBuf,
    client: reqwest::Client,
}

impl Daemon {
    async fn start(directory: &Path) -> Self {
        std::fs::create_dir_all(directory).unwrap();
        let rpc_socket = TcpListener::bind("127.0.0.1:0").unwrap();
        let p2p_socket = TcpListener::bind("127.0.0.1:0").unwrap();
        let rpc = rpc_socket.local_addr().unwrap().to_string();
        let p2p = p2p_socket.local_addr().unwrap().to_string();
        let log = directory.join("daemon.log");
        let output = std::fs::File::create(&log).unwrap();
        let child = TokioCommand::new(daemon_binary())
            .args([
                "--regtest",
                "--testnet",
                "--isolated",
                "--no-dht",
                "--rpc-addr",
                &rpc,
                "--listen",
                &p2p,
                "--public-addr",
                &p2p,
                "--data-dir",
                directory.to_str().unwrap(),
                "--log-level",
                "vtorrent_daemon=info,vtorrent_node=warn",
            ])
            .env_remove("RUST_LOG")
            .stdout(Stdio::from(output.try_clone().unwrap()))
            .stderr(Stdio::from(output))
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        drop(rpc_socket);
        drop(p2p_socket);

        let mut daemon = Self {
            child,
            rpc: format!("http://{rpc}"),
            log,
            client: reqwest::Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(10))
                .build()
                .unwrap(),
        };
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            assert!(
                daemon.child.try_wait().unwrap().is_none(),
                "daemon exited during startup: {}",
                daemon.logs()
            );
            if let Ok(response) = daemon.client.get(daemon.url("/api/v1/info")).send().await {
                if response.status().is_success() {
                    break;
                }
            }
            assert!(
                Instant::now() < deadline,
                "daemon did not start: {}",
                daemon.logs()
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        daemon
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.rpc)
    }

    fn logs(&self) -> String {
        std::fs::read_to_string(&self.log).unwrap_or_default()
    }

    async fn get(&self, path: &str) -> Value {
        let response = self
            .client
            .get(self.url(path))
            .send()
            .await
            .unwrap_or_else(|e| panic!("GET {path}: {e}; {}", self.logs()));
        let status = response.status();
        let body: Value = response.json().await.unwrap_or(Value::Null);
        assert!(
            status.is_success(),
            "GET {path}: {status} {body}; {}",
            self.logs()
        );
        body
    }

    async fn post(&self, path: &str, body: Value) -> Value {
        let response = self
            .client
            .post(self.url(path))
            .json(&body)
            .send()
            .await
            .unwrap_or_else(|e| panic!("POST {path}: {e}; {}", self.logs()));
        let status = response.status();
        let body: Value = response.json().await.unwrap_or(Value::Null);
        assert!(
            status.is_success(),
            "POST {path}: {status} {body}; {}",
            self.logs()
        );
        body
    }

    async fn mine(&self) {
        self.post(
            "/api/v1/blockchain/mine",
            json!({"address": ADDRESS, "amount_satoshis": COIN}),
        )
        .await;
    }

    /// The attestor public key the node logs at startup, which the design doc
    /// calls the trustworthy pin rather than the pubkey endpoint.
    fn logged_attestor_pubkey(&self) -> String {
        const PREFIX: &str = "Cold-stake attestor public key: ";
        self.logs()
            .lines()
            .find_map(|line| {
                line.split_once(PREFIX)
                    .map(|(_, key)| key.trim().to_owned())
            })
            .unwrap_or_else(|| panic!("attestor key line missing from log: {}", self.logs()))
    }

    /// Graceful shutdown: the store holds an exclusive lock until the process
    /// exits, and opening it immediately after a SIGKILL can still race.
    async fn stop(mut self) {
        if let Some(pid) = self.child.id() {
            let _ = Command::new("kill")
                .args(["-TERM", &pid.to_string()])
                .status();
        }
        let _ = tokio::time::timeout(Duration::from_secs(10), self.child.wait()).await;
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.start_kill();
    }
}

/// Unique scratch directory. `SystemTime::now()` is not unique across
/// concurrent calls (see vtorrent-torrent/tests/temp_root_uniqueness.rs), so
/// use a counter.
fn scratch() -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "vtr-cold-e2e-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn daemon_attestation_is_accepted_by_the_offline_cli() {
    let directory = scratch();
    let daemon = Daemon::start(&directory).await;

    daemon
        .post(
            "/api/v1/faucet",
            json!({"address": ADDRESS, "amount_satoshis": 10 * COIN}),
        )
        .await;
    daemon
        .post(
            "/api/v1/wallet/import",
            json!({"wif": WIF, "passphrase": PASS, "overwrite": false}),
        )
        .await;
    daemon
        .post(
            "/api/v1/wallet/unlock",
            json!({"passphrase": PASS, "timeout_secs": 0}),
        )
        .await;

    // 1. Create the cold-stake keypair and fund the raw P2CS script.
    let keys = daemon
        .post(
            "/api/v1/wallet/cold-stake",
            json!({"locktime": 0, "spending_key_passphrase": SPEND_PASS}),
        )
        .await;
    let script_hex = keys["script_pubkey"].as_str().unwrap().to_owned();
    let key_file = keys["spending_key_file"].as_str().unwrap().to_owned();
    let funded = daemon
        .post(
            "/api/v1/wallet/fund-cold-stake",
            json!({"script_pubkey": script_hex, "amount_satoshis": COIN, "passphrase": PASS}),
        )
        .await;
    let txid = funded["txid"].as_str().unwrap().to_owned();

    // 2. Confirm it past the attestation's minimum (6).
    for _ in 0..7 {
        daemon.mine().await;
    }

    // 3. The daemon signs the attestation. The pin is the startup log line, not
    //    the pubkey endpoint, so a malicious node cannot substitute both.
    let pinned = daemon.logged_attestor_pubkey();
    let attestation = daemon
        .post(
            "/api/v1/cold-stake/funding-attestation",
            json!({"txid": txid, "vout": 0}),
        )
        .await;
    assert_eq!(attestation["txid"].as_str().unwrap(), txid);
    assert_eq!(attestation["network"].as_str().unwrap(), "vtorrent-regtest");
    assert_eq!(attestation["value_satoshis"].as_u64().unwrap(), COIN);
    assert_eq!(
        attestation["script_pubkey"].as_str().unwrap(),
        script_hex,
        "the attestation must describe the funded script"
    );
    assert!(
        attestation["confirmations"].as_u64().unwrap() >= 6,
        "attestation should report at least the minimum confirmations: {attestation}"
    );
    assert_eq!(attestation["mempool_spend"], false);
    let attestation_path = directory.join("attestation.json");
    std::fs::write(&attestation_path, serde_json::to_vec(&attestation).unwrap()).unwrap();

    // 4. Reconstruct the exact serialized funding transaction from the
    //    daemon's lookup response. The CLI must derive the output value and
    //    script from this transaction; the attestation is accepted only when
    //    it matches.
    let lookup = daemon.get(&format!("/api/v1/blockchain/tx/{txid}")).await;
    let decoded_txid: [u8; 32] = hex::decode(&txid).unwrap().try_into().unwrap();
    let funding_tx = vtorrent_node::block::Transaction {
        version: lookup["version"].as_u64().unwrap() as u32,
        tx_type: vtorrent_node::block::TxType::Standard,
        inputs: lookup["inputs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|input| vtorrent_node::block::TxInput {
                prev_txid: hex::decode(input["prev_txid"].as_str().unwrap())
                    .unwrap()
                    .try_into()
                    .unwrap(),
                prev_vout: input["prev_vout"].as_u64().unwrap() as u32,
                script_sig: hex::decode(input["script_sig"].as_str().unwrap()).unwrap(),
                sequence: input["sequence"].as_u64().unwrap() as u32,
            })
            .collect(),
        outputs: lookup["outputs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|output| vtorrent_node::block::TxOutput {
                value: output["value_satoshis"].as_u64().unwrap(),
                script_pubkey: hex::decode(output["script_pubkey"].as_str().unwrap()).unwrap(),
            })
            .collect(),
        lock_time: lookup["lock_time"].as_u64().unwrap() as u32,
        claim_address: lookup["claim_address"].as_str().map(str::to_owned),
        claim_signature: None,
        auth: Vec::new(),
    };
    assert_eq!(
        funding_tx.txid(),
        decoded_txid,
        "reconstructed funding transaction must match the requested txid"
    );
    let raw_funding = hex::encode(bincode::serialize(&funding_tx).unwrap());

    // 5. Spend offline with the CLI.
    let command = format!(
        "{} cold-stake spend --key-file {} --script {} --funding-txid {} --vout 0 \
         --funding-tx {} --attestation {} --attestor-pubkey {} --network vtorrent-regtest \
         --min-confirmations 6 --to {} --amount-sat {} --fee-sat 10000 --max-fee-sat 10000 \
         --change {}",
        env!("CARGO_BIN_EXE_vtorrent-cli"),
        key_file,
        script_hex,
        txid,
        raw_funding,
        attestation_path.display(),
        pinned,
        ADDRESS,
        COIN / 2,
        ADDRESS,
    );
    fn run_with_confirmation(command: &str) -> std::process::Output {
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
            .write_all(format!("YES\n{SPEND_PASS}\n").as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    }
    let output = run_with_confirmation(&command);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "CLI refused a daemon attestation.\nstdout: {stdout}\nstderr: {stderr}"
    );
    assert!(
        stderr.contains("Funding output:") || stdout.contains("Funding output:"),
        "CLI did not report the funding output: {stdout} {stderr}"
    );
    // The test is only meaningful if a bad pin is rejected. Pipe the
    // confirmation so a missing signature check cannot hide behind the
    // interactive prompt failing on EOF.
    let wrong_pin = {
        let key = secp256k1::SecretKey::from_slice(&[9u8; 32]).unwrap();
        let secp = secp256k1::Secp256k1::new();
        hex::encode(secp256k1::PublicKey::from_secret_key(&secp, &key).serialize())
    };
    let wrong_pin_command = format!(
        "{} cold-stake spend --key-file {} --script {} --funding-txid {} --vout 0 \
         --funding-tx {} --attestation {} --attestor-pubkey {} --network vtorrent-regtest \
         --min-confirmations 6 --to {} --amount-sat {} --fee-sat 10000 --max-fee-sat 10000 \
         --change {}",
        env!("CARGO_BIN_EXE_vtorrent-cli"),
        key_file,
        script_hex,
        txid,
        raw_funding,
        attestation_path.display(),
        wrong_pin,
        ADDRESS,
        COIN / 2,
        ADDRESS,
    );
    let wrong_pin_run = run_with_confirmation(&wrong_pin_command);
    let wrong_output = format!(
        "{}{}",
        String::from_utf8_lossy(&wrong_pin_run.stdout),
        String::from_utf8_lossy(&wrong_pin_run.stderr)
    );
    assert!(
        !wrong_pin_run.status.success(),
        "the CLI must refuse an attestation that does not verify against the pinned key"
    );
    assert!(
        wrong_output.contains("signature"),
        "the wrong-pin refusal must name the signature check: {wrong_output}"
    );

    let raw_tx = stdout
        .lines()
        .find_map(|line| line.trim().strip_prefix("raw_tx: "))
        .unwrap_or_else(|| panic!("no raw_tx in CLI output: {stdout} {stderr}"))
        .to_owned();
    let spend: vtorrent_node::block::Transaction =
        bincode::deserialize(&hex::decode(&raw_tx).unwrap()).unwrap();

    // 5. Broadcast the transaction the CLI produced and confirm it on chain.
    daemon
        .post("/api/v1/blockchain/broadcast", json!({"raw_tx": raw_tx}))
        .await;
    daemon.mine().await;

    let info = daemon.get("/api/v1/info").await;
    let tip = info["best_block_hash"].as_str().unwrap().to_owned();
    daemon.stop().await;

    // The lock is released during process teardown; retry briefly rather than
    // flake on the race.
    let mut opened = None;
    for _ in 0..50 {
        match vtorrent_store::store::BlockStore::open(directory.join("chain.db")) {
            Ok(store) => {
                opened = Some(store);
                break;
            }
            Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
        }
    }
    let store = opened.expect("chain store did not become available after shutdown");
    let chain = store.load_into_regtest_chain().unwrap();
    assert_eq!(hex::encode(chain.best_hash().unwrap()), tip);
    let funding_txid: [u8; 32] = hex::decode(&txid).unwrap().try_into().unwrap();
    assert!(
        chain.get_utxo(&funding_txid, 0).is_none(),
        "the P2CS output must be spent by the CLI transaction"
    );
    let withdrawn = chain
        .get_utxo(&spend.txid(), 0)
        .expect("recipient output from the CLI cold-stake spend");
    assert_eq!(withdrawn.value, COIN / 2);
    let _ = std::fs::remove_dir_all(&directory);
}
