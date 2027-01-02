//! Installed-desktop acceptance fixture. Only compiled with `e2e-discovery-fixture`
//! on Linux and only active when a private fixture file and namespace are present.

use crate::state::AppState as DesktopState;
use axum::{extract::RawQuery, http::StatusCode, routing::get, Router};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    net::Ipv4Addr,
    os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU16, AtomicU64, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio::{
    io::BufReader,
    net::{TcpListener, UdpSocket, UnixListener},
    sync::Mutex,
    task::JoinHandle,
    time::{sleep, timeout},
};
use tokio_util::sync::CancellationToken;
use vtorrent_core::keys::PrivateKey;
use vtorrent_node::{
    block::{Block, BlockHeader, Transaction, TxInput, TxOutput, TxType},
    chain::BlockAcceptance,
    consensus::{compute_stake_modifier, COIN},
    genesis::GENESIS_BITS,
    mempool::Mempool,
    node::{discovery::Transport, Node as FixtureNode, NodeConfig as FixtureNodeConfig},
};
use vtorrent_rpc::{
    discovery::{
        agent, agent_canonical_has, agent_expire_cache, agent_receiver_cache_valid, execute,
        peer::{PeerAttachment, PeerBootstrap, PeerRuntime},
        Action, Fixture, Listing, Settings,
    },
    handlers::{
        torrent::run_torrent_queue_supervisor,
        torrent_catalog::{
            announce_catalog_with_wif, index_catalog_block, reconcile_discovery_catalog,
            CatalogSelection,
        },
    },
    services::TorrentSeeder,
    state::AppState as RpcState,
};
use vtorrent_store::BlockStore;
use vtorrent_torrent::{
    engine_disk::adopt_existing_torrent,
    metainfo::Metainfo,
    seed::{SeederConfig, SeederRegistry},
    session::{SessionState, TorrentSession},
};

const IP: Ipv4Addr = Ipv4Addr::new(9, 9, 9, 9);
const PIECE: usize = 16_384;
const DEFAULT_SIZE: usize = 512 * 1024;
const DEFAULT_SLOW_UPLOAD_BPS: u64 = 32 * 1024;
const FUNDED: u64 = 150 * COIN;
const RECEIVER_FUNDING: u64 = 100 * COIN;
const FIXTURE_ENV: &str = "VTORRENT_E2E_DISCOVERY_FIXTURE";
const FILES: [&str; 2] = ["desktop-discovery-one.bin", "desktop-discovery-two.bin"];

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Role {
    Receiver,
    Publisher,
    Neighbor,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Scenario {
    #[default]
    Default,
    Withdraw,
    Missing,
    Replace,
    Expire,
    Fallback,
    Queue,
    Restore,
    Crash,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Config {
    pub(crate) role: Role,
    pub(crate) stage: u8,
    #[serde(default)]
    scenario: Scenario,
    #[serde(default = "default_size")]
    size: usize,
    #[serde(default = "default_slow_upload_bps")]
    slow_upload_bps: u64,
    #[serde(default)]
    max_active_downloads: Option<usize>,
    #[serde(default)]
    crash_after_bytes: Option<u64>,
    #[serde(default)]
    multi: Option<MultiConfig>,
    status: PathBuf,
    #[serde(skip)]
    root: PathBuf,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct MultiConfig {
    agent_socket: PathBuf,
    identity_file: PathBuf,
    enrollment_file: PathBuf,
    barrier_dir: Option<PathBuf>,
}

#[derive(Clone, Default)]
struct StatusWriter {
    sequence: u64,
    last_content: Option<String>,
    terminal: bool,
}

impl StatusWriter {
    fn prepare<T: Serialize>(&mut self, value: &T) -> Result<Option<Vec<u8>>, String> {
        if self.terminal {
            return Ok(None);
        }
        let mut value = serde_json::to_value(value).map_err(|error| error.to_string())?;
        let content = {
            let Some(object) = value.as_object_mut() else {
                return Err("fixture status must be an object".into());
            };
            object.insert("sequence".into(), serde_json::Value::from(0));
            value.to_string()
        };
        if self.last_content.as_deref() == Some(content.as_str()) {
            return Ok(None);
        }
        static NEXT_SEQUENCE: AtomicU64 = AtomicU64::new(1);
        self.sequence = NEXT_SEQUENCE
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
            .map_err(|_| "fixture status sequence overflow".to_string())?;
        let Some(object) = value.as_object_mut() else {
            return Err("fixture status must be an object".into());
        };
        object.insert("sequence".into(), serde_json::Value::from(self.sequence));
        let bytes = serde_json::to_vec_pretty(&value).map_err(|error| error.to_string())?;
        self.last_content = Some(content);
        self.terminal = value.get("terminal").and_then(|v| v.as_bool()) == Some(true);
        Ok(Some(bytes))
    }
}

impl Config {
    pub(crate) fn max_active_downloads(&self) -> Option<usize> {
        self.max_active_downloads
    }
}

fn default_size() -> usize {
    DEFAULT_SIZE
}

fn default_slow_upload_bps() -> u64 {
    DEFAULT_SLOW_UPLOAD_BPS
}

pub(crate) struct Handle {
    stop: CancellationToken,
    task: JoinHandle<()>,
}

struct TaskGuard(Option<JoinHandle<()>>);

impl TaskGuard {
    async fn finish(mut self) {
        if let Some(task) = self.0.take() {
            task.abort();
            let _ = task.await;
        }
    }
}

impl Drop for TaskGuard {
    fn drop(&mut self) {
        if let Some(task) = self.0.as_ref() {
            task.abort();
        }
    }
}

#[derive(Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct RunStatus {
    role: String,
    stage: u8,
    phase: String,
    error: Option<String>,
    listings: Vec<ListingSummary>,
    app_download_dir: String,
    expected_file: Option<String>,
    expected_sha256: Option<String>,
    seed_session_id: Option<String>,
    receiver_session_id: Option<String>,
    receiver_state: Option<String>,
    receiver_bytes: u64,
    session_count: usize,
    receiver_seeding: bool,
    receiver_exact: bool,
    inbound_seeding: bool,
    round_done: bool,
    verified_txids: Vec<String>,
    shared_seeds: usize,
    receipt_observed: bool,
    settled_bytes: u64,
    settlement_txid: Option<String>,
    settlement_confirmed: bool,
    ledger_emitted_total: u64,
    expected_charge: u64,
    chain_height: u64,
    restored_chain_height: u64,
    download_file_bytes: u64,
    restored_file_bytes: u64,
    sessions: Vec<SessionSummary>,
    settings_kib: u8,
    effective_download_rate: u64,
    effective_upload_rate: u64,
    sent: u64,
    received: u64,
    withdrawal_verified: bool,
    round_cancelled: bool,
    tracker_url: Option<String>,
    tracker_requests: u64,
    replacement_txid: Option<String>,
    evidence_expired: bool,
    crashed: bool,
    seed_uploaded_bytes: u64,
}

impl RunStatus {
    fn expect_receiver_transfer(
        &mut self,
        path: &Path,
        size: usize,
        retry: bool,
    ) -> Result<u64, String> {
        let restored = std::fs::symlink_metadata(path)
            .ok()
            .filter(|meta| meta.is_file())
            .map_or(0, |meta| meta.len());
        let mut upload = size as u64;
        if retry {
            if restored == 0
                || restored >= upload
                || !restored.is_multiple_of(PIECE as u64)
                || std::fs::read(path).map_err(|_| "missing fixture partial file")?
                    != payload(0, restored as usize)
            {
                return Err("expected an intact partial fixture download".into());
            }
            upload -= restored;
        }
        self.restored_file_bytes = restored;
        self.download_file_bytes = restored;
        self.expected_charge = vtorrent_torrent::incentive::calculate_owed_for_bytes(upload);
        Ok(upload)
    }
}

#[derive(Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct SessionSummary {
    id: String,
    info_hash: String,
    state: String,
    bytes: u64,
}

#[derive(Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct ListingSummary {
    name: String,
    info_hash: String,
    txid: String,
    block_hash: String,
    block_height: u32,
    size: u64,
    expected_sha256: String,
    session_id: String,
}

fn isolated_network(devices: &str, routes: &str) -> bool {
    devices
        .lines()
        .skip(2)
        .map(|line| line.split(':').next().unwrap_or_default().trim())
        .eq(["lo"])
        && !routes
            .lines()
            .skip(1)
            .any(|line| line.split_whitespace().nth(7) == Some("00000000"))
}

fn validate_namespace() -> Result<(), String> {
    let devices =
        std::fs::read_to_string("/proc/net/dev").map_err(|_| "fixture namespace check failed")?;
    let routes =
        std::fs::read_to_string("/proc/net/route").map_err(|_| "fixture route check failed")?;
    if !isolated_network(&devices, &routes) {
        return Err("fixture requires a loopback-only network namespace".into());
    }
    Ok(())
}

fn validate_owner_only(path: &Path) -> Result<(), String> {
    let meta = std::fs::symlink_metadata(path).map_err(|_| "fixture file is unavailable")?;
    if meta.file_type().is_symlink() {
        return Err("fixture file must not be a symlink".into());
    }
    let uid = unsafe { libc::geteuid() };
    if meta.uid() != uid || meta.mode() & 0o077 != 0 {
        return Err("fixture requires an owner-only private file".into());
    }
    Ok(())
}

pub(crate) fn requested() -> Result<Option<Config>, String> {
    let Some(path) = std::env::var_os(FIXTURE_ENV) else {
        return Ok(None);
    };
    if path.is_empty() {
        return Ok(None);
    }
    load_config_inner(&PathBuf::from(path), true).map(Some)
}

