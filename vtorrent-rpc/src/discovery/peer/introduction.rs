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
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    task::Poll,
};
use tokio::{
    sync::oneshot,
    task::JoinSet,
    time::{sleep_until, timeout_at, Instant},
};
use tokio_util::sync::CancellationToken;
use vtorrent_node::node::discovery::{Link as Route, Transport};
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
    last_dial: u64,
    expires: Instant,
}

#[derive(Default)]
pub(super) struct IntroState {
    replies: HashMap<ReplyKey, (oneshot::Sender<Frame>, Instant)>,
    seed_pending: HashMap<([u8; 32], Request), SeedPending>,
    seed_confirmed: HashMap<([u8; 32], Request), ConfirmedIntro>,
    budget: Budget,
}

impl IntroState {
    pub(super) fn counts(&self) -> (usize, usize) {
        (self.seed_pending.len(), self.seed_confirmed.len())
    }
}

#[cfg(test)]
impl super::runtime::PeerAttachment {
    pub(crate) fn reply_count(&self) -> usize {
        let state = self.runtime.intro.lock().unwrap();
        state.replies.len()
    }

    pub(crate) fn confirmed_frames(&self) -> [Vec<u8>; 2] {
        let state = self.runtime.intro.lock().unwrap();
        let ((_, request), intro) = state.seed_confirmed.iter().next().unwrap();
        [
            Message::Challenge(intro.challenge),
            Message::Allow(intro.challenge, intro.port, intro.last_dial),
        ]
        .map(|message| {
            Frame {
                request: *request,
                message,
            }
            .encode()
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum ReplyKind {
    Candidate,
    Confirm,
    Allow(u64),
}

type ReplyKey = (LinkKey, Request, ReplyKind);

struct ReplyWait<'a> {
    runtime: &'a PeerRuntime,
    key: ReplyKey,
    rx: oneshot::Receiver<Frame>,
}

impl<'a> ReplyWait<'a> {
    fn new(
        runtime: &'a PeerRuntime,
        route: Route,
        request: Request,
        kind: ReplyKind,
        until: Instant,
    ) -> Result<Self, String> {
        let key = (LinkKey::new(route), request, kind);
        let mut state = runtime.intro.lock().unwrap();
        state
            .replies
            .retain(|_, (_, deadline)| Instant::now() < *deadline);
        if state.replies.len() >= 128 || state.replies.contains_key(&key) {
            return Err(FAILED.into());
        }
        let (tx, rx) = oneshot::channel();
        state.replies.insert(key, (tx, until));
        Ok(Self { runtime, key, rx })
    }

    async fn receive(mut self, until: Instant, stop: &CancellationToken) -> Result<Frame, String> {
        tokio::select! {
            biased;
            _ = stop.cancelled() => Err(STALE.into()),
            _ = sleep_until(until) => Err("Introduction timed out".into()),
            frame = &mut self.rx => frame.map_err(|_| FAILED.to_string()),
        }
    }
}

impl Drop for ReplyWait<'_> {
    fn drop(&mut self) {
        self.runtime.intro.lock().unwrap().replies.remove(&self.key);
    }
}

enum Guard {
    Relay(u64, Route),
    Find(Option<Route>),
    Publisher(ConsentDto, Option<Route>),
}

impl Guard {
    fn current(&self, runtime: &PeerRuntime) -> bool {
        let other = match self {
            Self::Relay(_, route) => Some(*route),
            Self::Find(route) | Self::Publisher(_, route) => *route,
        };
        other.is_none_or(|route| runtime.transport.observed(route).is_some())
    }
}

struct NewLink {
    transport: Transport,
    route: Option<Route>,
}

impl NewLink {
    fn disarm(&mut self) {
        self.route = None;
    }
}

impl Drop for NewLink {
    fn drop(&mut self) {
        let Some(route) = self.route.take() else {
            return;
        };
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let transport = self.transport.clone();
        runtime.spawn(async move {
            let _ = transport.disconnect(route).await;
        });
    }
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
    state.replies.retain(|_, (_, deadline)| now < *deadline);
    state
        .seed_pending
        .retain(|_, pending| now < pending.deadline);
    state.seed_confirmed.retain(|_, intro| now < intro.expires);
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
    let deliver = |kind| {
        let key = (LinkKey::new(route), frame.request, kind);
        let Some((sender, deadline)) = runtime.intro.lock().unwrap().replies.remove(&key) else {
            return false;
        };
        now < deadline && sender.send(frame).is_ok()
    };
    let handled = match frame.message {
        Message::Candidate(..) => deliver(ReplyKind::Candidate),
        Message::Confirm(..) => deliver(ReplyKind::Confirm),
        Message::Allow(_, _, dial) => deliver(ReplyKind::Allow(dial)),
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
        Message::Recheck(dial) => {
            handle_recheck(runtime, route, frame, dial, now).await;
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
        || !guard.current(runtime)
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
            || !guard.current(runtime)
        {
            return Poll::Ready(Err(STALE.into()));
        }
        let local = runtime.state.discovery.local();
        let allowed = match &guard {
            Guard::Relay(generation, _) => {
                local.settings.help && !local.suspended && local.generation == *generation
            }
            Guard::Find(_) => local.settings.find && !local.suspended,
            Guard::Publisher(consent, _) => {
                local.settings.share
                    && runtime.listener_live()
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

async fn publisher_ready(
    runtime: &PeerRuntime,
    key: Key,
    until: Instant,
) -> Result<ConsentDto, String> {
    timeout_at(until, async {
        let (consent, _stop) = fixture::publisher_approval(&runtime.state, key).await?;
        if !runtime.listener_live() || !canonical(&runtime.state).await.contains(&key) {
            return Err(STALE.into());
        }
        Ok(consent)
    })
    .await
    .map_err(|_| "Introduction timed out".to_string())?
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

async fn receiver_check_before(
    runtime: &PeerRuntime,
    state: &AppState,
    session: &str,
    grant: Grant,
    until: Instant,
) -> Result<(), String> {
    timeout_at(until, receiver_check(runtime, state, session, grant))
        .await
        .map_err(|_| "Introduction timed out".to_string())?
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
    if runtime.transport.observed(target).is_none() {
        runtime.note_drop("stale frame");
        return;
    }
    let until = now + runtime.timing.window;
    let Ok(Some((listing, generation))) =
        timeout_at(until, relay_key(runtime, frame.request.listing)).await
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
    let runtime = runtime.clone();
    tasks.spawn(async move {
        let _ = timeout_at(
            until,
            relay_forward(runtime, route, target, frame, listing, generation, until),
        )
        .await;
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
        || {
            runtime.transport.observed(requester).is_some()
                && runtime.transport.observed(target).is_some()
        },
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
    let Ok(wait) = ReplyWait::new(&runtime, target, request, ReplyKind::Candidate, until) else {
        return;
    };
    let forward = Frame {
        request,
        message: Message::Forward(requester.0),
    };
    if send_before(
        &runtime,
        target,
        forward,
        &stop,
        Guard::Relay(generation, requester),
        until,
    )
    .await
    .is_err()
    {
        return;
    }
    let Ok(reply) = wait.receive(until, &stop).await else {
        return;
    };
    let Message::Candidate(id, addr) = reply.message else {
        return;
    };
    if reply.request != request
        || id != target.0
        || runtime.transport.observed(requester).is_none()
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
        Guard::Relay(generation, target),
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
    let until = now + runtime.timing.window;
    if runtime.topology.introduce_from.as_deref() != Some(sender.as_str())
        || requester == own
        || requester == route.0
        || peer_entry(runtime, &requester).is_none()
    {
        runtime.note_drop("stale frame");
        return;
    }
    let Ok(keys) = timeout_at(until, canonical(&runtime.state)).await else {
        runtime.note_drop("stale frame");
        return;
    };
    let Some(key) = keys.into_iter().find(|key| key.tx == frame.request.listing) else {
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
    let Ok(consent) = publisher_ready(runtime, key, until).await else {
        runtime.update_metrics(|metrics| metrics.consent_denials += 1);
        return;
    };
    if fixture_barrier(
        runtime.barrier_dir.as_deref(),
        "dispatch",
        || runtime.transport.observed(route).is_some(),
        &runtime.stop,
        until,
    )
    .await
        != Ok(true)
    {
        return;
    }
    if runtime.transport.observed(route).is_none() || Instant::now() >= until {
        return;
    }
    match publisher_ready(runtime, key, until).await {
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
        Guard::Publisher(consent, None),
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
        runtime.note_drop("stale challenge");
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
    match publisher_ready(runtime, pending.key, pending.deadline).await {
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
        last_dial: 0,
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
        Guard::Publisher(pending.consent, Some(pending.neighbor)),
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

async fn handle_recheck(
    runtime: &Arc<PeerRuntime>,
    route: Route,
    frame: Frame,
    dial: u64,
    now: Instant,
) {
    let requester = route.0;
    let Some(entry) = peer_entry(runtime, &requester) else {
        runtime.note_drop("stale frame");
        return;
    };
    let key = (requester, frame.request);
    let confirmed = {
        let mut state = runtime.intro.lock().unwrap();
        let Some(confirmed) = state.seed_confirmed.get_mut(&key) else {
            runtime.note_drop("unknown recheck");
            return;
        };
        if now >= confirmed.expires || LinkKey::new(confirmed.direct) != LinkKey::new(route) {
            state.seed_confirmed.remove(&key);
            runtime.note_drop("stale frame");
            return;
        }
        if dial <= confirmed.last_dial {
            runtime.note_drop("duplicate recheck");
            return;
        }
        confirmed.last_dial = dial;
        confirmed.clone()
    };
    if runtime.transport.observed(route) != Some(entry.udp_addr) {
        runtime.note_drop("stale frame");
        return;
    }
    let Some(tcp) = runtime.tcp_addr else {
        return;
    };
    let until = confirmed.expires.min(now + runtime.timing.recheck);
    match publisher_ready(runtime, confirmed.key, until).await {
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
        message: Message::Allow(confirmed.challenge, confirmed.port, dial),
    };
    if send_before(
        runtime,
        route,
        allow,
        &runtime.stop,
        Guard::Publisher(confirmed.consent, None),
        until,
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
        receiver_check_before(self, state, session, grant, until).await?;
        let request = Request {
            listing: grant.key.tx,
            nonce: rand::random(),
        };
        let wait = {
            let mut intro = self.intro.lock().unwrap();
            if !intro.budget.admit(Instant::now(), via_id, request) {
                return Err(FAILED.into());
            }
            drop(intro);
            ReplyWait::new(self, via, request, ReplyKind::Candidate, until)?
        };
        self.update_metrics(|metrics| metrics.introduction_attempts += 1);
        if send_before(
            self,
            via,
            Frame {
                request,
                message: Message::Request,
            },
            &stop,
            Guard::Find(Some(via)),
            until,
        )
        .await
        .is_err()
        {
            return Err(FAILED.into());
        }
        let candidate = wait.receive(until, &stop).await?;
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
            || self.transport.observed(via).is_some(),
            &stop,
            until,
        )
        .await
            != Ok(true)
        {
            return Err(STALE.into());
        }
        if self.transport.observed(via).is_none() {
            return Err(STALE.into());
        }
        if Instant::now() >= until {
            return Err("Introduction timed out".into());
        }
        receiver_check_before(self, state, session, grant, until).await?;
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
        let mut new_link = NewLink {
            transport: self.transport.clone(),
            route: opened.then_some(direct),
        };
        let result = self
            .continue_intro(
                state,
                session,
                grant,
                stop.clone(),
                request,
                seed_udp,
                entry,
                via,
                direct,
                until,
            )
            .await;
        if result.is_ok() {
            new_link.disarm();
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
        via: Route,
        direct: Route,
        until: Instant,
    ) -> Result<DiscoveryPeer, String> {
        let challenge: [u8; 16] = rand::random();
        let wait = ReplyWait::new(self, direct, request, ReplyKind::Confirm, until)?;
        if send_before(
            self,
            direct,
            Frame {
                request,
                message: Message::Challenge(challenge),
            },
            &stop,
            Guard::Find(Some(via)),
            until,
        )
        .await
        .is_err()
        {
            return Err(FAILED.into());
        }
        let confirm = wait.receive(until, &stop).await?;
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
            || self.transport.observed(via).is_none()
            || Instant::now() >= until
        {
            return Err(FAILED.into());
        }
        receiver_check_before(self, state, session, grant, until).await?;
        if Instant::now() >= until || self.transport.observed(via).is_none() {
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
        let checks = Arc::new(AtomicU64::new(0));
        let checks_eligibility = checks.clone();
        let dials = Arc::new(AtomicU64::new(0));
        let dials_eligibility = dials.clone();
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
            let dials = dials_eligibility.clone();
            async move {
                if stop.is_cancelled()
                    || !runtime.live()
                    || runtime.transport.observed(direct) != Some(seed_udp)
                {
                    return false;
                }
                let check = checks.fetch_add(1, Ordering::SeqCst) + 1;
                runtime.update_metrics(|metrics| metrics.dial_checks += 1);
                let local_until = Instant::now() + runtime.timing.recheck;
                if receiver_check_before(&runtime, &runtime.state, &session, grant, local_until)
                    .await
                    .is_err()
                {
                    return false;
                }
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
                if stop.is_cancelled() {
                    return false;
                }
                let local_until = Instant::now() + runtime.timing.recheck;
                if receiver_check_before(&runtime, &runtime.state, &session, grant, local_until)
                    .await
                    .is_err()
                {
                    return false;
                }
                let request = Request {
                    listing: grant.key.tx,
                    nonce: request.nonce,
                };
                let dial = dials.fetch_add(1, Ordering::SeqCst) + 1;
                let recheck_until = Instant::now() + runtime.timing.recheck;
                let wait = match ReplyWait::new(
                    &runtime,
                    direct,
                    request,
                    ReplyKind::Allow(dial),
                    recheck_until,
                ) {
                    Ok(wait) => wait,
                    Err(_) => return false,
                };
                if send_before(
                    &runtime,
                    direct,
                    Frame {
                        request,
                        message: Message::Recheck(dial),
                    },
                    &stop,
                    Guard::Find(None),
                    recheck_until,
                )
                .await
                .is_err()
                {
                    return false;
                }
                matches!(
                    wait.receive(recheck_until, &stop).await,
                    Ok(frame)
                        if frame.request == request
                            && frame.message
                                == Message::Allow(challenge, endpoint.port(), dial)
                )
            }
        }))
    }
}
