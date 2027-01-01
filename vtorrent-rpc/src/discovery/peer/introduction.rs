use super::super::{
    agent::ConsentDto,
    batches::cache::{canonical, Grant, Key},
    fixture,
    protocol::{Budget, Frame, Message, Request},
};
use super::config::PeerEntry;
use super::runtime::{fixture_barrier, PeerRuntime};
use crate::state::AppState;
use std::{
    collections::HashMap,
    future::{poll_fn, Future},
    net::SocketAddr,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    task::Poll,
};
use tokio::{
    sync::oneshot,
    task::JoinSet,
    time::{sleep_until, Instant},
};
use tokio_util::sync::CancellationToken;
use vtorrent_node::node::discovery::Link as Route;
use vtorrent_torrent::engine::DiscoveryPeer;

const FAILED: &str = "Discovery exchange failed";
const STALE: &str = "Discovery authorization expired";

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
struct LinkKey([u8; 32], u64);

impl LinkKey {
    fn new(route: Route) -> Self {
        Self(route.0, route.generation_raw())
    }
}

#[derive(Clone)]
struct SeedPending {
    neighbor: Route,
    consent: ConsentDto,
    key: Key,
    deadline: Instant,
}

#[derive(Clone)]
struct ConfirmedIntro {
    direct: Route,
    consent: ConsentDto,
    key: Key,
    challenge: [u8; 16],
    port: u16,
    expires: Instant,
}

#[derive(Default)]
pub(super) struct IntroState {
    candidate_wait: HashMap<(LinkKey, Request), oneshot::Sender<Frame>>,
    confirm_wait: HashMap<(LinkKey, Request), oneshot::Sender<Frame>>,
    allow_wait: HashMap<(LinkKey, Request), oneshot::Sender<Frame>>,
    seed_pending: HashMap<([u8; 32], Request), SeedPending>,
    seed_confirmed: HashMap<([u8; 32], Request), ConfirmedIntro>,
    budget: Budget,
}

impl IntroState {
    pub(super) fn counts(&self) -> (usize, usize) {
        (self.seed_pending.len(), self.seed_confirmed.len())
    }
}

#[derive(Clone, Copy)]
enum ReplyKind {
    Candidate,
    Confirm,
    Allow,
}

enum Guard {
    Relay(u64),
    Find,
    Publisher(ConsentDto),
}

fn endpoint_allowed(addr: SocketAddr) -> bool {
    #[cfg(test)]
    if addr.ip().is_loopback() {
        return true;
    }
    vtorrent_torrent::tracker::tracker_target_allowed_with(addr.ip(), false)
}

fn self_id(runtime: &PeerRuntime) -> [u8; 32] {
    runtime.transport.id()
}

fn peer_entry(runtime: &PeerRuntime, id: &[u8; 32]) -> Option<PeerEntry> {
    let id = hex::encode(id);
    runtime
        .enrollment
        .peers
        .iter()
        .find(|peer| peer.node_id.eq_ignore_ascii_case(&id))
        .cloned()
}

fn relay_allowed(runtime: &PeerRuntime, generation: u64) -> bool {
    let local = runtime.state.discovery.local();
    local.settings.help && !local.suspended && local.generation == generation
}

async fn relay_current(runtime: &PeerRuntime, key: Key, generation: u64) -> bool {
    if !relay_allowed(runtime, generation) {
        return false;
    }
    let valid = canonical(&runtime.state).await.contains(&key);
    valid && relay_allowed(runtime, generation)
}

async fn relay_key(runtime: &PeerRuntime, listing: [u8; 32]) -> Option<(Key, u64)> {
    let generation = runtime.state.discovery.generation();
    if !relay_allowed(runtime, generation) {
        return None;
    }
    let key = canonical(&runtime.state)
        .await
        .into_iter()
        .find(|key| key.tx == listing)?;
    relay_allowed(runtime, generation).then_some((key, generation))
}

pub(super) fn expire(runtime: &PeerRuntime, now: Instant) {
    let mut state = runtime.intro.lock().unwrap();
    state
        .seed_pending
        .retain(|_, pending| now < pending.deadline);
    state.seed_confirmed.retain(|_, intro| now < intro.expires);
}

