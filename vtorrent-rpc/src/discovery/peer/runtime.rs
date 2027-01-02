use super::config::{
    read_enrollment, write_identity, Enrollment, PeerBootstrap, PeerIdentity, PeerMetrics,
};
use crate::discovery::fixture;
use crate::state::AppState;
use std::{
    collections::HashSet,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, Weak,
    },
    time::Duration,
};
use tokio::{
    task::JoinHandle,
    time::{sleep, timeout, Instant},
};
use tokio_util::sync::CancellationToken;
use vtorrent_node::node::discovery::{Inbox, Transport};

const STALE: &str = "Discovery authorization expired";

#[derive(Clone, Copy, Debug)]
pub struct PeerTiming {
    pub round: Duration,
    pub window: Duration,
    pub recheck: Duration,
    pub confirmed: Duration,
}

impl Default for PeerTiming {
    fn default() -> Self {
        Self {
            round: Duration::from_secs(60),
            window: Duration::from_secs(5),
            recheck: Duration::from_secs(5),
            confirmed: Duration::from_secs(600),
        }
    }
}

pub struct PeerRuntime {
    pub(super) state: Arc<AppState>,
    pub(super) transport: Transport,
    pub(super) enrollment: Enrollment,
    pub(super) topology: super::config::Topology,
    pub(super) timing: PeerTiming,
    pub(super) stop: CancellationToken,
    pub(super) metrics: Mutex<PeerMetrics>,
    pub(super) barrier_dir: Option<PathBuf>,
    pub(super) intro: Mutex<super::introduction::IntroState>,
    pub(super) admit: tokio::sync::Mutex<()>,
    pub(super) tcp_addr: Option<SocketAddr>,
    pub(super) listener: Mutex<Option<tokio::task::AbortHandle>>,
    start: Instant,
    live: AtomicBool,
}

#[derive(Default)]
struct AttachmentTasks {
    actor: Option<JoinHandle<()>>,
    connector: Option<JoinHandle<()>>,
}

pub struct PeerAttachment {
    state: Arc<AppState>,
    pub(super) runtime: Arc<PeerRuntime>,
    _handle: Arc<fixture::Handle>,
    stop: CancellationToken,
    tasks: Mutex<AttachmentTasks>,
}

impl Drop for PeerAttachment {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

impl PeerAttachment {
    pub fn watch_listener(&self, handle: tokio::task::AbortHandle) {
        *self.runtime.listener.lock().unwrap() = Some(handle);
    }

