//! Dedicated loopback service. The normal daemon and its event bridge never start.
use anyhow::{ensure, Context};
use axum::{
    body::Bytes,
    extract::{DefaultBodyLimit, Request, State},
    http::{HeaderMap, Method, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use clap::Parser;
use serde::{Deserialize, Serialize};
use std::{
    fs::OpenOptions,
    io::Read,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use subtle::ConstantTimeEq;
use tokio::{sync::Semaphore, task::JoinHandle};
use vtorrent_store::{
    error::Result as StoreResult,
    store::checkpoint::{MaintenanceStore, ReplayMode, Report},
};
use zeroize::Zeroizing;

#[cfg(test)]
mod tests;

type Key = Zeroizing<[u8; 32]>;
type Worker = dyn Fn(Option<u32>, &mut dyn FnMut(&str, u32)) -> StoreResult<Report> + Send + Sync;

fn read_key(path: &Path) -> anyhow::Result<Key> {
    ensure!(
        path.symlink_metadata()?.is_file(),
        "expected a regular key file"
    );
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && (64..=66).contains(&meta.len()),
        "invalid admin key file"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(
            meta.mode() & 0o077 == 0,
            "admin key requires private permissions"
        );
    }
    let mut buf = Zeroizing::new(Vec::with_capacity(67));
    file.take(67).read_to_end(&mut buf)?;
    let raw = buf
        .strip_suffix(b"\r\n")
        .or_else(|| buf.strip_suffix(b"\n"))
        .unwrap_or(&buf);
    let mut key = Zeroizing::new([0; 32]);
    hex::decode_to_slice(raw, key.as_mut())?;
    Ok(key)
}

fn install_panic_hook() {
    std::panic::set_hook(Box::new(|_| {
        use std::io::Write;
        let _ = writeln!(std::io::stderr(), "maintenance panic");
    }));
}

#[derive(Parser)]
#[command(
    name = "vtorrent-daemon",
    version,
    about = "Serve only local reindex requests. Back up chain.db first."
)]
struct MaintenanceCli {
    #[arg(long, required = true)]
    maintenance: bool,
    /// Dedicated private file containing 64 hexadecimal digits.
    #[arg(long)]
    admin_key_file: PathBuf,
    /// Directory containing the existing chain.db.
    #[arg(long)]
    data_dir: PathBuf,
    #[arg(long, default_value = "127.0.0.1:22525")]
    rpc_addr: String,
    #[arg(long, conflicts_with = "public_testnet")]
    testnet: bool,
    #[arg(long)]
    public_testnet: bool,
    #[arg(long)]
    regtest: bool,
    #[arg(long)]
    regtest_fast_stake: bool,
}

pub async fn serve() -> anyhow::Result<()> {
    install_panic_hook();
    let cli = MaintenanceCli::parse();
    let addr: SocketAddr = cli
        .rpc_addr
        .parse()
        .context("maintenance requires a numeric address")?;
    ensure!(addr.ip().is_loopback(), "maintenance requires loopback");
    ensure!(
        !(cli.regtest && (cli.testnet || cli.public_testnet))
            && (!cli.regtest_fast_stake || cli.regtest || cli.public_testnet),
        "invalid maintenance network flags"
    );
    ensure!(
        std::env::var_os("VTR_GOVERNANCE_TEST_ACTIVATION").is_none(),
        "maintenance does not support governance overrides"
    );
    let name = if cli.public_testnet {
        "public_testnet"
    } else if cli.regtest {
        "regtest"
    } else if cli.testnet {
        "testnet"
    } else {
        "mainnet"
    };
    let (mode, rules) = if cli.regtest_fast_stake || cli.public_testnet {
        (ReplayMode::FastRegtest, "fast_regtest")
    } else if cli.regtest {
        (ReplayMode::Regtest, "regtest")
    } else {
        (ReplayMode::Normal, "normal")
    };
    let key = read_key(&cli.admin_key_file)
        .map_err(|_| anyhow::anyhow!("invalid or inaccessible private admin key file"))?;
    let path = cli.data_dir.join("chain.db");
    let store = MaintenanceStore::open(&path, mode).map_err(|_| {
        anyhow::anyhow!("cannot open existing chain database exclusively or validate tip metadata")
    })?;
    let svc = Service::new(
        key,
        name,
        rules,
        store.tip(),
        Arc::new(move |h, progress| store.reindex(h, progress)),
    );
    listen(svc, addr, |addr| {
        println!("Maintenance listening on {addr}")
    })
    .await
}