fn deliver(
    map: &mut HashMap<(LinkKey, Request), oneshot::Sender<Frame>>,
    key: (LinkKey, Request),
    frame: Frame,
) -> bool {
    let Some(sender) = map.remove(&key) else {
        return false;
    };
    sender.send(frame).is_ok()
}

pub(super) async fn handle_inbox(
    runtime: &Arc<PeerRuntime>,
    tasks: &mut JoinSet<()>,
    route: Route,
    bytes: Vec<u8>,
    now: Instant,
) {
    if runtime.transport.observed(route).is_none() {
        runtime.note_drop("stale frame");
        return;
    }
    let Some(frame) = Frame::decode(&bytes) else {
        runtime.note_drop("stale frame");
        return;
    };
    let key = (LinkKey::new(route), frame.request);
    let handled = match frame.message {
        Message::Candidate(..) => {
            let mut state = runtime.intro.lock().unwrap();
            deliver(&mut state.candidate_wait, key, frame)
        }
        Message::Confirm(..) => {
            let mut state = runtime.intro.lock().unwrap();
            deliver(&mut state.confirm_wait, key, frame)
        }
        Message::Allow(..) => {
            let mut state = runtime.intro.lock().unwrap();
            deliver(&mut state.allow_wait, key, frame)
        }
        Message::Request => {
            handle_request(runtime, tasks, route, frame, now).await;
            true
        }
        Message::Forward(requester) => {
            handle_forward(runtime, route, frame, requester, now).await;
            true
        }
        Message::Challenge(nonce) => {
            handle_challenge(runtime, route, frame, nonce, now).await;
            true
        }
        Message::Recheck => {
            handle_recheck(runtime, route, frame, now).await;
            true
        }
    };
    if !handled {
        runtime.note_drop("stale frame");
    }
}

async fn send_guarded(
    runtime: &PeerRuntime,
    route: Route,
    frame: Frame,
    stop: &CancellationToken,
    guard: Guard,
) -> Result<(), String> {
    let bytes = frame.encode();
    if runtime.transport.observed(route).is_none()
        || stop.is_cancelled()
        || runtime.stop.is_cancelled()
    {
        return Err(FAILED.into());
    }
    fixture::charge(&runtime.state, false, false, bytes.len())?;
    let mut send = std::pin::pin!(runtime.transport.send(route, &bytes));
    poll_fn(|cx| {
        if stop.is_cancelled()
            || runtime.stop.is_cancelled()
            || runtime.transport.observed(route).is_none()
        {
            return Poll::Ready(Err(STALE.into()));
        }
        let local = runtime.state.discovery.local();
        let allowed = match &guard {
            Guard::Relay(generation) => {
                local.settings.help && !local.suspended && local.generation == *generation
            }
            Guard::Find => local.settings.find && !local.suspended,
            Guard::Publisher(consent) => {
                local.settings.share
                    && !local.suspended
                    && fixture::approval_active(&local, consent)
            }
        };
        if !allowed {
            return Poll::Ready(Err(STALE.into()));
        }
        match send.as_mut().poll(cx) {
            Poll::Ready(Ok(())) => Poll::Ready(Ok(())),
            Poll::Ready(Err(_)) => Poll::Ready(Err(FAILED.into())),
            Poll::Pending => Poll::Pending,
        }
    })
    .await
}

async fn send_before(
    runtime: &PeerRuntime,
    route: Route,
    frame: Frame,
    stop: &CancellationToken,
    guard: Guard,
    until: Instant,
) -> Result<(), String> {
    tokio::select! {
        biased;
        _ = stop.cancelled() => Err(STALE.into()),
        _ = sleep_until(until) => Err("Introduction timed out".into()),
        result = send_guarded(runtime, route, frame, stop, guard) => result,
    }
}

async fn publisher_ready(runtime: &PeerRuntime, key: Key) -> Result<ConsentDto, String> {
    let (consent, _stop) = fixture::publisher_approval(&runtime.state, key).await?;
    if !runtime.listener_live() || !canonical(&runtime.state).await.contains(&key) {
        return Err(STALE.into());
    }
    Ok(consent)
}

