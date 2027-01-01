use super::agent;
use super::batches::wire::{fits, TAG};
use super::*;
use crate::services::TorrentSeeder;
use std::{
    future::{poll_fn, Future},
    net::{Ipv4Addr, SocketAddr},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    task::Poll,
    time::{SystemTime, UNIX_EPOCH},
};
use tokio::{
    io::BufReader,
    net::{TcpListener, UdpSocket, UnixStream},
    sync::Mutex as AsyncMutex,
    task::JoinHandle,
    time::{sleep, timeout},
};
use vtorrent_node::node::{
    discovery::{Inbox, Link as Route, Transport},
    Node, NodeConfig,
};
use vtorrent_torrent::{engine::DiscoveryPeer, seed::SeederConfig};

const IP: Ipv4Addr = Ipv4Addr::new(9, 9, 9, 9);
const WINDOW: Duration = Duration::from_secs(5);
const ROUND: Duration = Duration::from_secs(60);
const FAILED: &str = "Discovery exchange failed";

#[tokio::test(start_paused = true)]
async fn control_deadline_excludes_admission_wait() {
    let lock = AsyncMutex::new(());
    let guard = lock.lock().await;
    let work = admitted(&lock, |_, _| {
        Box::pin(async {
            sleep(Duration::from_secs(4)).await;
            Ok(())
        })
    });
    let (_, result) = tokio::join!(
        async {
            sleep(Duration::from_secs(8)).await;
            drop(guard)
        },
        work
    );
    assert!(result.is_ok());
}

#[tokio::test(start_paused = true)]
async fn introduction_cannot_complete_at_or_after_the_deadline() {
    for millis in [4999, 5000, 5001] {
        let approved = AsyncMutex::new(false);
        let result = admitted(&approved, |mut guard, _| async move {
            sleep(Duration::from_millis(millis)).await;
            *guard = true;
            Ok(())
        })
        .await;
        assert_eq!(result.is_ok(), millis < 5000, "completed after {millis} ms");
        assert_eq!(*approved.try_lock().unwrap(), millis < 5000);
    }
}

#[test]
fn multi_agent_publisher_consent_checks_revocation_and_key() {
    let state = AppState::new();
    let key = Key {
        block: [1; 32],
        tx: [2; 32],
        hash: [3; 20],
        size: 1024,
    };
    let token = CancellationToken::new();
    let consent = Consent::new(key, token.clone());
    let dto = agent::ConsentDto {
        key: agent::KeyDto::from_key(key),
        session_id: "seed".into(),
        activation: consent.activation,
    };
    let live = |dto| agent_publisher_consents_active(&state, &[dto]).unwrap();
    assert!(!live(dto.clone()));
    state
        .discovery
        .local()
        .consent
        .insert("seed".into(), consent);
    assert!(live(dto.clone()));
    assert!(!live(agent::ConsentDto {
        session_id: "other".into(),
        ..dto.clone()
    }));
    assert!(!live(agent::ConsentDto {
        key: agent::KeyDto::from_key(Key { tx: [9; 32], ..key }),
        ..dto.clone()
    }));
    token.cancel();
    assert!(!live(dto));
}

#[cfg(test)]
fn approved_seeds() -> (AppState, Vec<agent::ConsentDto>, Vec<Record>) {
    let state = AppState::new();
    let mut approvals = Vec::new();
    let mut records = Vec::new();
    for n in [1, 2] {
        let key = Key {
            block: [n; 32],
            tx: [n + 1; 32],
            hash: [n; 20],
            size: 4096,
        };
        let consent = Consent::new(key, CancellationToken::new());
        let session_id = format!("seed-{n}");
        approvals.push(agent::ConsentDto {
            key: agent::KeyDto::from_key(key),
            session_id: session_id.clone(),
            activation: consent.activation,
        });
        records.push(Record {
            block: key.block,
            tx: key.tx,
            raw: vec![n; 5],
        });
        state.discovery.local().consent.insert(session_id, consent);
    }
    state.discovery.local().settings.share = true;
    (state, approvals, records)
}

#[tokio::test]
async fn publisher_dispatch_requires_the_frame_and_all_live_approvals() {
    let (state, approvals, records) = approved_seeds();
    let packet = |message| {
        Frame {
            request: Request {
                listing: records[0].tx,
                nonce: [1; 16],
            },
            message,
        }
        .encode()
    };
    let candidate = packet(Message::Candidate([3; 32], (IP, 1234).into()));
    let confirm = packet(Message::Confirm([4; 16], 1234));
    let request = packet(Message::Request);
    let batch = frames(1, &records);
    let mut stale = approvals.clone();
    stale[1].activation[0] ^= 1;
    for (bytes, expected) in [
        (&candidate, &approvals[..0]),
        (&candidate, &approvals[1..]),
        (&confirm, &approvals[1..]),
        (&confirm, &approvals[..]),
        (&request, &approvals[..1]),
        (&batch[0], &stale[..]),
        (&batch[1], &approvals[..1]),
        (&batch[0], &[approvals[1].clone(), approvals[0].clone()][..]),
    ] {
        assert!(
            dispatch(&state, agent::Role::Publisher, bytes, expected, async {
                Ok(())
            })
            .await
            .is_err(),
            "sent an unauthorized frame"
        );
    }
    for bytes in [&candidate, &confirm, &batch[0]] {
        assert!(
            dispatch(&state, agent::Role::Receiver, bytes, &[], async { Ok(()) })
                .await
                .is_err()
        );
    }
    assert!(
        dispatch(&state, agent::Role::Receiver, &request, &approvals, async {
            Ok(())
        })
        .await
        .is_err()
    );
    assert_eq!(state.discovery.local().bytes[0], 0);
    for bytes in [&candidate, &confirm] {
        dispatch(
            &state,
            agent::Role::Publisher,
            bytes,
            &approvals[..1],
            async { Ok(()) },
        )
        .await
        .unwrap();
    }
    dispatch(&state, agent::Role::Receiver, &request, &[], async {
        Ok(())
    })
    .await
    .unwrap();
    dispatch(
        &state,
        agent::Role::Publisher,
        &batch[1],
        &approvals,
        async { Ok(()) },
    )
    .await
    .unwrap();
    assert_eq!(
        state.discovery.local().bytes[0],
        (candidate.len() + confirm.len() + request.len() + batch[1].len()) as u64
    );
}

