use super::agent::{self, Request as AgentRequest, Response as AgentResponse};
use super::batches::wire::{frames, Receiver, Record};
use super::fixture;
use super::protocol::Link as ProtocolLink;
use super::*;
use crate::handlers::torrent_catalog::index_catalog_block;
use crate::state::AppState;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    net::{Ipv4Addr, SocketAddr},
    os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    process,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    io::BufReader,
    net::{UdpSocket, UnixListener, UnixStream},
    sync::Mutex as AsyncMutex,
    time::{sleep, timeout, Instant},
};
use tokio_util::sync::CancellationToken;
use vtorrent_node::{
    block::{Block, Transaction},
    chain::BlockAcceptance,
    consensus::COIN,
    node::{
        discovery::{Inbox, Link as Route, Transport},
        Node, NodeConfig,
    },
};

const IP: Ipv4Addr = Ipv4Addr::new(9, 9, 9, 9);
const WINDOW: Duration = Duration::from_secs(5);
const PIECE: usize = 16_384;
const DEFAULT_SIZE: usize = 512 * 1024;
const FUNDED: u64 = 150 * COIN;
const RECEIVER_FUNDING: u64 = 100 * COIN;
const FILE_NAME: &str = "desktop-discovery-one.bin";
const FAILED: &str = "Discovery exchange failed";
const OFF: &str = "Discovery unavailable";
const STALE: &str = "Discovery authorization expired";
const MIDDLE_SETTINGS: Settings = Settings {
    find: false,
    help: true,
    share: false,
    kib: 8,
};

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Scenario {
    #[default]
    Default,
    Withdraw,
    Consent,
    Interrupt(Fault),
    Recover(Listing),
}

impl Scenario {
    fn name(&self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Withdraw => "withdraw",
            Self::Consent => "consent",
            Self::Interrupt(_) => "interrupt",
            Self::Recover(_) => "recover",
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Fault {
    Publisher,
    Receiver,
    Lock,
    Coordinator,
}

fn default_size() -> usize {
    DEFAULT_SIZE
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CoordinatorConfig {
    publisher_socket: PathBuf,
    receiver_socket: PathBuf,
    coordinator_socket: PathBuf,
    status: PathBuf,
    #[serde(default = "default_size")]
    size: usize,
    #[serde(default)]
    scenario: Scenario,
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

fn current_uid() -> Result<u32, String> {
    std::fs::metadata("/proc/self/status")
        .map(|meta| meta.uid())
        .map_err(|_| "could not determine fixture owner".to_string())
}

fn validate_private_dir(path: &Path) -> Result<(), String> {
    let meta = std::fs::symlink_metadata(path).map_err(|_| "fixture directory is unavailable")?;
    if meta.file_type().is_symlink()
        || !meta.is_dir()
        || meta.uid() != current_uid()?
        || meta.mode() & 0o077 != 0
    {
        return Err("fixture directory must be owner-only".into());
    }
    Ok(())
}

fn validate_fixture_path(path: &Path) -> Result<(), String> {
    if !path.is_absolute() || path.file_name().is_none() {
        return Err("fixture path must be absolute".into());
    }
    let parent = path
        .parent()
        .ok_or_else(|| "fixture path has no directory".to_string())?;
    validate_private_dir(parent)
}

fn validate_config_path(path: &Path) -> Result<(), String> {
    let meta = std::fs::symlink_metadata(path).map_err(|_| "fixture file is unavailable")?;
    if meta.file_type().is_symlink() || !meta.is_file() || meta.len() > 8192 {
        return Err("fixture config must be a small regular file".into());
    }
    if meta.uid() != current_uid()? || meta.mode() & 0o077 != 0 {
        return Err("fixture requires an owner-only private file".into());
    }
    let parent = path
        .parent()
        .ok_or_else(|| "fixture config has no directory".to_string())?;
    validate_private_dir(parent)?;
    Ok(())
}

fn validate_config_paths(config: &CoordinatorConfig) -> Result<(), String> {
    if config.publisher_socket == config.receiver_socket
        || config.coordinator_socket == config.publisher_socket
        || config.coordinator_socket == config.receiver_socket
        || config.status == config.coordinator_socket
        || config.status == config.publisher_socket
        || config.status == config.receiver_socket
    {
        return Err("fixture paths must be distinct".into());
    }
    Ok(())
}

fn load_config(path: &Path) -> Result<(CoordinatorConfig, PathBuf), String> {
    validate_config_path(path)?;
    let config: CoordinatorConfig =
        serde_json::from_slice(&std::fs::read(path).map_err(|_| "cannot read fixture config")?)
            .map_err(|_| "invalid fixture config JSON".to_string())?;
    for socket in [
        &config.publisher_socket,
        &config.receiver_socket,
        &config.coordinator_socket,
    ] {
        validate_fixture_path(socket)?;
    }
    validate_fixture_path(&config.status)?;
    validate_config_paths(&config)?;
    if config.size < PIECE || config.size > 4 * 1024 * 1024 || !config.size.is_multiple_of(PIECE) {
        return Err("fixture size must be a bounded multiple of the fixture piece length".into());
    }
    validate_namespace()?;
    let root = path
        .parent()
        .ok_or_else(|| "fixture config has no directory".to_string())?
        .to_path_buf();
    Ok((config, root))
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn parse_identity(value: &str) -> Result<[u8; 32], String> {
    agent::parse_identity(value)
}

fn parse_hash(value: &str) -> Result<[u8; 20], String> {
    let mut hash = [0u8; 20];
    hex::decode_to_slice(value, &mut hash).map_err(|_| "invalid fixture info hash".to_string())?;
    Ok(hash)
}

fn write_json_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let tmp = path.with_extension(format!("tmp-{}", process::id()));
    std::fs::write(&tmp, bytes).map_err(|error| error.to_string())?;
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))
        .map_err(|error| error.to_string())?;
    std::fs::rename(&tmp, path).map_err(|error| error.to_string())
}

fn remove_stale_socket(path: &Path) -> Result<(), String> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_socket() => std::fs::remove_file(path)
            .map_err(|error| format!("could not remove stale fixture socket: {error}")),
        Ok(_) => Err("fixture socket path is occupied".into()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("could not inspect fixture socket: {error}")),
    }
}

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct ListingSummary {
    name: String,
    info_hash: String,
    txid: String,
    block_hash: String,
    block_height: u64,
    size: u64,
    expected_sha256: String,
    session_id: String,
}

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct SessionSummary {
    id: String,
    info_hash: String,
    state: String,
    bytes: u64,
}

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct MultiStatus {
    sequence: u64,
    phase: String,
    error: Option<String>,
    scenario: String,
    interrupted: Option<Fault>,
    listings: Vec<ListingSummary>,
    app_download_dir: String,
    publisher_download_dir: String,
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
    publisher_inbound_seeding: bool,
    round_done: bool,
    round_cancelled: bool,
    verified_txids: Vec<String>,
    shared_seeds: usize,
    settlement_txid: Option<String>,
    settlement_confirmed: bool,
    settlement_confirmations: u32,
    payment_count: usize,
    best_hash: String,
    replayed_blocks: u32,
    ledger_emitted_total: u64,
    expected_charge: u64,
    chain_height: u64,
    receiver_chain_height: u64,
    publisher_chain_height: u64,
    download_file_bytes: u64,
    restored_file_bytes: u64,
    sessions: Vec<SessionSummary>,
    settings_kib: u8,
    publisher_settings_kib: u8,
    receiver_settings_kib: u8,
    publisher_settings_share: bool,
    receiver_settings_find: bool,
    effective_download_rate: u64,
    effective_upload_rate: u64,
    sent: u64,
    received: u64,
    publisher_sent: u64,
    publisher_received: u64,
    middle_sent: u64,
    middle_received: u64,
    middle_drops: u64,
    withdrawal_verified: bool,
    publisher_pid: u32,
    receiver_pid: u32,
    coordinator_pid: u32,
    publisher_node_id: String,
    receiver_node_id: String,
    coordinator_node_id: String,
    publisher_udp_addr: Option<String>,
    receiver_udp_addr: Option<String>,
    coordinator_udp_addr: Option<String>,
    publisher_tcp_addr: Option<String>,
    metadata_round_completed: bool,
    metadata_hops: u8,
    introduction_confirmed: bool,
    introduction_attempts: u64,
    introductions: u64,
    dial_checks: u64,
    consent_denials: u64,
    direct_link_observed: bool,
    seed_uploaded_bytes: u64,
    receiver_wallet_address: Option<String>,
    publisher_wallet_address: Option<String>,
    last_failure: Option<String>,
}

#[derive(Clone)]
struct AgentClient {
    socket: PathBuf,
}

