use serde_json::{json, Value};
use std::{fs, path::Path, process::Stdio, time::Duration};
use tempfile::TempDir;
use tokio::process::Command;
use vtorrent_store::store::{
    checkpoint::{self, Action, ReplayMode},
    BlockStore,
};

fn setup() -> (TempDir, String) {
    let dir = tempfile::tempdir().unwrap();
    let key = hex::encode(rand::random::<[u8; 32]>());
    let file = dir.path().join("admin");
    fs::write(&file, format!("{key}\n")).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(file, fs::Permissions::from_mode(0o600)).unwrap();
    }
    (dir, key)
}

fn command(dir: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_vtorrent-daemon"));
    cmd.current_dir(dir)
        .env_remove("VTR_GOVERNANCE_TEST_ACTIVATION")
        .args([
            "--maintenance",
            "--data-dir",
            ".",
            "--admin-key-file",
            "admin",
            "--regtest",
        ])
        .kill_on_drop(true);
    cmd
}

async fn refused(mut cmd: Command) {
    let result = tokio::time::timeout(Duration::from_secs(15), cmd.output())
        .await
        .unwrap()
        .unwrap();
    assert!(!result.status.success());
    assert!(!String::from_utf8_lossy(&result.stderr).contains("unexpected argument"));
}

#[tokio::test]
async fn maintenance_help_excludes_normal_secrets() {
    let result = Command::new(env!("CARGO_BIN_EXE_vtorrent-daemon"))
        .args(["--help", "--maintenance"])
        .env("VTORRENT_STAKING_WIF", "dummy-staking-sentinel")
        .env_remove("VTORRENT_RPC_API_KEY")
        .env_remove("VTORRENT_BTC_SEED")
        .output()
        .await
        .unwrap();
    assert!(result.status.success());
    let help = String::from_utf8(result.stdout).unwrap();
    assert!(!help.contains("dummy-staking-sentinel"));
    assert!(!help.contains("VTORRENT_"));
    assert!(help.contains("--admin-key-file"));
}

#[tokio::test]
async fn maintenance_refuses_unsafe_startup() {
    let (dir, _) = setup();
    let path = dir.path().join("chain.db");
    let build = || command(dir.path());
    refused(build()).await;
    assert!(!path.exists());
    let held = BlockStore::open(&path).unwrap();
    refused(build()).await;
    drop(held);
    let mut cmd = build();
    cmd.args(["--rpc-addr", "0.0.0.0:0"]);
    refused(cmd).await;
    let mut cmd = build();
    cmd.arg("--testnet");
    refused(cmd).await;
    let mut normal = Command::new(env!("CARGO_BIN_EXE_vtorrent-daemon"));
    normal
        .current_dir(dir.path())
        .args([
            "--admin-key-file",
            "admin",
            "--data-dir",
            ".",
            "--rpc-addr",
            "127.0.0.1:0",
        ])
        .kill_on_drop(true);
    refused(normal).await;
    #[cfg(unix)]
    {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let file = dir.path().join("admin");
        fs::rename(&file, dir.path().join("real")).unwrap();
        symlink("real", &file).unwrap();
        refused(build()).await;
        fs::remove_file(&file).unwrap();
        fs::rename(dir.path().join("real"), &file).unwrap();
        fs::set_permissions(file, fs::Permissions::from_mode(0o644)).unwrap();
        refused(build()).await;
    }
}