async fn listen(
    svc: Arc<Service>,
    addr: SocketAddr,
    ready: impl FnOnce(SocketAddr),
) -> anyhow::Result<()> {
    #[cfg(unix)]
    let signal = {
        use tokio::signal::unix::{signal, SignalKind};
        let mut interrupt = signal(SignalKind::interrupt())?;
        let mut terminate = signal(SignalKind::terminate())?;
        async move {
            tokio::select! { _ = interrupt.recv() => {}, _ = terminate.recv() => {} }
        }
    };
    #[cfg(windows)]
    let signal = {
        let mut interrupt = tokio::signal::windows::ctrl_c()?;
        async move {
            interrupt.recv().await;
        }
    };
    #[cfg(not(any(unix, windows)))]
    let signal = crate::shutdown_signal();
    let listener = tokio::net::TcpListener::bind(addr).await?;
    ready(listener.local_addr()?);
    let shutdown = svc.clone();
    let result = axum::serve(listener, router(svc.clone()))
        .with_graceful_shutdown(async move {
            signal.await;
            shutdown.stop();
        })
        .await;
    svc.stop();
    svc.drain().await;
    result?;
    Ok(())
}

#[derive(Clone, Serialize)]
struct Status {
    profile: &'static str,
    replay_mode: &'static str,
    tip_hash: String,
    target_height: u32,
    state: &'static str,
    job_id: Option<u64>,
    mode: Option<&'static str>,
    from_height: Option<u32>,
    phase: String,
    current_height: u32,
    replayed: Option<u32>,
    error: Option<&'static str>,
}

struct Jobs {
    stopping: bool,
    status: Status,
    task: Option<JoinHandle<()>>,
}

struct Service {
    key: Key,
    requests: Semaphore,
    jobs: Mutex<Jobs>,
    worker: Arc<Worker>,
}

impl Service {
    fn new(
        key: Key,
        profile: &'static str,
        replay_mode: &'static str,
        tip: (u32, [u8; 32]),
        worker: Arc<Worker>,
    ) -> Arc<Self> {
        let status = Status {
            profile,
            replay_mode,
            tip_hash: hex::encode(tip.1),
            target_height: tip.0,
            state: "idle",
            job_id: None,
            mode: None,
            from_height: None,
            phase: "idle".into(),
            current_height: tip.0,
            replayed: None,
            error: None,
        };
        Arc::new(Self {
            key,
            requests: Semaphore::new(8),
            jobs: Mutex::new(Jobs {
                stopping: false,
                status,
                task: None,
            }),
            worker,
        })
    }
    fn status(&self) -> Status {
        self.jobs.lock().unwrap().status.clone()
    }
    fn stop(&self) {
        self.jobs.lock().unwrap().stopping = true;
    }
    async fn drain(&self) {
        let task = self.jobs.lock().unwrap().task.take();
        if let Some(task) = task {
            let _ = task.await;
        }
    }