fn load_config_inner(path: &Path, check_namespace: bool) -> Result<Config, String> {
    let meta =
        std::fs::symlink_metadata(path).map_err(|_| "fixture file is unavailable".to_string())?;
    if !meta.is_file() || meta.len() > 8192 {
        return Err("fixture config must be a small regular file".into());
    }
    validate_owner_only(path)?;
    let parent = path
        .parent()
        .ok_or_else(|| "fixture config has no directory".to_string())?;
    let dir_meta =
        std::fs::symlink_metadata(parent).map_err(|_| "fixture directory is unavailable")?;
    let uid = unsafe { libc::geteuid() };
    if !dir_meta.is_dir() || dir_meta.uid() != uid || dir_meta.mode() & 0o077 != 0 {
        return Err("fixture config directory must be owner-only".into());
    }
    let mut config: Config =
        serde_json::from_slice(&std::fs::read(path).map_err(|_| "cannot read fixture config")?)
            .map_err(|_| "invalid fixture config JSON".to_string())?;
    if !config.status.is_absolute()
        || config.status.parent() != Some(parent)
        || config.status.file_name().is_none()
    {
        return Err("fixture status path must stay in the private fixture directory".into());
    }
    if let Ok(meta) = std::fs::symlink_metadata(&config.status) {
        if meta.file_type().is_symlink() {
            return Err("fixture status must not be a symlink".into());
        }
    }
    if !(1..=2).contains(&config.stage) {
        return Err("fixture stage must be one or two".into());
    }
    if config.size < PIECE || config.size > 4 * 1024 * 1024 || !config.size.is_multiple_of(PIECE) {
        return Err("fixture size must be a bounded multiple of the fixture piece length".into());
    }
    if config.slow_upload_bps > 1024 * 1024 {
        return Err("fixture upload limit is above the fixture bound".into());
    }
    if config
        .max_active_downloads
        .is_some_and(|slots| !(1..=8).contains(&slots))
    {
        return Err("fixture maxActiveDownloads must be between one and eight".into());
    }
    if config.crash_after_bytes.is_some_and(|bytes| bytes == 0) {
        return Err("fixture crashAfterBytes must be positive".into());
    }
    if let Some(multi) = &config.multi {
        for path in [
            Some(&multi.agent_socket),
            Some(&multi.identity_file),
            Some(&multi.enrollment_file),
            multi.barrier_dir.as_ref(),
        ]
        .into_iter()
        .flatten()
        {
            if !path.is_absolute() || path.parent() != Some(parent) || path.file_name().is_none() {
                return Err(
                    "fixture multi paths must stay in the private fixture directory".into(),
                );
            }
            if let Ok(meta) = std::fs::symlink_metadata(path) {
                if meta.file_type().is_symlink() {
                    return Err("fixture paths must not be symlinks".into());
                }
            }
        }
        let mut distinct = vec![
            &config.status,
            &multi.agent_socket,
            &multi.identity_file,
            &multi.enrollment_file,
        ];
        if let Some(dir) = &multi.barrier_dir {
            distinct.push(dir);
        }
        for (i, a) in distinct.iter().enumerate() {
            if distinct[i + 1..].contains(a) {
                return Err("fixture paths must be distinct".into());
            }
        }
        if let Some(dir) = &multi.barrier_dir {
            if let Ok(meta) = std::fs::symlink_metadata(dir) {
                if !meta.is_dir()
                    || meta.file_type().is_symlink()
                    || meta.uid() != uid
                    || meta.mode() & 0o077 != 0
                {
                    return Err("fixture barrier directory must be owner-only".into());
                }
            }
        }
        for file in [&multi.identity_file, &multi.enrollment_file] {
            if let Ok(meta) = std::fs::symlink_metadata(file) {
                if !meta.is_file()
                    || meta.file_type().is_symlink()
                    || meta.uid() != uid
                    || meta.mode() & 0o077 != 0
                {
                    return Err("fixture enrollment paths must be owner-only regular files".into());
                }
            }
        }
        if let Ok(meta) = std::fs::symlink_metadata(&multi.agent_socket) {
            if !meta.file_type().is_socket() {
                return Err("fixture agent path must be a socket".into());
            }
        }
    }
    if check_namespace {
        validate_namespace()?;
    }
    config.root = parent.to_path_buf();
    Ok(config)
}

pub(crate) fn adjust_node_config(
    config: &mut vtorrent_node::node::NodeConfig,
    fixture: Option<&Config>,
) {
    if let Some(fixture) = fixture {
        config.isolated = true;
        config.bootstrap_enabled = false;
        config.use_dht = false;
        config.extra_seeds.clear();
        if fixture.multi.is_some() {
            config.listen_addr = "127.0.0.1:0".into();
            config.overlay_port = 0;
        }
    }
}

pub(crate) async fn start(
    desktop: &DesktopState,
    live: RpcState,
    store: Arc<BlockStore>,
    data_dir: PathBuf,
    config: Config,
) -> Result<(), String> {
    let stop = CancellationToken::new();
    let token = stop.clone();
    let task_config = config.clone();
    let task = tokio::spawn(async move {
        if let Err(error) = run(&config, Arc::new(live), store, &data_dir, &token).await {
            tracing::error!("desktop discovery fixture failed: {error}");
            write_error(&task_config, &error);
        }
    });
    let mut slot = desktop.discovery_fixture.lock().await;
    if slot.is_some() {
        stop.cancel();
        task.abort();
        return Err("desktop discovery fixture is already running".into());
    }
    *slot = Some(Handle { stop, task });
    Ok(())
}

pub(crate) async fn stop(desktop: &DesktopState) {
    let handle = desktop.discovery_fixture.lock().await.take();
    if let Some(mut handle) = handle {
        handle.stop.cancel();
        if timeout(Duration::from_secs(10), &mut handle.task)
            .await
            .is_err()
        {
            handle.task.abort();
            let _ = handle.task.await;
        }
    }
}

fn write_error(config: &Config, error: &str) {
    let status = RunStatus {
        role: format!("{:?}", config.role).to_lowercase(),
        stage: config.stage,
        phase: "error".into(),
        error: Some(error.to_string()),
        ..Default::default()
    };
    let _ = write_status(&config.status, &status);
}

fn write_status_bytes(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let tmp = path.with_extension("status.tmp");
    std::fs::write(&tmp, bytes).map_err(|e| format!("could not write fixture status: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))
            .map_err(|e| format!("could not protect fixture status: {e}"))?;
    }
    std::fs::rename(&tmp, path).map_err(|e| format!("could not publish fixture status: {e}"))
}

fn write_status(path: &Path, status: &RunStatus) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(status).map_err(|e| e.to_string())?;
    write_status_bytes(path, &bytes)
}

fn effective_rates(state: &RpcState, settings: &Settings) -> (u64, u64) {
    let cap = u64::from(settings.kib) * 1024;
    let download = state.torrent_limits.download_rate();
    let upload = state.torrent_limits.upload_rate();
    (
        if download == 0 {
            cap
        } else {
            cap.min(download)
        },
        if upload == 0 { cap } else { cap.min(upload) },
    )
}

async fn session_summaries(state: &RpcState) -> Vec<SessionSummary> {
    state
        .torrent_sessions
        .read()
        .await
        .list_sessions()
        .into_iter()
        .map(|s| SessionSummary {
            id: s.id.clone(),
            info_hash: hex::encode(s.metainfo.info_hash),
            state: format!("{:?}", s.state).to_lowercase(),
            bytes: s.bytes_downloaded,
        })
        .collect()
}

async fn spawn_local_tracker(
    seed_port: Arc<AtomicU16>,
) -> Result<(String, Arc<AtomicU64>, TaskGuard), String> {
    let listener = TcpListener::bind((IP, 0))
        .await
        .map_err(|e| format!("fixture tracker bind: {e}"))?;
    let addr = listener
        .local_addr()
        .map_err(|e| format!("fixture tracker address: {e}"))?;
    let hits = Arc::new(AtomicU64::new(0));
    let counter = hits.clone();
    let route = get(move |RawQuery(_): RawQuery| {
        let counter = counter.clone();
        let port = seed_port.clone();
        async move {
            counter.fetch_add(1, Ordering::Relaxed);
            let port = port.load(Ordering::SeqCst);
            if port == 0 {
                return (StatusCode::SERVICE_UNAVAILABLE, Vec::new());
            }
            let mut body = b"d8:intervali60e5:peers6:".to_vec();
            body.extend(IP.octets());
            body.extend(port.to_be_bytes());
            body.push(b'e');
            (StatusCode::OK, body)
        }
    });
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, Router::new().route("/announce", route)).await;
    });
    Ok((
        format!("http://{addr}/announce"),
        hits,
        TaskGuard(Some(task)),
    ))
}

fn payload(index: usize, size: usize) -> Vec<u8> {
    (0..size)
        .map(|i| ((i / PIECE + i % 251 + index * 13) % 241) as u8)
        .collect()
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn script(address: &str) -> Result<Vec<u8>, String> {
    vtorrent_wallet::tx_builder::output_script_for_address(address)
        .map_err(|e| format!("invalid fixture address: {e}"))
}

fn address_for_key(byte: u8) -> Result<(String, String), String> {
    let key =
        PrivateKey::from_bytes([byte; 32], true).map_err(|e| format!("fixture key failed: {e}"))?;
    let wif = key.to_wif(198);
    let pubkey = key
        .public_key()
        .map_err(|e| format!("fixture key failed: {e}"))?;
    let address = vtorrent_wallet::tx_builder::pubkey_to_vtorrent_address(&pubkey.serialize())
        .map_err(|e| format!("fixture address failed: {e}"))?;
    Ok((wif, address))
}

async fn synthetic(live: &RpcState, dir: &Path, key_byte: u8) -> Result<RpcState, String> {
    let mut state =
        RpcState::new_with_shared(live.chain.clone(), Arc::new(Mutex::new(Mempool::new(1000))));
    state.public_testnet = live.public_testnet;
    state.regtest = live.regtest;
    state.network = live.network.clone();
    state.vtr_min_holding_sats = live.vtr_min_holding_sats;
    state.vtr_min_holding_age_secs = live.vtr_min_holding_age_secs;
    state.torrent_state_path = Some(dir.join("torrents.json"));
    state.torrent_catalog_path = Some(dir.join("torrent-catalog.json"));
    *state.download_dir.write().await = dir.join("data");
    *state.torrent_seeder.write().await = Some(Arc::new(SeederRegistry::new()));
    let (wif, address) = address_for_key(key_byte)?;
    *state.wallet_wif.write().await = Some(zeroize::Zeroizing::new(wif));
    *state.wallet_change_address.write().await = Some(address);
    *state.wallet_unlock_expiry.write().await = Some(0);
    Ok(state)
}

fn coinbase(height: u32, script: &[u8], amount: u64) -> Transaction {
    Transaction {
        version: 1,
        tx_type: TxType::Coinbase,
        inputs: vec![TxInput {
            prev_txid: [0; 32],
            prev_vout: u32::MAX,
            script_sig: vec![height as u8],
            sequence: u32::MAX,
        }],
        outputs: vec![TxOutput {
            value: amount,
            script_pubkey: script.to_vec(),
        }],
        lock_time: height,
        claim_address: None,
        claim_signature: None,
        auth: Vec::new(),
    }
}

async fn mine(
    state: &RpcState,
    store: &BlockStore,
    index: &[Arc<RpcState>],
    reward_script: &[u8],
    reward: u64,
) -> Result<(u32, Block), String> {
    mine_with(state, store, index, reward_script, reward, true).await
}

async fn mine_with(
    state: &RpcState,
    store: &BlockStore,
    index: &[Arc<RpcState>],
    reward_script: &[u8],
    reward: u64,
    include_mempool: bool,
) -> Result<(u32, Block), String> {
    let height = {
        let chain = state.chain.lock().await;
        chain.best_height() + 1
    };
    let timestamp = 1_700_000_000u32.saturating_add(height);
    let prepared = {
        let mut chain = state.chain.lock().await;
        let mut mempool = state.mempool.lock().await;
        let prev = chain
            .best_hash()
            .ok_or_else(|| "fixture chain has no tip".to_string())?;
        let modifier = chain
            .get_header(&prev)
            .ok_or_else(|| "fixture parent header missing".to_string())?
            .stake_modifier;
        let coinbase = coinbase(height, reward_script, reward);
        let transactions = if include_mempool {
            mempool.get_transactions()
        } else {
            Vec::new()
        };
        let selected = chain
            .select_block_transactions(&coinbase, transactions, height, timestamp)
            .map_err(|e| format!("fixture block selection failed: {e}"))?;
        let included: Vec<[u8; 32]> = selected.iter().map(Transaction::txid).collect();
        let spent: Vec<([u8; 32], u32)> = selected
            .iter()
            .filter(|tx| !tx.is_coinbase())
            .flat_map(|tx| {
                tx.inputs
                    .iter()
                    .map(|input| (input.prev_txid, input.prev_vout))
                    .collect::<Vec<_>>()
            })
            .collect();
        let mut transactions = vec![coinbase];
        transactions.extend(selected);
        let mut block = Block {
            header: BlockHeader {
                version: 1,
                prev_block_hash: prev,
                merkle_root: [0; 32],
                utxo_root: [0; 32],
                timestamp,
                bits: GENESIS_BITS,
                nonce: height,
                stake_modifier: compute_stake_modifier(modifier, &prev),
            },
            transactions,
        };
        block.header.merkle_root = block.compute_merkle_root();
        let acceptance = chain
            .add_block(block.clone())
            .map_err(|e| format!("fixture block rejected: {e}"))?;
        let BlockAcceptance::MainChain {
            height,
            utxos_added,
            utxos_removed,
            claimed_addresses,
        } = acceptance
        else {
            return Err("fixture block did not extend the main chain".into());
        };
        mempool.observe_block(&block, false, &included);
        mempool.handle_confirmed_block(&included, &spent);
        (block, height, utxos_added, utxos_removed, claimed_addresses)
    };
    let (block, height, added, removed, claimed) = prepared;
    store
        .append_block(&block, height, &added, &removed, &claimed)
        .map_err(|e| format!("fixture block store append failed: {e}"))?;
    for row in index {
        index_catalog_block(
            row,
            height,
            &block.hash(),
            block.header.timestamp,
            &block.transactions,
        )
        .await;
    }
    Ok((height, block))
}

async fn mine_one_coinbase(
    state: &RpcState,
    store: &BlockStore,
    index: &[Arc<RpcState>],
    reward_script: &[u8],
) -> Result<(u32, Block), String> {
    mine(state, store, index, reward_script, COIN).await
}

async fn prepare_torrent(
    state: &RpcState,
    dir: &Path,
    name: &str,
    data: &[u8],
) -> Result<(String, Metainfo, Vec<u8>), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("fixture data directory: {e}"))?;
    std::fs::write(dir.join(name), data).map_err(|e| format!("fixture data write: {e}"))?;
    register_existing_seed(state, dir, name, data).await
}