#[tokio::test(start_paused = true)]
async fn withdrawal_wakes_an_already_pending_batch_send() {
    let (state, approvals, records) = approved_seeds();
    let batch = frames(1, &records);
    let started = tokio::sync::Notify::new();
    let send = dispatch(
        &state,
        agent::Role::Publisher,
        &batch[0],
        &approvals,
        async {
            started.notify_one();
            std::future::pending().await
        },
    );
    let start = Instant::now();
    let (result, ()) = timeout(Duration::from_secs(1), async {
        tokio::join!(send, async {
            started.notified().await;
            let mut l = state.discovery.local();
            let old = l.consent.remove("seed-2").unwrap();
            old.stop.cancel();
            l.consent.insert(
                "seed-2".into(),
                Consent::new(old.key, CancellationToken::new()),
            );
        })
    })
    .await
    .expect("send stayed pending after withdrawal");
    assert_eq!(result, Err(STALE.into()));
    assert_eq!(start.elapsed(), Duration::ZERO);
}

#[tokio::test]
async fn multi_agent_verified_insert_requires_find_and_generation() {
    let state = AppState::new();
    assert!(agent_insert_verified(&state, &[], 100, 1).await.is_err());
    state.discovery.local().settings.find = true;
    assert_eq!(agent_insert_verified(&state, &[], 100, 0).await.unwrap(), 0);
    state.discovery.local().generation = 1;
    assert!(agent_insert_verified(&state, &[], 100, 0).await.is_err());
}

#[tokio::test]
async fn multi_agent_receiver_check_requires_active_matching_session() {
    let state = AppState::new();
    let key = Key {
        block: [1; 32],
        tx: [2; 32],
        hash: [3; 20],
        size: 16384,
    };
    let grant = agent::GrantDto::from_grant(Grant::from_parts(key, 100, 1));
    assert!(
        agent_receiver_check(&state, grant.clone(), 0, "missing", 50)
            .await
            .is_err()
    );
    let (meta, _raw) = vtorrent_torrent::metainfo::Metainfo::fixture_single_file(
        "fixture.bin",
        &[7; 16384],
        16384,
    )
    .unwrap();
    let session = vtorrent_torrent::session::TorrentSession::new(meta, String::new());
    let id = state
        .torrent_sessions
        .write()
        .await
        .add_session(session)
        .unwrap();
    assert!(agent_receiver_check(&state, grant, 0, &id, 50)
        .await
        .is_err());
}

#[tokio::test]
async fn withdrawal_stops_pending_contact() {
    let consent = CancellationToken::new();
    let work = while_consented(&consent, async {
        consent.cancel();
        tokio::task::yield_now().await;
        Ok(())
    });
    assert!(work.await.is_err());
}

#[tokio::test]
async fn abandoned_receive_releases_the_inbox_for_a_retry() {
    use tokio::io::AsyncBufReadExt;
    let state = AppState::new();
    let (tx, inbox) = tokio::sync::mpsc::channel(4);
    let inbox = AsyncMutex::new(inbox);
    let route = Route::from_parts([1; 32], 1);
    let (client, stream) = UnixStream::pair().unwrap();
    let mut reader = BufReader::new(stream);
    let receive = agent_receive_frame(&state, &inbox, route, b"LAB1old", WINDOW, reader.fill_buf());
    tokio::pin!(receive);
    tokio::select! {
        biased;
        _ = &mut receive => panic!("receive finished without a frame"),
        _ = tokio::task::yield_now() => {}
    }
    assert!(inbox.try_lock().is_err());
    drop(client);
    assert!(timeout(Duration::from_secs(1), &mut receive)
        .await
        .expect("abandoned receive still owns the inbox")
        .is_err());
    tx.try_send((route, b"LAB1new".to_vec())).unwrap();
    let (_client, stream) = UnixStream::pair().unwrap();
    let mut reader = BufReader::new(stream);
    let data = agent_receive_frame(&state, &inbox, route, b"LAB1new", WINDOW, reader.fill_buf())
        .await
        .unwrap();
    assert_eq!(data, b"LAB1new");
    assert_eq!(state.discovery.local().drops, 0);
}

#[tokio::test(start_paused = true)]
async fn agent_receive_budget_includes_the_inbox_wait() {
    let state = AppState::new();
    let (tx, inbox) = tokio::sync::mpsc::channel(1);
    let inbox = AsyncMutex::new(inbox);
    let guard = inbox.lock().await;
    let route = Route::from_parts([1; 32], 1);
    tx.try_send((route, b"LAB1retry".to_vec())).unwrap();
    let wait = Duration::from_millis(30);
    let (result, _) = tokio::join!(
        agent_receive_frame(
            &state,
            &inbox,
            route,
            b"LAB1old",
            wait,
            std::future::pending::<()>()
        ),
        async {
            sleep(wait * 2).await;
            drop(guard);
        }
    );
    assert!(result.is_err());
    assert_eq!(inbox.lock().await.try_recv().unwrap().1, b"LAB1retry");
}

#[tokio::test]
async fn stale_packets_are_charged_and_drained() {
    let state = AppState::new();
    let (tx, mut inbox) = tokio::sync::mpsc::channel(128);
    let route = Route([1; 32], vtorrent_overlay::ConnectionId::fresh());
    for p in [b"LAB1previous".as_slice(), b"LAB1current"] {
        tx.try_send((route, p.to_vec())).unwrap();
    }
    let data = receive(&state, &mut inbox, route, b"LAB1current")
        .await
        .unwrap();
    assert_eq!(data, b"LAB1current");
    assert_eq!(state.discovery.local().bytes[1], 23);
    assert_eq!(state.discovery.local().drops, 1);
}

#[test]
fn finite_defaults_and_assembly_window_limit_complete_records() {
    let s = AppState::new();
    s.torrent_limits.set_rates(1024, 0);
    let settings = Settings::default();
    assert_eq!(rate(&s, true, settings), 1024);
    assert_eq!(rate(&s, false, settings), 8192);
    let mut budget = 3072;
    assert!(!fits(&mut budget, 3072));
    assert_eq!(budget, 3072);
    assert!(fits(&mut budget, 2048));
    assert_eq!(budget, 858);
    assert!(!fits(&mut budget, 776));
    assert!(fits(&mut budget, 775));
    assert_eq!(budget, 0);
}