async fn wait_reply(
    rx: oneshot::Receiver<Frame>,
    until: Instant,
    stop: &CancellationToken,
) -> Result<Frame, String> {
    tokio::select! {
        biased;
        _ = stop.cancelled() => Err(STALE.into()),
        _ = sleep_until(until) => Err("Introduction timed out".into()),
        frame = rx => frame.map_err(|_| FAILED.to_string()),
    }
}

async fn await_reply(
    runtime: &PeerRuntime,
    kind: ReplyKind,
    key: (LinkKey, Request),
    rx: oneshot::Receiver<Frame>,
    until: Instant,
    stop: &CancellationToken,
) -> Result<Frame, String> {
    let result = wait_reply(rx, until, stop).await;
    let mut state = runtime.intro.lock().unwrap();
    match kind {
        ReplyKind::Candidate => state.candidate_wait.remove(&key),
        ReplyKind::Confirm => state.confirm_wait.remove(&key),
        ReplyKind::Allow => state.allow_wait.remove(&key),
    };
    result
}

async fn receiver_check(
    runtime: &PeerRuntime,
    state: &AppState,
    session: &str,
    grant: Grant,
) -> Result<(), String> {
    if !runtime.live() || !state.discovery_sessions.active(session) {
        return Err(STALE.into());
    }
    {
        let local = state.discovery.local();
        if !local.settings.find || local.suspended || !local.cache.valid(grant, runtime.now()) {
            return Err(STALE.into());
        }
    }
    if !state.is_wallet_unlocked().await || !canonical(state).await.contains(&grant.key) {
        return Err(STALE.into());
    }
    crate::handlers::wallet::require_vtr_holding(state, "Downloading a torrent")
        .await
        .map_err(|_| STALE.to_string())?;
    let sessions = state.torrent_sessions.read().await;
    if !sessions.get_session(session).is_ok_and(|s| {
        s.metainfo.info_hash == grant.key.hash
            && !s.metainfo.is_private
            && s.metainfo.all_trackers().is_empty()
    }) {
        return Err(STALE.into());
    }
    Ok(())
}

async fn handle_request(
    runtime: &Arc<PeerRuntime>,
    tasks: &mut JoinSet<()>,
    route: Route,
    frame: Frame,
    now: Instant,
) {
    let sender = hex::encode(route.0);
    let (help, suspended) = {
        let local = runtime.state.discovery.local();
        (local.settings.help, local.suspended)
    };
    if !help || suspended || runtime.topology.introduce_from.as_deref() != Some(sender.as_str()) {
        runtime.note_drop("stale frame");
        return;
    }
    let Some(target_id) = runtime.topology.introduce_to.as_deref() else {
        runtime.note_drop("stale frame");
        return;
    };
    let Some(target_peer) = PeerRuntime::peer_id(target_id) else {
        runtime.note_drop("stale frame");
        return;
    };
    if target_peer == route.0 {
        runtime.note_drop("stale frame");
        return;
    }
    let Some(target) = runtime.transport.link(target_peer) else {
        runtime.note_drop("stale frame");
        return;
    };
    let Some((listing, generation)) = relay_key(runtime, frame.request.listing).await else {
        runtime.note_drop("stale frame");
        return;
    };
    {
        let mut state = runtime.intro.lock().unwrap();
        if !state.budget.admit(now, route.0, frame.request) {
            runtime.note_drop("stale frame");
            return;
        }
    }
    let until = now + runtime.timing.window;
    let runtime = runtime.clone();
    tasks.spawn(async move {
        relay_forward(runtime, route, target, frame, listing, generation, until).await;
    });
}