impl AgentClient {
    async fn raw_call(&self, request: AgentRequest) -> Result<AgentResponse, String> {
        let wait = match &request {
            AgentRequest::ReceiveFrame { timeout_ms, .. } => {
                Duration::from_millis(*timeout_ms) + Duration::from_secs(2)
            }
            _ => Duration::from_secs(8),
        };
        timeout(wait, async {
            let stream = UnixStream::connect(&self.socket)
                .await
                .map_err(|_| OFF.to_string())?;
            let (read, mut write) = stream.into_split();
            let mut reader = BufReader::new(read);
            agent::write_json_line(&mut write, &request).await?;
            let reply: AgentResponse = agent::read_json_line(&mut reader).await?;
            match reply {
                AgentResponse::Error { error } => Err(error),
                other => Ok(other),
            }
        })
        .await
        .map_err(|_| FAILED.to_string())?
    }
    async fn call(&self, request: AgentRequest) -> Result<AgentResponse, String> {
        self.raw_call(request).await
    }
    async fn snapshot(&self, file_name: Option<String>) -> Result<agent::Snapshot, String> {
        match self.call(AgentRequest::Snapshot { file_name }).await? {
            AgentResponse::Snapshot { snapshot } => Ok(*snapshot),
            _ => Err(FAILED.into()),
        }
    }
    async fn enroll(&self, peer_id: &[u8; 32], addr: SocketAddr) -> Result<(), String> {
        match self
            .call(AgentRequest::Enroll {
                peer_id: hex::encode(peer_id),
                addr: addr.to_string(),
            })
            .await?
        {
            AgentResponse::Ok => Ok(()),
            _ => Err(FAILED.into()),
        }
    }
    async fn connect(&self, peer_id: &[u8; 32], addr: SocketAddr) -> Result<Route, String> {
        match self
            .call(AgentRequest::Connect {
                peer_id: hex::encode(peer_id),
                addr: addr.to_string(),
            })
            .await?
        {
            AgentResponse::Link { link: Some(link) } => link.to_link(),
            _ => Err(FAILED.into()),
        }
    }
    async fn link(&self, peer_id: &[u8; 32]) -> Result<Option<agent::LinkDto>, String> {
        match self
            .call(AgentRequest::Link {
                peer_id: hex::encode(peer_id),
            })
            .await?
        {
            AgentResponse::Link { link } => Ok(link),
            _ => Err(FAILED.into()),
        }
    }
    async fn observed(&self, link: &Route) -> Result<Option<SocketAddr>, String> {
        match self
            .call(AgentRequest::Observed {
                link: agent::LinkDto::from_link(*link),
            })
            .await?
        {
            AgentResponse::Addr { addr } => addr.map(|value| agent::parse_addr(&value)).transpose(),
            _ => Err(FAILED.into()),
        }
    }
    async fn send_frame(
        &self,
        link: &Route,
        bytes: &[u8],
        consents: &[agent::ConsentDto],
    ) -> Result<(), String> {
        match self
            .call(AgentRequest::SendFrame {
                link: agent::LinkDto::from_link(*link),
                bytes: hex::encode(bytes),
                consents: consents.to_vec(),
            })
            .await?
        {
            AgentResponse::Ok => Ok(()),
            _ => Err(FAILED.into()),
        }
    }
    async fn receive_frame(
        &self,
        link: &Route,
        bytes: &[u8],
        batch: bool,
        until: Instant,
    ) -> Result<Vec<u8>, String> {
        let remaining = until.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(FAILED.into());
        }
        match self
            .call(AgentRequest::ReceiveFrame {
                link: agent::LinkDto::from_link(*link),
                expected: hex::encode(bytes),
                batch,
                timeout_ms: remaining.as_millis().max(1) as u64,
            })
            .await?
        {
            AgentResponse::Ok => Ok(bytes.to_vec()),
            _ => Err(FAILED.into()),
        }
    }
    async fn mine(
        &self,
        reward_address: &str,
        amount: u64,
        include_mempool: bool,
    ) -> Result<String, String> {
        match self
            .call(AgentRequest::Mine {
                reward_address: reward_address.to_owned(),
                amount,
                include_mempool,
            })
            .await?
        {
            AgentResponse::Block { block, .. } => Ok(block),
            _ => Err(FAILED.into()),
        }
    }
    async fn accept_block(&self, block: &str) -> Result<(), String> {
        match self
            .call(AgentRequest::AcceptBlock {
                block: block.to_owned(),
            })
            .await?
        {
            AgentResponse::Ok => Ok(()),
            _ => Err(FAILED.into()),
        }
    }
    async fn replay_block(&self, height: u32) -> Result<Block, String> {
        let request = AgentRequest::ReplayBlock {
            height: height.try_into()?,
        };
        let AgentResponse::Block {
            block,
            height: returned,
            hash,
        } = self.call(request).await?
        else {
            return Err(FAILED.into());
        };
        let block = agent::decode_block(&block)?;
        if returned != height || hex::encode(block.hash()) != hash {
            return Err("invalid replayed fixture block".into());
        }
        Ok(block)
    }
    async fn prepare_listing(
        &self,
        name: &str,
        size: usize,
    ) -> Result<agent::PublisherListingDto, String> {
        match self
            .call(AgentRequest::PreparePublisherTorrent {
                name: name.to_owned(),
                size,
            })
            .await?
        {
            AgentResponse::Listing { listing } => Ok(listing),
            _ => Err(FAILED.into()),
        }
    }
    async fn publisher_records(&self, capacity: usize) -> Result<Vec<agent::RecordEntry>, String> {
        match self
            .call(AgentRequest::PublisherRecords {
                capacity,
                now: now_secs(),
            })
            .await?
        {
            AgentResponse::Records { records } => Ok(records),
            _ => Err(FAILED.into()),
        }
    }
    async fn publisher_consents_active(
        &self,
        consents: &[agent::ConsentDto],
    ) -> Result<bool, String> {
        match self
            .call(AgentRequest::PublisherConsentsActive {
                consents: consents.to_vec(),
            })
            .await?
        {
            AgentResponse::Bool { value } => Ok(value),
            _ => Err(FAILED.into()),
        }
    }
    async fn publisher_consent_for(
        &self,
        key: &agent::KeyDto,
    ) -> Result<agent::ConsentDto, String> {
        match self
            .call(AgentRequest::PublisherConsentFor { key: key.clone() })
            .await?
        {
            AgentResponse::Consent { consent } if consent.key == *key => Ok(consent),
            _ => Err(STALE.into()),
        }
    }
    async fn check_consent(&self, expected: &agent::ConsentDto) -> Result<(), String> {
        if self.publisher_consent_for(&expected.key).await? != *expected {
            return Err(STALE.into());
        }
        Ok(())
    }
    async fn insert_verified(
        &self,
        records: &[agent::RecordDto],
        expected_generation: u64,
    ) -> Result<usize, String> {
        match self
            .call(AgentRequest::InsertVerified {
                records: records.to_vec(),
                now: now_secs(),
                expected_generation,
            })
            .await?
        {
            AgentResponse::Count { value } => Ok(value),
            _ => Err(FAILED.into()),
        }
    }
    async fn receiver_check(
        &self,
        grant: Grant,
        expected_generation: u64,
        session: &str,
    ) -> Result<(), String> {
        match self
            .call(AgentRequest::ReceiverCheck {
                grant: agent::GrantDto::from_grant(grant),
                expected_generation,
                session: session.to_owned(),
                now: now_secs(),
            })
            .await?
        {
            AgentResponse::Ok => Ok(()),
            _ => Err(STALE.into()),
        }
    }
    async fn canonical_has(&self, key: Key) -> Result<bool, String> {
        match self
            .call(AgentRequest::CanonicalHas {
                key: agent::KeyDto::from_key(key),
            })
            .await?
        {
            AgentResponse::Bool { value } => Ok(value),
            _ => Err(FAILED.into()),
        }
    }
    async fn retry_settlement(&self, session: &str) -> Result<(), String> {
        match self
            .call(AgentRequest::RetrySettlement {
                session: session.to_owned(),
            })
            .await?
        {
            AgentResponse::Ok => Ok(()),
            _ => Err(FAILED.into()),
        }
    }
}

struct Middle {
    state: AppState,
    transport: Transport,
    inbox: AsyncMutex<Inbox>,
    node: AsyncMutex<Node>,
}

struct SetupInfo {
    publisher_id: [u8; 32],
    publisher_udp: SocketAddr,
    receiver_id: [u8; 32],
    receiver_udp: SocketAddr,
    publisher_tcp: SocketAddr,
    publisher_address: String,
    receiver_address: String,
    listing: agent::PublisherListingDto,
    expected_charge: u64,
}

struct IntroRecord {
    checks: u64,
    versions: [u64; 3],
    grant: Grant,
    introduction: [u8; 16],
    consent: agent::ConsentDto,
    seed_id: [u8; 32],
    seed_udp: SocketAddr,
    seed_tcp: SocketAddr,
    receiver_udp: SocketAddr,
}

impl IntroRecord {
    fn matches(&self, grant: Grant, introduction: [u8; 16]) -> bool {
        self.introduction == introduction && self.grant.parts() == grant.parts()
    }
}

#[derive(Default)]
struct Progress {
    introduction_attempts: u64,
    dial_checks: u64,
    consent_denials: u64,
    announced: bool,
    round_attempted: bool,
    round_done: bool,
    round_cancelled: bool,
    metadata_hops: u8,
    settlement_requested: bool,
    settlement_txid: Option<[u8; 32]>,
    settlement_blocks: u32,
    settlement_pending_since: Option<Instant>,
    settlement_confirmed: bool,
}

impl Progress {
    fn consent_result<T>(&mut self, result: Result<T, String>) -> Result<T, String> {
        if matches!(&result, Err(error) if error == STALE) {
            self.consent_denials += 1;
        }
        result
    }
}

struct Inner {
    budgets: [Budget; 3],
    intros: HashMap<String, IntroRecord>,
    target_key: Option<Key>,
    progress: Progress,
    round: u64,
    last_round_minute: Option<u64>,
    intros_completed: u64,
    direct_link_observed: bool,
    start: Instant,
}

struct Coordinator {
    cfg: CoordinatorConfig,
    publisher: AgentClient,
    receiver: AgentClient,
    middle: Middle,
    middle_id: [u8; 32],
    middle_udp: SocketAddr,
    setup: std::sync::Mutex<Option<Arc<SetupInfo>>>,
    inner: AsyncMutex<Inner>,
    stop: CancellationToken,
}

impl Middle {
    fn generation(&self) -> u64 {
        0
    }
    fn enabled(&self, expected: u64) -> bool {
        self.state.discovery.local().settings.help && self.generation() == expected
    }
}