pub(super) async fn admitted<'a, T, R, F: std::future::Future<Output = Result<R, String>>>(
    lock: &'a AsyncMutex<T>,
    work: impl FnOnce(tokio::sync::MutexGuard<'a, T>, Instant) -> F,
) -> Result<R, String> {
    let guard = lock.lock().await;
    let until = Instant::now() + WINDOW;
    tokio::select! {
        biased;
        _ = tokio::time::sleep_until(until) => Err("Introduction timed out".into()),
        result = work(guard, until) => result,
    }
}

async fn while_consented<T>(
    consent: &CancellationToken,
    work: impl std::future::Future<Output = Result<T, String>>,
) -> Result<T, String> {
    tokio::select! {biased; _=consent.cancelled()=>Err(STALE.into()),result=work=>result}
}

pub(super) async fn receive(
    state: &AppState,
    inbox: &mut Inbox,
    expected: Route,
    bytes: &[u8],
) -> Result<Vec<u8>, String> {
    for _ in 0..128 {
        let (route, data) = inbox.recv().await.ok_or(FAILED)?;
        charge(state, true, data.starts_with(TAG), data.len())?;
        if route == expected && data == bytes {
            return Ok(data);
        }
        let mut l = state.discovery.local();
        l.drops += 1;
        l.last_failure = Some("stale frame");
    }
    Err(FAILED.into())
}

struct Peer {
    node: Node,
    io: Transport,
    inbox: Inbox,
    budget: Budget,
}
impl Peer {
    async fn start(path: &Path, index: usize) -> Result<Self, String> {
        let mut node = Node::new(NodeConfig {
            testnet: true,
            isolated: true,
            bootstrap_enabled: false,
            use_dht: false,
            ..Default::default()
        })
        .map_err(|_| OFF)?;
        let (inbox, status) = node.enable_discovery();
        let socket = UdpSocket::bind((IP, 0)).await.map_err(|_| OFF)?;
        node.start_discovery_fixture(socket, path.join(format!("fixture-{index}.key")))
            .await
            .map_err(|_| OFF)?;
        let io = status.borrow().clone().ok_or(OFF)?;
        Ok(Self {
            node,
            io,
            inbox,
            budget: Budget::default(),
        })
    }
}
struct Mesh {
    peers: [Peer; 3],
    last: Option<Instant>,
    round: u64,
}
pub(super) struct Network {
    pub states: [Arc<AppState>; 3],
    mesh: AsyncMutex<Mesh>,
    tcp: SocketAddr,
    start: Instant,
    pub stop: CancellationToken,
    listener: tokio::task::AbortHandle,
}
pub type RemoteRole = agent::Role;

pub(super) enum Handle {
    Local(Arc<Network>),
    Remote(Arc<RemoteFixture>),
    Peer(Arc<super::peer::PeerRuntime>),
}

impl Handle {
    pub fn live(&self) -> bool {
        match self {
            Self::Local(network) => network.live(),
            Self::Remote(remote) => remote.live(),
            Self::Peer(peer) => peer.live(),
        }
    }
    pub fn publisher(&self, service: &Service) -> bool {
        match self {
            Self::Local(network) => network.publisher(service),
            Self::Remote(remote) => remote.role == agent::Role::Publisher,
            Self::Peer(_) => true,
        }
    }
    pub fn receiver(&self, service: &Service) -> bool {
        match self {
            Self::Local(network) => network.receiver(service),
            Self::Remote(remote) => remote.role == agent::Role::Receiver,
            Self::Peer(_) => true,
        }
    }
    pub fn receiver_state(&self, state: &AppState) -> bool {
        match self {
            Self::Local(network) => Arc::ptr_eq(&state.discovery, &network.states[2].discovery),
            Self::Remote(remote) => remote.role == agent::Role::Receiver,
            Self::Peer(peer) => peer.owns(state),
        }
    }
    pub fn now(&self) -> u64 {
        match self {
            Self::Local(network) => network.now(),
            Self::Remote(remote) => remote.now(),
            Self::Peer(peer) => peer.now(),
        }
    }
    pub fn stop_token(&self) -> CancellationToken {
        match self {
            Self::Local(network) => network.stop.clone(),
            Self::Remote(remote) => remote.stop.clone(),
            Self::Peer(peer) => peer.stop_token(),
        }
    }
    pub fn metrics(&self) -> Option<super::peer::PeerMetrics> {
        match self {
            Self::Peer(peer) => Some(peer.metrics()),
            Self::Local(_) | Self::Remote(_) => None,
        }
    }
    pub async fn introduce(
        &self,
        state: &AppState,
        session: &str,
        grant: Grant,
        stop: CancellationToken,
    ) -> Result<DiscoveryPeer, String> {
        match self {
            Self::Local(network) => network.introduce(session, grant, stop).await,
            Self::Remote(remote) => remote.introduce(state, session, grant, stop).await,
            Self::Peer(peer) => peer.introduce(state, session, grant, stop).await,
        }
    }
}

pub struct RemoteFixture {
    role: agent::Role,
    live: AtomicBool,
    stop: CancellationToken,
    socket: PathBuf,
    transport: Option<Transport>,
}

