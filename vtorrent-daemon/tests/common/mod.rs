#![allow(dead_code)]
// Each binary pulls only the helpers it needs; unused ones are expected.
#![allow(unused_imports)]

pub use serde_json::{json, Value};
pub use std::{
    net::TcpListener,
    path::{Path, PathBuf},
    process::Stdio,
    time::{Duration, Instant},
};
pub use tokio::process::{Child, Command};
pub use vtorrent_store::store::BlockStore;

/// Path to the built daemon binary.
///
/// Cargo normally exports `CARGO_BIN_EXE_vtorrent-daemon` for integration
/// tests, but not in every invocation (it is absent in some workspace +
/// all-features builds). Prefer it, then fall back to the profile directory.
pub fn daemon_executable() -> PathBuf {
    if let Some(path) = option_env!("CARGO_BIN_EXE_vtorrent-daemon") {
        return PathBuf::from(path);
    }
    let profile = if cfg!(debug_assertions) {
        "debug"
    } else {
        "release"
    };
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("target")
        .join(profile)
        .join("vtorrent-daemon")
}

// Serialises scenarios *within this test binary*: each replays the full genesis
// snapshot, so they would starve one another if run together. Separate binaries
// (and separate CI jobs) run independently. Keep one static per binary.
pub static RECOVERY_SCENARIO: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
pub const STARTUP_TIMEOUT: Duration = Duration::from_secs(60);
pub const MUTATION_TIMEOUT: Duration = Duration::from_secs(30);

pub async fn get_json(client: &reqwest::Client, url: &str) -> Result<Value, reqwest::Error> {
    client
        .get(url)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await
}

pub async fn post_json_once(
    client: &reqwest::Client,
    url: &str,
    body: &Value,
    timeout: Duration,
) -> Result<(reqwest::StatusCode, Value), reqwest::Error> {
    let response = client.post(url).timeout(timeout).json(body).send().await?;
    let status = response.status();
    Ok((status, response.json().await?))
}