impl Coordinator {
    fn setup(&self) -> Option<Arc<SetupInfo>> {
        self.setup.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
    fn middle_rate(&self) -> u64 {
        u64::from(MIDDLE_SETTINGS.kib) * 1024
    }
    async fn snapshot_pair(
        &self,
        file_name: Option<String>,
    ) -> Result<(agent::Snapshot, agent::Snapshot), String> {
        let publisher = self.publisher.snapshot(file_name.clone()).await?;
        let receiver = self.receiver.snapshot(file_name).await?;
        Ok((publisher, receiver))
    }
    async fn enabled(
        &self,
        publisher: &agent::Snapshot,
        receiver: &agent::Snapshot,
        versions: [u64; 3],
    ) -> bool {
        !self.stop.is_cancelled()
            && self.middle.enabled(versions[1])
            && publisher.role == agent::Role::Publisher
            && receiver.role == agent::Role::Receiver
            && publisher.wallet_unlocked
            && receiver.wallet_unlocked
            && publisher.generation == versions[0]
            && publisher.settings.share
            && !publisher.suspended
            && receiver.generation == versions[2]
            && receiver.settings.find
            && !receiver.suspended
    }
    async fn apply_middle_block_async(&self, block: &Block) -> Result<u32, String> {
        let hash = block.hash();
        let height = {
            let mut chain = self.middle.state.chain.lock().await;
            let Some(prev) = chain.best_hash() else {
                return Err("fixture chain has no tip".into());
            };
            if prev != block.header.prev_block_hash {
                return Err("unexpected fixture block parent".into());
            }
            match chain
                .add_block(block.clone())
                .map_err(|error| error.to_string())?
            {
                BlockAcceptance::MainChain { height, .. } => height,
                _ => return Err("fixture block did not extend the main chain".into()),
            }
        };
        index_catalog_block(
            &self.middle.state,
            height,
            &hash,
            block.header.timestamp,
            &block.transactions,
        )
        .await;
        Ok(height)
    }
    async fn mine_on(
        &self,
        role: agent::Role,
        reward_address: &str,
        amount: u64,
        include_mempool: bool,
    ) -> Result<(), String> {
        let client = match role {
            agent::Role::Publisher => &self.publisher,
            agent::Role::Receiver => &self.receiver,
        };
        let block_hex = client.mine(reward_address, amount, include_mempool).await?;
        let other = match role {
            agent::Role::Publisher => &self.receiver,
            agent::Role::Receiver => &self.publisher,
        };
        other.accept_block(&block_hex).await?;
        let block = agent::decode_block(&block_hex)?;
        self.apply_middle_block_async(&block).await?;
        Ok(())
    }
    async fn middle_link(&self, peer: &[u8; 32]) -> Option<Route> {
        self.middle.transport.link(*peer)
    }
    async fn wait_middle_link(&self, peer: &[u8; 32], deadline: Instant) -> Result<Route, String> {
        loop {
            if let Some(link) = self.middle_link(peer).await {
                return Ok(link);
            }
            if Instant::now() >= deadline {
                return Err(FAILED.into());
            }
            sleep(Duration::from_millis(20)).await;
        }
    }
    async fn wait_agent_link(
        &self,
        client: &AgentClient,
        peer: &[u8; 32],
        expected: SocketAddr,
        deadline: Instant,
    ) -> Result<Route, String> {
        loop {
            if let Some(link) = client.link(peer).await? {
                let route = link.to_link()?;
                if client.observed(&route).await? == Some(expected) {
                    return Ok(route);
                }
            }
            if Instant::now() >= deadline {
                return Err(FAILED.into());
            }
            sleep(Duration::from_millis(20)).await;
        }
    }
    async fn packet_pub_middle(
        &self,
        bytes: &[u8],
        consents: &[agent::ConsentDto],
    ) -> Result<(Route, Vec<u8>), String> {
        let setup = self.setup().ok_or(FAILED)?;
        let outbound = self
            .publisher
            .link(&self.middle_id)
            .await?
            .ok_or(FAILED)?
            .to_link()?;
        let inbound = self
            .middle
            .transport
            .link(setup.publisher_id)
            .ok_or(FAILED)?;
        self.publisher
            .send_frame(&outbound, bytes, consents)
            .await?;
        let mut inbox = self.middle.inbox.lock().await;
        let data = fixture::receive(&self.middle.state, &mut inbox, inbound, bytes).await?;
        if self.middle.transport.observed(inbound).is_none() {
            return Err(FAILED.into());
        }
        Ok((inbound, data))
    }
    async fn packet_middle_pub(
        &self,
        bytes: &[u8],
        until: Instant,
    ) -> Result<(Route, Vec<u8>), String> {
        let setup = self.setup().ok_or(FAILED)?;
        let outbound = self
            .middle
            .transport
            .link(setup.publisher_id)
            .ok_or(FAILED)?;
        fixture::charge(&self.middle.state, false, false, bytes.len())?;
        self.middle
            .transport
            .send(outbound, bytes)
            .await
            .map_err(|_| FAILED.to_string())?;
        let inbound = self
            .publisher
            .link(&self.middle_id)
            .await?
            .ok_or(FAILED)?
            .to_link()?;
        let data = self
            .publisher
            .receive_frame(&inbound, bytes, false, until)
            .await?;
        if self.publisher.observed(&inbound).await?.is_none() {
            return Err(FAILED.into());
        }
        Ok((inbound, data))
    }
    async fn packet_middle_recv(
        &self,
        bytes: &[u8],
        batch: bool,
        until: Instant,
    ) -> Result<(Route, Vec<u8>), String> {
        let setup = self.setup().ok_or(FAILED)?;
        let outbound = self
            .middle
            .transport
            .link(setup.receiver_id)
            .ok_or(FAILED)?;
        fixture::charge(&self.middle.state, false, batch, bytes.len())?;
        self.middle
            .transport
            .send(outbound, bytes)
            .await
            .map_err(|_| FAILED.to_string())?;
        let inbound = self
            .receiver
            .link(&self.middle_id)
            .await?
            .ok_or(FAILED)?
            .to_link()?;
        let data = self
            .receiver
            .receive_frame(&inbound, bytes, batch, until)
            .await?;
        if self.receiver.observed(&inbound).await?.is_none() {
            return Err(FAILED.into());
        }
        Ok((inbound, data))
    }
    async fn packet_recv_middle(&self, bytes: &[u8]) -> Result<(Route, Vec<u8>), String> {
        let setup = self.setup().ok_or(FAILED)?;
        let outbound = self
            .receiver
            .link(&self.middle_id)
            .await?
            .ok_or(FAILED)?
            .to_link()?;
        let inbound = self
            .middle
            .transport
            .link(setup.receiver_id)
            .ok_or(FAILED)?;
        self.receiver.send_frame(&outbound, bytes, &[]).await?;
        let mut inbox = self.middle.inbox.lock().await;
        let data = fixture::receive(&self.middle.state, &mut inbox, inbound, bytes).await?;
        if self.middle.transport.observed(inbound).is_none() {
            return Err(FAILED.into());
        }
        Ok((inbound, data))
    }
    async fn packet_pub_recv(
        &self,
        bytes: &[u8],
        consent: &agent::ConsentDto,
        until: Instant,
    ) -> Result<(Route, Vec<u8>), String> {
        let setup = self.setup().ok_or(FAILED)?;
        let publisher_id = setup.publisher_id;
        let receiver_id = setup.receiver_id;
        let outbound = self
            .publisher
            .link(&receiver_id)
            .await?
            .ok_or(FAILED)?
            .to_link()?;
        let inbound = self
            .receiver
            .link(&publisher_id)
            .await?
            .ok_or(FAILED)?
            .to_link()?;
        self.publisher
            .send_frame(&outbound, bytes, std::slice::from_ref(consent))
            .await?;
        let data = self
            .receiver
            .receive_frame(&inbound, bytes, false, until)
            .await?;
        if self.receiver.observed(&inbound).await?.is_none() {
            return Err(FAILED.into());
        }
        Ok((inbound, data))
    }
    async fn packet_recv_pub(
        &self,
        bytes: &[u8],
        until: Instant,
    ) -> Result<(Route, Vec<u8>), String> {
        let setup = self.setup().ok_or(FAILED)?;
        let publisher_id = setup.publisher_id;
        let receiver_id = setup.receiver_id;
        let outbound = self
            .receiver
            .link(&publisher_id)
            .await?
            .ok_or(FAILED)?
            .to_link()?;
        let inbound = self
            .publisher
            .link(&receiver_id)
            .await?
            .ok_or(FAILED)?
            .to_link()?;
        self.receiver.send_frame(&outbound, bytes, &[]).await?;
        let data = self
            .publisher
            .receive_frame(&inbound, bytes, false, until)
            .await?;
        if self.publisher.observed(&inbound).await?.is_none() {
            return Err(FAILED.into());
        }
        Ok((inbound, data))
    }
}

fn write_status(cfg: &CoordinatorConfig, status: &mut MultiStatus) -> Result<(), String> {
    status.sequence = status.sequence.checked_add(1).ok_or(FAILED)?;
    let bytes = serde_json::to_vec_pretty(status).map_err(|error| error.to_string())?;
    write_json_file(&cfg.status, &bytes)
}

fn write_round_marker(cfg: &CoordinatorConfig) -> Result<(), String> {
    let path = cfg.status.with_extension("round-active");
    std::fs::write(&path, b"ready").map_err(|error| error.to_string())?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
        .map_err(|error| error.to_string())
}

fn metadata_status(progress: &Progress) -> (bool, u8) {
    if progress.round_done && !progress.round_cancelled {
        (progress.metadata_hops == 2, progress.metadata_hops)
    } else {
        (false, 0)
    }
}

fn refresh_status(
    status: &mut MultiStatus,
    coord: &Coordinator,
    inner: &Inner,
    publisher: &agent::Snapshot,
    receiver: &agent::Snapshot,
    setup: &SetupInfo,
) -> Result<(), String> {
    status.publisher_pid = publisher.pid;
    status.receiver_pid = receiver.pid;
    status.coordinator_pid = process::id();
    status.publisher_node_id = publisher.node_id.clone();
    status.receiver_node_id = receiver.node_id.clone();
    status.coordinator_node_id = hex::encode(coord.middle_id);
    status.publisher_udp_addr = Some(publisher.udp_addr.clone());
    status.receiver_udp_addr = Some(receiver.udp_addr.clone());
    status.coordinator_udp_addr = Some(coord.middle_udp.to_string());
    status.publisher_tcp_addr = publisher.tcp_addr.clone();
    status.publisher_wallet_address = publisher.wallet_address.clone();
    status.receiver_wallet_address = receiver.wallet_address.clone();
    status.publisher_settings_kib = publisher.settings.kib;
    status.receiver_settings_kib = receiver.settings.kib;
    status.settings_kib = receiver.settings.kib;
    status.publisher_settings_share = publisher.settings.share;
    status.receiver_settings_find = receiver.settings.find;
    status.effective_download_rate = receiver.effective_download_rate;
    status.effective_upload_rate = receiver.effective_upload_rate;
    status.sent = receiver.sent;
    status.received = receiver.received;
    status.publisher_sent = publisher.sent;
    status.publisher_received = publisher.received;
    {
        let local = coord.middle.state.discovery.local();
        status.middle_sent = local.bytes[0];
        status.middle_received = local.bytes[1];
        status.middle_drops = local.drops;
    }
    status.last_failure = receiver.last_failure.clone();
    status.publisher_chain_height = publisher.chain_height as u64;
    status.receiver_chain_height = receiver.chain_height as u64;
    status.chain_height = receiver.chain_height as u64;
    status.inbound_seeding = receiver.inbound_seeding;
    status.publisher_inbound_seeding = publisher.inbound_seeding;
    status.shared_seeds = publisher
        .seeds
        .iter()
        .filter(|seed| seed.enabled && seed.listing.info_hash == setup.listing.info_hash)
        .count();
    status.verified_txids = receiver
        .verified
        .iter()
        .map(|listing| listing.txid.clone())
        .filter(|txid| !txid.is_empty())
        .collect();
    status.sessions = receiver
        .sessions
        .iter()
        .map(|session| SessionSummary {
            id: session.id.clone(),
            info_hash: session.info_hash.clone(),
            state: session.state.clone(),
            bytes: session.bytes_downloaded,
        })
        .collect();
    status.session_count = status.sessions.len();
    let matching = receiver
        .sessions
        .iter()
        .find(|session| session.info_hash == setup.listing.info_hash);
    if let Some(session) = matching {
        status.receiver_session_id = Some(session.id.clone());
        status.receiver_state = Some(session.state.clone());
        status.receiver_bytes = session.bytes_downloaded;
        status.receiver_seeding = session.seeding;
    } else {
        status.receiver_session_id = None;
        status.receiver_state = None;
        status.receiver_bytes = 0;
        status.receiver_seeding = false;
    }
    if let Some(seed) = publisher
        .seeds
        .iter()
        .find(|seed| seed.listing.info_hash == setup.listing.info_hash)
    {
        if let Some(listing) = status.listings.first_mut() {
            if !seed.listing.txid.is_empty() {
                listing.txid = seed.listing.txid.clone();
                listing.block_hash = seed.listing.block_hash.clone();
            }
        }
    }
    status.app_download_dir = receiver.download_dir.clone();
    status.publisher_download_dir = publisher.download_dir.clone();
    let path = Path::new(&receiver.download_dir).join(&setup.listing.name);
    status.download_file_bytes = std::fs::metadata(&path).map(|meta| meta.len()).unwrap_or(0);
    if !status.receiver_exact && status.download_file_bytes == setup.listing.size {
        if let Ok(bytes) = std::fs::read(&path) {
            status.receiver_exact = bytes.len() as u64 == setup.listing.size
                && sha256_hex(&bytes) == setup.listing.expected_sha256;
        }
    }
    status.ledger_emitted_total = receiver.ledger_emitted_total;
    status.seed_uploaded_bytes = publisher
        .sessions
        .iter()
        .find(|session| session.info_hash == setup.listing.info_hash)
        .map(|session| session.bytes_uploaded)
        .unwrap_or(0);
    status.round_done = inner.progress.round_done;
    status.round_cancelled = inner.progress.round_cancelled;
    (status.metadata_round_completed, status.metadata_hops) = metadata_status(&inner.progress);
    status.introduction_confirmed = inner.intros_completed > 0;
    status.introduction_attempts = inner.progress.introduction_attempts;
    status.introductions = inner.intros_completed;
    status.dial_checks = inner.progress.dial_checks;
    status.consent_denials = inner.progress.consent_denials;
    status.direct_link_observed = inner.direct_link_observed;
    if let Some(txid) = inner.progress.settlement_txid {
        status.settlement_txid = Some(hex::encode(txid));
    }
    status.settlement_confirmed = inner.progress.settlement_confirmed;
    Ok(())
}

fn verify_recovery(
    listing: &Listing,
    publisher: (u32, &str),
    receiver: (u32, &str),
    rows: &[Key],
) -> Result<Key, String> {
    if publisher != receiver || publisher != (agent::LISTING_HEIGHT, listing.block_hash.as_str()) {
        return Err("fixture recovery requires both original three-block tips".into());
    }
    rows.iter()
        .copied()
        .find(|key| key.listing() == *listing)
        .ok_or(STALE.into())
}

async fn wait_for_release(
    dir: &Path,
    name: &str,
    until: Instant,
    stop: &CancellationToken,
) -> Result<(), String> {
    let release = dir.join(format!("{name}.release"));
    if release.try_exists().map_err(|_| FAILED)? || stop.is_cancelled() {
        return Err(FAILED.into());
    }
    std::fs::File::create_new(dir.join(format!("{name}.waiting"))).map_err(|_| FAILED)?;
    while Instant::now() < until && !stop.is_cancelled() {
        if release.is_file() {
            return Ok(());
        }
        tokio::select! {
            _ = stop.cancelled() => break,
            _ = sleep(Duration::from_millis(20)) => {}
        }
    }
    Err("fixture wait timed out or stopped".into())
}

fn verify_payment(
    payments: &[(u32, &Transaction)],
    expected: [u8; 32],
    script: &[u8],
    amount: u64,
) -> Result<(), String> {
    let [(height, tx)] = payments else {
        return Err("expected exactly one post-announcement payment".into());
    };
    let mut outputs = tx.outputs.iter().filter(|out| out.script_pubkey == script);
    if *height != agent::LISTING_HEIGHT + 1
        || tx.txid() != expected
        || outputs.next().map(|out| out.value) != Some(amount)
        || outputs.next().is_some()
    {
        return Err("unexpected payment block, transaction or recipient amount".into());
    }
    Ok(())
}

impl Coordinator {
    async fn recover_middle(
        &self,
        original: &Listing,
        publisher: &agent::Snapshot,
        receiver: &agent::Snapshot,
    ) -> Result<Key, String> {
        if !publisher.mempool.is_empty()
            || !receiver.mempool.is_empty()
            || receiver.ledger_emitted_total != 0
            || !matches!(receiver.sessions.as_slice(), [row] if row.state == "paused" && row.info_hash == original.info_hash)
        {
            return Err("expected a paused, unpaid Discover session".into());
        }
        for height in 1..=agent::LISTING_HEIGHT {
            let block = self.publisher.replay_block(height).await?;
            if self.apply_middle_block_async(&block).await? != height {
                return Err("unexpected fixture replay height".into());
            }
        }
        let key = verify_recovery(
            original,
            (publisher.chain_height, &publisher.best_hash),
            (receiver.chain_height, &receiver.best_hash),
            &canonical(&self.middle.state).await,
        )?;
        if key.size != self.cfg.size as u64
            || !self.publisher.canonical_has(key).await?
            || !self.receiver.canonical_has(key).await?
        {
            return Err(STALE.into());
        }
        Ok(key)
    }