async fn register_existing_seed(
    state: &RpcState,
    dir: &Path,
    name: &str,
    data: &[u8],
) -> Result<(String, Metainfo, Vec<u8>), String> {
    let (meta, raw) =
        Metainfo::fixture_single_file(name, data, PIECE as u64).map_err(|e| e.to_string())?;
    let file = std::fs::symlink_metadata(dir.join(name))
        .map_err(|e| format!("fixture publisher file: {e}"))?;
    if !file.is_file() || file.len() != meta.total_size {
        return Err("expected a regular publisher file of the declared size".into());
    }
    adopt_existing_torrent(&meta, dir)
        .await
        .map_err(|e| format!("fixture adoption failed: {e}"))?;
    let address = state
        .wallet_change_address
        .read()
        .await
        .clone()
        .ok_or_else(|| "fixture wallet address missing".to_string())?;
    let mut session = TorrentSession::new(meta.clone(), address);
    session.state = SessionState::Seeding;
    session.bytes_downloaded = meta.total_size;
    session.selected_bytes_done = meta.total_size;
    let id = state
        .torrent_sessions
        .write()
        .await
        .add_session(session)
        .ok_or_else(|| "fixture torrent session rejected".to_string())?;
    let registry = state
        .torrent_seeder
        .read()
        .await
        .clone()
        .ok_or_else(|| "fixture seeder registry missing".to_string())?;
    registry
        .register(
            id.clone(),
            meta.clone(),
            dir.to_path_buf(),
            Some(raw.clone()),
        )
        .await;
    Ok((id, meta, raw))
}

async fn configure_seed(
    seed: &Arc<RpcState>,
    middle: &Arc<RpcState>,
    slow_upload: u64,
) -> Result<(), String> {
    execute(
        seed,
        Action::Settings {
            settings: Settings {
                share: true,
                help: false,
                find: false,
                kib: 8,
            },
        },
    )
    .await?;
    execute(
        middle,
        Action::Settings {
            settings: Settings {
                share: false,
                help: true,
                find: false,
                kib: 8,
            },
        },
    )
    .await?;
    seed.torrent_limits.set_rates(0, slow_upload);
    for row in execute(seed, Action::Status).await?.seeds {
        execute(
            seed,
            Action::Consent {
                listing: row.listing,
                session_id: row.session_id,
                enabled: true,
            },
        )
        .await?;
    }
    Ok(())
}

async fn run(
    cfg: &Config,
    live: Arc<RpcState>,
    store: Arc<BlockStore>,
    data_dir: &Path,
    stop: &CancellationToken,
) -> Result<(), String> {
    vtorrent_torrent::dht::set_dht_enabled(false);
    vtorrent_torrent::tracker::set_allow_private_tracker_targets(false);
    let mut status = RunStatus {
        role: format!("{:?}", cfg.role).to_lowercase(),
        stage: cfg.stage,
        phase: "starting".into(),
        ..Default::default()
    };
    if cfg.multi.is_some() {
        return run_multi(cfg, live, store, data_dir, stop).await;
    }
    match cfg.role {
        Role::Receiver => run_receiver(cfg, live, store, data_dir, stop, &mut status).await,
        Role::Publisher => run_publisher(cfg, live, store, data_dir, stop, &mut status).await,
        Role::Neighbor => Err("neighbor role requires a multi fixture".into()),
    }
}