#[allow(clippy::too_many_arguments)]
async fn relay_forward(
    runtime: Arc<PeerRuntime>,
    requester: Route,
    target: Route,
    frame: Frame,
    listing: Key,
    generation: u64,
    until: Instant,
) {
    let stop = runtime.stop.clone();
    if fixture_barrier(
        runtime.barrier_dir.as_deref(),
        "forward",
        || true,
        &stop,
        until,
    )
    .await
        != Ok(true)
    {
        return;
    }
    let request = frame.request;
    if !relay_current(&runtime, listing, generation).await {
        return;
    }
    let wait_key = (LinkKey::new(target), request);
    let (tx, rx) = oneshot::channel();
    {
        let mut state = runtime.intro.lock().unwrap();
        if state.candidate_wait.contains_key(&wait_key) {
            return;
        }
        state.candidate_wait.insert(wait_key, tx);
    }
    let forward = Frame {
        request,
        message: Message::Forward(requester.0),
    };
    if send_before(
        &runtime,
        target,
        forward,
        &stop,
        Guard::Relay(generation),
        until,
    )
    .await
    .is_err()
    {
        runtime
            .intro
            .lock()
            .unwrap()
            .candidate_wait
            .remove(&wait_key);
        return;
    }
    let Ok(reply) = await_reply(&runtime, ReplyKind::Candidate, wait_key, rx, until, &stop).await
    else {
        return;
    };
    let Message::Candidate(id, addr) = reply.message else {
        return;
    };
    if reply.request != request
        || id != target.0
        || runtime.transport.observed(target) != Some(addr)
        || !relay_current(&runtime, listing, generation).await
    {
        return;
    }
    let _ = send_before(
        &runtime,
        requester,
        Frame {
            request,
            message: Message::Candidate(id, addr),
        },
        &stop,
        Guard::Relay(generation),
        until,
    )
    .await;
}

async fn handle_forward(
    runtime: &Arc<PeerRuntime>,
    route: Route,
    frame: Frame,
    requester: [u8; 32],
    now: Instant,
) {
    let sender = hex::encode(route.0);
    let own = self_id(runtime);
    if runtime.topology.introduce_from.as_deref() != Some(sender.as_str())
        || requester == own
        || requester == route.0
        || peer_entry(runtime, &requester).is_none()
    {
        runtime.note_drop("stale frame");
        return;
    }
    let Some(key) = canonical(&runtime.state)
        .await
        .into_iter()
        .find(|key| key.tx == frame.request.listing)
    else {
        runtime.note_drop("stale frame");
        return;
    };
    {
        let mut state = runtime.intro.lock().unwrap();
        if !state.budget.admit(now, route.0, frame.request) {
            runtime.note_drop("stale frame");
            return;
        }
    }
    let Ok(consent) = publisher_ready(runtime, key).await else {
        runtime.update_metrics(|metrics| metrics.consent_denials += 1);
        return;
    };
    let until = now + runtime.timing.window;
    if fixture_barrier(
        runtime.barrier_dir.as_deref(),
        "dispatch",
        || true,
        &runtime.stop,
        until,
    )
    .await
        != Ok(true)
    {
        return;
    }
    match publisher_ready(runtime, key).await {
        Ok(current) if current == consent => {}
        _ => {
            runtime.update_metrics(|metrics| metrics.consent_denials += 1);
            return;
        }
    }
    if runtime.tcp_addr.is_none() || Instant::now() >= until {
        return;
    }
    {
        let mut state = runtime.intro.lock().unwrap();
        if state.seed_pending.len() >= 128
            || state.seed_pending.contains_key(&(requester, frame.request))
        {
            runtime.note_drop("stale frame");
            return;
        }
        state.seed_pending.insert(
            (requester, frame.request),
            SeedPending {
                neighbor: route,
                consent: consent.clone(),
                key,
                deadline: until,
            },
        );
    }
    let candidate = Frame {
        request: frame.request,
        message: Message::Candidate(own, runtime.transport.local_addr()),
    };
    if send_before(
        runtime,
        route,
        candidate,
        &runtime.stop,
        Guard::Publisher(consent),
        until,
    )
    .await
    .is_err()
    {
        runtime
            .intro
            .lock()
            .unwrap()
            .seed_pending
            .remove(&(requester, frame.request));
    }
}