    async fn verify_settlement(
        &self,
        setup: &SetupInfo,
        status: &mut MultiStatus,
        txid: [u8; 32],
        publisher: &agent::Snapshot,
        receiver: &agent::Snapshot,
    ) -> Result<(), String> {
        let script =
            vtorrent_wallet::tx_builder::output_script_for_address(&setup.publisher_address)
                .map_err(|e| e.to_string())?;
        let chain = self.middle.state.chain.lock().await;
        let tip = chain.best_height();
        let hash = hex::encode(chain.best_hash().ok_or(FAILED)?);
        if tip != agent::LISTING_HEIGHT + 6
            || publisher.best_hash != hash
            || receiver.best_hash != hash
            || publisher.chain_height != tip
            || receiver.chain_height != tip
            || !publisher.mempool.is_empty()
            || !receiver.mempool.is_empty()
        {
            return Err("fixture settlement tips or mempools disagree".into());
        }
        let mut payments = Vec::new();
        for height in agent::LISTING_HEIGHT + 1..=tip {
            let block = chain.get_block_at_height(height).ok_or(FAILED)?;
            payments.extend(
                block
                    .transactions
                    .iter()
                    .filter(|tx| !tx.is_coinbase())
                    .map(|tx| (height, tx)),
            );
        }
        verify_payment(&payments, txid, &script, setup.expected_charge)?;
        status.payment_count = payments.len();
        status.settlement_confirmations = tip - payments[0].0 + 1;
        status.best_hash = hash;
        Ok(())
    }
}

async fn setup_and_ready(coord: &Coordinator, status: &mut MultiStatus) -> Result<(), String> {
    status.phase = "starting".into();
    write_status(&coord.cfg, status)?;
    let (publisher, receiver) = loop {
        if coord.stop.is_cancelled() {
            return Err("fixture stopped".into());
        }
        let publisher = coord.publisher.snapshot(None).await;
        let receiver = coord.receiver.snapshot(Some(FILE_NAME.into())).await;
        if let (Ok(publisher), Ok(receiver)) = (publisher, receiver) {
            status.publisher_pid = publisher.pid;
            status.receiver_pid = receiver.pid;
            status.publisher_node_id = publisher.node_id.clone();
            status.receiver_node_id = receiver.node_id.clone();
            status.publisher_udp_addr = Some(publisher.udp_addr.clone());
            status.receiver_udp_addr = Some(receiver.udp_addr.clone());
            status.publisher_tcp_addr = publisher.tcp_addr.clone();
            status.coordinator_node_id = hex::encode(coord.middle_id);
            status.coordinator_udp_addr = Some(coord.middle_udp.to_string());
            write_status(&coord.cfg, status)?;
            if publisher.wallet_unlocked
                && receiver.wallet_unlocked
                && publisher.wallet_address.is_some()
                && receiver.wallet_address.is_some()
            {
                break (publisher, receiver);
            }
        }
        sleep(Duration::from_millis(150)).await;
    };
    let restored = match coord.cfg.scenario {
        Scenario::Recover(_) => PIECE,
        _ => 0,
    };
    if receiver.download_file_bytes != restored as u64 {
        return Err("unexpected initial receiver file length".into());
    }
    status.restored_file_bytes = receiver.download_file_bytes;
    let publisher_id = parse_identity(&publisher.node_id)?;
    let publisher_udp = agent::parse_addr(&publisher.udp_addr)?;
    let receiver_id = parse_identity(&receiver.node_id)?;
    let receiver_udp = agent::parse_addr(&receiver.udp_addr)?;
    let publisher_address = publisher
        .wallet_address
        .clone()
        .ok_or_else(|| "publisher wallet address missing".to_string())?;
    let receiver_address = receiver
        .wallet_address
        .clone()
        .ok_or_else(|| "receiver wallet address missing".to_string())?;
    if publisher.role != agent::Role::Publisher
        || receiver.role != agent::Role::Receiver
        || publisher_id == receiver_id
        || publisher_udp == receiver_udp
        || publisher.pid == receiver.pid
    {
        return Err("publisher and receiver fixture processes are not independent".into());
    }
    coord
        .middle
        .transport
        .enroll_remote(publisher_id, publisher_udp)
        .map_err(|error| error.to_string())?;
    coord
        .middle
        .transport
        .enroll_remote(receiver_id, receiver_udp)
        .map_err(|error| error.to_string())?;
    coord
        .publisher
        .enroll(&coord.middle_id, coord.middle_udp)
        .await?;
    coord.publisher.enroll(&receiver_id, receiver_udp).await?;
    coord
        .receiver
        .enroll(&coord.middle_id, coord.middle_udp)
        .await?;
    coord.receiver.enroll(&publisher_id, publisher_udp).await?;
    coord
        .publisher
        .connect(&coord.middle_id, coord.middle_udp)
        .await?;
    coord
        .receiver
        .connect(&coord.middle_id, coord.middle_udp)
        .await?;
    let deadline = Instant::now() + Duration::from_secs(5);
    coord.wait_middle_link(&publisher_id, deadline).await?;
    coord.wait_middle_link(&receiver_id, deadline).await?;
    if let Scenario::Recover(original) = &coord.cfg.scenario {
        let key = coord
            .recover_middle(original, &publisher, &receiver)
            .await?;
        let mut inner = coord.inner.lock().await;
        inner.target_key = Some(key);
        inner.progress.announced = true;
        status.replayed_blocks = agent::LISTING_HEIGHT;
    } else {
        if publisher.chain_height != 0 || receiver.chain_height != 0 {
            return Err("expected fresh fixture profiles".into());
        }
        coord
            .mine_on(agent::Role::Publisher, &publisher_address, FUNDED, false)
            .await?;
        coord
            .mine_on(
                agent::Role::Publisher,
                &receiver_address,
                RECEIVER_FUNDING,
                false,
            )
            .await?;
    }
    let served = coord.cfg.size - restored;
    let listing = coord
        .publisher
        .prepare_listing(FILE_NAME, coord.cfg.size)
        .await?;
    let publisher_snapshot = coord.publisher.snapshot(Some(FILE_NAME.into())).await?;
    if let Scenario::Recover(original) = &coord.cfg.scenario {
        if listing.info_hash != original.info_hash
            || !publisher_snapshot
                .seeds
                .iter()
                .any(|seed| seed.listing == *original && !seed.enabled)
        {
            return Err("original fixture seed unavailable".into());
        }
    }
    let publisher_tcp = agent::parse_addr(
        publisher_snapshot
            .tcp_addr
            .as_ref()
            .ok_or_else(|| "publisher seeder address unavailable".to_string())?,
    )?;
    if publisher_tcp.ip() != IP || publisher_tcp.port() == 0 {
        return Err("publisher seeder must bind the fixture namespace address".into());
    }
    let expected_charge = vtorrent_torrent::incentive::calculate_owed_for_bytes(served as u64);
    let setup = Arc::new(SetupInfo {
        publisher_id,
        publisher_udp,
        receiver_id,
        receiver_udp,
        publisher_tcp,
        publisher_address,
        receiver_address,
        listing: listing.clone(),
        expected_charge,
    });
    *coord.setup.lock().unwrap_or_else(|e| e.into_inner()) = Some(setup.clone());
    status.phase = "ready".into();
    status.expected_file = Some(listing.name.clone());
    status.expected_sha256 = Some(listing.expected_sha256.clone());
    status.seed_session_id = Some(listing.session_id.clone());
    status.expected_charge = expected_charge;
    status.listings = vec![ListingSummary {
        name: listing.name.clone(),
        info_hash: listing.info_hash.clone(),
        txid: String::new(),
        block_hash: String::new(),
        block_height: publisher_snapshot.chain_height as u64,
        size: listing.size,
        expected_sha256: listing.expected_sha256.clone(),
        session_id: listing.session_id.clone(),
    }];
    status.publisher_chain_height = publisher_snapshot.chain_height as u64;
    status.chain_height = publisher_snapshot.chain_height as u64;
    write_status(&coord.cfg, status)?;
    Ok(())
}

async fn round_enabled(
    coord: &Coordinator,
    versions: [u64; 3],
    consents: &[agent::ConsentDto],
) -> Result<bool, String> {
    let (publisher, receiver) = coord.snapshot_pair(Some(FILE_NAME.to_string())).await?;
    if !coord.enabled(&publisher, &receiver, versions).await {
        return Ok(false);
    }
    coord.publisher.publisher_consents_active(consents).await
}

async fn run_metadata_round(
    coord: &Coordinator,
    inner: &mut Inner,
    setup: &SetupInfo,
    status: &mut MultiStatus,
) -> Result<u8, String> {
    let (publisher, receiver) = coord.snapshot_pair(Some(FILE_NAME.to_string())).await?;
    let versions = [
        publisher.generation,
        coord.middle.generation(),
        receiver.generation,
    ];
    if !coord.enabled(&publisher, &receiver, versions).await {
        return Ok(0);
    }
    let minute = inner.start.elapsed().as_secs() / 60;
    if inner.last_round_minute == Some(minute) {
        return Ok(0);
    }
    inner.last_round_minute = Some(minute);
    inner.round += 1;
    let round = inner.round;
    let publisher_rate = publisher.effective_upload_rate;
    let middle_rate = coord.middle_rate();
    let receiver_rate = receiver.effective_download_rate;
    let mut capacity = usize::MAX;
    capacity = capacity.min((publisher_rate as usize).saturating_mul(3));
    capacity = capacity.min((middle_rate as usize).saturating_mul(3));
    capacity = capacity.min((receiver_rate as usize).saturating_mul(3));
    let entries = coord.publisher.publisher_records(capacity).await?;
    if entries.is_empty() {
        return Err(FAILED.into());
    }
    let mut records: Vec<Record> = entries
        .iter()
        .map(|entry| entry.record.to_record())
        .collect::<Result<_, _>>()?;
    let consents: Vec<_> = entries.into_iter().map(|entry| entry.consent).collect();
    write_round_marker(&coord.cfg)?;
    let mut hops = 0u8;
    for hop in 0..2 {
        if records.is_empty() {
            return Err(FAILED.into());
        }
        let dest_link = if hop == 0 {
            coord
                .middle
                .transport
                .link(setup.publisher_id)
                .ok_or(FAILED)?
        } else {
            coord
                .receiver
                .link(&coord.middle_id)
                .await?
                .ok_or(FAILED)?
                .to_link()?
        };
        let mut receiver_frames = Receiver::new(
            ProtocolLink(dest_link.0, dest_link.1),
            round,
            Instant::now(),
        );
        let packets = frames(round, &records);
        if packets.is_empty() {
            return Err(FAILED.into());
        }
        let until = Instant::now() + WINDOW;
        tokio::time::timeout_at(until, async {
            for packet in packets {
                let (source_rate, dest_rate) = if hop == 0 {
                    (publisher_rate, middle_rate)
                } else {
                    (middle_rate, receiver_rate)
                };
                let rate = source_rate.min(dest_rate).max(1);
                sleep(Duration::from_secs_f64(
                    packet.len() as f64 * 4.0 / (3.0 * rate as f64),
                ))
                .await;
                if !round_enabled(coord, versions, &consents).await? {
                    return Err(STALE.to_string());
                }
                let (link, data) = if hop == 0 {
                    coord.packet_pub_middle(&packet, &consents).await?
                } else {
                    coord.packet_middle_recv(&packet, true, until).await?
                };
                receiver_frames.push(ProtocolLink(link.0, link.1), Instant::now(), &data);
            }
            Ok::<(), String>(())
        })
        .await
        .map_err(|_| FAILED.to_string())??;
        if !receiver_frames.done() {
            return Err(FAILED.into());
        }
        let finished = receiver_frames.finish();
        if hop == 0 {
            let middle_keys = canonical(&coord.middle.state).await;
            records = finished
                .into_iter()
                .filter(|record| middle_keys.iter().any(|key| key.matches(record)))
                .collect();
            if records.is_empty() {
                return Err(FAILED.into());
            }
        } else {
            if !round_enabled(coord, versions, &consents).await? {
                return Err(STALE.into());
            }
            let dto = finished
                .iter()
                .map(agent::RecordDto::from_record)
                .collect::<Vec<_>>();
            if coord.receiver.insert_verified(&dto, versions[2]).await? == 0 {
                return Err(STALE.into());
            }
        }
        hops += 1;
    }
    let _ = status;
    Ok(hops)
}

impl MultiStatus {
    fn snapshot_failed(&self, scenario: &Scenario, error: String) -> Result<(), String> {
        if self.settlement_confirmed
            || (*scenario == Scenario::Withdraw && self.withdrawal_verified)
        {
            return Ok(());
        }
        Err(error)
    }