impl RemoteFixture {
    pub fn live(&self) -> bool {
        self.live.load(Ordering::Acquire) && !self.stop.is_cancelled()
    }
    pub fn now(&self) -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs()
    }
    async fn coordinator_call(
        &self,
        request: &agent::CoordinatorRequest,
        timeout_duration: Duration,
    ) -> Result<agent::CoordinatorReply, String> {
        timeout(timeout_duration, async {
            let stream = UnixStream::connect(&self.socket)
                .await
                .map_err(|_| FAILED.to_string())?;
            let (read, mut write) = stream.into_split();
            let mut reader = BufReader::new(read);
            agent::write_json_line(&mut write, request).await?;
            agent::read_json_line::<_, agent::CoordinatorReply>(&mut reader).await
        })
        .await
        .map_err(|_| "Introduction timed out".to_string())?
    }
    #[allow(clippy::too_many_arguments)]
    async fn eligible(
        &self,
        state: &AppState,
        session: &str,
        introduction: [u8; 16],
        grant: Grant,
        key: Key,
        seed_id: [u8; 32],
        seed_udp_addr: SocketAddr,
        seed_tcp_addr: SocketAddr,
        direct: Route,
        transport: &Transport,
    ) -> bool {
        if !self.live() || transport.observed(direct) != Some(seed_udp_addr) {
            return false;
        }
        {
            let local = state.discovery.local();
            if !local.settings.find || local.suspended || !local.cache.valid(grant, self.now()) {
                return false;
            }
        }
        if !state.is_wallet_unlocked().await || !canonical(state).await.contains(&key) {
            return false;
        }
        if crate::handlers::wallet::require_vtr_holding(state, "Downloading a torrent")
            .await
            .is_err()
        {
            return false;
        }
        {
            let sessions = state.torrent_sessions.read().await;
            if !sessions.get_session(session).is_ok_and(|s| {
                s.metainfo.info_hash == key.hash
                    && !s.metainfo.is_private
                    && s.metainfo.all_trackers().is_empty()
            }) {
                return false;
            }
        }
        let request = agent::CoordinatorRequest::Eligibility {
            role: self.role,
            session: session.to_owned(),
            introduction,
            grant: agent::GrantDto::from_grant(grant),
            key: agent::KeyDto::from_key(key),
            seed_id: hex::encode(seed_id),
            seed_udp_addr: seed_udp_addr.to_string(),
            seed_tcp_addr: seed_tcp_addr.to_string(),
        };
        matches!(
            self.coordinator_call(&request, Duration::from_secs(15))
                .await,
            Ok(agent::CoordinatorReply::Eligible { allowed: true })
        )
    }
    async fn introduce(
        self: &Arc<Self>,
        state: &AppState,
        session: &str,
        grant: Grant,
        stop: CancellationToken,
    ) -> Result<DiscoveryPeer, String> {
        if self.role != agent::Role::Receiver {
            return Err(OFF.into());
        }
        let _introduction = state.discovery_sessions.introducing(session)?;
        let request = agent::CoordinatorRequest::Introduce {
            role: self.role,
            session: session.to_owned(),
            grant: agent::GrantDto::from_grant(grant),
        };
        let reply = self
            .coordinator_call(&request, Duration::from_secs(15))
            .await?;
        if stop.is_cancelled() {
            return Err(STALE.into());
        }
        let (introduction, seed_id, seed_udp_addr, seed_tcp_addr, hash) = match reply {
            agent::CoordinatorReply::Introduction {
                introduction,
                seed_id,
                seed_udp_addr,
                seed_tcp_addr,
                hash,
            } => (
                introduction,
                agent::parse_identity(&seed_id)?,
                agent::parse_addr(&seed_udp_addr)?,
                agent::parse_addr(&seed_tcp_addr)?,
                hash,
            ),
            agent::CoordinatorReply::Error { error } => return Err(error),
            _ => return Err(FAILED.into()),
        };
        let mut hash_bytes = [0u8; 20];
        hex::decode_to_slice(&hash, &mut hash_bytes).map_err(|_| FAILED.to_string())?;
        if hash_bytes != grant.key.hash {
            return Err(FAILED.into());
        }
        let transport = self.transport.clone().ok_or(OFF)?;
        let direct = transport.link(seed_id).ok_or(FAILED)?;
        if transport.observed(direct) != Some(seed_udp_addr) {
            return Err(FAILED.into());
        }
        let live_state = state.clone();
        let remote = self.clone();
        let session_owned = session.to_owned();
        let allowed = Arc::new(AtomicBool::new(false));
        let endpoint = seed_tcp_addr;
        let key = grant.key;
        let stop_for_dial = stop.clone();
        let transport_for_dial = transport.clone();
        let state_for_dial = live_state.clone();
        let remote_for_dial = remote.clone();
        let allowed_for_dial = allowed.clone();
        let peer = DiscoveryPeer::new(
            session.to_owned(),
            key.hash,
            endpoint,
            stop,
            move |addr| {
                if !remote_for_dial.live()
                    || addr != endpoint
                    || stop_for_dial.is_cancelled()
                    || !allowed_for_dial.load(Ordering::Acquire)
                    || transport_for_dial.observed(direct) != Some(seed_udp_addr)
                {
                    return false;
                }
                let local = state_for_dial.discovery.local();
                local.settings.find
                    && !local.suspended
                    && local.cache.valid(grant, remote_for_dial.now())
            },
            move |raw| key.valid_info(raw),
        )
        .with_eligibility(move || {
            let remote = remote.clone();
            let state = live_state.clone();
            let transport = transport.clone();
            let allowed = allowed.clone();
            let session = session_owned.clone();
            async move {
                let ok = remote
                    .eligible(
                        &state,
                        &session,
                        introduction,
                        grant,
                        key,
                        seed_id,
                        seed_udp_addr,
                        endpoint,
                        direct,
                        &transport,
                    )
                    .await;
                allowed.store(ok, Ordering::Release);
                ok
            }
        });
        Ok(peer)
    }
}

pub struct RemoteAttachment {
    handle: Arc<Handle>,
    stop: CancellationToken,
    state: AppState,
}

impl RemoteAttachment {
    pub fn attach(
        state: &AppState,
        role: agent::Role,
        socket: PathBuf,
        transport: Option<Transport>,
        stop: CancellationToken,
    ) -> Result<Self, String> {
        if role == agent::Role::Receiver && transport.is_none() {
            return Err(OFF.into());
        }
        let remote = Arc::new(RemoteFixture {
            role,
            live: AtomicBool::new(true),
            stop: stop.clone(),
            socket,
            transport,
        });
        let handle = Arc::new(Handle::Remote(remote));
        state.discovery.local().attach(Arc::downgrade(&handle));
        Ok(Self {
            handle,
            stop,
            state: state.clone(),
        })
    }
    pub fn live(&self) -> bool {
        self.handle.live()
    }
    pub fn close(&self) {
        if let Handle::Remote(remote) = self.handle.as_ref() {
            remote.live.store(false, Ordering::Release);
            self.stop.cancel();
        }
        self.state
            .discovery
            .local()
            .attach(std::sync::Weak::<Handle>::new());
    }
}