async fn handle_challenge(
    runtime: &Arc<PeerRuntime>,
    route: Route,
    frame: Frame,
    nonce: [u8; 16],
    now: Instant,
) {
    let requester = route.0;
    let pending = {
        let mut state = runtime.intro.lock().unwrap();
        state.seed_pending.remove(&(requester, frame.request))
    };
    let Some(pending) = pending else {
        return;
    };
    let Some(entry) = peer_entry(runtime, &requester) else {
        runtime.note_drop("stale frame");
        return;
    };
    if now >= pending.deadline
        || runtime.transport.observed(route) != Some(entry.udp_addr)
        || runtime.transport.observed(pending.neighbor).is_none()
    {
        runtime.note_drop("stale frame");
        return;
    }
    let Some(tcp) = runtime.tcp_addr else {
        return;
    };
    match publisher_ready(runtime, pending.key).await {
        Ok(current) if current == pending.consent && Instant::now() < pending.deadline => {}
        _ => {
            runtime.update_metrics(|metrics| metrics.consent_denials += 1);
            return;
        }
    }
    if tcp.ip() != runtime.transport.local_addr().ip() || tcp.port() == 0 {
        return;
    }
    let confirmed_now = Instant::now();
    let confirmed = ConfirmedIntro {
        direct: route,
        consent: pending.consent.clone(),
        key: pending.key,
        challenge: nonce,
        port: tcp.port(),
        expires: confirmed_now + runtime.timing.confirmed,
    };
    {
        let mut state = runtime.intro.lock().unwrap();
        state
            .seed_confirmed
            .retain(|_, intro| confirmed_now < intro.expires);
        if state.seed_confirmed.len() >= 128 {
            if let Some(key) = state.seed_confirmed.keys().next().copied() {
                state.seed_confirmed.remove(&key);
            }
        }
        state
            .seed_confirmed
            .insert((requester, frame.request), confirmed);
    }
    let confirm = Frame {
        request: frame.request,
        message: Message::Confirm(nonce, tcp.port()),
    };
    if send_before(
        runtime,
        route,
        confirm,
        &runtime.stop,
        Guard::Publisher(pending.consent),
        pending.deadline,
    )
    .await
    .is_err()
    {
        runtime
            .intro
            .lock()
            .unwrap()
            .seed_confirmed
            .remove(&(requester, frame.request));
        return;
    }
    runtime.update_metrics(|metrics| {
        metrics.introductions += 1;
        metrics.direct_link_observed = true;
    });
}

async fn handle_recheck(runtime: &Arc<PeerRuntime>, route: Route, frame: Frame, now: Instant) {
    let requester = route.0;
    let Some(entry) = peer_entry(runtime, &requester) else {
        runtime.note_drop("stale frame");
        return;
    };
    let key = (requester, frame.request);
    let confirmed = {
        let mut state = runtime.intro.lock().unwrap();
        let Some(confirmed) = state.seed_confirmed.get(&key).cloned() else {
            return;
        };
        if now >= confirmed.expires || LinkKey::new(confirmed.direct) != LinkKey::new(route) {
            state.seed_confirmed.remove(&key);
            runtime.note_drop("stale frame");
            return;
        }
        confirmed
    };
    if runtime.transport.observed(route) != Some(entry.udp_addr) {
        runtime.note_drop("stale frame");
        return;
    }
    let Some(tcp) = runtime.tcp_addr else {
        return;
    };
    match publisher_ready(runtime, confirmed.key).await {
        Ok(current) if current == confirmed.consent && Instant::now() < confirmed.expires => {}
        _ => {
            runtime.update_metrics(|metrics| metrics.consent_denials += 1);
            runtime.intro.lock().unwrap().seed_confirmed.remove(&key);
            return;
        }
    }
    if Instant::now() >= confirmed.expires {
        runtime.intro.lock().unwrap().seed_confirmed.remove(&key);
        return;
    }
    if tcp.port() != confirmed.port {
        runtime.intro.lock().unwrap().seed_confirmed.remove(&key);
        return;
    }
    let allow = Frame {
        request: frame.request,
        message: Message::Allow(confirmed.challenge, confirmed.port),
    };
    if send_before(
        runtime,
        route,
        allow,
        &runtime.stop,
        Guard::Publisher(confirmed.consent),
        confirmed.expires,
    )
    .await
    .is_err()
    {
        runtime.intro.lock().unwrap().seed_confirmed.remove(&key);
    }
}