    async fn confirm_interruption(
        &mut self,
        cfg: &CoordinatorConfig,
        fault: Fault,
        stop: &CancellationToken,
    ) -> Result<(), String> {
        let (kind, pid, socket) = match fault {
            Fault::Publisher => ("publisher", self.publisher_pid, &cfg.publisher_socket),
            Fault::Receiver => ("receiver", self.receiver_pid, &cfg.receiver_socket),
            Fault::Lock => ("lock", self.receiver_pid, &cfg.receiver_socket),
            Fault::Coordinator => return Err(FAILED.into()),
        };
        if pid <= 1
            || self.ledger_emitted_total != 0
            || self.settlement_txid.is_some()
            || self.payment_count != 0
        {
            return Err("unexpected interruption state".into());
        }
        let name = format!("{kind}-{pid}");
        wait_for_release(
            cfg.status.parent().ok_or(FAILED)?,
            &name,
            Instant::now() + Duration::from_secs(20),
            stop,
        )
        .await?;
        let running = Path::new(&format!("/proc/{pid}/exe"))
            .try_exists()
            .map_err(|_| FAILED)?;
        if running != (fault == Fault::Lock) {
            return Err("unexpected process state after interruption".into());
        }
        match timeout(WINDOW, UnixStream::connect(socket)).await {
            Ok(Err(error))
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
                ) => {}
            _ => return Err("expected fixture agent to be offline".into()),
        }
        self.interrupted = Some(fault);
        self.phase = "interrupted".into();
        Ok(())
    }
}

async fn monitor_inner(coord: &Coordinator, status: &mut MultiStatus) -> Result<(), String> {
    match setup_and_ready(coord, status).await {
        Ok(()) => {}
        Err(_) if coord.stop.is_cancelled() => return Ok(()),
        Err(error) => return Err(error),
    }
    let setup = coord.setup().ok_or(OFF)?;
    loop {
        if coord.stop.is_cancelled() {
            return Ok(());
        }
        let mut inner = coord.inner.lock().await;
        let (publisher, receiver) = match coord.snapshot_pair(Some(FILE_NAME.to_string())).await {
            Ok(pair) => pair,
            Err(error) => {
                return status.snapshot_failed(&coord.cfg.scenario, error);
            }
        };
        refresh_status(status, coord, &inner, &publisher, &receiver, &setup)?;
        if !publisher.mempool.is_empty() {
            if inner.progress.announced
                || publisher.chain_height != agent::LISTING_HEIGHT - 1
                || publisher.mempool.len() != 1
            {
                return Err("unexpected publisher transaction".into());
            }
            coord
                .mine_on(agent::Role::Publisher, &setup.publisher_address, COIN, true)
                .await?;
            write_status(&coord.cfg, status)?;
            drop(inner);
            tokio::select! {
                _ = coord.stop.cancelled() => return Ok(()),
                _ = sleep(Duration::from_millis(150)) => {}
            }
            continue;
        }
        if !inner.progress.announced {
            if let Some(seed) = publisher
                .seeds
                .iter()
                .find(|seed| seed.listing.info_hash == setup.listing.info_hash)
            {
                if !seed.listing.txid.is_empty() {
                    let key = Key {
                        block: parse_identity(&seed.listing.block_hash)?,
                        tx: parse_identity(&seed.listing.txid)?,
                        hash: parse_hash(&seed.listing.info_hash)?,
                        size: setup.listing.size,
                    };
                    inner.target_key = Some(key);
                    inner.progress.announced = true;
                    if let Some(listing) = status.listings.first_mut() {
                        listing.txid = seed.listing.txid.clone();
                        listing.block_hash = seed.listing.block_hash.clone();
                        listing.block_height = publisher.chain_height as u64;
                    }
                }
            }
        }
        if inner.progress.announced && !inner.progress.round_attempted {
            let shared = publisher
                .seeds
                .iter()
                .filter(|seed| seed.enabled && seed.listing.info_hash == setup.listing.info_hash)
                .count();
            if publisher.settings.share
                && shared > 0
                && receiver.settings.find
                && receiver.inbound_seeding
            {
                inner.progress.round_attempted = true;
                let result = run_metadata_round(coord, &mut inner, &setup, status).await;
                let _ = std::fs::remove_file(coord.cfg.status.with_extension("round-active"));
                match result {
                    Ok(0) => {
                        inner.progress.round_attempted = false;
                    }
                    Ok(hops) => {
                        inner.progress.round_done = true;
                        inner.progress.metadata_hops = hops;
                        status.round_done = true;
                        status.metadata_round_completed = hops == 2;
                        status.metadata_hops = hops;
                    }
                    Err(error) if error == STALE && coord.cfg.scenario == Scenario::Withdraw => {
                        inner.progress.round_cancelled = true;
                        inner.progress.round_done = true;
                        inner.progress.metadata_hops = 0;
                        status.round_done = true;
                        status.round_cancelled = true;
                        status.metadata_hops = 0;
                    }
                    Err(error) => return Err(error),
                }
            }
        }
        if coord.cfg.scenario == Scenario::Withdraw
            && status.round_cancelled
            && !status.withdrawal_verified
            && status.shared_seeds == 0
        {
            let receiver_has_session = receiver
                .sessions
                .iter()
                .any(|session| session.info_hash == setup.listing.info_hash);
            if !receiver.verified.is_empty() || receiver_has_session {
                return Err("fixture withdrawal left evidence or a session".into());
            }
            status.withdrawal_verified = true;
            status.phase = "withdrawn".into();
        }
        if inner.progress.round_done
            && !inner.progress.round_cancelled
            && !inner.progress.settlement_confirmed
        {
            let matching = receiver
                .sessions
                .iter()
                .find(|session| session.info_hash == setup.listing.info_hash);
            if let Some(session) =
                matching.filter(|session| status.receiver_exact && session.seeding)
            {
                if !inner.progress.settlement_requested {
                    coord.receiver.retry_settlement(&session.id).await?;
                    inner.progress.settlement_requested = true;
                }
                if inner.progress.settlement_txid.is_none() && inner.progress.settlement_blocks == 0
                {
                    let publisher_script = vtorrent_wallet::tx_builder::output_script_for_address(
                        &setup.publisher_address,
                    )
                    .map_err(|error| error.to_string())?;
                    let publisher_script = hex::encode(publisher_script);
                    let mut found = None;
                    for tx in &receiver.mempool {
                        let paid: u64 = tx
                            .outputs
                            .iter()
                            .filter(|output| output.script == publisher_script)
                            .map(|output| output.value)
                            .sum();
                        if paid == setup.expected_charge && paid > 0 {
                            found = Some(tx.txid.clone());
                            break;
                        }
                    }
                    if let Some(txid) = found {
                        let parsed = parse_identity(&txid)?;
                        coord
                            .mine_on(agent::Role::Receiver, &setup.receiver_address, COIN, true)
                            .await?;
                        inner.progress.settlement_txid = Some(parsed);
                        inner.progress.settlement_blocks = 1;
                        status.settlement_txid = Some(txid);
                    }
                } else if inner.progress.settlement_txid.is_some()
                    && inner.progress.settlement_blocks < 5
                {
                    coord
                        .mine_on(agent::Role::Receiver, &setup.receiver_address, COIN, false)
                        .await?;
                    inner.progress.settlement_blocks += 1;
                } else if inner.progress.settlement_blocks == 5
                    && inner.progress.settlement_pending_since.is_none()
                {
                    inner.progress.settlement_pending_since = Some(Instant::now());
                } else if inner.progress.settlement_blocks == 5
                    && inner
                        .progress
                        .settlement_pending_since
                        .is_some_and(|since| since.elapsed() >= Duration::from_secs(6))
                {
                    coord
                        .mine_on(agent::Role::Receiver, &setup.receiver_address, COIN, false)
                        .await?;
                    inner.progress.settlement_blocks += 1;
                }
                if let Some(txid) = inner.progress.settlement_txid {
                    let expected_txid = hex::encode(txid);
                    if let Some(account) = session
                        .incentive_accounts
                        .iter()
                        .find(|account| account.address == setup.publisher_address)
                    {
                        if account.last_confirmed_payment.as_deref() == Some(&expected_txid)
                            && receiver.ledger_emitted_total == setup.expected_charge
                        {
                            if account.total_paid_satoshis != setup.expected_charge
                                || account.unpaid_satoshis != 0
                                || account.pending_payment
                                || account.payment_in_flight
                            {
                                return Err(format!(
                                    "fixture settlement account mismatch: paid={} unpaid={} pending={}",
                                    account.total_paid_satoshis,
                                    account.unpaid_satoshis,
                                    account.pending_payment
                                ));
                            }
                            coord
                                .verify_settlement(&setup, status, txid, &publisher, &receiver)
                                .await?;
                            inner.progress.settlement_confirmed = true;
                            status.settlement_confirmed = true;
                            status.settlement_txid = Some(expected_txid);
                            status.ledger_emitted_total = receiver.ledger_emitted_total;
                        }
                    }
                }
            }
        }
        if inner.progress.settlement_confirmed {
            status.phase = "complete".into();
        } else if coord.cfg.scenario == Scenario::Withdraw && status.withdrawal_verified {
            status.phase = "withdrawn".into();
        } else if status.receiver_session_id.is_some() {
            status.phase = "active".into();
        } else if status.shared_seeds > 0 {
            status.phase = "sharing".into();
        } else if status.phase != "ready" {
            status.phase = "ready".into();
        }
        write_status(&coord.cfg, status)?;
        drop(inner);
        if let Scenario::Interrupt(fault) = coord.cfg.scenario {
            if fault != Fault::Coordinator
                && status.receiver_bytes == PIECE as u64
                && status.seed_uploaded_bytes == PIECE as u64
            {
                status
                    .confirm_interruption(&coord.cfg, fault, &coord.stop)
                    .await?;
                return write_status(&coord.cfg, status);
            }
        }
        tokio::select! {
            _ = coord.stop.cancelled() => return Ok(()),
            _ = sleep(Duration::from_millis(150)) => {}
        }
    }
}