async fn run_receiver(
    cfg: &Config,
    live: Arc<RpcState>,
    store: Arc<BlockStore>,
    data_dir: &Path,
    stop: &CancellationToken,
    status: &mut RunStatus,
) -> Result<(), String> {
    let seed_dir = cfg.root.join("seed");
    let middle_dir = cfg.root.join("middle");
    let seed = Arc::new(synthetic(&live, &seed_dir, 11).await?);
    let middle = Arc::new(synthetic(&live, &middle_dir, 12).await?);
    let states = [seed.clone(), middle.clone(), live.clone()];
    let seed_wif = seed
        .wallet_wif
        .read()
        .await
        .as_ref()
        .map(|value| value.to_string())
        .ok_or_else(|| "fixture seed wallet missing".to_string())?;
    let seed_address = seed
        .wallet_change_address
        .read()
        .await
        .clone()
        .ok_or_else(|| "fixture seed address missing".to_string())?;
    let app_address = live
        .wallet_change_address
        .read()
        .await
        .clone()
        .ok_or_else(|| "fixture app wallet address missing".to_string())?;
    let seed_script = script(&seed_address)?;
    let app_script = script(&app_address)?;
    let live_download = live.download_dir.read().await.clone();
    status.app_download_dir = live_download.display().to_string();
    status.restored_chain_height = live.chain.lock().await.best_height() as u64;
    status.chain_height = status.restored_chain_height;
    let expected_download = live_download.join(FILES[0]);
    let needs_settlement = cfg.scenario == Scenario::Default && cfg.stage == 2;
    let expected_upload =
        status.expect_receiver_transfer(&expected_download, cfg.size, needs_settlement)?;
    let expected_charge = status.expected_charge;

    if stop.is_cancelled() {
        return Ok(());
    }
    let scenario = cfg.scenario;
    let mut listings = Vec::new();
    if matches!(scenario, Scenario::Restore | Scenario::Fallback) {
        let dir = seed_dir.join("data");
        for (index, name) in FILES.iter().enumerate() {
            let data = payload(index, cfg.size);
            let (info_hash, session_id) = if scenario == Scenario::Fallback && index == 0 {
                let (session_id, meta, _raw) = prepare_torrent(&seed, &dir, name, &data).await?;
                (meta.info_hash_hex(), session_id)
            } else {
                let (meta, _raw) = Metainfo::fixture_single_file(name, &data, PIECE as u64)
                    .map_err(|e| e.to_string())?;
                (meta.info_hash_hex(), String::new())
            };
            listings.push(ListingSummary {
                name: name.to_string(),
                info_hash,
                txid: String::new(),
                block_hash: String::new(),
                block_height: live.chain.lock().await.best_height(),
                size: cfg.size as u64,
                expected_sha256: sha256_hex(&data),
                session_id,
            });
        }
    } else {
        tracing::info!("desktop discovery fixture: funding shared chain");
        mine(&seed, &store, &states, &seed_script, FUNDED).await?;
        mine(&live, &store, &states, &app_script, RECEIVER_FUNDING).await?;
        for (index, name) in FILES.iter().enumerate() {
            if stop.is_cancelled() {
                return Ok(());
            }
            tracing::info!(name, "desktop discovery fixture: preparing listing");
            let data = payload(index, cfg.size);
            let dir = seed_dir.join("data");
            let (session_id, meta, _raw) = prepare_torrent(&seed, &dir, name, &data).await?;
            tracing::info!(name, "desktop discovery fixture: announcing listing");
            seed.catalog_announce_cooldowns.lock().unwrap().clear();
            let response = announce_catalog_with_wif(
                &seed,
                &meta.info_hash_hex(),
                name.to_string(),
                meta.total_size,
                Some("other"),
                Some(&CatalogSelection {
                    session_id: session_id.clone(),
                    tracker: None,
                }),
                &seed_wif,
            )
            .await
            .map_err(|e| e.to_string())?;
            tracing::info!(name, "desktop discovery fixture: mining listing");
            mine_one_coinbase(&seed, &store, &states, &seed_script).await?;
            tracing::info!(name, "desktop discovery fixture: listing mined");
            if stop.is_cancelled() {
                return Ok(());
            }
            let (block_hash, block_height) = {
                let chain = live.chain.lock().await;
                (
                    chain.best_hash().map(hex::encode).unwrap_or_default(),
                    chain.best_height(),
                )
            };
            listings.push(ListingSummary {
                name: name.to_string(),
                info_hash: meta.info_hash_hex(),
                txid: response.txid,
                block_hash,
                block_height,
                size: cfg.size as u64,
                expected_sha256: sha256_hex(&data),
                session_id: session_id.clone(),
            });
        }
    }
    status.listings = listings.clone();
    status.expected_file = Some(FILES[0].to_string());
    status.expected_sha256 = Some(listings[0].expected_sha256.clone());
    status.seed_session_id = Some(listings[0].session_id.clone());
    status.phase = "setup".into();
    let _ = write_status(&cfg.status, status);
    if stop.is_cancelled() {
        return Ok(());
    }

    tracing::info!("desktop discovery fixture: starting discovery lab");
    let listener = TcpListener::bind((IP, 0))
        .await
        .map_err(|e| format!("fixture listener bind: {e}"))?;
    seed.torrent_limits.set_rates(0, cfg.slow_upload_bps);
    let lab = Fixture::start(&cfg.root, states.clone(), listener).await?;
    let seed_port = Arc::new(AtomicU16::new(
        seed.torrent_announce_port.load(Ordering::Relaxed),
    ));
    let mut tracker_hits = None;
    let _tracker_guard = if scenario == Scenario::Fallback {
        let (url, hits, guard) = spawn_local_tracker(seed_port).await?;
        status.tracker_url = Some(url);
        tracker_hits = Some(hits);
        Some(guard)
    } else {
        None
    };
    let outcome: Result<(), String> = async {
        if !matches!(
            scenario,
            Scenario::Restore | Scenario::Fallback | Scenario::Missing
        ) {
            tracing::info!("desktop discovery fixture: configuring sharing consent");
            configure_seed(&seed, &middle, cfg.slow_upload_bps).await?;
        }
        tracing::info!("desktop discovery fixture: ready for UI");
        status.phase = "ready".into();
        let _ = write_status(&cfg.status, status);
        let should_round = matches!(
            scenario,
            Scenario::Default
                | Scenario::Replace
                | Scenario::Expire
                | Scenario::Queue
                | Scenario::Crash
        );
        let mut round_done = false;
        let mut verified_since: Option<std::time::Instant> = None;
        let mut invalidated = false;
        let mut settlement_requested = false;
        let mut settlement_txid: Option<[u8; 32]> = None;
        let mut settlement_blocks = 0u32;
        let mut settlement_pending_since: Option<std::time::Instant> = None;
        let app_info_hash: [u8; 20] = hex::decode(&listings[0].info_hash)
            .map_err(|_| "fixture info hash invalid".to_string())?
            .try_into()
            .map_err(|_| "fixture info hash length".to_string())?;
        loop {
            if stop.is_cancelled() {
                break;
            }
            status.chain_height = live.chain.lock().await.best_height() as u64;
            status.download_file_bytes = std::fs::metadata(&expected_download)
                .map(|meta| meta.len())
                .unwrap_or(0);
            let st = execute(&live, Action::Status)
                .await
                .map_err(|e| e.to_string())?;
            if st.available && should_round && !round_done && st.settings.find {
                tokio::select! {
                    biased;
                    _ = stop.cancelled() => break,
                    result = lab.round() => result?,
                }
                round_done = true;
                status.round_done = true;
                tracing::info!("desktop discovery fixture: metadata round complete");
            }
            status.inbound_seeding = live.torrent_seeder.read().await.is_some();
            status.verified_txids = st.verified.iter().map(|row| row.txid.clone()).collect();
            status.shared_seeds = st.seeds.iter().filter(|row| row.enabled).count();
            status.settings_kib = st.settings.kib;
            let (effective_download, effective_upload) = effective_rates(&live, &st.settings);
            status.effective_download_rate = effective_download;
            status.effective_upload_rate = effective_upload;
            status.sent = st.sent;
            status.received = st.received;
            if let Some(hits) = &tracker_hits {
                status.tracker_requests = hits.load(Ordering::Relaxed);
            }
            if matches!(scenario, Scenario::Replace | Scenario::Expire)
                && round_done
                && !invalidated
            {
                if st.verified.is_empty() {
                    verified_since = None;
                } else {
                    let since = *verified_since.get_or_insert_with(std::time::Instant::now);
                    if since.elapsed() >= Duration::from_secs(10) {
                        if scenario == Scenario::Replace {
                            let listing = listings
                                .first()
                                .ok_or_else(|| "fixture listing missing".to_string())?;
                            seed.catalog_announce_cooldowns.lock().unwrap().clear();
                            let response = announce_catalog_with_wif(
                                &seed,
                                &listing.info_hash,
                                listing.name.clone(),
                                listing.size,
                                Some("other"),
                                Some(&CatalogSelection {
                                    session_id: listing.session_id.clone(),
                                    tracker: None,
                                }),
                                &seed_wif,
                            )
                            .await
                            .map_err(|e| e.to_string())?;
                            mine_one_coinbase(&seed, &store, &states, &seed_script).await?;
                            status.replacement_txid = Some(response.txid);
                        } else {
                            lab.expire_receiver_cache();
                            status.evidence_expired = true;
                        }
                        execute(
                            &seed,
                            Action::Settings {
                                settings: Settings::default(),
                            },
                        )
                        .await?;
                        invalidated = true;
                        verified_since = None;
                    }
                }
            }
            status.sessions = session_summaries(&live).await;
            status.session_count = status.sessions.len();
            status.seed_uploaded_bytes = seed
                .torrent_sessions
                .read()
                .await
                .list_sessions()
                .into_iter()
                .find(|s| s.metainfo.info_hash == app_info_hash)
                .map(|s| s.bytes_uploaded)
                .unwrap_or(0);
            let session = {
                let sessions = live.torrent_sessions.read().await;
                sessions
                    .list_sessions()
                    .into_iter()
                    .find(|s| s.metainfo.info_hash == app_info_hash)
                    .map(|s| {
                        if let Some(account) = s.incentive_accounts.get(&seed_address) {
                            status.receipt_observed |= account.peer_epoch.is_some();
                            status.settled_bytes = account.settled_peer_uploaded;
                        }
                        (s.id.clone(), s.state, s.bytes_downloaded, s.error.clone())
                    })
            };
            if let Some((id, state, bytes, error)) = session {
                status.receiver_session_id = Some(id.clone());
                status.receiver_state = Some(format!("{state:?}").to_lowercase());
                status.receiver_bytes = bytes;
                if let Some(error) = error {
                    status.error = Some(error);
                }
                let registry = live.torrent_seeder.read().await.clone();
                let seed_info = {
                    let sessions = live.torrent_sessions.read().await;
                    sessions.get_session(&id).ok().map(|s| {
                        (
                            s.metainfo.info_hash,
                            s.metainfo.name.clone(),
                            s.metainfo.total_size,
                            s.metainfo.piece_count,
                            s.metainfo.pieces.clone(),
                        )
                    })
                };
                if let (Some(registry), Some((hash, name, total_size, piece_count, pieces))) =
                    (registry, seed_info)
                {
                    status.receiver_seeding = registry
                        .is_registered_seed(&id, &hash, &name, total_size, piece_count, &pieces)
                        .await;
                }
                if let Ok(bytes) = std::fs::read(&expected_download) {
                    status.receiver_exact = bytes.len() == cfg.size
                        && sha256_hex(&bytes) == listings[0].expected_sha256;
                }
            }
            if scenario == Scenario::Crash
                && !status.crashed
                && cfg
                    .crash_after_bytes
                    .is_some_and(|limit| status.download_file_bytes >= limit)
            {
                status.phase = "crashed".into();
                status.crashed = true;
                let _ = write_status(&cfg.status, status);
                std::process::abort();
            }
            if needs_settlement
                && status.receiver_seeding
                && status.receiver_exact
                && !status.settlement_confirmed
            {
                if !settlement_requested {
                    live.incentive_retry_requests
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push(app_info_hash);
                    settlement_requested = true;
                }
                if settlement_txid.is_none() && settlement_blocks == 0 {
                    let pending = live
                        .mempool
                        .lock()
                        .await
                        .get_transactions()
                        .into_iter()
                        .find(|tx| {
                            tx.outputs
                                .iter()
                                .any(|output| output.script_pubkey == seed_script)
                        });
                    if let Some(tx) = pending {
                        let paid: u64 = tx
                            .outputs
                            .iter()
                            .filter(|output| output.script_pubkey == seed_script)
                            .map(|output| output.value)
                            .sum();
                        if status.seed_uploaded_bytes != expected_upload {
                            return Err(format!(
                                "fixture seed uploaded {} bytes, expected {expected_upload}",
                                status.seed_uploaded_bytes
                            ));
                        }
                        if paid != expected_charge {
                            return Err(format!(
                                "fixture payment amount {paid} did not match {expected_charge}"
                            ));
                        }
                        settlement_txid = Some(tx.txid());
                        let _ = mine_one_coinbase(
                            &live,
                            &store,
                            &[seed.clone(), middle.clone(), live.clone()],
                            &app_script,
                        )
                        .await?;
                        settlement_blocks = 1;
                    }
                } else if settlement_txid.is_some() && settlement_blocks < 5 {
                    let _ = mine_one_coinbase(
                        &live,
                        &store,
                        &[seed.clone(), middle.clone(), live.clone()],
                        &app_script,
                    )
                    .await?;
                    settlement_blocks += 1;
                } else if settlement_blocks == 5 && settlement_pending_since.is_none() {
                    settlement_pending_since = Some(std::time::Instant::now());
                } else if settlement_blocks == 5
                    && settlement_pending_since
                        .is_some_and(|t| t.elapsed() >= Duration::from_secs(6))
                {
                    let _ = mine_one_coinbase(
                        &live,
                        &store,
                        &[seed.clone(), middle.clone(), live.clone()],
                        &app_script,
                    )
                    .await?;
                    settlement_blocks = 6;
                }
                if let Some(txid) = settlement_txid {
                    if let Some(account) = {
                        let sessions = live.torrent_sessions.read().await;
                        sessions
                            .get_session(&status.receiver_session_id.clone().unwrap_or_default())
                            .ok()
                            .and_then(|s| s.incentive_accounts.get(&seed_address).cloned())
                    } {
                        if account.last_confirmed_payment == Some(txid) {
                            if account.peer_epoch.is_none()
                                || account.settled_peer_uploaded != expected_upload
                                || account.total_paid_satoshis != expected_charge
                                || account.unpaid_satoshis != 0
                                || account.pending_payment.is_some()
                                || account.payment_in_flight
                            {
                                return Err(format!(
                                "fixture settlement account mismatch: paid={} unpaid={} pending={}",
                                account.total_paid_satoshis,
                                account.unpaid_satoshis,
                                account.pending_payment.is_some()
                            ));
                            }
                            status.settlement_txid = Some(hex::encode(txid));
                            status.settlement_confirmed = true;
                        }
                    }
                }
            }
            if scenario == Scenario::Default
                && (status.receiver_state.as_deref() == Some("paused")
                    || status.settlement_confirmed)
            {
                status.ledger_emitted_total =
                    vtorrent_rpc::incentive::ledger::IncentiveLedger::load(
                        &data_dir.join("incentive-ledger.json"),
                    )
                    .map_err(|_| "could not read the fixture incentive ledger")?
                    .emitted_total;
            }
            if status.receiver_seeding
                && status.receiver_exact
                && (cfg.stage == 1 || !needs_settlement || status.settlement_confirmed)
            {
                status.phase = "complete".into();
            } else if status.receiver_session_id.is_some() {
                status.phase = "active".into();
            }
            let _ = write_status(&cfg.status, status);
            tokio::select! {
                _ = stop.cancelled() => break,
                _ = sleep(Duration::from_millis(150)) => {}
            }
        }
        Ok(())
    }
    .await;
    lab.shutdown().await;
    outcome
}