#[tokio::test]
async fn maintenance_round_trip() {
    let (dir, key) = setup();
    let path = dir.path().join("chain.db");
    let wallet = dir.path().join("wallet.json");
    fs::write(&wallet, b"untouched").unwrap();
    let mut c = vtorrent_node::chain::Chain::new_regtest().unwrap();
    for h in 1..=2 {
        c.mint_to_address("VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k", 1_000_000)
            .unwrap();
        BlockStore::open(&path)
            .unwrap()
            .append_block(c.get_block_at_height(h).unwrap(), h, &[], &[], &[])
            .unwrap();
        if h == 1 {
            checkpoint::run(&path, ReplayMode::Regtest, Action::Create, |_, _| {}).unwrap();
        }
    }
    let mut cmd = command(dir.path());
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        for name in [
            "VTORRENT_BTC_SEED",
            "VTORRENT_RPC_API_KEY",
            "VTORRENT_STAKING_WIF",
        ] {
            cmd.env(name, std::ffi::OsStr::from_bytes(&[0xff]));
        }
    }
    let mut child = cmd
        .args(["--rpc-addr", "127.0.0.1:0"])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    use tokio::io::AsyncBufReadExt;
    let mut lines = tokio::io::BufReader::new(child.stdout.take().unwrap()).lines();
    let ready = tokio::time::timeout(Duration::from_secs(30), lines.next_line())
        .await
        .unwrap()
        .unwrap()
        .expect("maintenance listener");
    let addr: std::net::SocketAddr = ready
        .strip_prefix("Maintenance listening on ")
        .unwrap()
        .parse()
        .unwrap();
    assert!(addr.ip().is_loopback());
    assert!(BlockStore::open(&path).is_err());
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();
    let url = format!("http://{addr}/api/v1/admin/reindex");
    let get = || client.get(&url).header("X-Admin-Key", &key);
    let post = |body: Value| client.post(&url).header("X-Admin-Key", &key).json(&body);
    assert_eq!(client.get(&url).send().await.unwrap().status(), 401);
    assert_eq!(
        client
            .head(&url)
            .header("X-Admin-Key", &key)
            .send()
            .await
            .unwrap()
            .status(),
        405
    );
    assert_eq!(
        client
            .get(format!("http://{addr}/api/v1/wallet/balance"))
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
    let idle = get().send().await.unwrap().json::<Value>().await.unwrap();
    assert_eq!(idle["profile"], "regtest");
    assert_eq!(idle["replay_mode"], "regtest");
    assert_eq!(idle["state"], "idle");
    let hash = hex::encode(c.best_hash().unwrap());
    assert_eq!(idle["tip_hash"], hash);
    assert_eq!(
        post(json!({"mode":"full","confirm":false,"expected_tip_hash":hash}))
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
    assert_eq!(
        post(json!({"mode":"full","confirm":true,"expected_tip_hash":"00".repeat(32)}))
            .send()
            .await
            .unwrap()
            .status(),
        409
    );
    for (body, count) in [
        (
            json!({"mode":"full","confirm":true,"expected_tip_hash":hash}),
            2,
        ),
        (
            json!({"mode":"checkpoint","from_height":1,"confirm":true,"expected_tip_hash":hash}),
            1,
        ),
    ] {
        let accepted = post(body).send().await.unwrap();
        assert_eq!(accepted.status(), 202);
        let id = accepted.json::<Value>().await.unwrap()["job_id"].clone();
        assert!(id.is_number());
        tokio::time::timeout(Duration::from_secs(180), async {
            loop {
                let status = get().send().await.unwrap().json::<Value>().await.unwrap();
                assert_eq!(status["job_id"], id);
                if status["state"] != "running" {
                    assert_eq!(status["state"], "succeeded");
                    assert_eq!(status["replayed"], count);
                    assert_eq!(status["tip_hash"], hash);
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .unwrap();
    }
    #[cfg(unix)]
    {
        assert!(Command::new("kill")
            .args(["-TERM", &child.id().unwrap().to_string()])
            .status()
            .await
            .unwrap()
            .success());
        assert!(tokio::time::timeout(Duration::from_secs(15), child.wait())
            .await
            .unwrap()
            .unwrap()
            .success());
    }
    #[cfg(not(unix))]
    child.kill().await.unwrap();
    assert_eq!(fs::read(wallet).unwrap(), b"untouched");
    assert_eq!(
        BlockStore::open(&path).unwrap().all_utxos().unwrap().len(),
        2
    );
}