impl PeerRuntime {
    pub(crate) async fn introduce(
        self: &Arc<Self>,
        state: &AppState,
        session: &str,
        grant: Grant,
        stop: CancellationToken,
    ) -> Result<DiscoveryPeer, String> {
        let _introduction = state.discovery_sessions.introducing(session)?;
        let until = {
            let _admit = self.admit.lock().await;
            Instant::now() + self.timing.window
        };
        let via_id = self
            .topology
            .introduce_via
            .as_deref()
            .and_then(PeerRuntime::peer_id)
            .ok_or_else(|| FAILED.to_string())?;
        let via = self
            .transport
            .link(via_id)
            .filter(|route| self.transport.observed(*route).is_some())
            .ok_or_else(|| FAILED.to_string())?;
        receiver_check(self, state, session, grant).await?;
        let request = Request {
            listing: grant.key.tx,
            nonce: rand::random(),
        };
        let key = (LinkKey::new(via), request);
        let (tx, rx) = oneshot::channel();
        {
            let mut intro = self.intro.lock().unwrap();
            if !intro.budget.admit(Instant::now(), via_id, request) {
                return Err(FAILED.into());
            }
            if intro.candidate_wait.contains_key(&key) {
                return Err(FAILED.into());
            }
            intro.candidate_wait.insert(key, tx);
        }
        self.update_metrics(|metrics| metrics.introduction_attempts += 1);
        if send_before(
            self,
            via,
            Frame {
                request,
                message: Message::Request,
            },
            &stop,
            Guard::Find,
            until,
        )
        .await
        .is_err()
        {
            self.intro.lock().unwrap().candidate_wait.remove(&key);
            return Err(FAILED.into());
        }
        let candidate = await_reply(self, ReplyKind::Candidate, key, rx, until, &stop).await?;
        let Message::Candidate(seed_id, seed_udp) = candidate.message else {
            return Err(FAILED.into());
        };
        let own = self.transport.id();
        if candidate.request != request || seed_id == own || seed_id == via_id {
            return Err(FAILED.into());
        }
        let Some(entry) = peer_entry(self, &seed_id) else {
            return Err(FAILED.into());
        };
        if entry.udp_addr != seed_udp || entry.tcp_addr.is_none() {
            return Err(FAILED.into());
        }
        if fixture_barrier(
            self.barrier_dir.as_deref(),
            "candidate",
            || true,
            &stop,
            until,
        )
        .await
            != Ok(true)
        {
            return Err(STALE.into());
        }
        if Instant::now() >= until {
            return Err("Introduction timed out".into());
        }
        receiver_check(self, state, session, grant).await?;
        if Instant::now() >= until {
            return Err("Introduction timed out".into());
        }
        let mut opened = false;
        if self.transport.link(seed_id).is_none() {
            let connect = self.transport.connect(seed_id, seed_udp);
            let result = tokio::select! {
                biased;
                _ = stop.cancelled() => return Err(STALE.into()),
                _ = sleep_until(until) => return Err("Introduction timed out".into()),
                result = connect => result,
            };
            result.map_err(|_| FAILED.to_string())?;
            opened = true;
        }
        let direct = self
            .transport
            .link(seed_id)
            .filter(|route| self.transport.observed(*route) == Some(seed_udp))
            .ok_or_else(|| FAILED.to_string())?;
        let result = self
            .continue_intro(
                state,
                session,
                grant,
                stop.clone(),
                request,
                seed_udp,
                entry,
                direct,
                until,
            )
            .await;
        if result.is_err() && opened {
            let _ = self.transport.disconnect(direct).await;
        }
        result
    }