async fn run_publisher(
    cfg: &Config,
    live: Arc<RpcState>,
    store: Arc<BlockStore>,
    _data_dir: &Path,
    stop: &CancellationToken,
    status: &mut RunStatus,
) -> Result<(), String> {
    let middle_dir = cfg.root.join("middle");
    let receiver_dir = cfg.root.join("receiver");
    let middle = Arc::new(synthetic(&live, &middle_dir, 21).await?);
    let receiver = Arc::new(synthetic(&live, &receiver_dir, 22).await?);
    let states = [live.clone(), middle.clone(), receiver.clone()];
    let app_address = live
        .wallet_change_address
        .read()
        .await
        .clone()
        .ok_or_else(|| "fixture app wallet address missing".to_string())?;
    let receiver_address = receiver
        .wallet_change_address
        .read()
        .await
        .clone()
        .ok_or_else(|| "fixture receiver address missing".to_string())?;
    let app_script = script(&app_address)?;
    let receiver_script = script(&receiver_address)?;
    if live.torrent_seeder.read().await.is_none() {
        *live.torrent_seeder.write().await = Some(Arc::new(SeederRegistry::new()));
    }
    let download_dir = live.download_dir.read().await.clone();
    status.app_download_dir = download_dir.display().to_string();
    if stop.is_cancelled() {
        return Ok(());
    }
    mine(&live, &store, &states, &app_script, FUNDED).await?;
    mine(
        &receiver,
        &store,
        &states,
        &receiver_script,
        RECEIVER_FUNDING,
    )
    .await?;
    if stop.is_cancelled() {
        return Ok(());
    }
    let data = payload(0, cfg.size);
    let name = FILES[0];
    let (session_id, meta, _raw) = prepare_torrent(&live, &download_dir, name, &data).await?;
    let info_hash = meta.info_hash_hex();
    let app_info_hash: [u8; 20] = hex::decode(&info_hash)
        .map_err(|_| "fixture info hash invalid".to_string())?
        .try_into()
        .map_err(|_| "fixture info hash length".to_string())?;
    status.expected_file = Some(name.to_string());
    status.expected_sha256 = Some(sha256_hex(&data));
    status.seed_session_id = Some(session_id.clone());
    status.listings = vec![ListingSummary {
        name: name.to_string(),
        info_hash: info_hash.clone(),
        txid: String::new(),
        block_hash: String::new(),
        block_height: live.chain.lock().await.best_height(),
        size: cfg.size as u64,
        expected_sha256: sha256_hex(&data),
        session_id: session_id.clone(),
    }];
    status.phase = "setup".into();
    let _ = write_status(&cfg.status, status);
    if stop.is_cancelled() {
        return Ok(());
    }
    let listener = TcpListener::bind((IP, 0))
        .await
        .map_err(|e| format!("fixture listener bind: {e}"))?;
    let lab = Fixture::start(&cfg.root, states.clone(), listener).await?;
    let outcome: Result<(), String> = async {
        execute(
            &middle,
            Action::Settings {
                settings: Settings {
                    share: false,
                    help: true,
                    find: false,
                    kib: 8,
                },
            },
        )
        .await?;
        execute(
            &receiver,
            Action::Settings {
                settings: Settings {
                    share: false,
                    help: false,
                    find: true,
                    kib: 8,
                },
            },
        )
        .await?;
        let supervisor = TaskGuard(Some(tokio::spawn(run_torrent_queue_supervisor(
            (*receiver).clone(),
        ))));
        status.phase = "ready".into();
        let _ = write_status(&cfg.status, status);
        let scenario = cfg.scenario;
        let mut round_done = false;
        let mut receiver_added = false;
        let mut withdrawal_verified = false;
        let mut observed_listing: Option<Listing> = None;
        let mut result = Ok(());
        loop {
            if stop.is_cancelled() {
                break;
            }
            let has_pending = live.mempool.lock().await.size() > 0;
            if has_pending {
                if let Err(error) = mine_one_coinbase(
                    &live,
                    &store,
                    &[live.clone(), middle.clone(), receiver.clone()],
                    &app_script,
                )
                .await
                {
                    result = Err(error);
                    break;
                }
            }
            let st = match execute(&live, Action::Status).await {
                Ok(st) => st,
                Err(error) => {
                    result = Err(error);
                    break;
                }
            };
            status.verified_txids = st.verified.iter().map(|row| row.txid.clone()).collect();
            status.shared_seeds = st.seeds.iter().filter(|row| row.enabled).count();
            status.settings_kib = st.settings.kib;
            let (effective_download, effective_upload) = effective_rates(&live, &st.settings);
            status.effective_download_rate = effective_download;
            status.effective_upload_rate = effective_upload;
            status.sent = st.sent;
            status.received = st.received;
            let seed = st
                .seeds
                .iter()
                .find(|seed| seed.listing.info_hash == info_hash);
            if let Some(listing) = seed.map(|seed| seed.listing.clone()) {
                observed_listing = Some(listing);
            }
            if let Some(row) = status.listings.first_mut() {
                if let Some(listing) = seed.map(|seed| &seed.listing) {
                    row.txid = listing.txid.clone();
                    row.block_hash = listing.block_hash.clone();
                    row.block_height = live.chain.lock().await.best_height();
                }
            }
            if let Some(listing) = seed
                .filter(|seed| st.settings.share && seed.enabled)
                .map(|seed| seed.listing.clone())
            {
                status.expected_file = Some(name.to_string());
                status.phase = "sharing".into();
                if !round_done {
                    let ready_file = cfg.status.with_extension("round-active");
                    let _ = std::fs::remove_file(&ready_file);
                    let ready_path = ready_file.clone();
                    let round = tokio::select! {
                        biased;
                        _ = stop.cancelled() => break,
                        result = lab.round_observed(move || {
                            let _ = std::fs::write(&ready_path, b"ready");
                        }) => result,
                    };
                    let _ = std::fs::remove_file(&ready_file);
                    match round {
                        Ok(()) => {
                            round_done = true;
                            status.round_done = true;
                        }
                        Err(error)
                            if scenario == Scenario::Withdraw
                                && error == "Discovery authorization expired" =>
                        {
                            tracing::info!(
                                "desktop discovery fixture: pending round cancelled: {error}"
                            );
                            round_done = true;
                            status.round_cancelled = true;
                        }
                        Err(error) => {
                            result = Err(error);
                            break;
                        }
                    }
                }
                if scenario != Scenario::Withdraw && round_done && !receiver_added {
                    let receiver_status = match execute(&receiver, Action::Status).await {
                        Ok(status) => status,
                        Err(error) => {
                            result = Err(error);
                            break;
                        }
                    };
                    if receiver_status
                        .verified
                        .iter()
                        .any(|row| row.info_hash == info_hash)
                    {
                        if let Err(error) = execute(
                            &receiver,
                            Action::Add {
                                listing,
                                wallet_address: String::new(),
                                download_dir: None,
                            },
                        )
                        .await
                        {
                            result = Err(error);
                            break;
                        }
                        receiver_added = true;
                    }
                }
            }
            if receiver_added {
                let session = {
                    let sessions = receiver.torrent_sessions.read().await;
                    status.session_count = sessions.list_sessions().len();
                    sessions
                        .list_sessions()
                        .into_iter()
                        .find(|s| s.metainfo.info_hash == app_info_hash)
                        .map(|s| (s.id.clone(), s.state, s.bytes_downloaded, s.error.clone()))
                };
                if let Some((id, state, bytes, error)) = session {
                    status.receiver_session_id = Some(id.clone());
                    status.receiver_state = Some(format!("{state:?}").to_lowercase());
                    status.receiver_bytes = bytes;
                    if let Some(error) = error {
                        status.error = Some(error);
                    }
                    let registry = receiver.torrent_seeder.read().await.clone();
                    let seed_info = {
                        let sessions = receiver.torrent_sessions.read().await;
                        sessions.get_session(&id).ok().map(|s| {
                            (
                                s.metainfo.info_hash,
                                s.metainfo.name.clone(),
                                s.metainfo.total_size,
                                s.metainfo.piece_count,
                                s.metainfo.pieces.clone(),
                            )
                        })
                    };
                    if let (Some(registry), Some((hash, name, total_size, piece_count, pieces))) =
                        (registry, seed_info)
                    {
                        status.receiver_seeding = registry
                            .is_registered_seed(&id, &hash, &name, total_size, piece_count, &pieces)
                            .await;
                    }
                    let received = receiver.download_dir.read().await.join(name);
                    if let Ok(bytes) = std::fs::read(&received) {
                        status.receiver_exact =
                            bytes.len() == cfg.size && sha256_hex(&bytes) == sha256_hex(&data);
                    }
                }
            }
            status.sessions = session_summaries(&receiver).await;
            status.session_count = status.sessions.len();
            if scenario == Scenario::Withdraw
                && round_done
                && !withdrawal_verified
                && status.shared_seeds == 0
            {
                let receiver_status = match execute(&receiver, Action::Status).await {
                    Ok(status) => status,
                    Err(error) => {
                        result = Err(error);
                        break;
                    }
                };
                if !receiver_status.verified.is_empty() {
                    result =
                        Err("fixture withdrawal occurred after metadata round completed".into());
                    break;
                }
                let Some(listing) = observed_listing.clone() else {
                    result = Err("fixture withdrawal listing unavailable".into());
                    break;
                };
                let before = receiver.torrent_sessions.read().await.list_sessions().len();
                if execute(
                    &receiver,
                    Action::Add {
                        listing,
                        wallet_address: String::new(),
                        download_dir: None,
                    },
                )
                .await
                .is_ok()
                {
                    result = Err("fixture withdrawn listing was addable".into());
                    break;
                }
                if receiver.torrent_sessions.read().await.list_sessions().len() != before {
                    result = Err("fixture withdrawn listing created a session".into());
                    break;
                }
                withdrawal_verified = true;
                status.withdrawal_verified = true;
            }
            if scenario == Scenario::Withdraw && withdrawal_verified {
                status.phase = "withdrawn".into();
            } else if status.receiver_seeding && status.receiver_exact {
                status.phase = "complete".into();
            } else if receiver_added {
                status.phase = "active".into();
            }
            let _ = write_status(&cfg.status, status);
            tokio::select! {
                _ = stop.cancelled() => break,
                _ = sleep(Duration::from_millis(150)) => {}
            }
        }
        supervisor.finish().await;
        result
    }
    .await;
    lab.shutdown().await;
    outcome
}

struct MultiAgent {
    live: Arc<RpcState>,
    store: Arc<BlockStore>,
    data_dir: PathBuf,
    role: agent::Role,
    restore_seed: bool,
    transport: Transport,
    seeder: Mutex<Option<TorrentSeeder>>,
    attachment: PeerAttachment,
    listing: Mutex<Option<agent::PublisherListingDto>>,
    status: std::sync::Mutex<StatusWriter>,
}

fn bind_multi_agent_socket(path: &Path) -> Result<UnixListener, String> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_socket() => {
            std::fs::remove_file(path).map_err(|error| format!("fixture stale socket: {error}"))?;
        }
        Ok(_) => return Err("fixture agent socket path is occupied".into()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(format!("fixture agent socket check: {error}")),
    }
    let listener =
        UnixListener::bind(path).map_err(|error| format!("fixture agent socket bind: {error}"))?;
    if let Err(error) = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)) {
        let _ = std::fs::remove_file(path);
        return Err(format!("fixture agent socket mode: {error}"));
    }
    Ok(listener)
}