pub struct Fixture {
    inner: Arc<Network>,
    _handle: Arc<Handle>,
    seeder: Option<TorrentSeeder>,
    worker: JoinHandle<()>,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.inner.stop.cancel();
    }
}
impl Fixture {
    #[cfg(test)]
    pub(crate) async fn hold_transport(&self) -> impl Drop + '_ {
        self.inner.mesh.lock().await
    }

    /// Enroll a publisher, one mutual neighbor and a receiver in a closed namespace.
    pub async fn start(
        dir: &Path,
        states: [Arc<AppState>; 3],
        listener: TcpListener,
    ) -> Result<Self, String> {
        let tcp = listener.local_addr().map_err(|_| OFF)?;
        if tcp.ip() != IP
            || vtorrent_torrent::dht::dht_enabled()
            || vtorrent_torrent::tracker::private_targets_allowed()
            || states.iter().enumerate().any(|(i, s)| {
                !s.public_testnet
                    || s.discovery.network().is_ok()
                    || states[..i]
                        .iter()
                        .any(|a| Arc::ptr_eq(&a.discovery, &s.discovery))
            })
        {
            return Err(OFF.into());
        }
        let registry = states[0].torrent_seeder.read().await.clone().ok_or(OFF)?;
        let peers = [
            Peer::start(dir, 0).await?,
            Peer::start(dir, 1).await?,
            Peer::start(dir, 2).await?,
        ];
        let relay = &peers[1].io;
        for p in [&peers[0].io, &peers[2].io] {
            p.enroll(relay).map_err(|_| OFF)?;
            p.connect(relay.id(), relay.local_addr())
                .await
                .map_err(|_| OFF)?;
        }
        peers[0].io.enroll(&peers[2].io).map_err(|_| OFF)?;
        let seeder = TorrentSeeder::start(
            &states[0],
            listener,
            registry,
            SeederConfig {
                listen_addr: tcp,
                advertised_port: None,
                max_connections: 8,
            },
            false,
        )
        .map_err(|_| OFF)?;
        let inner = Arc::new(Network {
            states,
            mesh: AsyncMutex::new(Mesh {
                peers,
                last: None,
                round: 0,
            }),
            tcp,
            start: Instant::now(),
            stop: CancellationToken::new(),
            listener: seeder.listener_handle(),
        });
        let handle = Arc::new(Handle::Local(inner.clone()));
        for s in &inner.states {
            s.discovery.local().attach(Arc::downgrade(&handle));
            crate::handlers::torrent_catalog::reconcile_discovery_catalog(s).await;
        }
        let runtime = inner.clone();
        let worker = tokio::spawn(async move {
            let mut ticks = tokio::time::interval_at(runtime.start + ROUND, ROUND);
            ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    _=runtime.stop.cancelled()=>break,
                    _=ticks.tick()=>{if runtime.batch::<fn()>(None).await.is_err(){for state in &runtime.states{state.discovery.local().last_failure=Some("metadata round failed");}}}
                }
            }
            for p in &mut runtime.mesh.lock().await.peers {
                p.node.stop_discovery_fixture().await;
            }
        });
        Ok(Self {
            inner,
            _handle: handle,
            seeder: Some(seeder),
            worker,
        })
    }
    /// Drive a scheduled fixture round. Calls within the same minute are ignored.
    pub async fn round(&self) -> Result<(), String> {
        self.inner.batch::<fn()>(None).await
    }
    pub async fn round_observed<F: FnOnce()>(&self, ready: F) -> Result<(), String> {
        self.inner.batch(Some(ready)).await
    }
    pub fn expire_receiver_cache(&self) {
        self.inner.states[2]
            .discovery
            .local()
            .cache
            .reconcile(&[], true);
    }
    pub async fn shutdown(mut self) {
        self.inner.stop.cancel();
        for s in &self.inner.states {
            s.discovery.shutdown().await;
        }
        let _ = (&mut self.worker).await;
        if let Some(seeder) = self.seeder.take() {
            seeder.stop(&self.inner.states[0]).await;
        }
    }
}

pub(super) fn rate(state: &AppState, inbound: bool, settings: Settings) -> u64 {
    let limit = if inbound {
        state.torrent_limits.download_rate()
    } else {
        state.torrent_limits.upload_rate()
    };
    let cap = u64::from(settings.kib) * 1024;
    if limit == 0 {
        cap
    } else {
        cap.min(limit)
    }
}
pub(super) fn charge(s: &AppState, inbound: bool, batch: bool, n: usize) -> Result<(), String> {
    charge_locked(s, &mut s.discovery.local(), inbound, batch, n)
}