    fn start(self: &Arc<Self>, height: Option<u32>, hash: &str) -> Result<Status, StatusCode> {
        let mut jobs = self.jobs.lock().unwrap();
        if jobs.stopping {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        let status = &mut jobs.status;
        if status.state == "running" || !status.tip_hash.eq_ignore_ascii_case(hash) {
            return Err(StatusCode::CONFLICT);
        }
        if height.is_some_and(|h| h > status.target_height) {
            return Err(StatusCode::BAD_REQUEST);
        }
        status.job_id = Some(status.job_id.unwrap_or(0) + 1);
        status.mode = Some(if height.is_some() {
            "checkpoint"
        } else {
            "full"
        });
        status.from_height = height;
        status.state = "running";
        status.phase = "starting".into();
        status.current_height = 0;
        status.replayed = None;
        status.error = None;
        let accepted = status.clone();
        let svc = self.clone();
        jobs.task = Some(tokio::spawn(async move {
            let work = svc.clone();
            let result = tokio::task::spawn_blocking(move || {
                (work.worker)(height, &mut |phase, h| {
                    let mut jobs = work.jobs.lock().unwrap();
                    phase.clone_into(&mut jobs.status.phase);
                    jobs.status.current_height = h;
                })
            })
            .await;
            let mut jobs = svc.jobs.lock().unwrap();
            let status = &mut jobs.status;
            match result {
                Ok(Ok(report)) => {
                    status.state = "succeeded";
                    status.phase = "committed".into();
                    status.current_height = report.height;
                    status.replayed = Some(report.replayed);
                }
                failure => {
                    status.state = "failed";
                    status.error = Some(if failure.is_err() {
                        "worker_failed"
                    } else {
                        "reindex_failed"
                    });
                }
            }
        }));
        Ok(accepted)
    }
}

#[derive(Deserialize)]
#[serde(tag = "mode", rename_all = "lowercase", deny_unknown_fields)]
enum Start {
    Full {
        confirm: bool,
        expected_tip_hash: String,
    },
    Checkpoint {
        confirm: bool,
        expected_tip_hash: String,
        from_height: u32,
    },
}

async fn submit(
    State(svc): State<Arc<Service>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<(StatusCode, Json<Status>), StatusCode> {
    let mut types = headers.get_all("content-type").iter();
    let mime = types
        .next()
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next());
    if types.next().is_some()
        || mime.is_none_or(|m| !m.trim().eq_ignore_ascii_case("application/json"))
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    let input: Start = serde_json::from_slice(&body).map_err(|_| StatusCode::BAD_REQUEST)?;
    let (hash, h) = match input {
        Start::Full {
            confirm: true,
            expected_tip_hash,
        } => (expected_tip_hash, None),
        Start::Checkpoint {
            confirm: true,
            expected_tip_hash,
            from_height,
        } => (expected_tip_hash, Some(from_height)),
        _ => return Err(StatusCode::BAD_REQUEST),
    };
    if hash.len() != 64 || !hash.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err(StatusCode::BAD_REQUEST);
    }
    Ok((StatusCode::ACCEPTED, Json(svc.start(h, &hash)?)))
}

async fn guard(State(svc): State<Arc<Service>>, req: Request, next: Next) -> Response {
    let Ok(_permit) = svc.requests.try_acquire() else {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    };
    let mut headers = req.headers().get_all("x-admin-key").iter();
    let mut supplied = Zeroizing::new([0; 32]);
    if headers
        .next()
        .is_none_or(|value| hex::decode_to_slice(value.as_bytes(), supplied.as_mut()).is_err())
        || headers.next().is_some()
        || !bool::from(svc.key.ct_eq(&*supplied))
    {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    if req.method() != Method::GET && req.method() != Method::POST {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    if req.uri().query().is_some() {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let mut response = tokio::time::timeout(Duration::from_secs(10), next.run(req))
        .await
        .unwrap_or_else(|_| StatusCode::REQUEST_TIMEOUT.into_response());
    response
        .headers_mut()
        .insert("cache-control", "no-store".parse().unwrap());
    response
}

fn router(svc: Arc<Service>) -> Router {
    Router::new()
        .route(
            "/api/v1/admin/reindex",
            get(|State(svc): State<Arc<Service>>| async move { Json(svc.status()) }).post(submit),
        )
        .layer(DefaultBodyLimit::max(4096))
        .route_layer(middleware::from_fn_with_state(svc.clone(), guard))
        .with_state(svc)
}