async fn monitor(coord: Arc<Coordinator>) -> Result<(), String> {
    let mut status = MultiStatus {
        scenario: coord.cfg.scenario.name().into(),
        coordinator_pid: process::id(),
        ..Default::default()
    };
    let result = monitor_inner(&coord, &mut status).await;
    if let Err(error) = &result {
        if !coord.stop.is_cancelled() {
            status.phase = "error".into();
            status.error = Some(error.clone());
            let _ = write_status(&coord.cfg, &mut status);
        }
    }
    result
}

async fn control(
    coord: &Coordinator,
    from: usize,
    to: usize,
    frame: Frame,
    until: Instant,
    consent: &agent::ConsentDto,
) -> Result<Message, String> {
    let bytes = frame.encode();
    let (link, data) = match (from, to) {
        (2, 1) => coord.packet_recv_middle(&bytes).await?,
        (1, 0) => coord.packet_middle_pub(&bytes, until).await?,
        (0, 1) => {
            coord
                .packet_pub_middle(&bytes, std::slice::from_ref(consent))
                .await?
        }
        (1, 2) => coord.packet_middle_recv(&bytes, false, until).await?,
        (2, 0) => coord.packet_recv_pub(&bytes, until).await?,
        (0, 2) => coord.packet_pub_recv(&bytes, consent, until).await?,
        _ => return Err(FAILED.into()),
    };
    let pending = Pending {
        link: ProtocolLink(link.0, link.1),
        request: frame.request,
        until,
    };
    let reply = Frame::decode(&data).ok_or(FAILED)?;
    if !pending.matches(Instant::now(), ProtocolLink(link.0, link.1), reply) {
        return Err(FAILED.into());
    }
    Ok(reply.message)
}

impl Coordinator {
    async fn wait_for_consent_action(&self, point: &str, until: Instant) -> Result<(), String> {
        wait_for_release(
            self.cfg.status.parent().ok_or(FAILED)?,
            point,
            until,
            &self.stop,
        )
        .await
    }

    async fn check_enabled(&self, versions: [u64; 3]) -> Result<bool, String> {
        let (publisher, receiver) = self.snapshot_pair(Some(FILE_NAME.to_string())).await?;
        Ok(self.enabled(&publisher, &receiver, versions).await)
    }
    async fn introduce_locked(
        &self,
        inner: &mut Inner,
        role: agent::Role,
        session: &str,
        grant: Grant,
        until: Instant,
    ) -> Result<agent::CoordinatorReply, String> {
        if role != agent::Role::Receiver || self.stop.is_cancelled() {
            return Err(OFF.into());
        }
        let setup = self.setup().ok_or(OFF)?;
        let key = grant.key;
        inner.progress.introduction_attempts += 1;
        inner.intros.remove(session);
        if inner.target_key != Some(key)
            || setup.listing.info_hash != hex::encode(key.hash)
            || setup.listing.size != key.size
        {
            return Err(STALE.into());
        }
        let consent = self
            .publisher
            .publisher_consent_for(&agent::KeyDto::from_key(key))
            .await?;
        let (publisher, receiver) = self.snapshot_pair(Some(FILE_NAME.to_string())).await?;
        let versions = [
            publisher.generation,
            self.middle.generation(),
            receiver.generation,
        ];
        if !self.enabled(&publisher, &receiver, versions).await {
            return Err(STALE.into());
        }
        self.receiver
            .receiver_check(grant, receiver.generation, session)
            .await?;
        let request = Request {
            listing: key.tx,
            nonce: rand::random(),
        };
        let exchange = |from, to, message| {
            control(self, from, to, Frame { request, message }, until, &consent)
        };
        if !inner.budgets[2].admit(Instant::now(), self.middle_id, request) {
            return Err(FAILED.into());
        }
        if exchange(2, 1, Message::Request).await? != Message::Request {
            return Err(FAILED.into());
        }
        if self.cfg.scenario == Scenario::Consent && inner.progress.introduction_attempts == 1 {
            self.wait_for_consent_action("forward", until).await?;
        }
        inner
            .progress
            .consent_result(self.publisher.check_consent(&consent).await)?;
        if !inner.budgets[1].admit(Instant::now(), setup.receiver_id, request)
            || !canonical(&self.middle.state).await.contains(&key)
            || !self.check_enabled(versions).await?
        {
            return Err(FAILED.into());
        }
        let Message::Forward(requester) =
            exchange(1, 0, Message::Forward(setup.receiver_id)).await?
        else {
            return Err(FAILED.into());
        };
        if requester != setup.receiver_id
            || !inner.budgets[0].admit(Instant::now(), self.middle_id, request)
            || !self.publisher.canonical_has(key).await?
        {
            return Err(FAILED.into());
        }
        self.publisher.check_consent(&consent).await?;
        if !self.check_enabled(versions).await? {
            return Err(STALE.into());
        }
        let candidate = Message::Candidate(setup.publisher_id, setup.publisher_udp);
        if self.cfg.scenario == Scenario::Consent && inner.progress.introduction_attempts == 2 {
            self.wait_for_consent_action("dispatch", until).await?;
        }
        let offer = inner
            .progress
            .consent_result(exchange(0, 1, candidate).await)?;
        if offer != candidate
            || self
                .middle
                .transport
                .link(setup.publisher_id)
                .and_then(|link| self.middle.transport.observed(link))
                != Some(setup.publisher_udp)
            || !self.check_enabled(versions).await?
        {
            return Err(FAILED.into());
        }
        self.publisher.check_consent(&consent).await?;
        if exchange(1, 2, offer).await? != candidate {
            return Err(FAILED.into());
        }
        if self.cfg.scenario == Scenario::Consent && inner.progress.introduction_attempts == 3 {
            self.wait_for_consent_action("candidate", until).await?;
        }
        self.receiver
            .receiver_check(grant, receiver.generation, session)
            .await?;
        inner
            .progress
            .consent_result(self.publisher.check_consent(&consent).await)?;
        if !self.check_enabled(versions).await? {
            return Err(STALE.into());
        }
        let existing = self.receiver.link(&setup.publisher_id).await?;
        if existing.is_none() {
            self.receiver
                .connect(&setup.publisher_id, setup.publisher_udp)
                .await?;
        }
        self.wait_agent_link(
            &self.receiver,
            &setup.publisher_id,
            setup.publisher_udp,
            until,
        )
        .await?;
        self.wait_agent_link(
            &self.publisher,
            &setup.receiver_id,
            setup.receiver_udp,
            until,
        )
        .await?;
        self.publisher.check_consent(&consent).await?;
        if !self.check_enabled(versions).await? {
            return Err(STALE.into());
        }
        let nonce = rand::random();
        let challenge = Message::Challenge(nonce);
        if exchange(2, 0, challenge).await? != challenge
            || self.publisher.link(&setup.receiver_id).await?.is_none()
            || self.publisher.check_consent(&consent).await.is_err()
            || !self.check_enabled(versions).await?
        {
            return Err(STALE.into());
        }
        let confirm = Message::Confirm(nonce, setup.publisher_tcp.port());
        if inner
            .progress
            .consent_result(exchange(0, 2, confirm).await)?
            != confirm
            || setup.publisher_tcp.ip() != setup.publisher_udp.ip()
        {
            return Err(FAILED.into());
        }
        let receiver_link = self
            .receiver
            .link(&setup.publisher_id)
            .await?
            .ok_or(FAILED)?
            .to_link()?;
        if self.receiver.observed(&receiver_link).await? != Some(setup.publisher_udp) {
            return Err(FAILED.into());
        }
        self.receiver
            .receiver_check(grant, receiver.generation, session)
            .await?;
        if !self.check_enabled(versions).await? {
            return Err(STALE.into());
        }
        self.publisher.check_consent(&consent).await?;
        if Instant::now() >= until {
            return Err(STALE.into());
        }
        inner.intros.insert(
            session.to_owned(),
            IntroRecord {
                checks: 0,
                versions,
                grant,
                introduction: request.nonce,
                consent,
                seed_id: setup.publisher_id,
                seed_udp: setup.publisher_udp,
                seed_tcp: setup.publisher_tcp,
                receiver_udp: setup.receiver_udp,
            },
        );
        inner.intros_completed += 1;
        inner.direct_link_observed = true;
        Ok(agent::CoordinatorReply::Introduction {
            introduction: request.nonce,
            seed_id: hex::encode(setup.publisher_id),
            seed_udp_addr: setup.publisher_udp.to_string(),
            seed_tcp_addr: setup.publisher_tcp.to_string(),
            hash: hex::encode(key.hash),
        })
    }
    #[allow(clippy::too_many_arguments)]
    async fn eligibility_locked(
        &self,
        inner: &mut Inner,
        role: agent::Role,
        session: &str,
        introduction: [u8; 16],
        grant: Grant,
        key: Key,
        seed_id: [u8; 32],
        seed_udp: SocketAddr,
        seed_tcp: SocketAddr,
    ) -> bool {
        if role != agent::Role::Receiver || self.stop.is_cancelled() {
            return false;
        }
        let Some(setup) = self.setup() else {
            return false;
        };
        let Some(intro) = inner.intros.get_mut(session) else {
            return false;
        };
        if !intro.matches(grant, introduction)
            || grant.key != key
            || intro.seed_id != seed_id
            || intro.seed_udp != seed_udp
            || intro.seed_tcp != seed_tcp
            || seed_id != setup.publisher_id
            || seed_udp != setup.publisher_udp
            || seed_tcp != setup.publisher_tcp
            || setup.listing.info_hash != hex::encode(key.hash)
            || setup.listing.size != key.size
            || intro.receiver_udp != setup.receiver_udp
        {
            return false;
        }
        intro.checks += 1;
        inner.progress.dial_checks += 1;
        if self.cfg.scenario == Scenario::Consent {
            let point = match (inner.progress.introduction_attempts, intro.checks) {
                (4, 1) => Some("confirmed"),
                (5, 2) => Some("fallback"),
                (6, 3) => Some("payload"),
                _ => None,
            };
            if let Some(point) = point {
                if self
                    .wait_for_consent_action(point, Instant::now() + WINDOW)
                    .await
                    .is_err()
                {
                    return false;
                }
            }
        }
        let versions = intro.versions;
        let Ok((publisher, receiver)) = self.snapshot_pair(Some(FILE_NAME.to_string())).await
        else {
            return false;
        };
        if !self.enabled(&publisher, &receiver, versions).await {
            return false;
        }
        if self
            .receiver
            .receiver_check(grant, receiver.generation, session)
            .await
            .is_err()
        {
            return false;
        }
        let Ok(Some(publisher_link)) = self.publisher.link(&setup.receiver_id).await else {
            return false;
        };
        let Ok(publisher_link) = publisher_link.to_link() else {
            return false;
        };
        if self
            .publisher
            .observed(&publisher_link)
            .await
            .ok()
            .flatten()
            != Some(setup.receiver_udp)
        {
            return false;
        }
        let Ok(Some(receiver_link)) = self.receiver.link(&setup.publisher_id).await else {
            return false;
        };
        let Ok(receiver_link) = receiver_link.to_link() else {
            return false;
        };
        if self.receiver.observed(&receiver_link).await.ok().flatten() != Some(setup.publisher_udp)
        {
            return false;
        }
        inner
            .progress
            .consent_result(self.publisher.check_consent(&intro.consent).await)
            .is_ok()
    }
}