fn charge_locked(
    s: &AppState,
    l: &mut Local,
    inbound: bool,
    batch: bool,
    n: usize,
) -> Result<(), String> {
    let i = inbound as usize;
    let r = rate(s, inbound, l.settings);
    if !l.rates[i].take(Instant::now(), r, batch, n as u64) {
        l.drops += 1;
        l.last_failure = Some("rate limit");
        return Err(FAILED.into());
    }
    l.bytes[i] += n as u64;
    Ok(())
}
impl Network {
    pub fn live(&self) -> bool {
        !self.stop.is_cancelled() && !self.listener.is_finished()
    }
    pub fn publisher(&self, s: &Service) -> bool {
        std::ptr::eq(s, self.states[0].discovery.as_ref())
    }
    pub fn receiver(&self, s: &Service) -> bool {
        std::ptr::eq(s, self.states[2].discovery.as_ref())
    }
    pub fn now(&self) -> u64 {
        self.start.elapsed().as_secs()
    }
    fn generations(&self) -> [u64; 3] {
        self.states
            .each_ref()
            .map(|s| s.discovery.local().generation)
    }
    fn enabled(&self, versions: [u64; 3]) -> bool {
        self.live()
            && self.states.iter().enumerate().all(|(i, s)| {
                let l = s.discovery.local();
                !l.suspended
                    && l.generation == versions[i]
                    && [l.settings.share, l.settings.help, l.settings.find][i]
            })
    }
    async fn packet(
        &self,
        m: &mut Mesh,
        from: usize,
        to: usize,
        bytes: &[u8],
        approvals: &[agent::ConsentDto],
    ) -> Result<(Link, Vec<u8>), String> {
        let source = &m.peers[from].io;
        let dest = &m.peers[to].io;
        let outbound = source.link(dest.id()).ok_or(FAILED)?;
        let inbound = dest.link(source.id()).ok_or(FAILED)?;
        if from == 0 {
            agent_send_frame(
                &self.states[0],
                agent::Role::Publisher,
                source,
                outbound,
                bytes,
                approvals,
            )
            .await?;
        } else {
            charge(
                &self.states[from],
                false,
                bytes.starts_with(TAG),
                bytes.len(),
            )?;
            source.send(outbound, bytes).await.map_err(|_| FAILED)?;
        }
        let data = receive(&self.states[to], &mut m.peers[to].inbox, inbound, bytes).await?;
        if m.peers[to].io.observed(inbound).is_none() {
            return Err(FAILED.into());
        }
        Ok((Link(inbound.0, inbound.1), data))
    }
    async fn batch<F: FnOnce()>(&self, ready: Option<F>) -> Result<(), String> {
        let mut m = self.mesh.lock().await;
        let versions = self.generations();
        if !self.enabled(versions)
            || m.last
                .is_some_and(|t| t.duration_since(self.start).as_secs() / 60 == self.now() / 60)
        {
            return Ok(());
        }
        m.last = Some(Instant::now());
        m.round += 1;
        let round = m.round;
        let mut capacity = usize::MAX;
        for (i, s) in self.states.iter().enumerate() {
            let settings = s.discovery.local().settings;
            for inbound in [true, false] {
                if (i == 0 && inbound) || (i == 2 && !inbound) {
                    continue;
                }
                capacity = capacity.min(rate(s, inbound, settings) as usize * 3);
            }
        }
        let (mut records, approvals): (Vec<_>, Vec<_>) =
            approved_records(&self.states[0], capacity)
                .await
                .into_iter()
                .unzip();
        if records.is_empty() {
            return Ok(());
        }
        if let Some(ready) = ready {
            ready();
        }
        for i in 0..2 {
            if records.is_empty() {
                return Ok(());
            }
            let dest = &m.peers[i + 1].io;
            let Route(id, g) = dest.link(m.peers[i].io.id()).ok_or(FAILED)?;
            let mut rx = Receiver::new(Link(id, g), round, Instant::now());
            let packets = frames(round, &records);
            timeout(WINDOW, async {
                for p in packets {
                    let src = &self.states[i];
                    let dst = &self.states[i + 1];
                    let r = rate(src, false, src.discovery.local().settings).min(rate(
                        dst,
                        true,
                        dst.discovery.local().settings,
                    ));
                    sleep(Duration::from_secs_f64(
                        p.len() as f64 * 4.0 / (3.0 * r as f64),
                    ))
                    .await;
                    if !self.enabled(versions)
                        || !agent_publisher_consents_active(&self.states[0], &approvals)?
                    {
                        return Err(STALE.to_owned());
                    }
                    let (link, data) = self.packet(&mut m, i, i + 1, &p, &approvals).await?;
                    rx.push(link, Instant::now(), &data);
                }
                Ok(())
            })
            .await
            .map_err(|_| FAILED)??;
            if !rx.done() {
                return Err(FAILED.into());
            }
            let keys = canonical(&self.states[i + 1]).await;
            records = rx
                .finish()
                .into_iter()
                .filter(|record| keys.iter().any(|k| k.matches(record)))
                .collect();
            if i == 1 && self.enabled(versions) {
                if !agent_publisher_consents_active(&self.states[0], &approvals)? {
                    return Err(STALE.into());
                }
                let l = self.states[2].discovery.local();
                if l.generation != versions[2] {
                    return Err(STALE.into());
                }
                for key in keys {
                    if records.iter().any(|r| key.matches(r)) {
                        l.cache.insert(key, self.now())
                    }
                }
            }
        }
        Ok(())
    }