async fn run_multi(
    cfg: &Config,
    live: Arc<RpcState>,
    store: Arc<BlockStore>,
    data_dir: &Path,
    stop: &CancellationToken,
) -> Result<(), String> {
    vtorrent_torrent::dht::set_dht_enabled(false);
    vtorrent_torrent::tracker::set_allow_private_tracker_targets(false);
    let multi = cfg
        .multi
        .as_ref()
        .ok_or_else(|| "fixture multi configuration missing".to_string())?;
    let role = match cfg.role {
        Role::Publisher => agent::Role::Publisher,
        Role::Receiver => agent::Role::Receiver,
        Role::Neighbor => agent::Role::Neighbor,
    };
    let listener = bind_multi_agent_socket(&multi.agent_socket)?;
    let mut fixture_node = match FixtureNode::new(FixtureNodeConfig {
        testnet: true,
        isolated: true,
        bootstrap_enabled: false,
        use_dht: false,
        ..Default::default()
    }) {
        Ok(node) => node,
        Err(error) => {
            let _ = std::fs::remove_file(&multi.agent_socket);
            return Err(error.to_string());
        }
    };
    let (inbox, status) = fixture_node.enable_discovery();
    let socket = match UdpSocket::bind((IP, 0)).await {
        Ok(socket) => socket,
        Err(error) => {
            let _ = std::fs::remove_file(&multi.agent_socket);
            fixture_node.stop_discovery_fixture().await;
            return Err(format!("fixture overlay bind: {error}"));
        }
    };
    if let Err(error) = fixture_node
        .start_discovery_fixture(socket, data_dir.join("agent-fixture.key"))
        .await
    {
        let _ = std::fs::remove_file(&multi.agent_socket);
        fixture_node.stop_discovery_fixture().await;
        return Err(error.to_string());
    }
    let Some(transport) = status.borrow().clone() else {
        let _ = std::fs::remove_file(&multi.agent_socket);
        fixture_node.stop_discovery_fixture().await;
        return Err("fixture overlay transport missing".into());
    };
    let mut seeder = None;
    let mut tcp_addr = None;
    let mut listener_handle = None;
    if role == agent::Role::Publisher {
        let registry = Arc::new(SeederRegistry::new());
        let listener = match TcpListener::bind((IP, 0)).await {
            Ok(listener) => listener,
            Err(error) => {
                let _ = std::fs::remove_file(&multi.agent_socket);
                fixture_node.stop_discovery_fixture().await;
                return Err(format!("fixture seeder bind: {error}"));
            }
        };
        let tcp = match listener.local_addr() {
            Ok(tcp) => tcp,
            Err(error) => {
                let _ = std::fs::remove_file(&multi.agent_socket);
                fixture_node.stop_discovery_fixture().await;
                return Err(format!("fixture seeder address: {error}"));
            }
        };
        match TorrentSeeder::start(
            &live,
            listener,
            registry.clone(),
            SeederConfig {
                listen_addr: tcp,
                advertised_port: None,
                max_connections: 8,
            },
            false,
        ) {
            Ok(started) => {
                listener_handle = Some(started.listener_handle());
                *live.torrent_seeder.write().await = Some(registry);
                live.torrent_limits.set_rates(0, cfg.slow_upload_bps);
                seeder = Some(started);
                tcp_addr = Some(tcp);
            }
            Err(error) => {
                let _ = std::fs::remove_file(&multi.agent_socket);
                fixture_node.stop_discovery_fixture().await;
                return Err(format!("fixture seeder start: {error}"));
            }
        }
    }
    let bootstrap = PeerBootstrap {
        identity_file: multi.identity_file.clone(),
        enrollment_file: multi.enrollment_file.clone(),
        barrier_dir: multi.barrier_dir.clone(),
    };
    let attachment = match PeerRuntime::start(
        live.clone(),
        transport.clone(),
        inbox,
        bootstrap,
        tcp_addr,
        stop.clone(),
    )
    .await
    {
        Ok(attachment) => attachment,
        Err(error) => {
            if let Some(seeder) = seeder {
                seeder.stop(&live).await;
            }
            let _ = std::fs::remove_file(&multi.agent_socket);
            fixture_node.stop_discovery_fixture().await;
            return Err(error);
        }
    };
    if let Some(handle) = listener_handle {
        attachment.watch_listener(handle);
    }
    reconcile_discovery_catalog(&live).await;
    let state = Arc::new(MultiAgent {
        live,
        store,
        data_dir: data_dir.to_path_buf(),
        role,
        restore_seed: cfg.stage == 2,
        transport,
        seeder: Mutex::new(seeder),
        attachment,
        listing: Mutex::new(None),
        status: std::sync::Mutex::new(StatusWriter::default()),
    });
    let status_stop = stop.clone();
    let task_stop = status_stop.clone();
    let status_state = state.clone();
    let status_path = cfg.status.clone();
    let terminal_request = multi
        .barrier_dir
        .as_ref()
        .map(|dir| dir.join("terminal.request"));
    let status_task = tokio::spawn(async move {
        let mut ticks = tokio::time::interval(Duration::from_millis(150));
        ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                biased;
                _ = task_stop.cancelled() => break,
                _ = ticks.tick() => {}
            }
            let terminal = terminal_request.as_ref().is_some_and(|path| path.is_file());
            match write_multi_status(&status_state, &status_path, terminal).await {
                Ok(()) if terminal => break,
                Ok(()) => {}
                Err(error) => tracing::debug!("fixture status update failed: {error}"),
            }
        }
    });
    let outcome = serve_agent(listener, stop, |stream, token| {
        handle_agent_connection(stream, state.clone(), token)
    })
    .await;
    status_stop.cancel();
    let _ = status_task.await;
    let _ = std::fs::remove_file(&multi.agent_socket);
    state.attachment.close().await;
    if let Some(seeder) = state.seeder.lock().await.take() {
        seeder.stop(&state.live).await;
    }
    fixture_node.stop_discovery_fixture().await;
    outcome
}

async fn write_multi_status(
    state: &Arc<MultiAgent>,
    path: &Path,
    terminal: bool,
) -> Result<(), String> {
    let snapshot = build_multi_snapshot(state, Some(FILES[0].to_string())).await?;
    let mut writer = state.status.lock().unwrap_or_else(|e| e.into_inner());
    let mut next = writer.clone();
    let mut record = serde_json::to_value(snapshot).map_err(|e| e.to_string())?;
    record["terminal"] = terminal.into();
    if let Some(bytes) = next.prepare(&record)? {
        write_status_bytes(path, &bytes)?;
        *writer = next;
    }
    Ok(())
}

async fn serve_agent<F: std::future::Future<Output = ()> + Send + 'static>(
    listener: UnixListener,
    stop: &CancellationToken,
    handle: impl Fn(tokio::net::UnixStream, CancellationToken) -> F,
) -> Result<(), String> {
    let mut connections = tokio::task::JoinSet::new();
    let outcome = loop {
        tokio::select! {
            biased;
            _ = stop.cancelled() => break Ok(()),
            Some(_) = connections.join_next(), if !connections.is_empty() => continue,
            result = listener.accept() => match result {
                Ok((stream, _)) => { connections.spawn(handle(stream, stop.clone())); }
                Err(error) => break Err(format!("fixture agent listener stopped: {error}")),
            },
        }
    };
    drop(listener);
    while connections.join_next().await.is_some() {}
    outcome
}

async fn handle_agent_connection(
    stream: tokio::net::UnixStream,
    state: Arc<MultiAgent>,
    stop: CancellationToken,
) {
    let (read, mut write) = stream.into_split();
    let mut reader = BufReader::new(read);
    let request = tokio::select! {
        biased;
        _ = stop.cancelled() => return,
        result = agent::read_json_line::<_, agent::Request>(&mut reader) => match result {
            Ok(request) => request,
            Err(_) => return,
        },
    };
    let reply = match handle_agent_request(&state, request).await {
        Ok(response) => response,
        Err(error) => agent::Response::Error { error },
    };
    let _ = agent::write_json_line(&mut write, &reply).await;
}

async fn handle_agent_request(
    state: &Arc<MultiAgent>,
    request: agent::Request,
) -> Result<agent::Response, String> {
    match request {
        agent::Request::Snapshot { file_name } => {
            if file_name.as_deref().is_some_and(|name| name != FILES[0]) {
                return Err("fixture file name is invalid".into());
            }
            Ok(agent::Response::Snapshot {
                snapshot: Box::new(multi_snapshot(state, file_name).await?),
            })
        }
        agent::Request::Mine {
            reward_address,
            amount,
            include_mempool,
        } => {
            if amount == 0 || amount > 1_000 * COIN {
                return Err("fixture reward amount is invalid".into());
            }
            let reward_script = script(&reward_address)?;
            let rows = [state.live.clone()];
            let (height, block) = mine_with(
                &state.live,
                &state.store,
                &rows,
                &reward_script,
                amount,
                include_mempool,
            )
            .await?;
            agent::Response::block(&block, height)
        }
        agent::Request::AcceptBlock { block } => {
            let block = agent::decode_block(&block)?;
            accept_block(&state.live, &state.store, &block).await?;
            Ok(agent::Response::Ok)
        }
        agent::Request::ReplayBlock { height } => {
            let chain = state.live.chain.lock().await;
            if state.role != agent::Role::Publisher || chain.best_height() != agent::LISTING_HEIGHT
            {
                return Err("replay requires the original publisher tip".into());
            }
            let block = chain
                .get_block_at_height(height.get())
                .ok_or("missing fixture block")?;
            agent::Response::block(block, height.get())
        }
        agent::Request::PreparePublisherTorrent { name, size } => {
            if state.role != agent::Role::Publisher {
                return Err("only the publisher prepares a fixture listing".into());
            }
            if name != FILES[0]
                || !(PIECE..=4 * 1024 * 1024).contains(&size)
                || !size.is_multiple_of(PIECE)
            {
                return Err("fixture torrent parameters are invalid".into());
            }
            let data = payload(0, size);
            let dir = state.live.download_dir.read().await.clone();
            let (session_id, meta, _raw) = if state.restore_seed {
                register_existing_seed(&state.live, &dir, &name, &data).await?
            } else {
                prepare_torrent(&state.live, &dir, &name, &data).await?
            };
            let listing = agent::PublisherListingDto {
                name,
                info_hash: meta.info_hash_hex(),
                size: meta.total_size,
                expected_sha256: sha256_hex(&data),
                session_id,
            };
            *state.listing.lock().await = Some(listing.clone());
            Ok(agent::Response::Listing { listing })
        }
        agent::Request::ReceiverCacheValid { grant, now: _ } => {
            if state.role != agent::Role::Receiver {
                return Err("fixture role cannot check receiver cache".into());
            }
            Ok(agent::Response::Bool {
                value: agent_receiver_cache_valid(&state.live, grant, state.live.discovery.now())?,
            })
        }
        agent::Request::RetrySettlement { session } => {
            if state.role != agent::Role::Receiver {
                return Err("fixture role cannot request receiver settlement".into());
            }
            vtorrent_rpc::incentive_failures::request_incentive_retry(&state.live, &session)
                .await
                .map_err(|error| error.to_string())?;
            Ok(agent::Response::Ok)
        }
        agent::Request::CanonicalHas { key } => Ok(agent::Response::Bool {
            value: agent_canonical_has(&state.live, key).await?,
        }),
        agent::Request::ExpireCache => {
            agent_expire_cache(&state.live);
            Ok(agent::Response::Ok)
        }
    }
}

async fn multi_snapshot(
    state: &Arc<MultiAgent>,
    file_name: Option<String>,
) -> Result<agent::Snapshot, String> {
    let mut snapshot = build_multi_snapshot(state, file_name).await?;
    snapshot.sequence = state
        .status
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .sequence;
    Ok(snapshot)
}