    #[allow(clippy::too_many_arguments)]
    async fn continue_intro(
        self: &Arc<Self>,
        state: &AppState,
        session: &str,
        grant: Grant,
        stop: CancellationToken,
        request: Request,
        seed_udp: SocketAddr,
        entry: PeerEntry,
        direct: Route,
        until: Instant,
    ) -> Result<DiscoveryPeer, String> {
        let challenge: [u8; 16] = rand::random();
        let key = (LinkKey::new(direct), request);
        let (tx, rx) = oneshot::channel();
        {
            let mut intro = self.intro.lock().unwrap();
            if intro.confirm_wait.contains_key(&key) {
                return Err(FAILED.into());
            }
            intro.confirm_wait.insert(key, tx);
        }
        if send_before(
            self,
            direct,
            Frame {
                request,
                message: Message::Challenge(challenge),
            },
            &stop,
            Guard::Find,
            until,
        )
        .await
        .is_err()
        {
            self.intro.lock().unwrap().confirm_wait.remove(&key);
            return Err(FAILED.into());
        }
        let confirm = await_reply(self, ReplyKind::Confirm, key, rx, until, &stop).await?;
        let Message::Confirm(nonce, port) = confirm.message else {
            return Err(FAILED.into());
        };
        let observed = self
            .transport
            .observed(direct)
            .filter(|addr| *addr == seed_udp)
            .ok_or_else(|| FAILED.to_string())?;
        let endpoint = SocketAddr::new(observed.ip(), port);
        if confirm.request != request
            || nonce != challenge
            || port == 0
            || entry.tcp_addr != Some(endpoint)
            || !endpoint_allowed(endpoint)
            || Instant::now() >= until
        {
            return Err(FAILED.into());
        }
        receiver_check(self, state, session, grant).await?;
        if Instant::now() >= until {
            return Err("Introduction timed out".into());
        }
        self.update_metrics(|metrics| {
            metrics.introductions += 1;
            metrics.direct_link_observed = true;
        });
        let runtime = self.clone();
        let dial_runtime = runtime.clone();
        let dial_stop = stop.clone();
        let dial_session = session.to_owned();
        let allow_runtime = runtime.clone();
        let allow_stop = stop.clone();
        let allow_session = session.to_owned();
        let checks = Arc::new(AtomicUsize::new(0));
        let checks_eligibility = checks.clone();
        Ok(DiscoveryPeer::new(
            session.to_owned(),
            grant.key.hash,
            endpoint,
            stop.clone(),
            move |addr| {
                addr == endpoint
                    && !dial_stop.is_cancelled()
                    && dial_runtime.live()
                    && dial_runtime.transport.observed(direct) == Some(seed_udp)
                    && dial_runtime.state.discovery_sessions.active(&dial_session)
                    && {
                        let local = dial_runtime.state.discovery.local();
                        local.settings.find
                            && !local.suspended
                            && local.cache.valid(grant, dial_runtime.now())
                    }
            },
            move |raw| grant.key.valid_info(raw),
        )
        .with_eligibility(move || {
            let runtime = allow_runtime.clone();
            let stop = allow_stop.clone();
            let session = allow_session.clone();
            let checks = checks_eligibility.clone();
            async move {
                if stop.is_cancelled()
                    || !runtime.live()
                    || runtime.transport.observed(direct) != Some(seed_udp)
                {
                    return false;
                }
                if receiver_check(&runtime, &runtime.state, &session, grant)
                    .await
                    .is_err()
                {
                    return false;
                }
                let check = checks.fetch_add(1, Ordering::SeqCst) + 1;
                runtime.update_metrics(|metrics| metrics.dial_checks += 1);
                let barrier = match check {
                    1 => Some("confirmed"),
                    2 => Some("fallback"),
                    3 => Some("payload"),
                    _ => None,
                };
                if let Some(name) = barrier {
                    let deadline = Instant::now() + runtime.timing.window;
                    let barrier_dir = runtime.barrier_dir.as_deref();
                    if fixture_barrier(barrier_dir, name, || true, &stop, deadline).await
                        != Ok(true)
                    {
                        return false;
                    }
                }
                if stop.is_cancelled()
                    || receiver_check(&runtime, &runtime.state, &session, grant)
                        .await
                        .is_err()
                {
                    return false;
                }
                let request = Request {
                    listing: grant.key.tx,
                    nonce: request.nonce,
                };
                let key = (LinkKey::new(direct), request);
                let (tx, rx) = oneshot::channel();
                {
                    let mut intro = runtime.intro.lock().unwrap();
                    if intro.allow_wait.contains_key(&key) {
                        return false;
                    }
                    intro.allow_wait.insert(key, tx);
                }
                let recheck_until = Instant::now() + runtime.timing.recheck;
                if send_before(
                    &runtime,
                    direct,
                    Frame {
                        request,
                        message: Message::Recheck,
                    },
                    &stop,
                    Guard::Find,
                    recheck_until,
                )
                .await
                .is_err()
                {
                    runtime.intro.lock().unwrap().allow_wait.remove(&key);
                    return false;
                }
                let reply =
                    await_reply(&runtime, ReplyKind::Allow, key, rx, recheck_until, &stop).await;
                matches!(
                    reply,
                    Ok(frame)
                        if frame.request == request
                            && frame.message == Message::Allow(challenge, endpoint.port())
                )
            }
        }))
    }
}