pub async fn get_json_with_deadline(
    client: &reqwest::Client,
    url: &str,
    timeout: Duration,
) -> Result<Value, String> {
    let mut last_error = "no response received".to_owned();
    tokio::time::timeout(timeout, async {
        loop {
            match get_json(client, url).await {
                Ok(value) => return Ok(value),
                Err(error) if error.is_timeout() || error.is_connect() => {
                    last_error = format!("{error:?}");
                }
                Err(error) => return Err(format!("GET {url}: {error:?}")),
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        Err(format!(
            "GET {url} timed out after {timeout:?}; {last_error}"
        ))
    })
}

pub async fn wait_tip(
    client: &reqwest::Client,
    url: &str,
    expected: &str,
    timeout: Duration,
) -> Result<(), String> {
    let mut last_observation = "no response received".to_owned();
    tokio::time::timeout(timeout, async {
        loop {
            match get_json(client, url).await {
                Ok(info) => {
                    let tip = info["best_block_hash"]
                        .as_str()
                        .ok_or_else(|| format!("missing or invalid best_block_hash: {info}"))?;
                    if tip == expected {
                        return Ok(());
                    }
                    last_observation = format!("observed tip {tip}");
                }
                Err(error) if error.is_timeout() || error.is_connect() => {
                    last_observation = format!("RPC transport error: {error:?}");
                }
                Err(error) => return Err(format!("RPC response failed: {error:?}")),
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        Err(format!(
            "timed out waiting for tip {expected} at {url}; {last_observation}"
        ))
    })
}

/// Keeps the original `rpc_polling::<helper>` call sites working. The helpers
/// live here so every recovery binary can use them; `process_recovery` also
/// declares its own `rpc_polling` test module, which shadows this name there.
pub mod rpc_polling {
    pub use super::{get_json, get_json_with_deadline, post_json_once, wait_tip};
}

pub struct Daemon {
    pub child: Child,
    pub rpc: String,
    pub p2p: String,
    pub log: PathBuf,
    pub client: reqwest::Client,
}

impl Daemon {
    pub async fn start(directory: &Path, log_name: &str, seed: Option<&str>) -> Self {
        Self::start_with_activation(directory, log_name, seed, None).await
    }

    pub async fn start_with_activation(
        directory: &Path,
        log_name: &str,
        seed: Option<&str>,
        activation: Option<u32>,
    ) -> Self {
        Self::start_configured(directory, log_name, seed, activation, None, None, None).await
    }

    #[cfg(feature = "test-util")]
    pub async fn start_with_btc(
        directory: &Path,
        log_name: &str,
        seed: Option<&str>,
        activation: Option<u32>,
        btc_seed: &str,
        btc_peer: &str,
    ) -> Self {
        use sha2::{Digest, Sha256};

        if !directory.exists() {
            std::fs::create_dir_all(directory).unwrap();
            let mut hasher = Sha256::new();
            hasher.update(b"vtorrent-btc-wallet-id-v1");
            hasher.update(hex::decode(btc_seed).unwrap());
            let id = hex::encode(&hasher.finalize()[..8]);
            let path = directory.join(format!("btc_utxos-regtest-{id}.json"));
            vtorrent_btc::utxo::UtxoSet::new().save(&path).unwrap();
        }
        Self::start_configured(
            directory,
            log_name,
            seed,
            activation,
            None,
            None,
            Some((btc_seed, btc_peer)),
        )
        .await
    }

    pub async fn start_configured(
        directory: &Path,
        log_name: &str,
        seed: Option<&str>,
        activation: Option<u32>,
        reorg_pause: Option<usize>,
        executable: Option<&Path>,
        btc: Option<(&str, &str)>,
    ) -> Self {
        let started = Instant::now();
        std::fs::create_dir_all(directory).unwrap();
        for attempt in 0..5 {
            let rpc_port = TcpListener::bind("127.0.0.1:0").unwrap();
            let p2p_port = TcpListener::bind("127.0.0.1:0").unwrap();
            let rpc = rpc_port.local_addr().unwrap().to_string();
            let p2p = p2p_port.local_addr().unwrap().to_string();
            let log = directory.join(log_name);
            let output = std::fs::File::create(&log).unwrap();
            let fallback = daemon_executable();
            let mut command = Command::new(executable.unwrap_or(fallback.as_path()));
            command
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
                    "--log-level",
                    if btc.is_some() {
                        "vtorrent_daemon=debug,vtorrent_node=warn,vtorrent_store=info,vtorrent_btc=debug"
                    } else if activation.is_some() {
                        "vtorrent_daemon=debug,vtorrent_node=info,vtorrent_store=info"
                    } else {
                        "vtorrent_daemon=debug,vtorrent_node=warn,vtorrent_store=info"
                    },
                ])
                .arg("--data-dir")
                .arg(directory)
                .env_remove("VTORRENT_BTC_SEED")
                .env_remove("VTORRENT_STAKING_WIF")
                .env_remove("VTORRENT_RPC_API_KEY")
                .env_remove("RUST_LOG")
                .env_remove("VTR_GOVERNANCE_TEST_ACTIVATION")
                .env_remove("VTR_TEST_REORG_PAUSE_AFTER")
                .stdout(Stdio::from(output.try_clone().unwrap()))
                .stderr(Stdio::from(output))
                .kill_on_drop(true);
            if let Some(seed) = seed {
                command.args(["--seed", seed]);
            }
            if let Some(height) = activation {
                if !cfg!(feature = "test-util") {
                    panic!("governance recovery tests require test-util");
                }
                command.env("VTR_GOVERNANCE_TEST_ACTIVATION", height.to_string());
            }
            if let Some(boundary) = reorg_pause {
                if !cfg!(feature = "test-util") {
                    panic!("governance recovery tests require test-util");
                }
                command.env("VTR_TEST_REORG_PAUSE_AFTER", boundary.to_string());
            }
            if let Some((btc_seed, btc_peer)) = btc {
                let seed_path = directory.join("btc-seed.hex");
                std::fs::write(&seed_path, format!("{btc_seed}\n")).unwrap();
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    std::fs::set_permissions(&seed_path, std::fs::Permissions::from_mode(0o600))
                        .unwrap();
                }
                command.args([
                    "--btc-regtest",
                    "--btc-seed-file",
                    seed_path.to_str().unwrap(),
                    "--btc-peer",
                    btc_peer,
                ]);
            }
            drop(rpc_port);
            drop(p2p_port);
            let mut daemon = Self {
                child: command.spawn().unwrap(),
                rpc: format!("http://{rpc}"),
                p2p,
                log,
                client: reqwest::Client::builder()
                    .no_proxy()
                    .timeout(Duration::from_secs(3))
                    .build()
                    .unwrap(),
            };
            let ready = tokio::time::timeout(STARTUP_TIMEOUT, async {
                loop {
                    if let Some(status) = daemon.child.try_wait().unwrap() {
                        return Err(format!("daemon exited with {status}: {}", daemon.logs()));
                    }
                    if daemon
                        .client
                        .get(format!("{}/api/v1/info", daemon.rpc))
                        .send()
                        .await
                        .is_ok_and(|r| r.status().is_success())
                    {
                        return Ok(());
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            })
            .await;
            match ready {
                Ok(Ok(())) => {
                    eprintln!(
                        "Daemon ready in {:?}: {}",
                        started.elapsed(),
                        daemon.log.display()
                    );
                    return daemon;
                }
                Ok(Err(error)) if attempt < 4 => {
                    eprintln!(
                        "Daemon startup attempt {} failed, retrying with new ports: {error}",
                        attempt + 1
                    );
                    continue;
                }
                Ok(Err(error)) => panic!("{error}"),
                Err(_) => panic!(
                    "daemon startup timed out after {:?}: {}",
                    started.elapsed(),
                    daemon.logs()
                ),
            }
        }
        unreachable!("daemon startup attempts exhausted")
    }

    pub fn logs(&self) -> String {
        std::fs::read_to_string(&self.log).unwrap_or_default()
    }

    pub async fn get(&self, path: &str) -> Value {
        get_json_with_deadline(
            &self.client,
            &format!("{}{path}", self.rpc),
            Duration::from_secs(20),
        )
        .await
        .unwrap_or_else(|error| panic!("GET {path} failed: {error}; {}", self.logs()))
    }

    pub async fn post(&self, path: &str, body: Value) -> Value {
        let (status, response) = self.try_post(path, body).await;
        assert!(
            status.is_success(),
            "POST {path}: {status} {response}; {}",
            self.logs()
        );
        response
    }

    pub async fn try_post(&self, path: &str, body: Value) -> (reqwest::StatusCode, Value) {
        post_json_once(
            &self.client,
            &format!("{}{path}", self.rpc),
            &body,
            MUTATION_TIMEOUT,
        )
        .await
        .unwrap_or_else(|error| panic!("POST {path} failed: {error}; {}", self.logs()))
    }

    pub async fn mint(&self, tag: u8) -> Value {
        let address = vtorrent_core::address::Address::from_hash160(&[tag; 20], 70)
            .unwrap()
            .to_string();
        let started = Instant::now();
        let (status, body) = post_json_once(
            &self.client,
            &format!("{}/api/v1/faucet", self.rpc),
            &json!({"address": address, "amount_satoshis": u64::from(tag) * 100_000}),
            MUTATION_TIMEOUT,
        )
        .await
        .unwrap_or_else(|error| {
            panic!(
                "faucet request failed after {:?} (not retried): {error}; {}",
                started.elapsed(),
                self.logs()
            )
        });
        assert!(
            status.is_success(),
            "faucet failed: {status} {body}; {}",
            self.logs()
        );
        eprintln!(
            "Faucet completed in {:?}: {}",
            started.elapsed(),
            self.log.display()
        );
        body
    }

    pub async fn persisted(&self, height: u64) {
        tokio::time::timeout(Duration::from_secs(15), async {
            while !self
                .logs()
                .contains(&format!("Persisted block at height {height}"))
            {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("block persistence timed out: {}", self.logs()));
    }

    pub async fn wait_tip(&self, hash: &str) {
        wait_tip(
            &self.client,
            &format!("{}/api/v1/info", self.rpc),
            hash,
            Duration::from_secs(20),
        )
        .await
        .unwrap_or_else(|error| panic!("chain synchronization failed: {error}; {}", self.logs()));
    }

    pub async fn stop(mut self, crash: bool) {
        if crash {
            self.child.start_kill().unwrap();
        } else {
            let status = Command::new("kill")
                .args(["-TERM", &self.child.id().unwrap().to_string()])
                .status()
                .await
                .unwrap();
            assert!(status.success());
        }
        let status = tokio::time::timeout(Duration::from_secs(10), self.child.wait())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            status.success(),
            !crash,
            "unexpected daemon exit: {}",
            self.logs()
        );
        let logs = self.logs();
        assert!(!logs.contains("BlockStore::"), "persistence failed: {logs}");
    }
}
