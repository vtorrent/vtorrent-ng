//! Installed-desktop acceptance fixture. Only compiled with `e2e-discovery-fixture`
//! on Linux and only active when a private fixture file and namespace are present.

use crate::state::AppState as DesktopState;
use axum::{extract::RawQuery, http::StatusCode, routing::get, Router};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    net::Ipv4Addr,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU16, AtomicU64, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio::{
    net::TcpListener,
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
};
use vtorrent_rpc::{
    discovery::{execute, Action, Fixture, Listing, Settings},
    handlers::{
        torrent::run_torrent_queue_supervisor,
        torrent_catalog::{announce_catalog_with_wif, index_catalog_block, CatalogSelection},
    },
    state::AppState as RpcState,
};
use vtorrent_store::BlockStore;
use vtorrent_torrent::{
    engine_disk::adopt_existing_torrent,
    metainfo::Metainfo,
    seed::SeederRegistry,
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
    status: PathBuf,
    #[serde(skip)]
    root: PathBuf,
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
    let path = PathBuf::from(path);
    let meta =
        std::fs::symlink_metadata(&path).map_err(|_| "fixture file is unavailable".to_string())?;
    if !meta.is_file() || meta.len() > 8192 {
        return Err("fixture config must be a small regular file".into());
    }
    validate_owner_only(&path)?;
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
        serde_json::from_slice(&std::fs::read(&path).map_err(|_| "cannot read fixture config")?)
            .map_err(|_| "invalid fixture config JSON".to_string())?;
    if !config.status.is_absolute()
        || config.status.parent() != Some(parent)
        || config.status.file_name().is_none()
    {
        return Err("fixture status path must stay in the private fixture directory".into());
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
    validate_namespace()?;
    config.root = parent.to_path_buf();
    Ok(Some(config))
}

pub(crate) fn adjust_node_config(config: &mut vtorrent_node::node::NodeConfig, fixture: bool) {
    if fixture {
        config.isolated = true;
        config.bootstrap_enabled = false;
        config.use_dht = false;
        config.extra_seeds.clear();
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

fn write_status(path: &Path, status: &RunStatus) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(status).map_err(|e| e.to_string())?;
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
        let selected = chain
            .select_block_transactions(&coinbase, mempool.get_transactions(), height, timestamp)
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
    let (meta, raw) =
        Metainfo::fixture_single_file(name, data, PIECE as u64).map_err(|e| e.to_string())?;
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
    match cfg.role {
        Role::Receiver => run_receiver(cfg, live, store, data_dir, stop, &mut status).await,
        Role::Publisher => run_publisher(cfg, live, store, data_dir, stop, &mut status).await,
    }
}

async fn run_receiver(
    cfg: &Config,
    live: Arc<RpcState>,
    store: Arc<BlockStore>,
    _data_dir: &Path,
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
    let expected_charge = vtorrent_torrent::incentive::calculate_owed_for_bytes(cfg.size as u64);
    status.expected_charge = expected_charge;
    status.restored_chain_height = live.chain.lock().await.best_height() as u64;
    status.chain_height = status.restored_chain_height;
    status.restored_file_bytes = std::fs::metadata(live_download.join(FILES[0]))
        .map(|meta| meta.len())
        .unwrap_or(0);
    status.download_file_bytes = status.restored_file_bytes;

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
        let needs_settlement = scenario == Scenario::Default && cfg.stage == 2;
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
        let expected_download = live_download.join(FILES[0]);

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
                    .map(|s| (s.id.clone(), s.state, s.bytes_downloaded, s.error.clone()))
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
                            if account.total_paid_satoshis != expected_charge
                                || account.unpaid_satoshis != 0
                                || account.pending_payment.is_some()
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
                            status.ledger_emitted_total =
                                vtorrent_rpc::incentive::ledger::IncentiveLedger::load(
                                    &_data_dir.join("incentive-ledger.json"),
                                )
                                .map(|ledger| ledger.emitted_total)
                                .unwrap_or(0);
                        }
                    }
                }
            }
            if needs_settlement && status.settlement_confirmed {
                status.ledger_emitted_total =
                    vtorrent_rpc::incentive::ledger::IncentiveLedger::load(
                        &_data_dir.join("incentive-ledger.json"),
                    )
                    .map(|ledger| ledger.emitted_total)
                    .unwrap_or(status.ledger_emitted_total);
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

#[cfg(test)]
mod tests {
    use super::*;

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
}