    async fn control(
        &self,
        m: &mut Mesh,
        from: usize,
        to: usize,
        frame: Frame,
        until: Instant,
        approval: &agent::ConsentDto,
    ) -> Result<Message, String> {
        let Route(id, g) = m.peers[to].io.link(m.peers[from].io.id()).ok_or(FAILED)?;
        let pending = Pending {
            link: Link(id, g),
            request: frame.request,
            until,
        };
        let (link, data) = self
            .packet(m, from, to, &frame.encode(), std::slice::from_ref(approval))
            .await?;
        let reply = Frame::decode(&data).ok_or(FAILED)?;
        if !pending.matches(Instant::now(), link, reply) {
            return Err(FAILED.into());
        }
        Ok(reply.message)
    }
    async fn check(&self, grant: Grant, versions: [u64; 3]) -> Result<(), String> {
        let s = &self.states[2];
        if !s.is_wallet_unlocked().await || !canonical(s).await.contains(&grant.key) {
            return Err(STALE.into());
        }
        crate::handlers::wallet::require_vtr_holding(s, "Downloading a torrent").await?;
        if !self.enabled(versions) || !s.discovery.local().cache.valid(grant, self.now()) {
            return Err(STALE.into());
        }
        Ok(())
    }
    pub async fn introduce(
        self: &Arc<Self>,
        session: &str,
        grant: Grant,
        stop: CancellationToken,
    ) -> Result<DiscoveryPeer, String> {
        admitted(&self.mesh, |mut m, until| async move {
            let versions = self.generations();
            let key = grant.key;
            let (approval, consent) = publisher_approval(&self.states[0], key).await?;
            self.check(grant, versions).await?;
            let [seed, relay, down] = m.peers.each_ref().map(|p| p.io.clone());
            let request = Request {
                listing: key.tx,
                nonce: rand::random(),
            };
            let frame = |message| Frame { request, message };
            if !m.peers[2].budget.admit(Instant::now(), relay.id(), request) {
                return Err(FAILED.into());
            }
            let _introduction = self.states[2].discovery_sessions.introducing(session)?;
            let direct = while_consented(&consent, async {
                if self
                    .control(&mut m, 2, 1, frame(Message::Request), until, &approval)
                    .await?
                    != Message::Request
                {
                    return Err(FAILED.into());
                }
                if !m.peers[1].budget.admit(Instant::now(), down.id(), request)
                    || !canonical(&self.states[1]).await.contains(&key)
                    || consent.is_cancelled()
                    || !self.enabled(versions)
                {
                    return Err(FAILED.into());
                }
                let Message::Forward(requester) = self
                    .control(
                        &mut m,
                        1,
                        0,
                        frame(Message::Forward(down.id())),
                        until,
                        &approval,
                    )
                    .await?
                else {
                    return Err(FAILED.into());
                };
                if requester != down.id()
                    || !m.peers[0].budget.admit(Instant::now(), relay.id(), request)
                    || !canonical(&self.states[0]).await.contains(&key)
                {
                    return Err(FAILED.into());
                }
                if consent.is_cancelled() || !self.enabled(versions) {
                    return Err(STALE.into());
                }
                let candidate = Message::Candidate(seed.id(), seed.local_addr());
                let offer = self
                    .control(&mut m, 0, 1, frame(candidate), until, &approval)
                    .await?;
                if offer != candidate
                    || relay.observed(relay.link(seed.id()).ok_or(FAILED)?)
                        != Some(seed.local_addr())
                    || consent.is_cancelled()
                    || !self.enabled(versions)
                {
                    return Err(FAILED.into());
                }
                if self
                    .control(&mut m, 1, 2, frame(offer), until, &approval)
                    .await?
                    != candidate
                {
                    return Err(FAILED.into());
                }
                self.check(grant, versions).await?;
                if consent.is_cancelled() {
                    return Err(STALE.into());
                }
                let direct = match down.link(seed.id()) {
                    Some(link) => link,
                    None => down
                        .connect(seed.id(), seed.local_addr())
                        .await
                        .map_err(|_| FAILED)?,
                };
                if consent.is_cancelled() || !self.enabled(versions) {
                    return Err(STALE.into());
                }
                let nonce = rand::random();
                let challenge = Message::Challenge(nonce);
                if self
                    .control(&mut m, 2, 0, frame(challenge), until, &approval)
                    .await?
                    != challenge
                    || seed.link(requester).is_none()
                    || !seed_record(&self.states[0], key)
                        .await
                        .is_some_and(|(s, _, _)| s.enabled && s.session_id == approval.session_id)
                    || consent.is_cancelled()
                    || !self.enabled(versions)
                {
                    return Err(STALE.into());
                }
                let confirm = Message::Confirm(nonce, self.tcp.port());
                if self
                    .control(&mut m, 0, 2, frame(confirm), until, &approval)
                    .await?
                    != confirm
                    || down.observed(direct) != Some(seed.local_addr())
                    || self.tcp.ip() != seed.local_addr().ip()
                {
                    return Err(FAILED.into());
                }
                self.check(grant, versions).await?;
                if consent.is_cancelled() || Instant::now() >= until {
                    return Err(FAILED.into());
                }
                Ok(direct)
            })
            .await?;
            let weak = Arc::downgrade(self);
            let runtime = weak.clone();
            let id = session.to_owned();
            Ok(DiscoveryPeer::new(
                session.into(),
                key.hash,
                self.tcp,
                stop,
                move |addr| {
                    weak.upgrade().is_some_and(|f| {
                        f.live()
                            && addr == f.tcp
                            && !consent.is_cancelled()
                            && down.observed(direct) == Some(seed.local_addr())
                            && f.states[2].discovery.local().cache.valid(grant, f.now())
                    })
                },
                move |raw| key.valid_info(raw),
            )
            .with_eligibility(move || {
                let network = runtime.upgrade();
                let id = id.clone();
                async move {
                    let Some(f) = network else { return false };
                    if f.check(grant, versions).await.is_err() {
                        return false;
                    }
                    let sessions = f.states[2].torrent_sessions.read().await;
                    sessions.get_session(&id).is_ok_and(|s| {
                        s.metainfo.info_hash == key.hash
                            && !s.metainfo.is_private
                            && s.metainfo.all_trackers().is_empty()
                    })
                }
            }))
        })
        .await
    }
}

pub async fn agent_send_frame(
    state: &AppState,
    role: agent::Role,
    transport: &Transport,
    link: Route,
    bytes: &[u8],
    consents: &[agent::ConsentDto],
) -> Result<(), String> {
    dispatch(state, role, bytes, consents, async {
        transport.send(link, bytes).await.map_err(|_| FAILED.into())
    })
    .await
}

async fn dispatch(
    state: &AppState,
    role: agent::Role,
    bytes: &[u8],
    consents: &[agent::ConsentDto],
    send: impl Future<Output = Result<(), String>>,
) -> Result<(), String> {
    if role == agent::Role::Receiver {
        if !consents.is_empty()
            || !matches!(
                Frame::decode(bytes).map(|f| f.message),
                Some(Message::Request | Message::Challenge(_))
            )
        {
            return Err(STALE.into());
        }
        charge(state, false, false, bytes.len())?;
        return send.await;
    }
    if !(1..=16).contains(&consents.len()) {
        return Err(STALE.into());
    }
    let keys = consents
        .iter()
        .map(|c| c.key.to_key())
        .collect::<Result<Vec<_>, _>>()?;
    let batch = bytes.starts_with(TAG);
    let bound = if batch {
        batches::wire::matches_slot(bytes, &keys)
    } else {
        keys.len() == 1
            && Frame::decode(bytes).is_some_and(|f| {
                f.request.listing == keys[0].tx
                    && matches!(f.message, Message::Candidate(..) | Message::Confirm(..))
            })
    };
    if !bound {
        return Err(STALE.into());
    }
    let mut revoked = {
        let mut local = state.discovery.local();
        if !local.settings.share || local.suspended {
            return Err(STALE.into());
        }
        let mut revoked = Vec::with_capacity(keys.len());
        for (expected, key) in consents.iter().zip(keys) {
            let approval = active_approval(&local, expected, key).ok_or(STALE)?;
            revoked.push(Box::pin(approval.stop.clone().cancelled_owned()));
        }
        charge_locked(state, &mut local, false, batch, bytes.len())?;
        revoked
    };
    let mut send = std::pin::pin!(send);
    poll_fn(|cx| {
        // Serialize each nonblocking UDP poll with withdrawal, never the wait for writability.
        let _local = state.discovery.local();
        if revoked
            .iter_mut()
            .any(|stop| stop.as_mut().poll(cx).is_ready())
        {
            return Poll::Ready(Err(STALE.into()));
        }
        send.as_mut().poll(cx)
    })
    .await
}

