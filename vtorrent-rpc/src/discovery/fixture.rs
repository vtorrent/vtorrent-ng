use super::batches::wire::{fits, TAG};
use super::*;
use crate::services::TorrentSeeder;
use std::{
    net::{Ipv4Addr, SocketAddr},
    path::Path,
};
use tokio::{
    net::{TcpListener, UdpSocket},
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
    let work = admitted(&lock, |_| {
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

async fn admitted<'a, T, R, F: std::future::Future<Output = Result<R, String>>>(
    lock: &'a AsyncMutex<T>,
    work: impl FnOnce(tokio::sync::MutexGuard<'a, T>) -> F,
) -> Result<R, String> {
    let guard = lock.lock().await;
    timeout(WINDOW, work(guard))
        .await
        .map_err(|_| "Introduction timed out")?
}

async fn while_consented<T>(
    consent: &CancellationToken,
    work: impl std::future::Future<Output = Result<T, String>>,
) -> Result<T, String> {
    tokio::select! {biased; _=consent.cancelled()=>Err(STALE.into()),result=work=>result}
}

async fn receive(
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
pub struct Fixture {
    inner: Arc<Network>,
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
        for s in &inner.states {
            s.discovery.local().attach(Arc::downgrade(&inner));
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

fn rate(state: &AppState, inbound: bool, settings: Settings) -> u64 {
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
fn charge(s: &AppState, inbound: bool, batch: bool, n: usize) -> Result<(), String> {
    let mut l = s.discovery.local();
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
        batch: bool,
    ) -> Result<(Link, Vec<u8>), String> {
        let source = &m.peers[from].io;
        let dest = &m.peers[to].io;
        let outbound = source.link(dest.id()).ok_or(FAILED)?;
        let inbound = dest.link(source.id()).ok_or(FAILED)?;
        charge(&self.states[from], false, batch, bytes.len())?;
        source.send(outbound, bytes).await.map_err(|_| FAILED)?;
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
        let mut records = vec![];
        let mut tokens = vec![];
        for key in canonical(&self.states[0]).await {
            if records.len() == 16 {
                break;
            }
            let Some((row, record, _)) = seed_record(&self.states[0], key).await else {
                continue;
            };
            let l = self.states[0].discovery.local();
            let Some((k, token)) = l.consent.get(&row.session_id) else {
                continue;
            };
            if *k != key || token.is_cancelled() {
                continue;
            }
            if fits(&mut capacity, record.raw.len()) {
                records.push(record);
                tokens.push(token.clone())
            }
        }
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
                    if !self.enabled(versions) || tokens.iter().any(CancellationToken::is_cancelled)
                    {
                        return Err(STALE.to_owned());
                    }
                    let (link, data) = self.packet(&mut m, i, i + 1, &p, true).await?;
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
    ) -> Result<Message, String> {
        let Route(id, g) = m.peers[to].io.link(m.peers[from].io.id()).ok_or(FAILED)?;
        let pending = Pending {
            link: Link(id, g),
            request: frame.request,
            until,
        };
        let (link, data) = self.packet(m, from, to, &frame.encode(), false).await?;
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
        admitted(&self.mesh, |mut m| async move {
            let until = Instant::now() + WINDOW;
            let versions = self.generations();
            self.check(grant, versions).await?;
            let [seed, relay, down] = m.peers.each_ref().map(|p| p.io.clone());
            let key = grant.key;
            let request = Request {
                listing: key.tx,
                nonce: rand::random(),
            };
            let frame = |message| Frame { request, message };
            if !m.peers[2].budget.admit(Instant::now(), relay.id(), request) {
                return Err(FAILED.into());
            }
            let _introduction = self.states[2].discovery_sessions.introducing(session)?;
            if self
                .control(&mut m, 2, 1, frame(Message::Request), until)
                .await?
                != Message::Request
            {
                return Err(FAILED.into());
            }
            if !m.peers[1].budget.admit(Instant::now(), down.id(), request)
                || !canonical(&self.states[1]).await.contains(&key)
                || !self.enabled(versions)
            {
                return Err(FAILED.into());
            }
            let Message::Forward(requester) = self
                .control(&mut m, 1, 0, frame(Message::Forward(down.id())), until)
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
            let (row, _, _) = seed_record(&self.states[0], key).await.ok_or(STALE)?;
            let (_, consent) = self.states[0]
                .discovery
                .local()
                .consent
                .get(&row.session_id)
                .cloned()
                .filter(|(k, t)| *k == key && !t.is_cancelled())
                .ok_or(STALE)?;
            if !self.enabled(versions) {
                return Err(STALE.into());
            }
            let direct = while_consented(&consent, async {
                let candidate = Message::Candidate(seed.id(), seed.local_addr());
                let offer = self.control(&mut m, 0, 1, frame(candidate), until).await?;
                if offer != candidate
                    || relay.observed(relay.link(seed.id()).ok_or(FAILED)?)
                        != Some(seed.local_addr())
                    || consent.is_cancelled()
                    || !self.enabled(versions)
                {
                    return Err(FAILED.into());
                }
                if self.control(&mut m, 1, 2, frame(offer), until).await? != candidate {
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
                if self.control(&mut m, 2, 0, frame(challenge), until).await? != challenge
                    || seed.link(requester).is_none()
                    || !seed_record(&self.states[0], key)
                        .await
                        .is_some_and(|(s, _, _)| s.enabled)
                    || consent.is_cancelled()
                    || !self.enabled(versions)
                {
                    return Err(STALE.into());
                }
                let confirm = Message::Confirm(nonce, self.tcp.port());
                if self.control(&mut m, 0, 2, frame(confirm), until).await? != confirm
                    || down.observed(direct) != Some(seed.local_addr())
                    || self.tcp.ip() != seed.local_addr().ip()
                {
                    return Err(FAILED.into());
                }
                self.check(grant, versions).await?;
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