    pub async fn close(&self) {
        self.stop.cancel();
        self.runtime.live.store(false, Ordering::Release);
        let (actor, connector) = {
            let mut tasks = self.tasks.lock().unwrap();
            (tasks.actor.take(), tasks.connector.take())
        };
        if let Some(mut actor) = actor {
            if timeout(Duration::from_secs(5), &mut actor).await.is_err() {
                actor.abort();
                let _ = actor.await;
            }
        }
        if let Some(mut connector) = connector {
            if timeout(Duration::from_secs(5), &mut connector)
                .await
                .is_err()
            {
                connector.abort();
                let _ = connector.await;
            }
        }
        self.runtime.transport.clear_inbound_hooks();
        self.state
            .discovery
            .local()
            .attach(Weak::<fixture::Handle>::new());
    }
}

impl PeerRuntime {
    pub async fn start(
        state: Arc<AppState>,
        transport: Transport,
        inbox: Inbox,
        bootstrap: PeerBootstrap,
        tcp_addr: Option<SocketAddr>,
        stop: CancellationToken,
    ) -> Result<PeerAttachment, String> {
        Self::start_with_timing(
            state,
            transport,
            inbox,
            bootstrap,
            tcp_addr,
            stop,
            PeerTiming::default(),
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn start_with_timing(
        state: Arc<AppState>,
        transport: Transport,
        inbox: Inbox,
        bootstrap: PeerBootstrap,
        tcp_addr: Option<SocketAddr>,
        stop: CancellationToken,
        timing: PeerTiming,
    ) -> Result<PeerAttachment, String> {
        if timing.round.is_zero() || timing.window.is_zero() || timing.recheck.is_zero() {
            return Err("invalid discovery timing".into());
        }
        let identity = PeerIdentity {
            node_id: hex::encode(transport.id()),
            udp_addr: transport.local_addr(),
            tcp_addr,
        };
        write_identity(&bootstrap.identity_file, &identity)?;
        let enrollment = loop {
            if stop.is_cancelled() {
                return Err(STALE.into());
            }
            if bootstrap
                .enrollment_file
                .try_exists()
                .map_err(|_| "fixture enrollment is unavailable".to_string())?
            {
                let enrollment = read_enrollment(&bootstrap.enrollment_file)?;
                enrollment.validate(&identity.node_id, identity.udp_addr)?;
                break enrollment;
            }
            tokio::select! {
                _ = stop.cancelled() => return Err(STALE.into()),
                _ = sleep(Duration::from_millis(20)) => {}
            }
        };
        for peer in &enrollment.peers {
            let mut id = [0u8; 32];
            hex::decode_to_slice(&peer.node_id, &mut id)
                .map_err(|_| "invalid peer identity".to_string())?;
            transport
                .enroll_remote(id, peer.udp_addr)
                .map_err(|error| error.to_string())?;
        }
        let topology = enrollment.topology.clone();
        let runtime = Arc::new(Self {
            state,
            transport,
            enrollment,
            topology,
            timing,
            stop: stop.clone(),
            metrics: Mutex::new(PeerMetrics::default()),
            barrier_dir: bootstrap.barrier_dir,
            intro: Mutex::new(super::introduction::IntroState::default()),
            admit: tokio::sync::Mutex::new(()),
            tcp_addr,
            listener: Mutex::new(None),
            start: Instant::now(),
            live: AtomicBool::new(true),
        });
        let handle = Arc::new(fixture::Handle::Peer(runtime.clone()));
        runtime
            .state
            .discovery
            .local()
            .attach(Arc::downgrade(&handle));
        let weak = Arc::downgrade(&runtime);
        let charge_weak = weak.clone();
        runtime.transport.set_inbound_hooks(
            Arc::new(move |metadata, bytes| {
                let Some(runtime) = charge_weak.upgrade() else {
                    return true;
                };
                if runtime.stop.is_cancelled() {
                    return true;
                }
                fixture::charge(&runtime.state, true, metadata, bytes).is_ok()
            }),
            Arc::new(move |failure| {
                if let Some(runtime) = weak.upgrade() {
                    if runtime.live() {
                        runtime.note_drop(failure);
                    }
                }
            }),
        );
        let connector_runtime = runtime.clone();
        let connector = tokio::spawn(async move {
            connector_runtime.connect_initial().await;
        });
        let actor_runtime = runtime.clone();
        let actor = tokio::spawn(async move {
            actor_runtime.run_actor(inbox).await;
        });
        Ok(PeerAttachment {
            state: runtime.state.clone(),
            runtime,
            _handle: handle,
            stop,
            tasks: Mutex::new(AttachmentTasks {
                actor: Some(actor),
                connector: Some(connector),
            }),
        })
    }

    pub fn live(&self) -> bool {
        self.live.load(Ordering::Acquire) && !self.stop.is_cancelled()
    }

    pub fn now(&self) -> u64 {
        self.start.elapsed().as_secs()
    }

    pub fn stop_token(&self) -> CancellationToken {
        self.stop.clone()
    }

    pub fn owns(&self, state: &AppState) -> bool {
        Arc::ptr_eq(&self.state.discovery, &state.discovery)
    }

    pub(super) fn listener_live(&self) -> bool {
        if self.tcp_addr.is_none() {
            return false;
        }
        self.listener
            .lock()
            .unwrap()
            .as_ref()
            .is_none_or(|handle| !handle.is_finished())
    }

    pub fn metrics(&self) -> PeerMetrics {
        let mut metrics = self.metrics.lock().unwrap().clone();
        metrics.links = self
            .enrollment
            .peers
            .iter()
            .filter_map(|peer| {
                let mut id = [0u8; 32];
                hex::decode_to_slice(&peer.node_id, &mut id).ok()?;
                self.transport.link(id)?;
                Some(peer.node_id.clone())
            })
            .collect();
        let (pending, confirmed) = self.intro.lock().unwrap().counts();
        metrics.pending_introductions = pending;
        metrics.confirmed_introductions = confirmed;
        metrics
    }

    pub(super) fn note_drop(&self, failure: &'static str) {
        let mut local = self.state.discovery.local();
        local.drops += 1;
        local.last_failure = Some(failure);
    }

    pub(super) fn update_metrics(&self, update: impl FnOnce(&mut PeerMetrics)) {
        update(&mut self.metrics.lock().unwrap());
    }

    pub(super) fn peer_id(value: &str) -> Option<[u8; 32]> {
        let mut id = [0u8; 32];
        hex::decode_to_slice(value, &mut id).ok()?;
        Some(id)
    }

    async fn connect_initial(self: Arc<Self>) {
        let mut pending: HashSet<[u8; 32]> = self
            .topology
            .initial_links
            .iter()
            .filter_map(|id| Self::peer_id(id))
            .collect();
        while !pending.is_empty() && !self.stop.is_cancelled() {
            for id in pending.clone() {
                if self.transport.link(id).is_some() {
                    pending.remove(&id);
                    continue;
                }
                let Some(peer) = self.enrollment.peers.iter().find(|peer| {
                    let mut known = [0u8; 32];
                    hex::decode_to_slice(&peer.node_id, &mut known).ok();
                    known == id
                }) else {
                    pending.remove(&id);
                    continue;
                };
                let connect = self.transport.connect(id, peer.udp_addr);
                tokio::select! {
                    _ = self.stop.cancelled() => return,
                    result = connect => {
                        if result.is_ok() {
                            pending.remove(&id);
                        }
                    }
                }
            }
            if !pending.is_empty() {
                tokio::select! {
                    _ = self.stop.cancelled() => return,
                    _ = sleep(Duration::from_millis(40)) => {}
                }
            }
        }
    }

    async fn run_actor(self: Arc<Self>, mut inbox: Inbox) {
        let mut metadata = super::metadata::MetadataState::default();
        let mut metadata_forwards = tokio::task::JoinSet::new();
        let mut intro_tasks = tokio::task::JoinSet::new();
        loop {
            if self.stop.is_cancelled() {
                break;
            }
            let now = Instant::now();
            super::introduction::expire(&self, now);
            super::metadata::expire(&self, &mut metadata, now);
            super::metadata::poll(&self, &mut metadata, now).await;
            if self.stop.is_cancelled() {
                break;
            }
            let next = super::metadata::next_deadline(&self, &metadata, now, self.timing);
            tokio::select! {
                biased;
                _ = self.stop.cancelled() => break,
                Some(_) = metadata_forwards.join_next(), if !metadata_forwards.is_empty() => {}
                Some(_) = intro_tasks.join_next(), if !intro_tasks.is_empty() => {}
                _ = tokio::time::sleep_until(next) => {}
                frame = inbox.recv() => {
                    match frame {
                        Some((route, bytes)) => {
                            let now = Instant::now();
                            if bytes.starts_with(super::metadata::TAG) {
                                super::metadata::handle_inbox(&self, &mut metadata, &mut metadata_forwards, route, bytes, now).await;
                            } else if bytes.starts_with(b"LAB1") {
                                super::introduction::handle_inbox(&self, &mut intro_tasks, route, bytes, now).await;
                            } else {
                                self.note_drop("stale frame");
                            }
                        }
                        None => break,
                    }
                }
            }
        }
        metadata_forwards.abort_all();
        intro_tasks.abort_all();
        while metadata_forwards.join_next().await.is_some() {}
        while intro_tasks.join_next().await.is_some() {}
    }
}

pub(super) async fn fixture_barrier(
    dir: Option<&Path>,
    name: &str,
    active: impl Fn() -> bool,
    stop: &CancellationToken,
    until: Instant,
) -> Result<bool, String> {
    let Some(dir) = dir else { return Ok(true) };
    let arm = dir.join(format!("{name}.arm"));
    if !arm.is_file() {
        return Ok(true);
    }
    let waiting = dir.join(format!("{name}.waiting"));
    let release = dir.join(format!("{name}.release"));
    let _ = std::fs::write(&waiting, b"waiting");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&waiting, std::fs::Permissions::from_mode(0o600));
    }
    loop {
        if stop.is_cancelled() {
            let _ = std::fs::remove_file(&arm);
            return Ok(false);
        }
        if !active() {
            let _ = std::fs::remove_file(&arm);
            return Ok(false);
        }
        if release.is_file() {
            let _ = std::fs::remove_file(&arm);
            let _ = std::fs::remove_file(&waiting);
            return Ok(true);
        }
        if Instant::now() >= until {
            let _ = std::fs::remove_file(&arm);
            return Ok(false);
        }
        tokio::select! {
            _ = stop.cancelled() => {
                let _ = std::fs::remove_file(&arm);
                return Ok(false);
            }
            _ = sleep(Duration::from_millis(20)) => {}
        }
    }
}