async fn handle_coordinator_request(
    coord: &Coordinator,
    request: agent::CoordinatorRequest,
) -> agent::CoordinatorReply {
    match request {
        agent::CoordinatorRequest::Introduce {
            role,
            session,
            grant,
        } => {
            let Ok(grant) = grant.to_grant() else {
                return agent::CoordinatorReply::Error {
                    error: FAILED.into(),
                };
            };
            match fixture::admitted(&coord.inner, |mut inner, until| async move {
                coord
                    .introduce_locked(&mut inner, role, &session, grant, until)
                    .await
            })
            .await
            {
                Ok(reply) => reply,
                Err(error) => agent::CoordinatorReply::Error { error },
            }
        }
        agent::CoordinatorRequest::Eligibility {
            role,
            session,
            introduction,
            grant,
            key,
            seed_id,
            seed_udp_addr,
            seed_tcp_addr,
        } => {
            let Ok(grant) = grant.to_grant() else {
                return agent::CoordinatorReply::Eligible { allowed: false };
            };
            let Ok(key) = key.to_key() else {
                return agent::CoordinatorReply::Eligible { allowed: false };
            };
            let (Ok(seed_id), Ok(seed_udp), Ok(seed_tcp)) = (
                parse_identity(&seed_id),
                agent::parse_addr(&seed_udp_addr),
                agent::parse_addr(&seed_tcp_addr),
            ) else {
                return agent::CoordinatorReply::Eligible { allowed: false };
            };
            let mut inner = coord.inner.lock().await;
            let allowed = coord
                .eligibility_locked(
                    &mut inner,
                    role,
                    &session,
                    introduction,
                    grant,
                    key,
                    seed_id,
                    seed_udp,
                    seed_tcp,
                )
                .await;
            agent::CoordinatorReply::Eligible { allowed }
        }
    }
}

async fn shutdown_rpc_server_with(mut server: tokio::task::JoinHandle<()>, wait: Duration) {
    match timeout(wait, &mut server).await {
        Ok(_) => {}
        Err(_) => {
            server.abort();
            let _ = server.await;
        }
    }
}

async fn serve_rpc(listener: UnixListener, coord: Arc<Coordinator>) {
    let mut connections = tokio::task::JoinSet::new();
    loop {
        let accepted = tokio::select! {
            biased;
            _ = coord.stop.cancelled() => break,
            Some(_) = connections.join_next(), if !connections.is_empty() => continue,
            result = listener.accept() => result,
        };
        let Ok((stream, _)) = accepted else {
            break;
        };
        let coord = coord.clone();
        connections.spawn(async move {
            let (read, mut write) = stream.into_split();
            let mut reader = BufReader::new(read);
            let Ok(request) =
                agent::read_json_line::<_, agent::CoordinatorRequest>(&mut reader).await
            else {
                return;
            };
            let reply = handle_coordinator_request(&coord, request).await;
            let _ = agent::write_json_line(&mut write, &reply).await;
        });
    }
    connections.abort_all();
    while connections.join_next().await.is_some() {}
}