pub async fn agent_receive_frame(
    state: &AppState,
    inbox: &AsyncMutex<Inbox>,
    expected: Route,
    bytes: &[u8],
    wait: Duration,
    disconnected: impl Future,
) -> Result<Vec<u8>, String> {
    tokio::select! {
        biased;
        _ = disconnected => Err(FAILED.into()),
        _ = sleep(wait) => Err(FAILED.into()),
        frame = async {
            let mut inbox = inbox.lock().await;
            receive(state, &mut inbox, expected, bytes).await
        } => frame,
    }
}

pub(super) fn capture_approval(state: &AppState, key: Key) -> Option<(agent::ConsentDto, CancellationToken)> {
    let local = state.discovery.local();
    if !local.settings.share || local.suspended {
        return None;
    }
    let (session_id, consent) = local.consent.iter().find(|(_, c)| c.active(key))?;
    Some((
        agent::ConsentDto {
            key: agent::KeyDto::from_key(key),
            session_id: session_id.clone(),
            activation: consent.activation,
        },
        consent.stop.clone(),
    ))
}

pub(super) async fn publisher_approval(
    state: &AppState,
    key: Key,
) -> Result<(agent::ConsentDto, CancellationToken), String> {
    let (expected, stop) = capture_approval(state, key).ok_or(STALE)?;
    let (row, _, _) = seed_record(state, key).await.ok_or(STALE)?;
    if !row.enabled || row.session_id != expected.session_id || stop.is_cancelled() {
        return Err(STALE.into());
    }
    Ok((expected, stop))
}

pub async fn agent_publisher_records(
    state: &AppState,
    capacity: usize,
    _now: u64,
) -> Result<Vec<agent::RecordEntry>, String> {
    Ok(approved_records(state, capacity)
        .await
        .into_iter()
        .map(|(record, consent)| agent::RecordEntry {
            record: agent::RecordDto::from_record(&record),
            consent,
        })
        .collect())
}

pub(super) async fn approved_records(
    state: &AppState,
    mut capacity: usize,
) -> Vec<(Record, agent::ConsentDto)> {
    let mut records = Vec::new();
    for key in canonical(state).await {
        if records.len() == 16 {
            break;
        }
        let Some((consent, stop)) = capture_approval(state, key) else {
            continue;
        };
        let Some((row, record, _)) = seed_record(state, key).await else {
            continue;
        };
        if row.session_id == consent.session_id
            && !stop.is_cancelled()
            && fits(&mut capacity, record.raw.len())
        {
            records.push((record, consent));
        }
    }
    records
}

pub(super) fn active_approval<'a>(
    local: &'a Local,
    expected: &agent::ConsentDto,
    key: Key,
) -> Option<&'a Consent> {
    local
        .consent
        .get(&expected.session_id)
        .filter(|c| c.active(key) && c.activation == expected.activation)
}

pub(super) fn approval_active(local: &Local, expected: &agent::ConsentDto) -> bool {
    expected
        .key
        .to_key()
        .ok()
        .and_then(|key| active_approval(local, expected, key))
        .is_some()
}

pub fn agent_publisher_consents_active(
    state: &AppState,
    consents: &[agent::ConsentDto],
) -> Result<bool, String> {
    let local = state.discovery.local();
    for expected in consents {
        if active_approval(&local, expected, expected.key.to_key()?).is_none() {
            return Ok(false);
        }
    }
    Ok(!consents.is_empty())
}

pub async fn agent_publisher_consent_for(
    state: &AppState,
    key: agent::KeyDto,
) -> Result<agent::ConsentDto, String> {
    Ok(publisher_approval(state, key.to_key()?).await?.0)
}

pub async fn agent_insert_verified(
    state: &AppState,
    records: &[agent::RecordDto],
    now: u64,
    expected_generation: u64,
) -> Result<usize, String> {
    let records: Vec<Record> = records
        .iter()
        .map(agent::RecordDto::to_record)
        .collect::<Result<_, _>>()?;
    let keys = canonical(state).await;
    let local = state.discovery.local();
    if local.generation != expected_generation || local.suspended || !local.settings.find {
        return Err(STALE.into());
    }
    let mut count = 0;
    for key in keys {
        if records.iter().any(|record| key.matches(record)) {
            local.cache.insert(key, now);
            count += 1;
        }
    }
    Ok(count)
}

pub async fn agent_receiver_check(
    state: &AppState,
    grant: agent::GrantDto,
    expected_generation: u64,
    session: &str,
    now: u64,
) -> Result<(), String> {
    let grant = grant.to_grant()?;
    if !state.discovery_sessions.active(session) {
        return Err(STALE.into());
    }
    {
        let sessions = state.torrent_sessions.read().await;
        if !sessions.get_session(session).is_ok_and(|row| {
            row.metainfo.info_hash == grant.key.hash
                && !row.metainfo.is_private
                && row.metainfo.all_trackers().is_empty()
        }) {
            return Err(STALE.into());
        }
    }
    if !state.is_wallet_unlocked().await || !canonical(state).await.contains(&grant.key) {
        return Err(STALE.into());
    }
    crate::handlers::wallet::require_vtr_holding(state, "Downloading a torrent").await?;
    let local = state.discovery.local();
    if local.generation != expected_generation
        || local.suspended
        || !local.settings.find
        || !local.cache.valid(grant, now)
    {
        return Err(STALE.into());
    }
    Ok(())
}

pub fn agent_receiver_cache_valid(
    state: &AppState,
    grant: agent::GrantDto,
    now: u64,
) -> Result<bool, String> {
    let grant = grant.to_grant()?;
    Ok(state.discovery.local().cache.valid(grant, now))
}

pub async fn agent_canonical_has(state: &AppState, key: agent::KeyDto) -> Result<bool, String> {
    let key = key.to_key()?;
    Ok(canonical(state).await.contains(&key))
}

pub fn agent_expire_cache(state: &AppState) {
    state.discovery.local().cache.reconcile(&[], true);
}