async fn build_multi_snapshot(
    state: &Arc<MultiAgent>,
    file_name: Option<String>,
) -> Result<agent::Snapshot, String> {
    let status = execute(&state.live, Action::Status)
        .await
        .map_err(|error| error.to_string())?;
    let settings = status.settings;
    let (effective_download_rate, effective_upload_rate) = effective_rates(&state.live, &settings);
    let wallet_address = state.live.wallet_change_address.read().await.clone();
    let wallet_unlocked = state.live.is_wallet_unlocked().await;
    let (chain_height, best_hash) = {
        let chain = state.live.chain.lock().await;
        (
            chain.best_height(),
            chain.best_hash().map(hex::encode).unwrap_or_default(),
        )
    };
    let mempool = {
        let mempool = state.live.mempool.lock().await;
        mempool
            .get_transactions()
            .into_iter()
            .map(|tx| agent::MempoolTxDto {
                txid: hex::encode(tx.txid()),
                outputs: tx
                    .outputs
                    .iter()
                    .map(|output| agent::OutputDto {
                        script: hex::encode(&output.script_pubkey),
                        value: output.value,
                    })
                    .collect(),
            })
            .collect()
    };
    let rows = {
        let sessions = state.live.torrent_sessions.read().await;
        sessions
            .list_sessions()
            .into_iter()
            .map(|session| {
                (
                    session.id.clone(),
                    session.metainfo.info_hash,
                    session.metainfo.name.clone(),
                    session.metainfo.total_size,
                    session.metainfo.piece_count,
                    session.metainfo.pieces.clone(),
                    format!("{:?}", session.state).to_lowercase(),
                    session.bytes_downloaded,
                    session.bytes_uploaded,
                    session.error.clone(),
                    session
                        .incentive_accounts
                        .iter()
                        .map(|(address, account)| agent::IncentiveAccountDto {
                            address: address.clone(),
                            last_confirmed_payment: account.last_confirmed_payment.map(hex::encode),
                            total_paid_satoshis: account.total_paid_satoshis,
                            unpaid_satoshis: account.unpaid_satoshis,
                            pending_payment: account.pending_payment.is_some(),
                            payment_in_flight: account.payment_in_flight,
                            receipt_observed: account.peer_epoch.is_some(),
                            settled_bytes: account.settled_peer_uploaded,
                        })
                        .collect::<Vec<_>>(),
                )
            })
            .collect::<Vec<_>>()
    };
    let registry = state.live.torrent_seeder.read().await.clone();
    let mut sessions = Vec::new();
    for row in rows {
        let seeding = if let Some(registry) = &registry {
            registry
                .is_registered_seed(&row.0, &row.1, &row.2, row.3, row.4, &row.5)
                .await
        } else {
            false
        };
        sessions.push(agent::SessionDto {
            id: row.0,
            info_hash: hex::encode(row.1),
            state: row.6,
            bytes_downloaded: row.7,
            bytes_uploaded: row.8,
            error: row.9,
            seeding,
            incentive_accounts: row.10,
        });
    }
    let download_dir = state.live.download_dir.read().await.display().to_string();
    let download_file_bytes = file_name
        .as_ref()
        .and_then(|name| std::fs::metadata(Path::new(&download_dir).join(name)).ok())
        .map(|meta| meta.len())
        .unwrap_or(0);
    let ledger_emitted_total = vtorrent_rpc::incentive::ledger::IncentiveLedger::load(
        &state.data_dir.join("incentive-ledger.json"),
    )
    .map_err(|_| "could not read the fixture incentive ledger")?
    .emitted_total;
    let retry_queue = state
        .live
        .incentive_retry_requests
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .len();
    let tcp_addr = if state.role == agent::Role::Publisher {
        let port = state
            .live
            .torrent_announce_port
            .load(std::sync::atomic::Ordering::Relaxed);
        (port != 0).then(|| format!("{IP}:{port}"))
    } else {
        None
    };
    let metrics = state.live.discovery.peer_metrics().unwrap_or_default();
    Ok(agent::Snapshot {
        role: state.role,
        pid: std::process::id(),
        wallet_address,
        wallet_unlocked,
        node_id: hex::encode(state.transport.id()),
        udp_addr: state.transport.local_addr().to_string(),
        tcp_addr,
        chain_height,
        best_hash,
        mempool,
        available: status.available,
        settings,
        generation: state.live.discovery.generation(),
        suspended: state.live.discovery.suspended(),
        verified: status.verified,
        seeds: status.seeds.into_iter().map(agent::SeedDto::from).collect(),
        sessions,
        sent: status.sent,
        received: status.received,
        drops: status.drops,
        last_failure: status.last_failure.map(str::to_owned),
        effective_download_rate,
        effective_upload_rate,
        download_dir,
        download_file_bytes,
        inbound_seeding: registry.is_some(),
        ledger_emitted_total,
        retry_queue,
        listing: state.listing.lock().await.clone(),
        error: None,
        sequence: 0,
        links: metrics.links,
        round: metrics.round,
        round_done: metrics.round_done,
        round_cancelled: metrics.round_cancelled,
        metadata_sent: metrics.metadata_sent,
        metadata_received: metrics.metadata_received,
        metadata_forwarded: metrics.metadata_forwarded,
        introduction_attempts: metrics.introduction_attempts,
        introductions: metrics.introductions,
        dial_checks: metrics.dial_checks,
        consent_denials: metrics.consent_denials,
        direct_link_observed: metrics.direct_link_observed,
    })
}