pub async fn run(config_path: &Path) -> Result<(), String> {
    let (cfg, root) = load_config(config_path)?;
    vtorrent_torrent::dht::set_dht_enabled(false);
    vtorrent_torrent::tracker::set_allow_private_tracker_targets(false);
    let mut node = Node::new(NodeConfig {
        testnet: true,
        isolated: true,
        bootstrap_enabled: false,
        use_dht: false,
        ..Default::default()
    })
    .map_err(|error| error.to_string())?;
    let (inbox, status) = node.enable_discovery();
    let socket = UdpSocket::bind((IP, 0))
        .await
        .map_err(|error| format!("fixture middle bind: {error}"))?;
    node.start_discovery_fixture(socket, root.join("middle-fixture.key"))
        .await
        .map_err(|error| error.to_string())?;
    let transport = status.borrow().clone().ok_or(OFF)?;
    let middle_id = transport.id();
    let middle_udp = transport.local_addr();
    let mut middle_state = AppState::new();
    middle_state.public_testnet = true;
    middle_state.chain = Arc::new(AsyncMutex::new(
        vtorrent_node::chain::Chain::new_regtest_fast().map_err(|error| error.to_string())?,
    ));
    middle_state.discovery.local().settings = MIDDLE_SETTINGS;
    remove_stale_socket(&cfg.coordinator_socket)?;
    let listener = UnixListener::bind(&cfg.coordinator_socket)
        .map_err(|error| format!("coordinator socket bind: {error}"))?;
    std::fs::set_permissions(
        &cfg.coordinator_socket,
        std::fs::Permissions::from_mode(0o600),
    )
    .map_err(|error| error.to_string())?;
    let stop = CancellationToken::new();
    let coord = Arc::new(Coordinator {
        publisher: AgentClient {
            socket: cfg.publisher_socket.clone(),
        },
        receiver: AgentClient {
            socket: cfg.receiver_socket.clone(),
        },
        cfg: cfg.clone(),
        middle: Middle {
            state: middle_state,
            transport,
            inbox: AsyncMutex::new(inbox),
            node: AsyncMutex::new(node),
        },
        middle_id,
        middle_udp,
        setup: std::sync::Mutex::new(None),
        inner: AsyncMutex::new(Inner {
            budgets: std::array::from_fn(|_| Budget::default()),
            intros: HashMap::new(),
            target_key: None,
            progress: Progress::default(),
            round: 0,
            last_round_minute: None,
            intros_completed: 0,
            direct_link_observed: false,
            start: Instant::now(),
        }),
        stop: stop.clone(),
    });
    let server = tokio::spawn(serve_rpc(listener, coord.clone()));
    let signal_stop = stop.clone();
    tokio::spawn(async move {
        let mut terminate =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
        let mut interrupt =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt()).ok();
        tokio::select! {
            _ = async {
                if let Some(signal) = terminate.as_mut() {
                    signal.recv().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {}
            _ = async {
                if let Some(signal) = interrupt.as_mut() {
                    signal.recv().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {}
            _ = signal_stop.cancelled() => {}
        }
        signal_stop.cancel();
    });
    let result = monitor(coord.clone()).await;
    coord.stop.cancel();
    shutdown_rpc_server_with(server, Duration::from_secs(2)).await;
    let _ = std::fs::remove_file(&cfg.coordinator_socket);
    coord
        .middle
        .node
        .lock()
        .await
        .stop_discovery_fixture()
        .await;
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coordinator_requires_loopback_only_namespace() {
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

    #[tokio::test]
    async fn agent_receive_uses_only_the_remaining_exchange_budget() {
        use std::os::fd::AsRawFd;
        let dir = tempfile::tempdir().unwrap();
        let parent = std::fs::File::open(dir.path()).unwrap();
        let socket = PathBuf::from(format!("/proc/self/fd/{}/agent.sock", parent.as_raw_fd()));
        let listener = UnixListener::bind(&socket).unwrap();
        let client = AgentClient { socket };
        let route = Route::from_parts([3; 32], 1);
        let until = Instant::now() + Duration::from_secs(1);
        let agent = async {
            let (mut stream, _) = listener.accept().await.unwrap();
            let request = agent::read_json_line(&mut BufReader::new(&mut stream))
                .await
                .unwrap();
            let AgentRequest::ReceiveFrame { timeout_ms, .. } = request else {
                panic!("expected a frame receive");
            };
            agent::write_json_line(&mut stream, &AgentResponse::Ok)
                .await
                .unwrap();
            timeout_ms
        };
        let (reply, budget) = timeout(Duration::from_secs(3), async {
            tokio::join!(client.receive_frame(&route, b"LAB1", false, until), agent)
        })
        .await
        .unwrap();
        assert_eq!(reply.unwrap(), b"LAB1");
        assert!((1..=1000).contains(&budget), "sent a {budget} ms timeout");
        tokio::select! {
            result = client.receive_frame(&route, b"LAB1", false, Instant::now()) => assert!(result.is_err()),
            _ = listener.accept() => panic!("sent a receive after the deadline"),
            _ = sleep(Duration::from_secs(1)) => panic!("expired receive did not return"),
        }
    }

    #[tokio::test]
    async fn rpc_shutdown_tolerates_finished_and_hung_tasks() {
        shutdown_rpc_server_with(tokio::spawn(async {}), Duration::from_millis(50)).await;
        shutdown_rpc_server_with(
            tokio::spawn(async {
                tokio::time::sleep(Duration::from_secs(30)).await;
            }),
            Duration::from_millis(10),
        )
        .await;
    }

    #[test]
    fn metadata_status_requires_two_completed_hops() {
        let mut progress = Progress {
            round_done: true,
            metadata_hops: 0,
            ..Default::default()
        };
        assert_eq!(metadata_status(&progress), (false, 0));
        progress.metadata_hops = 1;
        assert_eq!(metadata_status(&progress), (false, 1));
        progress.metadata_hops = 2;
        assert_eq!(metadata_status(&progress), (true, 2));
        progress.round_cancelled = true;
        assert_eq!(metadata_status(&progress), (false, 0));
        progress.round_cancelled = false;
        progress.round_done = false;
        assert_eq!(metadata_status(&progress), (false, 0));
    }

    #[test]
    fn coordinator_status_advances_on_each_write() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = CoordinatorConfig {
            publisher_socket: dir.path().join("p.sock"),
            receiver_socket: dir.path().join("r.sock"),
            coordinator_socket: dir.path().join("c.sock"),
            status: dir.path().join("status.json"),
            size: DEFAULT_SIZE,
            scenario: Scenario::Consent,
        };
        let mut status = MultiStatus::default();
        for sequence in 1..=2 {
            write_status(&cfg, &mut status).unwrap();
            let saved: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&cfg.status).unwrap()).unwrap();
            assert_eq!(saved["sequence"], sequence);
        }
    }

    #[test]
    fn snapshot_errors_after_one_piece_do_not_prove_an_interruption() {
        let status = MultiStatus {
            phase: "active".into(),
            receiver_bytes: 16384,
            seed_uploaded_bytes: 16384,
            ..Default::default()
        };
        let failure = "could not read the fixture incentive ledger".to_string();
        assert_eq!(
            status.snapshot_failed(&Scenario::Interrupt(Fault::Publisher), failure.clone()),
            Err(failure)
        );
        assert_eq!(status.phase, "active");
    }

    #[test]
    fn interruption_requires_a_specific_fault() {
        assert!(
            serde_json::from_str::<Scenario>(r#""interrupt""#).is_err(),
            "accepted an unspecified fault"
        );
        assert!(serde_json::from_str::<Scenario>(r#"{"interrupt":"unknown"}"#).is_err());
        for fault in ["publisher", "receiver", "lock", "coordinator"] {
            let scenario: Scenario =
                serde_json::from_value(serde_json::json!({"interrupt":fault})).unwrap();
            assert_eq!(scenario.name(), "interrupt");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_fault_marker_requires_the_matching_process_and_agent_loss() {
        use std::os::fd::AsRawFd;
        let dir = tempfile::tempdir().unwrap();
        let parent = std::fs::File::open(dir.path()).unwrap();
        let socket = PathBuf::from(format!(
            "/proc/self/fd/{}/receiver.sock",
            parent.as_raw_fd()
        ));
        let cfg = CoordinatorConfig {
            publisher_socket: dir.path().join("p.sock"),
            receiver_socket: socket.clone(),
            coordinator_socket: dir.path().join("c.sock"),
            status: dir.path().join("status.json"),
            size: DEFAULT_SIZE,
            scenario: Scenario::Interrupt(Fault::Lock),
        };
        let pid = process::id();
        let stop = CancellationToken::new();
        let mut status = MultiStatus {
            phase: "active".into(),
            receiver_pid: pid,
            receiver_bytes: 16384,
            seed_uploaded_bytes: 16384,
            ..Default::default()
        };
        let release = dir.path().join(format!("lock-{pid}.release"));
        let waiting = release.with_extension("waiting");
        let listener = UnixListener::bind(&socket).unwrap();
        let (result, ()) = tokio::join!(biased; status.confirm_interruption(&cfg, Fault::Lock, &stop), async {
            std::fs::write(&release, []).unwrap();
        });
        assert!(
            result.is_err(),
            "accepted a lock with a live receiver agent"
        );
        assert!(status.interrupted.is_none());
        drop(listener);
        std::fs::remove_file(&socket).unwrap();
        std::fs::remove_file(&release).unwrap();
        std::fs::remove_file(&waiting).unwrap();
        std::fs::write(dir.path().join(format!("receiver-{pid}.release")), []).unwrap();
        std::fs::write(dir.path().join(format!("lock-{}.release", pid + 1)), []).unwrap();
        assert!(status
            .confirm_interruption(&cfg, Fault::Lock, &stop)
            .await
            .is_err());
        assert!(status.interrupted.is_none());
        std::fs::remove_file(&waiting).unwrap();
        let (result, ()) = tokio::join!(biased; status.confirm_interruption(&cfg, Fault::Lock, &stop), async {
            std::fs::write(&release, []).unwrap();
        });
        result.unwrap();
        assert_eq!(status.interrupted, Some(Fault::Lock));
    }

    #[test]
    fn coordinator_config_rejects_colliding_fixture_paths() {
        let base = CoordinatorConfig {
            publisher_socket: PathBuf::from("/tmp/a/p.sock"),
            receiver_socket: PathBuf::from("/tmp/a/r.sock"),
            coordinator_socket: PathBuf::from("/tmp/a/c.sock"),
            status: PathBuf::from("/tmp/a/status.json"),
            size: DEFAULT_SIZE,
            scenario: Scenario::Default,
        };
        assert!(validate_config_paths(&base).is_ok());
        for status in ["/tmp/a/p.sock", "/tmp/a/r.sock", "/tmp/a/c.sock"] {
            let mut config = base.clone();
            config.status = PathBuf::from(status);
            assert!(validate_config_paths(&config).is_err());
        }
    }

    #[test]
    fn delayed_dial_cannot_take_the_place_of_the_next_introduction() {
        let key = Key {
            block: [1; 32],
            tx: [2; 32],
            hash: [3; 20],
            size: DEFAULT_SIZE as u64,
        };
        let grant = Grant::from_parts(key, 100, 7);
        let current = IntroRecord {
            checks: 0,
            versions: [0; 3],
            grant,
            introduction: [5; 16],
            consent: agent::ConsentDto {
                key: agent::KeyDto::from_key(key),
                session_id: "seed".into(),
                activation: [6; 16],
            },
            seed_id: [7; 32],
            seed_udp: (IP, 1).into(),
            seed_tcp: (IP, 2).into(),
            receiver_udp: (IP, 3).into(),
        };
        assert!(current.matches(grant, [5; 16]));
        assert!(!current.matches(grant, [4; 16]));
        assert!(!current.matches(Grant::from_parts(key, 100, 8), [5; 16]));
        assert!(!current.matches(Grant::from_parts(key, 101, 7), [5; 16]));
    }

    #[test]
    fn settlement_requires_one_correct_payment_in_the_first_confirmation_block() {
        use vtorrent_node::block::{TxOutput, TxType};
        let mut tx = Transaction {
            version: 1,
            tx_type: TxType::Standard,
            inputs: vec![],
            outputs: vec![TxOutput {
                script_pubkey: vec![1],
                value: 23_651,
            }],
            lock_time: 0,
            claim_address: None,
            claim_signature: None,
            auth: vec![],
        };
        let id = tx.txid();
        assert!(verify_payment(&[(4, &tx)], id, &[1], 23_651).is_ok());
        assert!(verify_payment(&[(4, &tx), (5, &tx)], id, &[1], 23_651).is_err());
        assert!(verify_payment(&[(5, &tx)], id, &[1], 23_651).is_err());
        assert!(verify_payment(&[(4, &tx)], id, &[2], 23_651).is_err());
        assert!(verify_payment(&[(4, &tx)], id, &[1], 24_414).is_err());
        assert!(verify_payment(&[(4, &tx)], [0; 32], &[1], 23_651).is_err());
        tx.outputs.push(tx.outputs[0].clone());
        assert!(verify_payment(&[(4, &tx)], tx.txid(), &[1], 23_651).is_err());
    }

    #[test]
    fn recovery_requires_original_listing_and_matching_three_block_tips() {
        let key = Key {
            block: [1; 32],
            tx: [2; 32],
            hash: [3; 20],
            size: DEFAULT_SIZE as u64,
        };
        let listing = key.listing();
        let expected = (3, listing.block_hash.as_str());
        let other = "04".repeat(32);
        assert!(verify_recovery(&listing, expected, expected, &[key]).is_ok());
        for bad in [(2, expected.1), (4, expected.1), (3, other.as_str())] {
            assert!(verify_recovery(&listing, bad, expected, &[key]).is_err());
            assert!(verify_recovery(&listing, expected, bad, &[key]).is_err());
            assert!(verify_recovery(&listing, bad, bad, &[key]).is_err());
        }
        for changed in [
            Key { tx: [9; 32], ..key },
            Key {
                hash: [9; 20],
                ..key
            },
        ] {
            assert!(verify_recovery(&listing, expected, expected, &[changed]).is_err());
        }
        assert!(verify_recovery(&listing, expected, expected, &[]).is_err());
    }

    #[tokio::test]
    async fn consent_wait_rejects_timeout_cancellation_and_stale_release() {
        let dir = tempfile::tempdir().unwrap();
        let stop = CancellationToken::new();
        let wait = |name| {
            wait_for_release(
                dir.path(),
                name,
                Instant::now() + Duration::from_millis(40),
                &stop,
            )
        };
        assert!(wait("timed").await.is_err());
        std::fs::write(dir.path().join("stale.release"), []).unwrap();
        assert!(wait("stale").await.is_err());
        let (result, ()) = tokio::join!(
            wait_for_release(dir.path(), "current", Instant::now() + WINDOW, &stop),
            async {
                assert!(dir.path().join("current.waiting").exists());
                std::fs::write(dir.path().join("current.release"), []).unwrap();
            }
        );
        assert!(result.is_ok());
        assert!(wait("current").await.is_err());
        stop.cancel();
        assert!(wait("cancelled").await.is_err());
    }

    #[test]
    fn coordinator_config_defaults_stay_inside_fixture_bounds() {
        assert_eq!(default_size(), 512 * 1024);
        assert_eq!(Scenario::default(), Scenario::Default);
        let settings = MIDDLE_SETTINGS;
        assert!(settings.help && !settings.share && !settings.find);
    }
}