async fn accept_block(state: &RpcState, store: &BlockStore, block: &Block) -> Result<(), String> {
    let hash = block.hash();
    let (height, added, removed, claimed) = {
        let mut chain = state.chain.lock().await;
        let prev = chain
            .best_hash()
            .ok_or_else(|| "fixture chain has no tip".to_string())?;
        if prev != block.header.prev_block_hash {
            return Err("unexpected fixture block parent".into());
        }
        let acceptance = chain
            .add_block(block.clone())
            .map_err(|error| format!("fixture block rejected: {error}"))?;
        let BlockAcceptance::MainChain {
            height,
            utxos_added,
            utxos_removed,
            claimed_addresses,
        } = acceptance
        else {
            return Err("fixture block did not extend the main chain".into());
        };
        let mut mempool = state.mempool.lock().await;
        let included: Vec<[u8; 32]> = block.transactions.iter().map(Transaction::txid).collect();
        let spent: Vec<([u8; 32], u32)> = block
            .transactions
            .iter()
            .filter(|tx| !tx.is_coinbase())
            .flat_map(|tx| {
                tx.inputs
                    .iter()
                    .map(|input| (input.prev_txid, input.prev_vout))
                    .collect::<Vec<_>>()
            })
            .collect();
        mempool.observe_block(block, false, &included);
        mempool.handle_confirmed_block(&included, &spent);
        (height, utxos_added, utxos_removed, claimed_addresses)
    };
    store
        .append_block(block, height, &added, &removed, &claimed)
        .map_err(|error| format!("fixture block store append failed: {error}"))?;
    index_catalog_block(
        state,
        height,
        &hash,
        block.header.timestamp,
        &block.transactions,
    )
    .await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn receiver_retry_excludes_verified_pieces_from_settlement() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILES[0]);
        let mut status = RunStatus::default();
        for (restored, upload, charge) in [
            (0, 524_288, 24_414),
            (16_384, 507_904, 23_651),
            (49_152, 475_136, 22_125),
        ] {
            std::fs::write(&path, payload(0, restored)).unwrap();
            let actual = status
                .expect_receiver_transfer(&path, DEFAULT_SIZE, restored > 0)
                .unwrap();
            assert_eq!(status.restored_file_bytes, restored as u64);
            assert_eq!(actual, upload);
            assert_eq!(status.expected_charge, charge);
        }
    }

    #[test]
    fn receiver_retry_rejects_missing_corrupt_or_incomplete_pieces() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILES[0]);
        let retry = || RunStatus::default().expect_receiver_transfer(&path, DEFAULT_SIZE, true);
        assert!(retry().is_err());
        for bytes in [
            vec![0; PIECE],
            payload(0, PIECE + 1),
            payload(0, DEFAULT_SIZE),
        ] {
            std::fs::write(&path, bytes).unwrap();
            assert!(retry().is_err());
        }
    }

    #[tokio::test]
    async fn recovery_cannot_replace_a_missing_or_corrupt_publisher_file() {
        let dir = tempfile::tempdir().unwrap();
        let state = synthetic(&RpcState::new(), dir.path(), 7).await.unwrap();
        let data = payload(0, PIECE * 2);
        let path = dir.path().join(FILES[0]);
        let restore = || register_existing_seed(&state, dir.path(), FILES[0], &data);
        assert!(
            restore().await.is_err(),
            "recreated a missing publisher file"
        );
        assert!(!path.exists());
        let mut corrupt = data.clone();
        corrupt[PIECE] ^= 1;
        std::fs::write(&path, &corrupt).unwrap();
        assert!(restore().await.is_err());
        assert!(std::fs::read(&path).unwrap() == corrupt);
        let mut oversized = data.clone();
        oversized.push(0);
        std::fs::write(&path, &oversized).unwrap();
        assert!(
            restore().await.is_err(),
            "accepted trailing publisher bytes"
        );
        assert!(std::fs::read(&path).unwrap() == oversized);
        assert!(state
            .torrent_sessions
            .read()
            .await
            .list_sessions()
            .is_empty());
        std::fs::write(&path, &data).unwrap();
        let (id, meta, _) = restore().await.unwrap();
        assert!(state
            .torrent_sessions
            .read()
            .await
            .get_session(&id)
            .unwrap()
            .can_seed());
        assert_eq!(meta.total_size, data.len() as u64);
    }

    #[tokio::test]
    async fn agent_listener_failure_returns_an_error_once() {
        let (socket, peer) = std::os::unix::net::UnixStream::pair().unwrap();
        socket.set_nonblocking(true).unwrap();
        drop(peer);
        let fd = std::os::fd::OwnedFd::from(socket);
        let listener = UnixListener::from_std(fd.into()).unwrap();
        let result = timeout(
            Duration::from_secs(2),
            serve_agent(listener, &CancellationToken::new(), |_, _| async {
                panic!("accepted a non-listening socket")
            }),
        )
        .await
        .unwrap();
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn agent_stop_does_not_abort_an_admitted_mutation() {
        use std::os::fd::AsRawFd;
        let dir = tempfile::tempdir().unwrap();
        let parent = std::fs::File::open(dir.path()).unwrap();
        let path = PathBuf::from(format!("/proc/self/fd/{}/agent.sock", parent.as_raw_fd()));
        let listener = bind_multi_agent_socket(&path).unwrap();
        let client = tokio::net::UnixStream::connect(&path).await.unwrap();
        let stop = CancellationToken::new();
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        timeout(
            Duration::from_secs(2),
            serve_agent(listener, &stop, |_, _| {
                let started = stop.clone();
                let tx = tx.clone();
                async move {
                    started.cancel();
                    tokio::task::yield_now().await;
                    tx.send(()).await.unwrap();
                }
            }),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(rx.try_recv(), Ok(()));
        drop(client);
    }

    #[tokio::test]
    async fn agent_cancellation_stops_idle_handlers_and_removes_listener() {
        use std::os::fd::AsRawFd;
        let dir = tempfile::tempdir().unwrap();
        let parent = std::fs::File::open(dir.path()).unwrap();
        let path = PathBuf::from(format!("/proc/self/fd/{}/agent.sock", parent.as_raw_fd()));
        let listener = bind_multi_agent_socket(&path).unwrap();
        let stop = CancellationToken::new();
        let started = stop.clone();
        let _client = tokio::net::UnixStream::connect(&path).await.unwrap();
        let active = Arc::new(());
        let handle = active.clone();
        timeout(
            Duration::from_secs(2),
            serve_agent(listener, &stop, move |stream, token| {
                let started = started.clone();
                let held = handle.clone();
                async move {
                    started.cancel();
                    token.cancelled().await;
                    drop((stream, held));
                }
            }),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(Arc::strong_count(&active), 1);
        assert!(tokio::net::UnixStream::connect(path).await.is_err());
    }

    #[test]
    fn fixture_network_requires_only_loopback_without_default_route() {
        let devices = "Inter-| Receive | Transmit\n face |bytes packets errs drop fifo frame compressed multicast|bytes packets errs drop fifo colls carrier compressed\n    lo: 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0\n";
        let routes = "Iface Destination Gateway Flags RefCnt Use Metric Mask MTU Window IRTT\n";
        assert!(isolated_network(devices, routes));
        assert!(!isolated_network(
            devices,
            "Iface Destination Gateway Flags RefCnt Use Metric Mask MTU Window IRTT\neth0 00000000 0101A8C0 0003 0 0 0 00000000 0 0 0\n"
        ));
        assert!(!isolated_network(
            &format!("{devices}  eth0: 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0\n"),
            routes
        ));
    }

    #[test]
    fn fixture_effective_rates_respect_lower_finite_limits() {
        let state = RpcState::new();
        let settings = Settings {
            share: false,
            help: false,
            find: true,
            kib: 32,
        };
        assert_eq!(effective_rates(&state, &settings), (32768, 32768));
        state.torrent_limits.set_rates(1024, 4096);
        assert_eq!(effective_rates(&state, &settings), (1024, 4096));
    }

    #[test]
    fn fixture_payload_is_deterministic_and_sized() {
        let a = payload(0, PIECE * 2);
        let b = payload(0, PIECE * 2);
        let c = payload(1, PIECE * 2);
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert_eq!(a.len(), PIECE * 2);
    }

    fn private_root() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        dir
    }

    fn write_owner_file(path: &Path, bytes: &[u8], mode: u32) {
        std::fs::write(path, bytes).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    fn multi_json(root: &Path, coordinator: bool) -> serde_json::Value {
        let mut multi = serde_json::json!({
            "agentSocket": root.join("agent.sock"),
            "identityFile": root.join("identity.json"),
            "enrollmentFile": root.join("enrollment.json"),
            "barrierDir": root.join("barrier"),
        });
        if coordinator {
            multi["coordinatorSocket"] = serde_json::json!(root.join("coordinator.sock"));
        }
        serde_json::json!({
            "role": "neighbor",
            "stage": 1,
            "size": DEFAULT_SIZE,
            "slowUploadBps": 0,
            "multi": multi,
            "status": root.join("status.json"),
        })
    }

    fn write_config(root: &Path, value: &serde_json::Value) -> PathBuf {
        let path = root.join("config.json");
        write_owner_file(&path, &serde_json::to_vec(value).unwrap(), 0o600);
        path
    }

    #[test]
    fn multi_config_rejects_coordinator_socket_and_unsafe_enrollment_paths() {
        let root = private_root();
        let barrier = root.path().join("barrier");
        std::fs::create_dir(&barrier).unwrap();
        std::fs::set_permissions(&barrier, std::fs::Permissions::from_mode(0o700)).unwrap();
        let valid = write_config(root.path(), &multi_json(root.path(), false));
        let cfg = load_config_inner(&valid, false).unwrap();
        assert_eq!(cfg.role, Role::Neighbor);
        let multi = cfg.multi.unwrap();
        assert_eq!(multi.identity_file, root.path().join("identity.json"));
        assert_eq!(multi.enrollment_file, root.path().join("enrollment.json"));
        assert_eq!(multi.barrier_dir, Some(barrier.clone()));

        let coordinator = write_config(root.path(), &multi_json(root.path(), true));
        assert!(load_config_inner(&coordinator, false).is_err());

        let outside = serde_json::json!({
            "role": "neighbor",
            "stage": 1,
            "size": DEFAULT_SIZE,
            "multi": {
                "agentSocket": root.path().join("agent.sock"),
                "identityFile": "/tmp/outside-identity.json",
                "enrollmentFile": root.path().join("enrollment.json"),
            },
            "status": root.path().join("status.json"),
        });
        let path = write_config(root.path(), &outside);
        assert!(load_config_inner(&path, false).is_err());

        for (name, target) in [
            ("identity.json", "identity-target"),
            ("enrollment.json", "enrollment-target"),
        ] {
            let target = root.path().join(target);
            write_owner_file(&target, b"{}", 0o600);
            let link = root.path().join(name);
            std::os::unix::fs::symlink(&target, &link).unwrap();
            let path = write_config(root.path(), &multi_json(root.path(), false));
            assert!(
                load_config_inner(&path, false).is_err(),
                "accepted {name} symlink"
            );
            std::fs::remove_file(&link).unwrap();
            std::fs::remove_file(&target).unwrap();
        }

        let status_target = root.path().join("status-target");
        write_owner_file(&status_target, b"{}", 0o600);
        std::os::unix::fs::symlink(&status_target, root.path().join("status.json")).unwrap();
        let path = write_config(root.path(), &multi_json(root.path(), false));
        assert!(load_config_inner(&path, false).is_err());
        std::fs::remove_file(root.path().join("status.json")).unwrap();
        std::fs::remove_file(&status_target).unwrap();

        let barrier_target = root.path().join("barrier-target");
        std::fs::create_dir(&barrier_target).unwrap();
        std::fs::set_permissions(&barrier_target, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::remove_dir(&barrier).unwrap();
        std::os::unix::fs::symlink(&barrier_target, &barrier).unwrap();
        let path = write_config(root.path(), &multi_json(root.path(), false));
        assert!(load_config_inner(&path, false).is_err());
        std::fs::remove_file(&barrier).unwrap();
        std::fs::remove_dir(&barrier_target).unwrap();

        std::fs::create_dir(&barrier).unwrap();
        std::fs::set_permissions(&barrier, std::fs::Permissions::from_mode(0o755)).unwrap();
        let path = write_config(root.path(), &multi_json(root.path(), false));
        assert!(load_config_inner(&path, false).is_err());
        std::fs::set_permissions(&barrier, std::fs::Permissions::from_mode(0o700)).unwrap();
        let path = write_config(root.path(), &multi_json(root.path(), false));
        let enrollment = root.path().join("enrollment.json");
        write_owner_file(&enrollment, b"{}", 0o644);
        assert!(load_config_inner(&path, false).is_err());
    }

    #[test]
    fn multi_agent_only_exposes_setup_and_observation() {
        for op in [
            "enroll",
            "connect",
            "link",
            "observed",
            "sendFrame",
            "receiveFrame",
            "publisherRecords",
            "publisherConsentsActive",
            "publisherConsentFor",
            "insertVerified",
            "receiverCheck",
            "eligibility",
            "introduce",
        ] {
            assert!(
                serde_json::from_value::<agent::Request>(serde_json::json!({"op": op})).is_err(),
                "accepted removed op {op}"
            );
        }
        for request in [
            serde_json::json!({"op":"snapshot","fileName":null}),
            serde_json::json!({"op":"canonicalHas","key":{"block":"00".repeat(32),"tx":"00".repeat(32),"hash":"00".repeat(20),"size":1}}),
            serde_json::json!({"op":"expireCache"}),
            serde_json::json!({"op":"retrySettlement","session":"s"}),
        ] {
            serde_json::from_value::<agent::Request>(request).unwrap();
        }
    }

    #[test]
    fn peer_status_sequence_changes_only_when_content_changes() {
        let mut writer = StatusWriter::default();
        let first = serde_json::json!({"role":"neighbor","settings":{"find":false}});
        let bytes = writer.prepare(&first).unwrap().unwrap();
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        let initial = value["sequence"].as_u64().unwrap();
        assert!(initial > 0);
        assert!(writer.prepare(&first).unwrap().is_none());
        assert_eq!(writer.sequence, initial);
        let changed = serde_json::json!({"role":"neighbor","settings":{"find":true}});
        let bytes = writer.prepare(&changed).unwrap().unwrap();
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert!(value["sequence"].as_u64().unwrap() > initial);
        let dir = private_root();
        let path = dir.path().join("status.json");
        write_status_bytes(&path, &bytes).unwrap();
        let terminal = std::fs::read(&path).unwrap();
        assert!(writer.prepare(&changed).unwrap().is_none());
        write_status_bytes(&path, &terminal).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), terminal);
    }

    #[test]
    fn terminal_peer_status_rejects_later_teardown_changes() {
        let mut writer = StatusWriter::default();
        let live = serde_json::json!({"role":"publisher","links":["neighbor"]});
        let terminal = serde_json::json!({"role":"publisher","links":["neighbor"],"terminal":true});
        let closing = serde_json::json!({"role":"publisher","links":[]});
        assert!(writer.prepare(&live).unwrap().is_some());
        assert!(writer.prepare(&terminal).unwrap().is_some());
        let sequence = writer.sequence;
        assert!(writer.prepare(&closing).unwrap().is_none());
        assert_eq!(writer.sequence, sequence);
    }

    #[test]
    fn peer_status_sequence_survives_wallet_lock_and_runtime_restart() {
        let snapshot = serde_json::json!({"role":"receiver","pid":std::process::id()});
        let publish = || {
            let mut writer = StatusWriter::default();
            let bytes = writer.prepare(&snapshot).unwrap().unwrap();
            let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            value["sequence"].as_u64().unwrap()
        };
        let before_lock = publish();
        assert!(publish() > before_lock);
    }

    #[tokio::test]
    async fn runtime_attach_close_detaches_and_stops_overlay_and_agent() {
        let dir = private_root();
        let state = Arc::new(RpcState::new());
        let mut node = FixtureNode::new(FixtureNodeConfig {
            testnet: true,
            isolated: true,
            bootstrap_enabled: false,
            use_dht: false,
            ..Default::default()
        })
        .unwrap();
        let (inbox, status) = node.enable_discovery();
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        node.start_discovery_loopback_for_test(socket, dir.path().join("node.key"))
            .await
            .unwrap();
        let transport = status.borrow().clone().unwrap();
        let enrollment = serde_json::json!({
            "peers": [],
            "topology": {
                "initialLinks": [],
                "metadataTarget": null,
                "metadataSource": null,
                "forwardFrom": null,
                "forwardTo": null,
                "introduceVia": null,
                "introduceFrom": null,
                "introduceTo": null,
            }
        });
        let enrollment_path = dir.path().join("enrollment.json");
        write_owner_file(
            &enrollment_path,
            &serde_json::to_vec(&enrollment).unwrap(),
            0o600,
        );
        let bootstrap = PeerBootstrap {
            identity_file: dir.path().join("identity.json"),
            enrollment_file: enrollment_path,
            barrier_dir: None,
        };
        let attachment = PeerRuntime::start(
            state.clone(),
            transport,
            inbox,
            bootstrap,
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert!(state.discovery.peer_metrics().is_some());
        assert!(state.discovery.peer_metrics().is_some());
        attachment.close().await;
        assert!(state.discovery.peer_metrics().is_none());
        assert!(state.discovery.peer_metrics().is_none());
        node.stop_discovery_fixture().await;
    }
}
