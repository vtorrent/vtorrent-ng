use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::{interval, timeout, MissedTickBehavior};

use vtorrent_chat::{
    is_global_endpoint, ChatContactView, ChatDatagram, ChatEngine, ChatError, ChatEvent,
    ChatNetwork, ChatProfile, ChatRoute, MagnetCard, StoredMessage, ThreadFilter, ThreadRef,
    ThreadSummary,
};
use vtorrent_node::node::{ChatOverlay, OverlayChatDatagram};

use crate::host::{ChatEventSink, ChatHost};
use crate::transport::{ChatTransport, OverlayTransport};
use crate::types::{
    AddressProofMessage, AddressProofPreview, ChatAccess, ChatRuntimeError, ChatStatus,
    WalletSnapshot,
};
use crate::Result;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const RECONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const SEND_TIMEOUT: Duration = Duration::from_secs(5);

/// Command sent to the running chat worker.
pub enum ChatCommand {
    Status {
        reply: oneshot::Sender<Result<ChatStatus>>,
    },
    Enable {
        reply: oneshot::Sender<Result<ChatProfile>>,
    },
    Disable {
        reply: oneshot::Sender<Result<()>>,
    },
    Profile {
        reply: oneshot::Sender<Result<ChatProfile>>,
    },
    RotateInvitation {
        reply: oneshot::Sender<Result<ChatProfile>>,
    },
    ImportContact {
        qr: String,
        alias: Option<String>,
        replace: bool,
        reply: oneshot::Sender<Result<ChatProfile>>,
    },
    ConfirmEndpoint {
        signing_key: String,
        reply: oneshot::Sender<Result<ChatProfile>>,
    },
    RemoveContact {
        signing_key: String,
        reply: oneshot::Sender<Result<ChatProfile>>,
    },
    Block {
        signing_key: String,
        reply: oneshot::Sender<Result<ChatProfile>>,
    },
    Unblock {
        signing_key: String,
        reply: oneshot::Sender<Result<ChatProfile>>,
    },
    Request {
        signing_key: String,
        reply: oneshot::Sender<Result<ChatProfile>>,
    },
    Accept {
        signing_key: String,
        reply: oneshot::Sender<Result<ChatProfile>>,
    },
    Decline {
        signing_key: String,
        reply: oneshot::Sender<Result<ChatProfile>>,
    },
    Send {
        signing_key: String,
        body: String,
        thread: Option<ThreadRef>,
        magnet: Option<MagnetCard>,
        reply: oneshot::Sender<Result<StoredMessage>>,
    },
    List {
        signing_key: String,
        limit: usize,
        before: Option<u64>,
        filter: ThreadFilter,
        reply: oneshot::Sender<Result<Vec<StoredMessage>>>,
    },
    ListThreads {
        signing_key: String,
        reply: oneshot::Sender<Result<Vec<ThreadSummary>>>,
    },
    SetMuted {
        signing_key: String,
        muted: bool,
        reply: oneshot::Sender<Result<ChatProfile>>,
    },
    SetPresence {
        signing_key: String,
        enabled: bool,
        reply: oneshot::Sender<Result<ChatProfile>>,
    },
    PrepareProof {
        contact_signing_key: String,
        address: String,
        reply: oneshot::Sender<Result<AddressProofPreview>>,
    },
    ProofMessage {
        contact_signing_key: String,
        address: String,
        challenge_hex: String,
        issued_at: u64,
        expires_at: u64,
        reply: oneshot::Sender<Result<AddressProofMessage>>,
    },
    SendProof {
        contact_signing_key: String,
        payload: Vec<u8>,
        reply: oneshot::Sender<Result<()>>,
    },
    Stop,
}

/// Handle to the running chat worker.
#[derive(Clone)]
pub struct ChatRuntimeHandle {
    tx: mpsc::Sender<ChatCommand>,
    probe: Arc<WorkerProbe>,
}

impl ChatRuntimeHandle {
    pub fn sender(&self) -> mpsc::Sender<ChatCommand> {
        self.tx.clone()
    }

    pub fn engine_active_for_test(&self) -> bool {
        self.probe.active.load(Ordering::SeqCst)
    }

    pub fn engine_sessions_for_test(&self) -> usize {
        self.probe.sessions.load(Ordering::SeqCst)
    }
}

#[derive(Default)]
struct WorkerProbe {
    active: AtomicBool,
    sessions: AtomicUsize,
}

/// Spawn the production worker and watch the node's overlay handle.
pub fn start_chat_runtime<H: ChatHost, S: ChatEventSink>(
    host: Arc<H>,
    chat_rx: mpsc::Receiver<OverlayChatDatagram>,
    mut overlay_watch: watch::Receiver<Option<ChatOverlay>>,
    sink: Arc<S>,
) -> ChatRuntimeHandle {
    let (transport_tx, transport_rx) = watch::channel(None::<Arc<dyn ChatTransport>>);
    tokio::spawn(async move {
        loop {
            let mapped = overlay_watch
                .borrow_and_update()
                .clone()
                .map(|overlay| Arc::new(OverlayTransport::new(overlay)) as Arc<dyn ChatTransport>);
            if transport_tx.send(mapped).is_err() {
                break;
            }
            if overlay_watch.changed().await.is_err() {
                break;
            }
        }
    });
    spawn_chat_runtime(host, chat_rx, transport_rx, sink)
}

/// Spawn the chat worker with a transport watch (used directly by tests).
pub fn spawn_chat_runtime<H: ChatHost, S: ChatEventSink>(
    host: Arc<H>,
    chat_rx: mpsc::Receiver<OverlayChatDatagram>,
    transport_watch: watch::Receiver<Option<Arc<dyn ChatTransport>>>,
    sink: Arc<S>,
) -> ChatRuntimeHandle {
    let (command_tx, command_rx) = mpsc::channel(64);
    let probe = Arc::new(WorkerProbe::default());
    let worker = Worker {
        host,
        sink,
        engine: None,
        engine_route: None,
        engine_snapshot: None,
        transport: None,
        generation: Arc::new(AtomicU64::new(0)),
        connect_guards: HashMap::new(),
        renewals: HashMap::new(),
        probe: Arc::clone(&probe),
    };
    tokio::spawn(worker.run(chat_rx, transport_watch, command_rx));
    ChatRuntimeHandle {
        tx: command_tx,
        probe,
    }
}

struct Outbound {
    to_node_id: String,
    payload: Vec<u8>,
    endpoint: Option<SocketAddr>,
    endpoint_confirmed: bool,
}

struct FailedDial {
    finished: Instant,
    endpoint: Option<SocketAddr>,
    endpoint_confirmed: bool,
}

type ConnectGuard = Arc<tokio::sync::Mutex<Option<FailedDial>>>;

struct RenewalWork {
    session_id: [u8; 16],
    endpoint: Option<SocketAddr>,
    refreshed: Arc<AtomicBool>,
    tasks: tokio::task::JoinSet<()>,
}

fn is_disabled_error(error: &ChatRuntimeError) -> bool {
    matches!(error, ChatRuntimeError::Chat(ChatError::Disabled))
}

fn contact_can_exchange(contact: &ChatContactView) -> bool {
    match (contact.outgoing_request, contact.incoming_request) {
        (true, true) => contact.accepted_incoming && contact.accepted_outgoing,
        (true, false) => contact.accepted_outgoing,
        (false, true) => contact.accepted_incoming,
        (false, false) => false,
    }
}

fn validate_proof_address(address: &str) -> Result<()> {
    if address.is_empty()
        || address.len() > 128
        || address.chars().any(char::is_control)
        || vtorrent_core::address::Address::parse(address).is_err()
    {
        return Err(ChatError::Serialization("invalid chat proof address".into()).into());
    }
    Ok(())
}

fn decode_proof_challenge(challenge_hex: &str) -> Result<[u8; 16]> {
    if challenge_hex.len() != 32 {
        return Err(ChatError::Serialization(
            "address proof challenge must be 32 hex characters".into(),
        )
        .into());
    }
    let bytes = hex::decode(challenge_hex).map_err(|_| {
        ChatRuntimeError::from(ChatError::Serialization(
            "address proof challenge must be 32 hex characters".into(),
        ))
    })?;
    bytes.try_into().map_err(|_| {
        ChatError::Serialization("address proof challenge must be 32 hex characters".into()).into()
    })
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

struct Worker<H: ChatHost, S: ChatEventSink> {
    host: Arc<H>,
    sink: Arc<S>,
    engine: Option<ChatEngine>,
    engine_route: Option<ChatRoute>,
    engine_snapshot: Option<WalletSnapshot>,
    transport: Option<Arc<dyn ChatTransport>>,
    generation: Arc<AtomicU64>,
    connect_guards: HashMap<String, ConnectGuard>,
    renewals: HashMap<String, RenewalWork>,
    probe: Arc<WorkerProbe>,
}

impl<H: ChatHost, S: ChatEventSink> Worker<H, S> {
    async fn run(
        mut self,
        mut chat_rx: mpsc::Receiver<OverlayChatDatagram>,
        mut transport_watch: watch::Receiver<Option<Arc<dyn ChatTransport>>>,
        mut command_rx: mpsc::Receiver<ChatCommand>,
    ) {
        self.transport = transport_watch.borrow_and_update().clone();
        let mut tick = interval(Duration::from_secs(1));
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut revalidate = interval(Duration::from_secs(2));
        revalidate.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut chat_closed = false;
        let mut transport_closed = false;
        loop {
            tokio::select! {
                command = command_rx.recv() => {
                    let Some(command) = command else { break; };
                    let stop = matches!(command, ChatCommand::Stop);
                    self.handle_command(command, unix_now()).await;
                    if stop { break; }
                }
                ingress = chat_rx.recv(), if !chat_closed => {
                    match ingress {
                        Some(datagram) => self.handle_ingress(datagram, unix_now()).await,
                        None => chat_closed = true,
                    }
                }
                changed = transport_watch.changed(), if !transport_closed => {
                    match changed {
                        Ok(()) => {
                            self.connect_guards.clear();
                            self.renewals.clear();
                            self.transport = transport_watch.borrow_and_update().clone();
                            self.revalidate(unix_now()).await;
                        }
                        Err(_) => {
                            transport_closed = true;
                            self.transport = None;
                            self.revalidate(unix_now()).await;
                        }
                    }
                }
                _ = tick.tick() => self.tick_engine(unix_now()).await,
                _ = revalidate.tick() => self.revalidate(unix_now()).await,
            }
        }
        self.drop_engine();
    }

    fn drop_engine(&mut self) {
        self.renewals.clear();
        self.connect_guards.clear();
        if self.engine.take().is_some() {
            self.generation.fetch_add(1, Ordering::SeqCst);
        }
        self.engine_route = None;
        self.engine_snapshot = None;
        self.refresh_probe();
    }

    fn refresh_probe(&self) {
        self.probe
            .active
            .store(self.engine.is_some(), Ordering::SeqCst);
        self.probe.sessions.store(
            self.engine
                .as_ref()
                .map(|engine| engine.stats().sessions)
                .unwrap_or(0),
            Ordering::SeqCst,
        );
    }

    fn current_route(&self) -> Option<ChatRoute> {
        let transport = self.transport.as_ref()?;
        let overlay_node_id: [u8; 32] = hex::decode(transport.node_id()).ok()?.try_into().ok()?;
        Some(ChatRoute {
            overlay_node_id,
            endpoint: transport.endpoint(),
        })
    }

    async fn prepare(
        &mut self,
        now: u64,
        outbox: &mut Vec<Outbound>,
        events: &mut Vec<ChatEvent>,
    ) -> Result<ChatAccess> {
        let access = match self.host.access(now).await {
            Ok(access) => access,
            Err(error) => {
                self.drop_engine();
                return Err(error);
            }
        };
        let snapshot = match self.host.wallet_snapshot(access.network).await {
            Ok(snapshot) => snapshot,
            Err(error) => {
                self.drop_engine();
                return Err(error);
            }
        };
        if self.engine.is_some() && self.engine_snapshot.as_ref() != Some(&snapshot) {
            self.drop_engine();
        }
        let route = self.current_route();
        if self.engine.is_some()
            && (route.is_none() || self.engine_route.as_ref() != route.as_ref())
        {
            self.drop_engine();
        }
        if let Some(engine) = self.engine.as_ref() {
            match engine.profile(now) {
                Ok(_) => {}
                Err(ChatError::Disabled) => self.drop_engine(),
                Err(error) => {
                    self.drop_engine();
                    return Err(error.into());
                }
            }
        }
        if self.engine.is_none() {
            if let Some(route) = route {
                match self
                    .host
                    .build_service(&access, now, false, Some(route))
                    .await
                {
                    Ok(service) => match service.profile(now) {
                        Ok(_) => {
                            let mut engine = ChatEngine::from_service(service, route);
                            let output = match engine.tick(now) {
                                Ok(output) => output,
                                Err(error) => {
                                    self.drop_engine();
                                    return Err(error.into());
                                }
                            };
                            self.engine_route = Some(route);
                            self.engine_snapshot = Some(snapshot);
                            self.engine = Some(engine);
                            self.enqueue_engine_datagrams(output.datagrams, outbox);
                            events.extend(output.events);
                        }
                        Err(ChatError::Disabled) => {}
                        Err(error) => return Err(error.into()),
                    },
                    Err(error) if is_disabled_error(&error) => {}
                    Err(error) => return Err(error),
                }
            }
        }
        self.refresh_probe();
        Ok(access)
    }

    fn enqueue_engine_datagrams(&self, datagrams: Vec<ChatDatagram>, outbox: &mut Vec<Outbound>) {
        for datagram in datagrams {
            let endpoint_info = self
                .engine
                .as_ref()
                .and_then(|engine| engine.peer_endpoint_info(&datagram.to_node_id));
            let endpoint = endpoint_info.and_then(|info| info.endpoint);
            let endpoint_confirmed = endpoint_info.map(|info| info.confirmed).unwrap_or(true);
            outbox.push(Outbound {
                to_node_id: datagram.to_node_id,
                payload: datagram.payload,
                endpoint,
                endpoint_confirmed,
            });
        }
    }

    fn require_route(&self) -> Result<ChatRoute> {
        self.current_route().ok_or(ChatRuntimeError::Offline)
    }

    fn dispatch(&mut self, outbox: Vec<Outbound>) {
        self.renewals.retain(|id, work| {
            self.engine
                .as_ref()
                .and_then(|engine| engine.active_renewal(id))
                .is_some_and(|renewal| renewal.session_id == work.session_id)
        });
        if outbox.is_empty() {
            return;
        }
        let Some(transport) = self.transport.clone() else {
            return;
        };
        let generation = Arc::clone(&self.generation);
        let current_generation = generation.load(Ordering::SeqCst);
        let queued = Instant::now();
        for outbound in outbox {
            let transport = Arc::clone(&transport);
            let generation = Arc::clone(&generation);
            let connect_guard = self
                .connect_guards
                .entry(outbound.to_node_id.clone())
                .or_default()
                .clone();
            let renewal = self
                .engine
                .as_ref()
                .and_then(|engine| engine.active_renewal(&outbound.to_node_id))
                .filter(|renewal| renewal.request == outbound.payload);
            let work = renewal.as_ref().map(|renewal| {
                self.renewals
                    .entry(outbound.to_node_id.clone())
                    .or_insert_with(|| RenewalWork {
                        session_id: renewal.session_id,
                        endpoint: outbound.endpoint,
                        refreshed: Arc::new(AtomicBool::new(false)),
                        tasks: tokio::task::JoinSet::new(),
                    })
            });
            let refreshed = work.as_ref().map(|work| work.refreshed.clone());
            let reconnect = renewal.as_ref().is_some_and(|renewal| renewal.reconnect);
            let expiry = renewal.map(|renewal| renewal.expires_at);
            let send = async move {
                if generation.load(Ordering::SeqCst) != current_generation {
                    return;
                }
                let mut last_failure = connect_guard.lock().await;
                if generation.load(Ordering::SeqCst) != current_generation {
                    return;
                }
                let Outbound {
                    to_node_id,
                    payload: raw_payload,
                    endpoint,
                    endpoint_confirmed,
                } = outbound;
                let endpoint_gate_ok = match endpoint {
                    Some(endpoint) => endpoint_confirmed || is_global_endpoint(endpoint),
                    None => endpoint_confirmed,
                };
                if !endpoint_gate_ok {
                    return;
                }
                let mut connected = timeout(CONNECT_TIMEOUT, transport.is_connected(&to_node_id))
                    .await
                    .is_ok_and(|result| matches!(result, Ok(true)));
                if generation.load(Ordering::SeqCst) != current_generation {
                    return;
                }
                // Fragments and retries already waiting on this dial share its failure.
                let dial_failed = last_failure.as_ref().is_some_and(|failure| {
                    queued < failure.finished
                        && endpoint == failure.endpoint
                        && endpoint_confirmed == failure.endpoint_confirmed
                });
                if let Some(refreshed) = refreshed.as_ref().filter(|done| {
                    connected && reconnect && !dial_failed && !done.load(Ordering::SeqCst)
                }) {
                    // Keep using the old path if the peer cannot be reached in time.
                    let dial = async {
                        let addr = match endpoint {
                            Some(addr) => addr,
                            None => transport.known_endpoint(&to_node_id).await?,
                        };
                        if !endpoint_confirmed && !is_global_endpoint(addr) {
                            return None;
                        }
                        transport.connect(&to_node_id, addr).await.ok()
                    };
                    if matches!(timeout(RECONNECT_TIMEOUT, dial).await, Ok(Some(()))) {
                        refreshed.store(true, Ordering::SeqCst);
                    }
                } else if !connected && !dial_failed {
                    if let Some(endpoint) = endpoint {
                        connected =
                            timeout(CONNECT_TIMEOUT, transport.connect(&to_node_id, endpoint))
                                .await
                                .is_ok_and(|result| result.is_ok());
                    }
                    if !connected {
                        let known = timeout(CONNECT_TIMEOUT, transport.known_endpoint(&to_node_id))
                            .await
                            .ok()
                            .flatten();
                        let known_allowed = match known {
                            Some(endpoint) => endpoint_confirmed || is_global_endpoint(endpoint),
                            None => endpoint_confirmed,
                        };
                        if known_allowed {
                            connected =
                                timeout(CONNECT_TIMEOUT, transport.connect_known(&to_node_id))
                                    .await
                                    .is_ok_and(|result| matches!(result, Ok(true)));
                        }
                    }
                    *last_failure = (!connected).then(|| FailedDial {
                        finished: Instant::now(),
                        endpoint,
                        endpoint_confirmed,
                    });
                    if let Some(refreshed) = &refreshed {
                        refreshed.store(connected, Ordering::SeqCst);
                    }
                }
                drop(last_failure);
                if generation.load(Ordering::SeqCst) != current_generation {
                    return;
                }
                if connected {
                    let direct_payload = raw_payload.clone();
                    let direct_sent =
                        timeout(SEND_TIMEOUT, transport.send(&to_node_id, direct_payload))
                            .await
                            .is_ok_and(|result| result.is_ok());
                    if direct_sent {
                        return;
                    }
                    if generation.load(Ordering::SeqCst) != current_generation {
                        return;
                    }
                }
                let _ = timeout(
                    SEND_TIMEOUT,
                    transport.send_relayed(&to_node_id, raw_payload),
                )
                .await;
            };
            if let (Some(work), Some(expiry)) = (work, expiry) {
                let remaining = expiry.saturating_sub(unix_now());
                if remaining > 0 {
                    let bounded = timeout(Duration::from_secs(remaining), send);
                    work.tasks.spawn(async move {
                        let _ = bounded.await;
                    });
                }
            } else {
                tokio::spawn(send);
            }
        }
    }

    fn emit_events(&self, events: Vec<ChatEvent>, now: u64) {
        for event in events {
            match event {
                ChatEvent::Unread {
                    contact_signing_key,
                } => {
                    let Some(contact) = self
                        .engine
                        .as_ref()
                        .and_then(|engine| engine.profile(now).ok())
                        .and_then(|profile| {
                            profile
                                .contacts
                                .into_iter()
                                .find(|contact| contact.signing_key == contact_signing_key)
                        })
                    else {
                        continue;
                    };
                    if contact.muted {
                        continue;
                    }
                    self.sink
                        .emit_unread(&contact_signing_key, contact.alias.as_deref());
                }
                ChatEvent::AddressProof {
                    contact_signing_key,
                    address,
                    verified_at,
                } => {
                    self.sink
                        .emit_address_proof(&contact_signing_key, &address, verified_at);
                }
            }
        }
    }

    async fn require_engine(&mut self, access: &ChatAccess, now: u64) -> Result<&mut ChatEngine> {
        if self.engine.is_none() {
            let enabled = match self.host.build_service(access, now, false, None).await {
                Ok(service) => match service.profile(now) {
                    Ok(_) => true,
                    Err(ChatError::Disabled) => false,
                    Err(error) => return Err(error.into()),
                },
                Err(error) if is_disabled_error(&error) => false,
                Err(error) => return Err(error),
            };
            if !enabled {
                return Err(ChatError::Disabled.into());
            }
            return Err(ChatRuntimeError::Offline);
        }
        Ok(self.engine.as_mut().expect("engine is present"))
    }

    async fn handle_command(&mut self, command: ChatCommand, now: u64) {
        if matches!(command, ChatCommand::Stop) {
            self.drop_engine();
            return;
        }
        let mut outbox = Vec::new();
        let mut events = Vec::new();
        match command {
            ChatCommand::Stop => unreachable!("stop is handled before dispatch"),
            ChatCommand::Status { reply } => {
                let result = self.host.status(now).await;
                let _ = reply.send(result);
            }
            ChatCommand::Enable { reply } => {
                let result = self.cmd_enable(now, &mut outbox, &mut events).await;
                let _ = reply.send(result);
            }
            ChatCommand::Disable { reply } => {
                self.drop_engine();
                let result = self.host.disable(now).await;
                let _ = reply.send(result);
            }
            ChatCommand::Profile { reply } => {
                let result = self.cmd_profile(now, &mut outbox, &mut events).await;
                let _ = reply.send(result);
            }
            ChatCommand::RotateInvitation { reply } => {
                let result = self.cmd_rotate(now, &mut outbox, &mut events).await;
                let _ = reply.send(result);
            }
            ChatCommand::ImportContact {
                qr,
                alias,
                replace,
                reply,
            } => {
                let result = self
                    .cmd_import(
                        &qr,
                        alias.as_deref(),
                        replace,
                        now,
                        &mut outbox,
                        &mut events,
                    )
                    .await;
                let _ = reply.send(result);
            }
            ChatCommand::ConfirmEndpoint { signing_key, reply } => {
                let result = self
                    .cmd_confirm_endpoint(&signing_key, now, &mut outbox, &mut events)
                    .await;
                let _ = reply.send(result);
            }
            ChatCommand::RemoveContact { signing_key, reply } => {
                let result = self
                    .cmd_remove(&signing_key, now, &mut outbox, &mut events)
                    .await;
                let _ = reply.send(result);
            }
            ChatCommand::Block { signing_key, reply } => {
                let result = self
                    .cmd_block(&signing_key, now, &mut outbox, &mut events)
                    .await;
                let _ = reply.send(result);
            }
            ChatCommand::Unblock { signing_key, reply } => {
                let result = self
                    .cmd_unblock(&signing_key, now, &mut outbox, &mut events)
                    .await;
                let _ = reply.send(result);
            }
            ChatCommand::Request { signing_key, reply } => {
                let result = self
                    .cmd_request(&signing_key, now, &mut outbox, &mut events)
                    .await;
                let _ = reply.send(result);
            }
            ChatCommand::Accept { signing_key, reply } => {
                let result = self
                    .cmd_accept(&signing_key, now, &mut outbox, &mut events)
                    .await;
                let _ = reply.send(result);
            }
            ChatCommand::Decline { signing_key, reply } => {
                let result = self
                    .cmd_decline(&signing_key, now, &mut outbox, &mut events)
                    .await;
                let _ = reply.send(result);
            }
            ChatCommand::Send {
                signing_key,
                body,
                thread,
                magnet,
                reply,
            } => {
                let result = self
                    .cmd_send(
                        &signing_key,
                        &body,
                        thread,
                        magnet,
                        now,
                        &mut outbox,
                        &mut events,
                    )
                    .await;
                let _ = reply.send(result);
            }
            ChatCommand::List {
                signing_key,
                limit,
                before,
                filter,
                reply,
            } => {
                let result = self
                    .cmd_list(
                        &signing_key,
                        limit,
                        before,
                        filter,
                        now,
                        &mut outbox,
                        &mut events,
                    )
                    .await;
                let _ = reply.send(result);
            }
            ChatCommand::ListThreads { signing_key, reply } => {
                let result = self
                    .cmd_list_threads(&signing_key, now, &mut outbox, &mut events)
                    .await;
                let _ = reply.send(result);
            }
            ChatCommand::SetMuted {
                signing_key,
                muted,
                reply,
            } => {
                let result = self
                    .cmd_set_muted(&signing_key, muted, now, &mut outbox, &mut events)
                    .await;
                let _ = reply.send(result);
            }
            ChatCommand::SetPresence {
                signing_key,
                enabled,
                reply,
            } => {
                let result = self
                    .cmd_set_presence(&signing_key, enabled, now, &mut outbox, &mut events)
                    .await;
                let _ = reply.send(result);
            }
            ChatCommand::PrepareProof {
                contact_signing_key,
                address,
                reply,
            } => {
                let result = self
                    .cmd_prepare_proof(
                        &contact_signing_key,
                        &address,
                        now,
                        &mut outbox,
                        &mut events,
                    )
                    .await;
                let _ = reply.send(result);
            }
            ChatCommand::ProofMessage {
                contact_signing_key,
                address,
                challenge_hex,
                issued_at,
                expires_at,
                reply,
            } => {
                let result = self
                    .cmd_proof_message(
                        &contact_signing_key,
                        &address,
                        &challenge_hex,
                        issued_at,
                        expires_at,
                        now,
                        &mut outbox,
                        &mut events,
                    )
                    .await;
                let _ = reply.send(result);
            }
            ChatCommand::SendProof {
                contact_signing_key,
                payload,
                reply,
            } => {
                let result = self
                    .cmd_send_proof(&contact_signing_key, payload, now, &mut outbox, &mut events)
                    .await;
                let _ = reply.send(result);
            }
        }
        self.dispatch(outbox);
        self.emit_events(events, now);
    }

    async fn cmd_enable(
        &mut self,
        now: u64,
        outbox: &mut Vec<Outbound>,
        events: &mut Vec<ChatEvent>,
    ) -> Result<ChatProfile> {
        let access = self.prepare(now, outbox, events).await?;
        let route = self.require_route()?;
        if self.engine.is_some() {
            let (profile, datagrams) = {
                let engine = self.engine.as_mut().expect("engine is present");
                engine.enable(now)?
            };
            self.enqueue_engine_datagrams(datagrams, outbox);
            self.refresh_probe();
            return Ok(profile);
        }
        let service = self
            .host
            .build_service(&access, now, true, Some(route))
            .await?;
        let profile = service.enable(now)?;
        let mut engine = ChatEngine::from_service(service, route);
        let output = engine.tick(now)?;
        let snapshot = self.host.wallet_snapshot(access.network).await?;
        self.engine_route = Some(route);
        self.engine_snapshot = Some(snapshot);
        self.engine = Some(engine);
        self.enqueue_engine_datagrams(output.datagrams, outbox);
        events.extend(output.events);
        self.refresh_probe();
        Ok(profile)
    }

    async fn cmd_profile(
        &mut self,
        now: u64,
        outbox: &mut Vec<Outbound>,
        events: &mut Vec<ChatEvent>,
    ) -> Result<ChatProfile> {
        let access = self.prepare(now, outbox, events).await?;
        let route = self.require_route()?;
        if let Some(engine) = self.engine.as_ref() {
            let profile = engine.profile(now)?;
            self.refresh_probe();
            return Ok(profile);
        }
        let service = self
            .host
            .build_service(&access, now, false, Some(route))
            .await?;
        Ok(service.profile(now)?)
    }

    async fn cmd_rotate(
        &mut self,
        now: u64,
        outbox: &mut Vec<Outbound>,
        events: &mut Vec<ChatEvent>,
    ) -> Result<ChatProfile> {
        let access = self.prepare(now, outbox, events).await?;
        let route = self.require_route()?;
        if let Some(engine) = self.engine.as_ref() {
            let profile = engine.rotate_invitation(now)?;
            self.refresh_probe();
            return Ok(profile);
        }
        let service = self
            .host
            .build_service(&access, now, false, Some(route))
            .await?;
        service.profile(now)?;
        Ok(service.rotate_invitation(now)?)
    }

    #[allow(clippy::too_many_arguments)]
    async fn cmd_import(
        &mut self,
        qr: &str,
        alias: Option<&str>,
        replace: bool,
        now: u64,
        outbox: &mut Vec<Outbound>,
        events: &mut Vec<ChatEvent>,
    ) -> Result<ChatProfile> {
        let access = self.prepare(now, outbox, events).await?;
        let route = self.require_route()?;
        if let Some(engine) = self.engine.as_ref() {
            let profile = engine.import_contact(qr, alias, replace, now)?;
            self.renewals.retain(|id, work| {
                let Some(renewal) = engine.active_renewal(id) else {
                    return false;
                };
                profile.contacts.iter().any(|contact| {
                    contact.signing_key == renewal.signing_key
                        && contact.overlay_node_id.as_ref() == Some(id)
                        && contact.endpoint == work.endpoint.map(|addr| addr.to_string())
                        && contact.endpoint_confirmed
                        && contact_can_exchange(contact)
                })
            });
            self.refresh_probe();
            return Ok(profile);
        }
        let service = self
            .host
            .build_service(&access, now, false, Some(route))
            .await?;
        service.profile(now)?;
        Ok(service.import_contact(qr, alias, replace, now)?)
    }

    #[allow(clippy::too_many_arguments)]
    async fn cmd_confirm_endpoint(
        &mut self,
        signing_key: &str,
        now: u64,
        outbox: &mut Vec<Outbound>,
        events: &mut Vec<ChatEvent>,
    ) -> Result<ChatProfile> {
        let access = self.prepare(now, outbox, events).await?;
        let route = self.require_route()?;
        if let Some(engine) = self.engine.as_ref() {
            let profile = engine.confirm_endpoint(signing_key, now)?;
            self.refresh_probe();
            return Ok(profile);
        }
        let service = self
            .host
            .build_service(&access, now, false, Some(route))
            .await?;
        service.profile(now)?;
        Ok(service.confirm_endpoint(signing_key, now)?)
    }

    async fn cmd_remove(
        &mut self,
        signing_key: &str,
        now: u64,
        outbox: &mut Vec<Outbound>,
        events: &mut Vec<ChatEvent>,
    ) -> Result<ChatProfile> {
        let access = self.prepare(now, outbox, events).await?;
        let route = self.require_route()?;
        if self.engine.is_some() {
            let profile = {
                let engine = self.engine.as_mut().expect("engine is present");
                engine.remove_contact(signing_key, now)?
            };
            self.refresh_probe();
            return Ok(profile);
        }
        let service = self
            .host
            .build_service(&access, now, false, Some(route))
            .await?;
        service.profile(now)?;
        Ok(service.remove_contact(signing_key, now)?)
    }

    async fn cmd_block(
        &mut self,
        signing_key: &str,
        now: u64,
        outbox: &mut Vec<Outbound>,
        events: &mut Vec<ChatEvent>,
    ) -> Result<ChatProfile> {
        let access = self.prepare(now, outbox, events).await?;
        let route = self.require_route()?;
        if self.engine.is_some() {
            let profile = {
                let engine = self.engine.as_mut().expect("engine is present");
                engine.block(signing_key, now)?
            };
            self.refresh_probe();
            return Ok(profile);
        }
        let service = self
            .host
            .build_service(&access, now, false, Some(route))
            .await?;
        service.profile(now)?;
        Ok(service.block(signing_key, now)?)
    }

    async fn cmd_unblock(
        &mut self,
        signing_key: &str,
        now: u64,
        outbox: &mut Vec<Outbound>,
        events: &mut Vec<ChatEvent>,
    ) -> Result<ChatProfile> {
        let access = self.prepare(now, outbox, events).await?;
        let route = self.require_route()?;
        if self.engine.is_some() {
            let profile = {
                let engine = self.engine.as_mut().expect("engine is present");
                engine.unblock(signing_key, now)?
            };
            self.refresh_probe();
            return Ok(profile);
        }
        let service = self
            .host
            .build_service(&access, now, false, Some(route))
            .await?;
        service.profile(now)?;
        Ok(service.unblock(signing_key, now)?)
    }

    async fn cmd_request(
        &mut self,
        signing_key: &str,
        now: u64,
        outbox: &mut Vec<Outbound>,
        events: &mut Vec<ChatEvent>,
    ) -> Result<ChatProfile> {
        let access = self.prepare(now, outbox, events).await?;
        self.require_route()?;
        let (profile, datagrams) = {
            let engine = self.require_engine(&access, now).await?;
            let datagrams = engine.request_contact(signing_key, now)?;
            let profile = engine.profile(now)?;
            (profile, datagrams)
        };
        self.enqueue_engine_datagrams(datagrams, outbox);
        self.refresh_probe();
        Ok(profile)
    }

    async fn cmd_accept(
        &mut self,
        signing_key: &str,
        now: u64,
        outbox: &mut Vec<Outbound>,
        events: &mut Vec<ChatEvent>,
    ) -> Result<ChatProfile> {
        let access = self.prepare(now, outbox, events).await?;
        self.require_route()?;
        let (profile, datagrams) = {
            let engine = self.require_engine(&access, now).await?;
            let datagrams = engine.accept_contact(signing_key, now)?;
            let profile = engine.profile(now)?;
            (profile, datagrams)
        };
        self.enqueue_engine_datagrams(datagrams, outbox);
        self.refresh_probe();
        Ok(profile)
    }

    async fn cmd_decline(
        &mut self,
        signing_key: &str,
        now: u64,
        outbox: &mut Vec<Outbound>,
        events: &mut Vec<ChatEvent>,
    ) -> Result<ChatProfile> {
        let access = self.prepare(now, outbox, events).await?;
        self.require_route()?;
        let (profile, datagrams) = {
            let engine = self.require_engine(&access, now).await?;
            let datagrams = engine.decline_contact(signing_key, now)?;
            let profile = engine.profile(now)?;
            (profile, datagrams)
        };
        self.enqueue_engine_datagrams(datagrams, outbox);
        self.refresh_probe();
        Ok(profile)
    }

    #[allow(clippy::too_many_arguments)]
    async fn cmd_send(
        &mut self,
        signing_key: &str,
        body: &str,
        thread: Option<ThreadRef>,
        magnet: Option<MagnetCard>,
        now: u64,
        outbox: &mut Vec<Outbound>,
        events: &mut Vec<ChatEvent>,
    ) -> Result<StoredMessage> {
        let access = self.prepare(now, outbox, events).await?;
        self.require_route()?;
        let (stored, datagrams) = {
            let engine = self.require_engine(&access, now).await?;
            let (stored, datagrams) = if thread.is_some() || magnet.is_some() {
                engine.queue_structured_message(signing_key, body, thread, magnet, now)?
            } else {
                engine.queue_message(signing_key, body, now)?
            };
            (stored, datagrams)
        };
        self.enqueue_engine_datagrams(datagrams, outbox);
        self.refresh_probe();
        Ok(stored)
    }

    #[allow(clippy::too_many_arguments)]
    async fn cmd_list(
        &mut self,
        signing_key: &str,
        limit: usize,
        before: Option<u64>,
        filter: ThreadFilter,
        now: u64,
        outbox: &mut Vec<Outbound>,
        events: &mut Vec<ChatEvent>,
    ) -> Result<Vec<StoredMessage>> {
        let limit = limit.clamp(1, vtorrent_chat::MAX_MESSAGES_PER_CONTACT);
        let access = self.prepare(now, outbox, events).await?;
        if let Some(engine) = self.engine.as_ref() {
            let messages = engine.list_messages(signing_key, limit, before, filter)?;
            self.refresh_probe();
            return Ok(messages);
        }
        let service = self.host.build_service(&access, now, false, None).await?;
        service.profile(now)?;
        Ok(service.list_messages(signing_key, limit, before, filter)?)
    }

    #[allow(clippy::too_many_arguments)]
    async fn cmd_list_threads(
        &mut self,
        signing_key: &str,
        now: u64,
        outbox: &mut Vec<Outbound>,
        events: &mut Vec<ChatEvent>,
    ) -> Result<Vec<ThreadSummary>> {
        let access = self.prepare(now, outbox, events).await?;
        if let Some(engine) = self.engine.as_ref() {
            let threads = engine.list_threads(signing_key)?;
            self.refresh_probe();
            return Ok(threads);
        }
        let service = self.host.build_service(&access, now, false, None).await?;
        service.profile(now)?;
        Ok(service.list_threads(signing_key)?)
    }

    #[allow(clippy::too_many_arguments)]
    async fn cmd_set_muted(
        &mut self,
        signing_key: &str,
        muted: bool,
        now: u64,
        outbox: &mut Vec<Outbound>,
        events: &mut Vec<ChatEvent>,
    ) -> Result<ChatProfile> {
        let access = self.prepare(now, outbox, events).await?;
        let route = self.require_route()?;
        if let Some(engine) = self.engine.as_ref() {
            engine.set_muted(signing_key, muted, now)?;
            let profile = engine.profile(now)?;
            self.refresh_probe();
            return Ok(profile);
        }
        let service = self
            .host
            .build_service(&access, now, false, Some(route))
            .await?;
        service.profile(now)?;
        service.set_muted(signing_key, muted, now)?;
        Ok(service.profile(now)?)
    }

    #[allow(clippy::too_many_arguments)]
    async fn cmd_set_presence(
        &mut self,
        signing_key: &str,
        enabled: bool,
        now: u64,
        outbox: &mut Vec<Outbound>,
        events: &mut Vec<ChatEvent>,
    ) -> Result<ChatProfile> {
        let access = self.prepare(now, outbox, events).await?;
        let route = self.require_route()?;
        if let Some(engine) = self.engine.as_ref() {
            engine.set_presence_enabled(signing_key, enabled, now)?;
            let profile = engine.profile(now)?;
            self.refresh_probe();
            return Ok(profile);
        }
        let service = self
            .host
            .build_service(&access, now, false, Some(route))
            .await?;
        service.profile(now)?;
        service.set_presence_enabled(signing_key, enabled, now)?;
        Ok(service.profile(now)?)
    }

    async fn proof_parties(
        &mut self,
        contact_signing_key: &str,
        now: u64,
        outbox: &mut Vec<Outbound>,
        events: &mut Vec<ChatEvent>,
    ) -> Result<(ChatNetwork, [u8; 33], [u8; 33])> {
        let access = self.prepare(now, outbox, events).await?;
        self.require_route()?;
        let profile = {
            let engine = self.require_engine(&access, now).await?;
            engine.profile(now)?
        };
        let contact_bytes: [u8; 33] = hex::decode(contact_signing_key)
            .ok()
            .and_then(|bytes| bytes.try_into().ok())
            .ok_or_else(|| {
                ChatRuntimeError::from(ChatError::Ineligible("invalid contact signing key".into()))
            })?;
        let normalized_contact = hex::encode(contact_bytes);
        let accepted = profile.contacts.iter().any(|contact| {
            contact.signing_key == normalized_contact && contact_can_exchange(contact)
        });
        if !accepted {
            return Err(
                ChatError::Ineligible("contact is not accepted for messaging".into()).into(),
            );
        }
        let sender_bytes: [u8; 33] = hex::decode(&profile.signing_key)
            .ok()
            .and_then(|bytes| bytes.try_into().ok())
            .ok_or_else(|| {
                ChatRuntimeError::from(ChatError::Corrupt("invalid chat signing key".into()))
            })?;
        Ok((access.network, sender_bytes, contact_bytes))
    }

    #[allow(clippy::too_many_arguments)]
    async fn cmd_prepare_proof(
        &mut self,
        contact_signing_key: &str,
        address: &str,
        now: u64,
        outbox: &mut Vec<Outbound>,
        events: &mut Vec<ChatEvent>,
    ) -> Result<AddressProofPreview> {
        let (network, from, to) = self
            .proof_parties(contact_signing_key, now, outbox, events)
            .await?;
        validate_proof_address(address)?;
        let challenge: [u8; 16] = rand::random();
        let issued_at = now;
        let expires_at = now.saturating_add(3_600);
        let message = vtorrent_chat::address_proof_message(
            network, &from, &to, address, &challenge, issued_at, expires_at,
        );
        Ok(AddressProofPreview {
            challenge_hex: hex::encode(challenge),
            issued_at,
            expires_at,
            message,
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn cmd_proof_message(
        &mut self,
        contact_signing_key: &str,
        address: &str,
        challenge_hex: &str,
        issued_at: u64,
        expires_at: u64,
        now: u64,
        outbox: &mut Vec<Outbound>,
        events: &mut Vec<ChatEvent>,
    ) -> Result<AddressProofMessage> {
        let (network, from, to) = self
            .proof_parties(contact_signing_key, now, outbox, events)
            .await?;
        validate_proof_address(address)?;
        let challenge = decode_proof_challenge(challenge_hex)?;
        vtorrent_chat::validate_address_proof_window(issued_at, expires_at, now)?;
        let message = vtorrent_chat::address_proof_message(
            network, &from, &to, address, &challenge, issued_at, expires_at,
        );
        Ok(AddressProofMessage {
            message,
            sender_signing_key: from,
            network,
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn cmd_send_proof(
        &mut self,
        contact_signing_key: &str,
        payload: Vec<u8>,
        now: u64,
        outbox: &mut Vec<Outbound>,
        events: &mut Vec<ChatEvent>,
    ) -> Result<()> {
        let access = self.prepare(now, outbox, events).await?;
        self.require_route()?;
        let datagrams = {
            let engine = self.require_engine(&access, now).await?;
            engine.send_proof(contact_signing_key, payload, now)?
        };
        self.enqueue_engine_datagrams(datagrams, outbox);
        self.refresh_probe();
        Ok(())
    }

    async fn handle_ingress(&mut self, datagram: OverlayChatDatagram, now: u64) {
        let mut outbox = Vec::new();
        let mut events = Vec::new();
        match self.prepare(now, &mut outbox, &mut events).await {
            Ok(_) => {
                let handling = match self.engine.as_mut() {
                    Some(engine) => {
                        engine.handle_datagram(&datagram.from_node_id, &datagram.payload, now)
                    }
                    None => Ok(Default::default()),
                };
                match handling {
                    Ok(output) => {
                        self.enqueue_engine_datagrams(output.datagrams, &mut outbox);
                        events.extend(output.events);
                    }
                    Err(error) => {
                        tracing::debug!("chat ingress dropped: {}", error);
                        if matches!(error, ChatError::Disabled) {
                            self.drop_engine();
                        }
                    }
                }
            }
            Err(error) => tracing::debug!("chat ingress dropped: {}", error),
        }
        self.refresh_probe();
        self.dispatch(outbox);
        self.emit_events(events, now);
    }

    async fn tick_engine(&mut self, now: u64) {
        if self.engine.is_none() {
            return;
        }
        let mut outbox = Vec::new();
        let mut events = Vec::new();
        if let Err(error) = self.host.access(now).await {
            tracing::debug!("chat tick access check failed: {}", error);
            self.drop_engine();
            self.refresh_probe();
            self.emit_events(events, now);
            return;
        }
        let result = match self.engine.as_mut() {
            Some(engine) => engine.tick(now),
            None => Ok(Default::default()),
        };
        match result {
            Ok(output) => {
                self.enqueue_engine_datagrams(output.datagrams, &mut outbox);
                events.extend(output.events);
            }
            Err(error) => {
                tracing::debug!("chat tick failed: {}", error);
                if matches!(error, ChatError::Disabled) {
                    self.drop_engine();
                }
            }
        }
        self.refresh_probe();
        self.dispatch(outbox);
        self.emit_events(events, now);
    }

    async fn revalidate(&mut self, now: u64) {
        let mut outbox = Vec::new();
        let mut events = Vec::new();
        if let Err(error) = self.prepare(now, &mut outbox, &mut events).await {
            tracing::debug!("chat access revalidation failed: {}", error);
        }
        self.refresh_probe();
        self.dispatch(outbox);
        self.emit_events(events, now);
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::net::SocketAddr;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use tokio::sync::{mpsc, oneshot, watch};

    use vtorrent_chat::{
        ChatContact, ChatEngine, ChatError, ChatIdentity, ChatNetwork, ChatProfile, ChatRoute,
        ChatSecrets, ChatService, ChatState, ChatStore, DeliveryState, Direction, StoredMessage,
        ThreadFilter, ThreadSummary,
    };
    use vtorrent_node::node::{
        decode_chat_netmessage, encode_chat_netmessage, ChatOverlay, OverlayChatDatagram,
    };

    use super::{
        spawn_chat_runtime, ChatCommand, ChatRuntimeHandle, Outbound, Worker, WorkerProbe,
    };
    use crate::host::{ChatHost, NoopEventSink};
    use crate::transport::{ChatTransport, OverlayTransport};
    use crate::types::{
        AddressProofMessage, AddressProofPreview, ChatAccess, ChatAccessState, ChatRuntimeError,
        ChatStatus, WalletSnapshot,
    };
    use crate::{BoxFuture, Result};

    fn unix_now() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs()
    }

    fn test_secrets_dir(now: u64) -> (tempfile::TempDir, ChatSecrets) {
        let secrets = ChatSecrets::from_parts([0x11; 16], [0x22; 32], [0x33; 32], [0x44; 32], now);
        (tempfile::tempdir().unwrap(), secrets)
    }

    fn sample_contact(now: u64) -> ChatContact {
        let contact_secrets =
            ChatSecrets::from_parts([0x55; 16], [0x56; 32], [0x57; 32], [0x58; 32], now);
        let contact_identity = ChatIdentity::from_secrets(&contact_secrets).unwrap();
        ChatContact {
            signing_key: hex::encode(contact_identity.signing_public()),
            noise_key: hex::encode(contact_identity.noise_public()),
            overlay_node_id: Some(hex::encode([0x24u8; 32])),
            endpoint: None,
            endpoint_confirmed: false,
            alias: Some("Bob".into()),
            invitation_digest: hex::encode([0x25u8; 32]),
            added_at: now,
            invitation_token: None,
            outgoing_request: true,
            incoming_request: false,
            accepted_incoming: false,
            accepted_outgoing: true,
            request_id: None,
            outgoing_request_id: Some(hex::encode([0x26u8; 16])),
            muted: false,
            presence_enabled: false,
            last_seen_at: None,
            verified_address: None,
            verified_at: None,
        }
    }

    fn seed_store(
        dir: &Path,
        secrets: &ChatSecrets,
        network: ChatNetwork,
        now: u64,
        with_message: bool,
    ) -> String {
        let contact = sample_contact(now);
        let contact_key = contact.signing_key.clone();
        let store = ChatStore::new(dir, network, secrets).unwrap();
        let mut state = ChatState::new(&secrets.profile_id, now);
        state.enabled = true;
        state.contacts.push(contact);
        if with_message {
            state.messages.push(StoredMessage {
                message_id: hex::encode([0x31u8; 16]),
                contact_signing_key: contact_key.clone(),
                direction: Direction::Incoming,
                body: "stored locally".into(),
                timestamp: now,
                state: DeliveryState::Delivered,
                attempts: 0,
                next_retry_at: None,
                created_at: now,
                updated_at: now,
                thread: None,
                magnet: None,
            });
        }
        store.save(&state).unwrap();
        contact_key
    }

    struct FakeHost {
        dir: PathBuf,
        secrets: ChatSecrets,
        network: ChatNetwork,
        access: Mutex<Option<ChatNetwork>>,
        disable_calls: AtomicUsize,
    }

    impl FakeHost {
        fn new(dir: PathBuf, secrets: ChatSecrets, network: ChatNetwork) -> Self {
            Self {
                dir,
                secrets,
                network,
                access: Mutex::new(Some(network)),
                disable_calls: AtomicUsize::new(0),
            }
        }

        fn set_locked(&self) {
            *self.access.lock().unwrap() = None;
        }
    }

    impl ChatHost for FakeHost {
        fn status<'a>(&'a self, _now: u64) -> BoxFuture<'a, Result<ChatStatus>> {
            Box::pin(async {
                Ok(ChatStatus {
                    state: ChatAccessState::Enabled,
                    message: "Chat is enabled.".into(),
                    required_sats: 0,
                    balance_sats: 0,
                    restore_required: false,
                })
            })
        }

        fn access<'a>(&'a self, _now: u64) -> BoxFuture<'a, Result<ChatAccess>> {
            let access = *self.access.lock().unwrap();
            Box::pin(async move {
                access
                    .map(|network| ChatAccess { network })
                    .ok_or(ChatRuntimeError::Locked)
            })
        }

        fn build_service<'a>(
            &'a self,
            access: &'a ChatAccess,
            _now: u64,
            _create: bool,
            route: Option<ChatRoute>,
        ) -> BoxFuture<'a, Result<ChatService>> {
            let dir = self.dir.clone();
            let secrets = self.secrets.clone();
            let network = access.network;
            Box::pin(async move {
                let identity = ChatIdentity::from_secrets(&secrets)?;
                let store = ChatStore::new(&dir, network, &secrets)?;
                Ok(match route {
                    Some(route) => ChatService::with_route(identity, store, route),
                    None => ChatService::new(identity, store),
                })
            })
        }

        fn disable<'a>(&'a self, now: u64) -> BoxFuture<'a, Result<()>> {
            self.disable_calls.fetch_add(1, Ordering::SeqCst);
            let dir = self.dir.clone();
            let secrets = self.secrets.clone();
            let network = self.network;
            Box::pin(async move {
                let store = ChatStore::new(&dir, network, &secrets)?;
                if store.exists() {
                    let identity = ChatIdentity::from_secrets(&secrets)?;
                    ChatService::new(identity, store).disable(now)?;
                }
                Ok(())
            })
        }

        fn wallet_snapshot<'a>(
            &'a self,
            network: ChatNetwork,
        ) -> BoxFuture<'a, Result<WalletSnapshot>> {
            let path = self.dir.join("wallet.json");
            let profile_id = self.secrets.profile_id.clone();
            Box::pin(async move {
                Ok(WalletSnapshot {
                    wallet_path: Some(path),
                    network: Some(network),
                    profile_id: Some(profile_id),
                })
            })
        }
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum FakeGateMethod {
        IsConnected,
        Connect,
        ConnectKnown,
        Send,
    }

    struct FakeGate {
        method: FakeGateMethod,
        entered: Option<oneshot::Sender<()>>,
        release: Option<oneshot::Receiver<()>>,
        exited: Option<oneshot::Sender<()>>,
    }

    struct FakeTransport {
        node_id: String,
        endpoint: Option<SocketAddr>,
        known_endpoint: Option<SocketAddr>,
        sent: Mutex<Vec<(String, Vec<u8>)>>,
        connects: Mutex<Vec<(String, Option<SocketAddr>)>>,
        connected: Mutex<HashSet<String>>,
        relayed: Mutex<Vec<(String, Vec<u8>)>>,
        relay_result: Mutex<std::result::Result<bool, String>>,
        fail_connect: AtomicBool,
        fail_send: AtomicBool,
        gate: Mutex<Option<FakeGate>>,
    }

    type FakeGateParts = (
        Option<oneshot::Sender<()>>,
        Option<oneshot::Receiver<()>>,
        Option<oneshot::Sender<()>>,
    );

    impl FakeTransport {
        fn new(overlay: [u8; 32], endpoint: Option<SocketAddr>) -> Self {
            Self {
                node_id: hex::encode(overlay),
                endpoint,
                known_endpoint: None,
                sent: Mutex::new(Vec::new()),
                connects: Mutex::new(Vec::new()),
                connected: Mutex::new(HashSet::new()),
                relayed: Mutex::new(Vec::new()),
                relay_result: Mutex::new(Ok(false)),
                fail_connect: AtomicBool::new(false),
                fail_send: AtomicBool::new(false),
                gate: Mutex::new(None),
            }
        }

        fn with_known_endpoint(mut self, endpoint: Option<SocketAddr>) -> Self {
            self.known_endpoint = endpoint;
            self
        }

        fn set_fail_connect(&self, fail: bool) {
            self.fail_connect.store(fail, Ordering::SeqCst);
        }

        fn set_fail_send(&self, fail: bool) {
            self.fail_send.store(fail, Ordering::SeqCst);
        }

        fn set_relay_result(&self, result: std::result::Result<bool, String>) {
            *self.relay_result.lock().unwrap() = result;
        }

        fn arm_gate(
            &self,
            method: FakeGateMethod,
        ) -> (
            oneshot::Receiver<()>,
            oneshot::Sender<()>,
            oneshot::Receiver<()>,
        ) {
            let (entered_tx, entered_rx) = oneshot::channel();
            let (release_tx, release_rx) = oneshot::channel();
            let (exited_tx, exited_rx) = oneshot::channel();
            *self.gate.lock().unwrap() = Some(FakeGate {
                method,
                entered: Some(entered_tx),
                release: Some(release_rx),
                exited: Some(exited_tx),
            });
            (entered_rx, release_tx, exited_rx)
        }

        fn take_gate(&self, method: FakeGateMethod) -> Option<FakeGateParts> {
            let mut gate = self.gate.lock().unwrap();
            if gate
                .as_ref()
                .is_some_and(|pending| pending.method == method)
            {
                let pending = gate.take().expect("gate is present");
                Some((pending.entered, pending.release, pending.exited))
            } else {
                None
            }
        }

        fn sent_len(&self) -> usize {
            self.sent.lock().unwrap().len()
        }

        fn connect_count(&self) -> usize {
            self.connects.lock().unwrap().len()
        }

        fn relayed_len(&self) -> usize {
            self.relayed.lock().unwrap().len()
        }

        fn relayed(&self) -> Vec<(String, Vec<u8>)> {
            self.relayed.lock().unwrap().clone()
        }
    }

    impl ChatTransport for FakeTransport {
        fn node_id(&self) -> String {
            self.node_id.clone()
        }

        fn endpoint(&self) -> Option<SocketAddr> {
            self.endpoint
        }

        fn is_connected<'a>(
            &'a self,
            node_id: &'a str,
        ) -> BoxFuture<'a, std::result::Result<bool, String>> {
            let gate = self.take_gate(FakeGateMethod::IsConnected);
            Box::pin(async move {
                if let Some((entered, release, exited)) = gate {
                    if let Some(tx) = entered {
                        let _ = tx.send(());
                    }
                    if let Some(rx) = release {
                        let _ = rx.await;
                    }
                    let connected = self.connected.lock().unwrap().contains(node_id);
                    if let Some(tx) = exited {
                        let _ = tx.send(());
                    }
                    Ok(connected)
                } else {
                    Ok(self.connected.lock().unwrap().contains(node_id))
                }
            })
        }

        fn send<'a>(
            &'a self,
            node_id: &'a str,
            payload: Vec<u8>,
        ) -> BoxFuture<'a, std::result::Result<(), String>> {
            let gate = self.take_gate(FakeGateMethod::Send);
            let fail = self.fail_send.load(Ordering::SeqCst);
            Box::pin(async move {
                if let Some((entered, release, exited)) = gate {
                    if let Some(tx) = entered {
                        let _ = tx.send(());
                    }
                    if let Some(rx) = release {
                        let _ = rx.await;
                    }
                    self.sent
                        .lock()
                        .unwrap()
                        .push((node_id.to_string(), payload));
                    if let Some(tx) = exited {
                        let _ = tx.send(());
                    }
                    return if fail {
                        Err("send failed".into())
                    } else {
                        Ok(())
                    };
                }
                self.sent
                    .lock()
                    .unwrap()
                    .push((node_id.to_string(), payload));
                if fail {
                    Err("send failed".into())
                } else {
                    Ok(())
                }
            })
        }

        fn connect<'a>(
            &'a self,
            node_id: &'a str,
            endpoint: SocketAddr,
        ) -> BoxFuture<'a, std::result::Result<(), String>> {
            let gate = self.take_gate(FakeGateMethod::Connect);
            let fail = self.fail_connect.load(Ordering::SeqCst);
            Box::pin(async move {
                if let Some((entered, release, exited)) = gate {
                    if let Some(tx) = entered {
                        let _ = tx.send(());
                    }
                    if let Some(rx) = release {
                        let _ = rx.await;
                    }
                    self.connects
                        .lock()
                        .unwrap()
                        .push((node_id.to_string(), Some(endpoint)));
                    let result = if fail {
                        Err("connect failed".into())
                    } else {
                        self.connected.lock().unwrap().insert(node_id.to_string());
                        Ok(())
                    };
                    if let Some(tx) = exited {
                        let _ = tx.send(());
                    }
                    return result;
                }
                self.connects
                    .lock()
                    .unwrap()
                    .push((node_id.to_string(), Some(endpoint)));
                if fail {
                    Err("connect failed".into())
                } else {
                    self.connected.lock().unwrap().insert(node_id.to_string());
                    Ok(())
                }
            })
        }

        fn connect_known<'a>(
            &'a self,
            node_id: &'a str,
        ) -> BoxFuture<'a, std::result::Result<bool, String>> {
            let gate = self.take_gate(FakeGateMethod::ConnectKnown);
            let fail = self.fail_connect.load(Ordering::SeqCst);
            Box::pin(async move {
                if let Some((entered, release, exited)) = gate {
                    if let Some(tx) = entered {
                        let _ = tx.send(());
                    }
                    if let Some(rx) = release {
                        let _ = rx.await;
                    }
                    self.connects
                        .lock()
                        .unwrap()
                        .push((node_id.to_string(), None));
                    let result = if fail {
                        Err("connect failed".into())
                    } else {
                        self.connected.lock().unwrap().insert(node_id.to_string());
                        Ok(true)
                    };
                    if let Some(tx) = exited {
                        let _ = tx.send(());
                    }
                    return result;
                }
                self.connects
                    .lock()
                    .unwrap()
                    .push((node_id.to_string(), None));
                if fail {
                    Err("connect failed".into())
                } else {
                    self.connected.lock().unwrap().insert(node_id.to_string());
                    Ok(true)
                }
            })
        }

        fn known_endpoint<'a>(&'a self, _node_id: &'a str) -> BoxFuture<'a, Option<SocketAddr>> {
            let endpoint = self.known_endpoint;
            Box::pin(async move { endpoint })
        }

        fn send_relayed<'a>(
            &'a self,
            target_node_id: &'a str,
            payload: Vec<u8>,
        ) -> BoxFuture<'a, std::result::Result<bool, String>> {
            self.relayed
                .lock()
                .unwrap()
                .push((target_node_id.to_string(), payload));
            let result = self.relay_result.lock().unwrap().clone();
            Box::pin(async move { result })
        }
    }

    type SpawnedRuntime = (
        ChatRuntimeHandle,
        mpsc::Sender<OverlayChatDatagram>,
        watch::Sender<Option<Arc<dyn ChatTransport>>>,
    );

    fn spawn_runtime(
        host: Arc<FakeHost>,
        transport: Option<Arc<dyn ChatTransport>>,
    ) -> SpawnedRuntime {
        let (chat_tx, chat_rx) = mpsc::channel(16);
        let (transport_tx, transport_rx) = watch::channel(transport);
        let handle = spawn_chat_runtime(host, chat_rx, transport_rx, Arc::new(NoopEventSink));
        (handle, chat_tx, transport_tx)
    }

    async fn send_command<T>(
        handle: &ChatRuntimeHandle,
        make: impl FnOnce(oneshot::Sender<Result<T>>) -> ChatCommand,
    ) -> Result<T> {
        let (reply, rx) = oneshot::channel();
        handle.sender().send(make(reply)).await.unwrap();
        rx.await.unwrap()
    }

    async fn wait_until(mut condition: impl FnMut() -> bool) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while !condition() {
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for condition"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    fn test_dispatch_worker(
        transport: Arc<FakeTransport>,
    ) -> (Worker<FakeHost, NoopEventSink>, tempfile::TempDir) {
        let now = unix_now();
        let (dir, secrets) = test_secrets_dir(now);
        let host = Arc::new(FakeHost::new(
            dir.path().to_path_buf(),
            secrets,
            ChatNetwork::Testnet,
        ));
        let worker = Worker {
            host,
            sink: Arc::new(NoopEventSink),
            engine: None,
            engine_route: None,
            engine_snapshot: None,
            transport: Some(transport as Arc<dyn ChatTransport>),
            generation: Arc::new(AtomicU64::new(0)),
            connect_guards: Default::default(),
            renewals: Default::default(),
            probe: Arc::new(WorkerProbe::default()),
        };
        (worker, dir)
    }

    struct EstablishedWorkerPair {
        _dir: tempfile::TempDir,
        _b_dir: tempfile::TempDir,
        transport: Arc<FakeTransport>,
        worker: Worker<FakeHost, NoopEventSink>,
        b_engine: ChatEngine,
        local_overlay_hex: String,
        b_overlay_hex: String,
        b_key: String,
        now: u64,
    }

    async fn established_worker_pair(
        local_overlay: [u8; 32],
        b_overlay: [u8; 32],
    ) -> EstablishedWorkerPair {
        established_pair_at(local_overlay, b_overlay, None).await
    }

    async fn established_pair_at(
        local_overlay: [u8; 32],
        b_overlay: [u8; 32],
        endpoint: Option<SocketAddr>,
    ) -> EstablishedWorkerPair {
        let now = unix_now();
        let (dir, secrets) = test_secrets_dir(now);
        let host = Arc::new(FakeHost::new(
            dir.path().to_path_buf(),
            secrets.clone(),
            ChatNetwork::Testnet,
        ));
        let local_endpoint: SocketAddr = "127.0.0.1:22551".parse().unwrap();
        let local_overlay_hex = hex::encode(local_overlay);
        let b_overlay_hex = hex::encode(b_overlay);
        let identity = ChatIdentity::from_secrets(&secrets).unwrap();
        let a_key = hex::encode(identity.signing_public());
        let store = ChatStore::new(dir.path(), ChatNetwork::Testnet, &secrets).unwrap();
        let route = ChatRoute {
            overlay_node_id: local_overlay,
            endpoint: Some(local_endpoint),
        };
        let mut a_engine = ChatEngine::new(identity, store, route);
        a_engine.enable(now).unwrap();

        let b_secrets =
            ChatSecrets::from_parts([0x66; 16], [0x67; 32], [0x68; 32], [0x69; 32], now);
        let b_identity = ChatIdentity::from_secrets(&b_secrets).unwrap();
        let b_key = hex::encode(b_identity.signing_public());
        let b_dir = tempfile::tempdir().unwrap();
        let b_store = ChatStore::new(b_dir.path(), ChatNetwork::Testnet, &b_secrets).unwrap();
        let mut b_engine = ChatEngine::new(
            b_identity,
            b_store,
            ChatRoute {
                overlay_node_id: b_overlay,
                endpoint,
            },
        );
        let (b_profile, _) = b_engine.enable(now).unwrap();
        let b_qr = b_profile.qr.unwrap();

        a_engine
            .import_contact(&b_qr, Some("Bob"), false, now + 1)
            .unwrap();
        let request = a_engine.request_contact(&b_key, now + 2).unwrap();
        assert_eq!(request.len(), 1);
        let b_out = b_engine
            .handle_datagram(&local_overlay_hex, &request[0].payload, now + 2)
            .unwrap();
        assert_eq!(b_out.datagrams.len(), 1);
        let a_out = a_engine
            .handle_datagram(&b_overlay_hex, &b_out.datagrams[0].payload, now + 2)
            .unwrap();
        assert!(a_out.datagrams.is_empty());
        let accept = b_engine.accept_contact(&a_key, now + 3).unwrap();
        assert_eq!(accept.len(), 1);
        let a_out = a_engine
            .handle_datagram(&b_overlay_hex, &accept[0].payload, now + 3)
            .unwrap();
        assert!(a_out.datagrams.is_empty());

        let transport = Arc::new(FakeTransport::new(local_overlay, Some(local_endpoint)));
        let snapshot = host.wallet_snapshot(ChatNetwork::Testnet).await.unwrap();
        let worker = Worker {
            host,
            sink: Arc::new(NoopEventSink),
            engine: Some(a_engine),
            engine_route: Some(route),
            engine_snapshot: Some(snapshot),
            transport: Some(transport.clone() as Arc<dyn ChatTransport>),
            generation: Arc::new(AtomicU64::new(0)),
            connect_guards: Default::default(),
            renewals: Default::default(),
            probe: Arc::new(WorkerProbe::default()),
        };
        EstablishedWorkerPair {
            _dir: dir,
            _b_dir: b_dir,
            transport,
            worker,
            b_engine,
            local_overlay_hex,
            b_overlay_hex,
            b_key,
            now,
        }
    }

    #[tokio::test]
    async fn runtime_routes_commands_and_keeps_engine_state() {
        let now = unix_now();
        let (dir, secrets) = test_secrets_dir(now);
        let host = Arc::new(FakeHost::new(
            dir.path().to_path_buf(),
            secrets,
            ChatNetwork::Testnet,
        ));
        let transport = Arc::new(FakeTransport::new(
            [0xB1; 32],
            Some("127.0.0.1:22526".parse().unwrap()),
        ));
        let transport_dyn = transport.clone() as Arc<dyn ChatTransport>;
        let (handle, _chat_tx, _transport_tx) = spawn_runtime(host.clone(), Some(transport_dyn));

        let status: ChatStatus = send_command(&handle, |reply| ChatCommand::Status { reply })
            .await
            .unwrap();
        assert_eq!(status.state, ChatAccessState::Enabled);

        let profile: ChatProfile = send_command(&handle, |reply| ChatCommand::Enable { reply })
            .await
            .unwrap();
        assert!(profile.enabled);
        assert!(handle.engine_active_for_test());

        let profile: ChatProfile = send_command(&handle, |reply| ChatCommand::Profile { reply })
            .await
            .unwrap();
        assert!(profile.enabled);

        let threads: Vec<ThreadSummary> = send_command(&handle, |reply| ChatCommand::ListThreads {
            signing_key: profile.signing_key.clone(),
            reply,
        })
        .await
        .unwrap();
        assert!(threads.is_empty());

        send_command::<()>(&handle, |reply| ChatCommand::Disable { reply })
            .await
            .unwrap();
        assert_eq!(host.disable_calls.load(Ordering::SeqCst), 1);
        assert!(!handle.engine_active_for_test());

        let profile: ChatProfile = send_command(&handle, |reply| ChatCommand::Enable { reply })
            .await
            .unwrap();
        assert!(profile.enabled);
        assert!(handle.engine_active_for_test());

        handle.sender().send(ChatCommand::Stop).await.unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while handle.engine_active_for_test() {
            assert!(
                tokio::time::Instant::now() < deadline,
                "Stop did not drop the engine"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    #[tokio::test]
    async fn runtime_drops_engine_on_access_loss() {
        let now = unix_now();
        let (dir, secrets) = test_secrets_dir(now);
        let host = Arc::new(FakeHost::new(
            dir.path().to_path_buf(),
            secrets,
            ChatNetwork::Testnet,
        ));
        let transport = Arc::new(FakeTransport::new(
            [0xB2; 32],
            Some("127.0.0.1:22527".parse().unwrap()),
        ));
        let transport_dyn = transport.clone() as Arc<dyn ChatTransport>;
        let (handle, _chat_tx, _transport_tx) = spawn_runtime(host.clone(), Some(transport_dyn));

        let profile: ChatProfile = send_command(&handle, |reply| ChatCommand::Enable { reply })
            .await
            .unwrap();
        assert!(handle.engine_active_for_test());

        host.set_locked();
        let result: Result<Vec<StoredMessage>> = send_command(&handle, |reply| ChatCommand::List {
            signing_key: profile.signing_key.clone(),
            limit: 50,
            before: None,
            filter: ThreadFilter::All,
            reply,
        })
        .await;
        assert!(matches!(result, Err(ChatRuntimeError::Locked)));
        assert!(!handle.engine_active_for_test());
    }

    #[tokio::test]
    async fn runtime_local_history_works_without_route_and_network_commands_are_offline() {
        let now = unix_now();
        let (dir, secrets) = test_secrets_dir(now);
        let contact_key = seed_store(dir.path(), &secrets, ChatNetwork::Testnet, now, true);
        let host = Arc::new(FakeHost::new(
            dir.path().to_path_buf(),
            secrets,
            ChatNetwork::Testnet,
        ));
        let (handle, _chat_tx, _transport_tx) = spawn_runtime(host.clone(), None);

        let messages: Vec<StoredMessage> = send_command(&handle, |reply| ChatCommand::List {
            signing_key: contact_key.clone(),
            limit: 50,
            before: None,
            filter: ThreadFilter::All,
            reply,
        })
        .await
        .unwrap();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].body, "stored locally");

        let enable: Result<ChatProfile> =
            send_command(&handle, |reply| ChatCommand::Enable { reply }).await;
        assert!(matches!(enable, Err(ChatRuntimeError::Offline)));

        let request: Result<ChatProfile> = send_command(&handle, |reply| ChatCommand::Request {
            signing_key: contact_key.clone(),
            reply,
        })
        .await;
        assert!(matches!(request, Err(ChatRuntimeError::Offline)));

        let send: Result<StoredMessage> = send_command(&handle, |reply| ChatCommand::Send {
            signing_key: contact_key.clone(),
            body: "hello".into(),
            thread: None,
            magnet: None,
            reply,
        })
        .await;
        assert!(matches!(send, Err(ChatRuntimeError::Offline)));

        send_command::<()>(&handle, |reply| ChatCommand::Disable { reply })
            .await
            .unwrap();
        assert_eq!(host.disable_calls.load(Ordering::SeqCst), 1);
        let store = ChatStore::new(dir.path(), ChatNetwork::Testnet, &host.secrets).unwrap();
        assert!(!store.load(now).unwrap().enabled);
    }

    #[tokio::test]
    async fn runtime_validates_proof_inputs() {
        let now = unix_now();
        let (dir, secrets) = test_secrets_dir(now);
        let contact_key = seed_store(dir.path(), &secrets, ChatNetwork::Testnet, now, false);
        let sender_signing_key = ChatIdentity::from_secrets(&secrets)
            .unwrap()
            .signing_public();
        let host = Arc::new(FakeHost::new(
            dir.path().to_path_buf(),
            secrets,
            ChatNetwork::Testnet,
        ));
        let transport = Arc::new(FakeTransport::new(
            [0xB3; 32],
            Some("127.0.0.1:22528".parse().unwrap()),
        ));
        let transport_dyn = transport.clone() as Arc<dyn ChatTransport>;
        let (handle, _chat_tx, _transport_tx) = spawn_runtime(host, Some(transport_dyn));

        let key = vtorrent_core::keys::PrivateKey::from_bytes([0x61; 32], true).unwrap();
        let address = vtorrent_core::message::sign_message(&key, "address")
            .unwrap()
            .address;

        let invalid_address: Result<AddressProofPreview> =
            send_command(&handle, |reply| ChatCommand::PrepareProof {
                contact_signing_key: contact_key.clone(),
                address: "not-an-address".into(),
                reply,
            })
            .await;
        assert!(
            matches!(
                invalid_address,
                Err(ChatRuntimeError::Chat(ChatError::Serialization(_)))
            ),
            "{invalid_address:?}"
        );

        let invalid_challenge: Result<AddressProofMessage> =
            send_command(&handle, |reply| ChatCommand::ProofMessage {
                contact_signing_key: contact_key.clone(),
                address: address.clone(),
                challenge_hex: "not-a-challenge".into(),
                issued_at: now,
                expires_at: now + 3_600,
                reply,
            })
            .await;
        assert!(
            matches!(
                invalid_challenge,
                Err(ChatRuntimeError::Chat(ChatError::Serialization(_)))
            ),
            "{invalid_challenge:?}"
        );
        assert_eq!(transport.sent_len(), 0);
        assert_eq!(transport.connect_count(), 0);

        let preview: AddressProofPreview =
            send_command(&handle, |reply| ChatCommand::PrepareProof {
                contact_signing_key: contact_key.clone(),
                address: address.clone(),
                reply,
            })
            .await
            .unwrap();
        assert_eq!(preview.challenge_hex.len(), 32);
        assert_eq!(preview.expires_at, preview.issued_at + 3_600);
        let challenge: [u8; 16] = hex::decode(&preview.challenge_hex)
            .unwrap()
            .try_into()
            .unwrap();
        let to: [u8; 33] = hex::decode(&contact_key).unwrap().try_into().unwrap();
        let expected = vtorrent_chat::address_proof_message(
            ChatNetwork::Testnet,
            &sender_signing_key,
            &to,
            &address,
            &challenge,
            preview.issued_at,
            preview.expires_at,
        );
        assert_eq!(preview.message, expected);

        let message: AddressProofMessage =
            send_command(&handle, |reply| ChatCommand::ProofMessage {
                contact_signing_key: contact_key.clone(),
                address: address.clone(),
                challenge_hex: preview.challenge_hex.clone(),
                issued_at: preview.issued_at,
                expires_at: preview.expires_at,
                reply,
            })
            .await
            .unwrap();
        assert_eq!(message.message, expected);
        assert_eq!(message.sender_signing_key, sender_signing_key);
        assert_eq!(message.network, ChatNetwork::Testnet);
        assert_eq!(transport.sent_len(), 0);
        assert_eq!(transport.connect_count(), 0);
    }

    #[tokio::test]
    async fn handle_probe_reports_engine_transitions() {
        fn assert_transport<T: ChatTransport>() {}
        assert_transport::<OverlayTransport>();
        let _constructor: fn(ChatOverlay) -> OverlayTransport = OverlayTransport::new;

        let now = unix_now();
        let (dir, secrets) = test_secrets_dir(now);
        let host = Arc::new(FakeHost::new(
            dir.path().to_path_buf(),
            secrets,
            ChatNetwork::Testnet,
        ));
        let transport = Arc::new(FakeTransport::new(
            [0xB4; 32],
            Some("127.0.0.1:22529".parse().unwrap()),
        ));
        let transport_dyn = transport.clone() as Arc<dyn ChatTransport>;
        let (handle, chat_tx, _transport_tx) = spawn_runtime(host, Some(transport_dyn));
        assert!(!handle.engine_active_for_test());
        assert_eq!(handle.engine_sessions_for_test(), 0);

        let profile: ChatProfile = send_command(&handle, |reply| ChatCommand::Enable { reply })
            .await
            .unwrap();
        assert!(handle.engine_active_for_test());
        assert_eq!(handle.engine_sessions_for_test(), 0);

        let b_secrets =
            ChatSecrets::from_parts([0x77; 16], [0x78; 32], [0x79; 32], [0x7A; 32], now);
        let b_identity = ChatIdentity::from_secrets(&b_secrets).unwrap();
        let b_dir = tempfile::tempdir().unwrap();
        let b_store = ChatStore::new(b_dir.path(), ChatNetwork::Testnet, &b_secrets).unwrap();
        let b_overlay = [0xC3u8; 32];
        let b_route = ChatRoute {
            overlay_node_id: b_overlay,
            endpoint: Some("127.0.0.1:22530".parse().unwrap()),
        };
        let mut b_engine = vtorrent_chat::ChatEngine::new(b_identity, b_store, b_route);
        b_engine.enable(now).unwrap();
        let worker_key = profile.signing_key.clone();
        let qr = profile.qr.clone().unwrap();
        b_engine
            .import_contact(&qr, Some("Worker"), false, now + 1)
            .unwrap();
        let request = b_engine.request_contact(&worker_key, now + 2).unwrap();
        assert_eq!(request.len(), 1);
        chat_tx
            .send(OverlayChatDatagram {
                from_node_id: hex::encode(b_overlay),
                payload: request[0].payload.clone(),
            })
            .await
            .unwrap();

        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while handle.engine_sessions_for_test() == 0 {
            assert!(
                tokio::time::Instant::now() < deadline,
                "worker did not establish a chat session"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(handle.engine_sessions_for_test(), 1);

        handle.sender().send(ChatCommand::Stop).await.unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while handle.engine_active_for_test() {
            assert!(
                tokio::time::Instant::now() < deadline,
                "Stop did not drop the engine"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(handle.engine_sessions_for_test(), 0);
    }

    fn worker_message(
        worker: &Worker<FakeHost, NoopEventSink>,
        contact_key: &str,
        body: &str,
    ) -> StoredMessage {
        worker
            .engine
            .as_ref()
            .unwrap()
            .list_messages(contact_key, 100, None, ThreadFilter::All)
            .unwrap()
            .into_iter()
            .find(|message| message.body == body)
            .expect("message is stored")
    }

    #[tokio::test]
    async fn direct_send_success_does_not_call_relay() {
        let target = hex::encode([0x24u8; 32]);
        let endpoint: SocketAddr = "127.0.0.1:22526".parse().unwrap();
        let transport = Arc::new(FakeTransport::new([0xA1; 32], Some(endpoint)));
        transport.connected.lock().unwrap().insert(target.clone());
        let (mut worker, _dir) = test_dispatch_worker(transport.clone());
        let raw = vec![0x56, 0x01, 0x02, 0x03, 0x04];
        worker.dispatch(vec![Outbound {
            to_node_id: target.clone(),
            payload: raw.clone(),
            endpoint: Some(endpoint),
            endpoint_confirmed: true,
        }]);
        wait_until(|| transport.sent_len() == 1).await;
        tokio::time::sleep(Duration::from_millis(50)).await;

        assert_eq!(transport.relayed_len(), 0);
        assert_eq!(transport.connect_count(), 0);
        let sent = transport.sent.lock().unwrap().clone();
        assert_eq!(sent[0].0, target);
        assert_eq!(sent[0].1, raw);
        assert_ne!(sent[0].1, encode_chat_netmessage(&raw));
        assert!(decode_chat_netmessage(&sent[0].1).is_none());
    }

    #[tokio::test]
    async fn direct_failure_falls_back_to_relay_with_raw_frame() {
        let target = hex::encode([0x24u8; 32]);
        let endpoint: SocketAddr = "127.0.0.1:22526".parse().unwrap();
        let raw = vec![0x56, 0x11, 0x12, 0x13, 0x14];

        let connect_transport = Arc::new(FakeTransport::new([0xA2; 32], Some(endpoint)));
        connect_transport.set_fail_connect(true);
        connect_transport.set_relay_result(Ok(true));
        let (mut connect_worker, _connect_dir) = test_dispatch_worker(connect_transport.clone());
        connect_worker.dispatch(vec![Outbound {
            to_node_id: target.clone(),
            payload: raw.clone(),
            endpoint: Some(endpoint),
            endpoint_confirmed: true,
        }]);
        wait_until(|| connect_transport.relayed_len() == 1).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(connect_transport.sent_len(), 0);
        assert_eq!(connect_transport.connect_count(), 2);
        assert_eq!(
            connect_transport.relayed_len(),
            1,
            "relay result is one attempt"
        );
        let relayed = connect_transport.relayed();
        assert_eq!(relayed[0], (target.clone(), raw.clone()));
        assert_ne!(relayed[0].1, encode_chat_netmessage(&raw));
        assert!(decode_chat_netmessage(&relayed[0].1).is_none());

        let send_transport = Arc::new(FakeTransport::new([0xA3; 32], Some(endpoint)));
        send_transport
            .connected
            .lock()
            .unwrap()
            .insert(target.clone());
        send_transport.set_fail_send(true);
        send_transport.set_relay_result(Ok(false));
        let (mut send_worker, _send_dir) = test_dispatch_worker(send_transport.clone());
        send_worker.dispatch(vec![Outbound {
            to_node_id: target.clone(),
            payload: raw.clone(),
            endpoint: None,
            endpoint_confirmed: true,
        }]);
        wait_until(|| send_transport.relayed_len() == 1).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(send_transport.sent_len(), 1);
        assert_eq!(send_transport.connect_count(), 0);
        assert_eq!(send_transport.relayed_len(), 1);
        let sent = send_transport.sent.lock().unwrap().clone();
        assert_eq!(sent[0].1, raw);
        assert_ne!(sent[0].1, encode_chat_netmessage(&raw));
        let relayed = send_transport.relayed();
        assert_eq!(relayed[0], (target, raw));
    }

    #[tokio::test]
    async fn unconfirmed_local_endpoint_never_connects_or_relays() {
        let target = hex::encode([0x24u8; 32]);
        let local: SocketAddr = "127.0.0.1:22526".parse().unwrap();
        let global: SocketAddr = "8.8.8.8:22526".parse().unwrap();
        let raw = vec![0x56, 0x21, 0x22, 0x23];

        let blocked_transport = Arc::new(FakeTransport::new([0xA4; 32], Some(local)));
        blocked_transport.set_fail_connect(true);
        blocked_transport.set_relay_result(Ok(true));
        let (mut blocked_worker, _blocked_dir) = test_dispatch_worker(blocked_transport.clone());
        blocked_worker.dispatch(vec![Outbound {
            to_node_id: target.clone(),
            payload: raw.clone(),
            endpoint: Some(local),
            endpoint_confirmed: false,
        }]);
        blocked_worker.dispatch(vec![Outbound {
            to_node_id: target.clone(),
            payload: raw.clone(),
            endpoint: None,
            endpoint_confirmed: false,
        }]);
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(blocked_transport.connect_count(), 0);
        assert_eq!(blocked_transport.sent_len(), 0);
        assert_eq!(blocked_transport.relayed_len(), 0);

        for (endpoint, confirmed) in [(Some(local), true), (Some(global), false), (None, true)] {
            let transport = Arc::new(FakeTransport::new([0xA5; 32], Some(local)));
            transport.set_fail_connect(true);
            transport.set_relay_result(Ok(true));
            let (mut worker, _dir) = test_dispatch_worker(transport.clone());
            worker.dispatch(vec![Outbound {
                to_node_id: target.clone(),
                payload: raw.clone(),
                endpoint,
                endpoint_confirmed: confirmed,
            }]);
            wait_until(|| transport.relayed_len() == 1).await;
            tokio::time::sleep(Duration::from_millis(50)).await;
            assert_eq!(transport.relayed_len(), 1, "{endpoint:?} {confirmed}");
            assert_eq!(transport.relayed()[0], (target.clone(), raw.clone()));
        }

        let known_local: SocketAddr = "127.0.0.1:22534".parse().unwrap();
        let known_transport = Arc::new(
            FakeTransport::new([0xA6; 32], Some(global)).with_known_endpoint(Some(known_local)),
        );
        known_transport.set_fail_connect(true);
        known_transport.set_relay_result(Ok(true));
        let (mut known_worker, _known_dir) = test_dispatch_worker(known_transport.clone());
        known_worker.dispatch(vec![Outbound {
            to_node_id: target.clone(),
            payload: raw.clone(),
            endpoint: Some(global),
            endpoint_confirmed: false,
        }]);
        wait_until(|| known_transport.relayed_len() == 1).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(
            !known_transport
                .connects
                .lock()
                .unwrap()
                .iter()
                .any(|(_, endpoint)| endpoint.is_none()),
            "dialed an unconfirmed local known endpoint"
        );
        assert_eq!(known_transport.relayed()[0], (target, raw.clone()));
    }

    #[tokio::test]
    async fn relay_failure_retries_and_unconfirmed() {
        for relay_result in [Ok(false), Err("relay failed".to_string())] {
            let mut pair = established_worker_pair([0xA7; 32], [0xC7; 32]).await;
            pair.transport.set_fail_connect(true);
            pair.transport.set_relay_result(relay_result);
            let start = pair.now + 10;
            let (stored, datagrams) = pair
                .worker
                .engine
                .as_mut()
                .unwrap()
                .queue_message(&pair.b_key, "lost", start)
                .unwrap();
            assert_eq!(stored.state, DeliveryState::Pending);
            assert_eq!(stored.attempts, 0);
            assert_eq!(stored.next_retry_at, Some(start + 1));
            let mut outbox = Vec::new();
            pair.worker.enqueue_engine_datagrams(datagrams, &mut outbox);
            pair.worker.dispatch(outbox);
            wait_until(|| pair.transport.relayed_len() == 1).await;
            let stored = worker_message(&pair.worker, &pair.b_key, "lost");
            assert_eq!(stored.state, DeliveryState::Pending);
            assert_eq!(stored.attempts, 0);
            assert_eq!(stored.next_retry_at, Some(start + 1));

            let mut expected_relayed = 1;
            for (offset, attempts, next_retry, state, frames) in [
                (1, 1, Some(start + 3), DeliveryState::Pending, 1),
                (3, 2, Some(start + 7), DeliveryState::Pending, 2),
                (4, 2, Some(start + 7), DeliveryState::Pending, 1),
                (6, 2, Some(start + 7), DeliveryState::Pending, 1),
                (7, 3, Some(start + 15), DeliveryState::Pending, 1),
                (10, 3, Some(start + 15), DeliveryState::Pending, 1),
                (15, 4, None, DeliveryState::Unconfirmed, 1),
            ] {
                pair.worker.tick_engine(start + offset).await;
                expected_relayed += frames;
                wait_until(|| pair.transport.relayed_len() == expected_relayed).await;
                tokio::time::sleep(Duration::from_millis(20)).await;
                let stored = worker_message(&pair.worker, &pair.b_key, "lost");
                assert_eq!(stored.attempts, attempts);
                assert_eq!(stored.next_retry_at, next_retry);
                assert_eq!(stored.state, state);
                assert_eq!(pair.transport.sent_len(), 0);
            }
            pair.worker.tick_engine(start + 100).await;
            tokio::time::sleep(Duration::from_millis(50)).await;
            let relayed = pair.transport.relayed();
            let requests = relayed
                .iter()
                .filter(|(_, frame)| {
                    matches!(
                        vtorrent_chat::wire::OuterFrame::decode(frame).unwrap(),
                        vtorrent_chat::wire::OuterFrame::Handshake { .. }
                    )
                })
                .count();
            assert_eq!(requests, 4);
            assert_eq!(relayed.len() - requests, 5);
            let stored = worker_message(&pair.worker, &pair.b_key, "lost");
            assert_eq!(stored.state, DeliveryState::Unconfirmed);
            assert_eq!(stored.attempts, 4);
            assert_eq!(stored.next_retry_at, None);
        }
    }

    #[tokio::test]
    async fn relayed_ack_still_marks_delivered() {
        let mut pair = established_worker_pair([0xA8; 32], [0xC8; 32]).await;
        pair.transport.set_fail_connect(true);
        pair.transport.set_relay_result(Ok(true));
        let start = pair.now + 10;
        let (stored, datagrams) = pair
            .worker
            .engine
            .as_mut()
            .unwrap()
            .queue_message(&pair.b_key, "hello relay", start)
            .unwrap();
        assert_eq!(stored.state, DeliveryState::Pending);
        let raw_frame = datagrams[0].payload.clone();
        let mut outbox = Vec::new();
        pair.worker.enqueue_engine_datagrams(datagrams, &mut outbox);
        pair.worker.dispatch(outbox);
        wait_until(|| pair.transport.relayed_len() == 1).await;
        let relayed = pair.transport.relayed();
        assert_eq!(relayed[0].0, pair.b_overlay_hex);
        assert_eq!(relayed[0].1, raw_frame);
        assert!(decode_chat_netmessage(&relayed[0].1).is_none());
        assert!(matches!(
            vtorrent_chat::wire::OuterFrame::decode(&relayed[0].1).unwrap(),
            vtorrent_chat::wire::OuterFrame::Transport { .. }
        ));
        assert_eq!(pair.transport.sent_len(), 0);
        assert_eq!(
            worker_message(&pair.worker, &pair.b_key, "hello relay").state,
            DeliveryState::Pending
        );

        let b_out = pair
            .b_engine
            .handle_datagram(&pair.local_overlay_hex, &relayed[0].1, start)
            .unwrap();
        assert_eq!(b_out.datagrams.len(), 1);
        assert_eq!(b_out.datagrams[0].to_node_id, pair.local_overlay_hex);
        assert_eq!(
            worker_message(&pair.worker, &pair.b_key, "hello relay").state,
            DeliveryState::Pending
        );

        pair.worker
            .handle_ingress(
                OverlayChatDatagram {
                    from_node_id: pair.b_overlay_hex.clone(),
                    payload: b_out.datagrams[0].payload.clone(),
                },
                start,
            )
            .await;
        let stored = worker_message(&pair.worker, &pair.b_key, "hello relay");
        assert_eq!(stored.state, DeliveryState::Delivered);
        assert_eq!(stored.next_retry_at, None);
    }

    fn dispatch_test_message(pair: &mut EstablishedWorkerPair, body: &str) {
        let start = pair.now + 10;
        let (_stored, datagrams) = pair
            .worker
            .engine
            .as_mut()
            .unwrap()
            .queue_message(&pair.b_key, body, start)
            .unwrap();
        let mut outbox = Vec::new();
        pair.worker.enqueue_engine_datagrams(datagrams, &mut outbox);
        pair.worker.dispatch(outbox);
    }

    async fn wait_gate<T>(rx: oneshot::Receiver<T>) -> T {
        tokio::time::timeout(Duration::from_secs(1), rx)
            .await
            .expect("gate signal timed out")
            .expect("gate sender dropped")
    }

    async fn stale_pair(confirmed: bool) -> EstablishedWorkerPair {
        let endpoint = "127.0.0.1:22552".parse().unwrap();
        let pair = established_pair_at([0xA1; 32], [0xC1; 32], Some(endpoint)).await;
        if confirmed {
            pair.worker
                .engine
                .as_ref()
                .unwrap()
                .confirm_endpoint(&pair.b_key, pair.now + 4)
                .unwrap();
        }
        pair.transport
            .connected
            .lock()
            .unwrap()
            .insert(pair.b_overlay_hex.clone());
        pair
    }

    async fn start_renewal(pair: &mut EstablishedWorkerPair) {
        dispatch_test_message(pair, "waiting");
        wait_until(|| pair.transport.sent_len() == 1).await;
        pair.worker.tick_engine(pair.now + 11).await;
        pair.worker.tick_engine(pair.now + 13).await;
        wait_until(|| pair.transport.sent_len() == 4).await;
        assert_eq!(pair.transport.connect_count(), 0);
    }

    #[tokio::test]
    async fn unanswered_renewal_shares_bounded_reconnects_without_extending_retries() {
        for failed in [false, true] {
            let mut pair = stale_pair(true).await;
            pair.transport.set_fail_connect(failed);
            dispatch_test_message(&mut pair, "one");
            dispatch_test_message(&mut pair, "two");
            let start = pair.now + 10;
            for (offset, frames, dials) in [
                (0, 2, 0),
                (1, 4, 0),
                (3, 7, 0),
                (4, 8, 1),
                (6, 9, 1),
                (7, 11, 1),
                (10, 12, if failed { 2 } else { 1 }),
                (15, 14, if failed { 2 } else { 1 }),
            ] {
                pair.worker.tick_engine(start + offset).await;
                wait_until(|| pair.transport.sent_len() == frames).await;
                assert_eq!(pair.transport.connect_count(), dials, "second {offset}");
            }
            pair.worker.tick_engine(start + 90).await;
            tokio::task::yield_now().await;
            for body in ["one", "two"] {
                let msg = worker_message(&pair.worker, &pair.b_key, body);
                assert_eq!((msg.attempts, msg.next_retry_at), (4, None));
                assert_eq!(msg.state, DeliveryState::Unconfirmed);
            }
            let connects = pair.transport.connects.lock().unwrap();
            assert_eq!(connects.len(), if failed { 2 } else { 1 });
            assert!(connects.iter().all(|(id, addr)| *id == pair.b_overlay_hex
                && *addr == Some("127.0.0.1:22552".parse().unwrap())));
            let frames = pair.transport.sent.lock().unwrap();
            let requests: Vec<_> = frames
                .iter()
                .filter(|(_, p)| {
                    matches!(
                        vtorrent_chat::OuterFrame::decode(p).unwrap(),
                        vtorrent_chat::OuterFrame::Handshake { .. }
                    )
                })
                .collect();
            assert_eq!(requests.len(), 4);
            assert!(requests.iter().all(|f| *f == requests[0]));
            assert_eq!(frames.len(), 14);
            assert_eq!(pair.transport.relayed_len(), 0);
        }
    }

    #[tokio::test]
    async fn renewal_does_not_use_an_unconfirmed_local_endpoint() {
        let mut pair = stale_pair(false).await;
        dispatch_test_message(&mut pair, "waiting");
        for offset in [1, 3, 4, 6, 7, 10, 15] {
            pair.worker.tick_engine(pair.now + 10 + offset).await;
            tokio::task::yield_now().await;
        }
        assert_eq!(
            worker_message(&pair.worker, &pair.b_key, "waiting").state,
            DeliveryState::Unconfirmed
        );
        assert_eq!(pair.transport.connect_count(), 0);
        assert_eq!(pair.transport.sent_len() + pair.transport.relayed_len(), 0);
    }

    #[tokio::test]
    async fn queued_renewal_stops_on_lock_block_ack_or_expiry() {
        for reason in ["lock", "block", "ack", "expiry", "response"] {
            let mut pair = stale_pair(true).await;
            start_renewal(&mut pair).await;
            let (entered, release, exited) = pair.transport.arm_gate(FakeGateMethod::Connect);
            pair.worker.tick_engine(pair.now + 14).await;
            wait_gate(entered).await;
            let now = pair.now + 15;
            match reason {
                "lock" => {
                    pair.worker.host.set_locked();
                    pair.worker.revalidate(now).await;
                }
                "block" => {
                    let (reply, rx) = oneshot::channel();
                    pair.worker
                        .handle_command(
                            ChatCommand::Block {
                                signing_key: pair.b_key.clone(),
                                reply,
                            },
                            now,
                        )
                        .await;
                    rx.await.unwrap().unwrap();
                }
                "expiry" => pair.worker.tick_engine(pair.now + 25).await,
                _ => {
                    let payload = {
                        let frames = pair.transport.sent.lock().unwrap();
                        frames
                            .iter()
                            .find(|(_, data)| {
                                matches!(
                                    vtorrent_chat::OuterFrame::decode(data).unwrap(),
                                    vtorrent_chat::OuterFrame::Handshake { .. }
                                ) == (reason == "response")
                            })
                            .unwrap()
                            .1
                            .clone()
                    };
                    let response = pair
                        .b_engine
                        .handle_datagram(&pair.local_overlay_hex, &payload, now)
                        .unwrap()
                        .datagrams
                        .pop()
                        .unwrap();
                    pair.worker
                        .handle_ingress(
                            OverlayChatDatagram {
                                from_node_id: pair.b_overlay_hex.clone(),
                                payload: response.payload,
                            },
                            now,
                        )
                        .await;
                    let msg = worker_message(&pair.worker, &pair.b_key, "waiting");
                    assert_eq!(msg.state == DeliveryState::Delivered, reason == "ack");
                }
            }
            assert!(
                tokio::time::timeout(Duration::from_secs(1), exited)
                    .await
                    .unwrap()
                    .is_err(),
                "{reason} left a reconnect active"
            );
            assert!(release.send(()).is_err());
            tokio::task::yield_now().await;
            assert_eq!(
                pair.transport.sent_len(),
                if reason == "expiry" { 5 } else { 4 }
            );
            assert_eq!(pair.transport.relayed_len(), 0);
        }
    }

    #[tokio::test]
    async fn contact_import_only_cancels_renewal_for_a_changed_route() {
        for changed in [true, false] {
            let mut pair = stale_pair(true).await;
            start_renewal(&mut pair).await;
            let (entered, release, exited) = pair.transport.arm_gate(FakeGateMethod::Connect);
            pair.worker.tick_engine(pair.now + 14).await;
            wait_gate(entered).await;
            let now = pair.now + 15;
            let qr = if changed {
                pair.b_engine.profile(now).unwrap().qr.unwrap()
            } else {
                ChatIdentity::from_secrets(&ChatSecrets::generate(now))
                    .unwrap()
                    .contact_qr(ChatNetwork::Testnet, Some([0xD1; 32]), None, now)
                    .unwrap()
            };
            let (reply, rx) = oneshot::channel();
            pair.worker
                .handle_command(
                    ChatCommand::ImportContact {
                        qr,
                        alias: None,
                        replace: false,
                        reply,
                    },
                    now,
                )
                .await;
            let profile = rx.await.unwrap().unwrap();
            let recipient = profile
                .contacts
                .iter()
                .find(|contact| contact.signing_key == pair.b_key)
                .unwrap();
            assert_eq!(recipient.endpoint_confirmed, !changed);
            if changed {
                assert!(tokio::time::timeout(Duration::from_secs(1), exited)
                    .await
                    .unwrap()
                    .is_err());
                assert!(release.send(()).is_err());
            } else {
                release.send(()).unwrap();
                wait_gate(exited).await;
            }
            for offset in [16, 17, 20] {
                pair.worker.tick_engine(pair.now + offset).await;
                tokio::task::yield_now().await;
            }
            assert_eq!(pair.transport.connect_count(), usize::from(!changed));
            assert_eq!(pair.transport.sent_len(), if changed { 4 } else { 8 });
            assert_eq!(pair.transport.relayed_len(), 0);
        }
    }

    #[tokio::test]
    async fn stalled_renewal_dial_releases_ordinary_retries_and_allows_the_last_reconnect() {
        let mut pair = stale_pair(true).await;
        start_renewal(&mut pair).await;
        let (entered, _release, exited) = pair.transport.arm_gate(FakeGateMethod::Connect);
        pair.worker.tick_engine(pair.now + 14).await;
        wait_gate(entered).await;
        pair.worker.tick_engine(pair.now + 16).await;
        assert!(tokio::time::timeout(Duration::from_secs(3), exited)
            .await
            .unwrap()
            .is_err());
        pair.worker.tick_engine(pair.now + 17).await;
        wait_until(|| pair.transport.sent_len() == 7).await;
        let pending = worker_message(&pair.worker, &pair.b_key, "waiting");
        assert_eq!(
            (pending.attempts, pending.next_retry_at),
            (3, Some(pair.now + 25))
        );
        pair.transport.set_fail_send(true);
        pair.worker.tick_engine(pair.now + 20).await;
        wait_until(|| pair.transport.relayed_len() == 1).await;
        assert_eq!(pair.transport.connect_count(), 1);
        let frames = pair.transport.sent.lock().unwrap();
        assert_eq!(frames.last(), pair.transport.relayed().first());
        assert!(matches!(
            vtorrent_chat::OuterFrame::decode(&frames.last().unwrap().1).unwrap(),
            vtorrent_chat::OuterFrame::Handshake { .. }
        ));
    }

    #[tokio::test]
    async fn queued_fragments_and_retry_share_one_failed_dial() {
        let mut pair = established_worker_pair([0xAD; 32], [0xCD; 32]).await;
        pair.transport.set_fail_connect(true);
        pair.transport.set_relay_result(Ok(true));
        let (entered, release, exited) = pair.transport.arm_gate(FakeGateMethod::ConnectKnown);
        let body = "x".repeat(8192);
        dispatch_test_message(&mut pair, &body);
        wait_gate(entered).await;
        pair.worker.tick_engine(pair.now + 11).await;
        assert_eq!(pair.transport.relayed_len(), 0);
        release.send(()).unwrap();
        wait_gate(exited).await;
        wait_until(|| pair.transport.relayed_len() == 18).await;
        assert_eq!(pair.transport.connect_count(), 1);

        for (target, frame) in pair.transport.relayed() {
            assert_eq!(target, pair.b_overlay_hex);
            pair.b_engine
                .handle_datagram(&pair.local_overlay_hex, &frame, pair.now + 15)
                .unwrap();
        }
        let sender = pair.b_engine.profile(pair.now + 15).unwrap().contacts[0]
            .signing_key
            .clone();
        let history = pair
            .b_engine
            .list_messages(&sender, 10, None, ThreadFilter::All)
            .unwrap();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].body, body);
        assert_eq!(
            worker_message(&pair.worker, &pair.b_key, &body).state,
            DeliveryState::Pending
        );

        pair.transport.set_fail_connect(false);
        dispatch_test_message(&mut pair, "direct again");
        wait_until(|| pair.transport.sent_len() == 1).await;
        assert_eq!(pair.transport.relayed_len(), 18);
    }

    #[tokio::test]
    async fn queued_frames_retry_direct_on_endpoint_or_confirmation_change() {
        let original = "8.8.8.8:22526".parse().unwrap();
        let changed = "8.8.8.8:22527".parse().unwrap();
        let local = "127.0.0.1:22528".parse().unwrap();
        for (endpoint, confirmed) in [(changed, false), (original, true)] {
            let transport =
                Arc::new(FakeTransport::new([0xAE; 32], None).with_known_endpoint(Some(local)));
            let (mut worker, _dir) = test_dispatch_worker(transport.clone());
            let target = hex::encode([0xCE; 32]);
            let frame = |id, endpoint, endpoint_confirmed| Outbound {
                to_node_id: target.clone(),
                payload: vec![id],
                endpoint: Some(endpoint),
                endpoint_confirmed,
            };
            transport.set_fail_connect(true);
            let (entered, release, exited) = transport.arm_gate(FakeGateMethod::Connect);
            worker.dispatch(vec![frame(1, original, false)]);
            wait_gate(entered).await;
            transport.set_fail_connect(false);
            worker.dispatch(vec![frame(2, local, false), frame(3, endpoint, confirmed)]);
            release.send(()).unwrap();
            wait_gate(exited).await;
            wait_until(|| transport.sent_len() + transport.relayed_len() >= 2).await;
            assert_eq!(transport.relayed(), vec![(target.clone(), vec![1])]);
            assert_eq!(*transport.sent.lock().unwrap(), vec![(target, vec![3])]);
        }
    }

    #[tokio::test]
    async fn lock_during_direct_connect_suppresses_send_and_relay() {
        let mut pair = established_worker_pair([0xA9; 32], [0xC9; 32]).await;
        let (entered_rx, release_tx, exited_rx) =
            pair.transport.arm_gate(FakeGateMethod::ConnectKnown);
        dispatch_test_message(&mut pair, "lock during connect");
        wait_gate(entered_rx).await;

        pair.worker.host.set_locked();
        pair.worker.revalidate(unix_now()).await;
        assert!(pair.worker.engine.is_none(), "lock must drop the engine");

        let _ = release_tx.send(());
        wait_gate(exited_rx).await;
        tokio::task::yield_now().await;
        assert_eq!(pair.transport.sent_len(), 0);
        assert_eq!(pair.transport.relayed_len(), 0);
    }

    #[tokio::test]
    async fn lock_during_direct_connect_endpoint_suppresses_send_and_relay() {
        let mut pair = established_worker_pair([0xAC; 32], [0xCC; 32]).await;
        let target = pair.b_overlay_hex.clone();
        let endpoint: SocketAddr = "127.0.0.1:22552".parse().unwrap();
        let (entered_rx, release_tx, exited_rx) = pair.transport.arm_gate(FakeGateMethod::Connect);
        pair.worker.dispatch(vec![Outbound {
            to_node_id: target,
            payload: vec![0x56, 0x01, 0x02, 0x03],
            endpoint: Some(endpoint),
            endpoint_confirmed: true,
        }]);
        wait_gate(entered_rx).await;

        pair.worker.host.set_locked();
        pair.worker.revalidate(unix_now()).await;
        assert!(pair.worker.engine.is_none(), "lock must drop the engine");

        let _ = release_tx.send(());
        wait_gate(exited_rx).await;
        tokio::task::yield_now().await;
        assert_eq!(pair.transport.sent_len(), 0);
        assert_eq!(pair.transport.relayed_len(), 0);
    }

    #[tokio::test]
    async fn overlay_loss_during_connected_check_suppresses_send_and_relay() {
        let mut pair = established_worker_pair([0xAA; 32], [0xCA; 32]).await;
        pair.transport
            .connected
            .lock()
            .unwrap()
            .insert(pair.b_overlay_hex.clone());
        let (entered_rx, release_tx, exited_rx) =
            pair.transport.arm_gate(FakeGateMethod::IsConnected);
        dispatch_test_message(&mut pair, "overlay loss during check");
        wait_gate(entered_rx).await;

        pair.worker.transport = None;
        pair.worker.revalidate(unix_now()).await;
        assert!(
            pair.worker.engine.is_none(),
            "overlay loss must drop the engine"
        );

        let _ = release_tx.send(());
        wait_gate(exited_rx).await;
        tokio::task::yield_now().await;
        assert_eq!(pair.transport.sent_len(), 0);
        assert_eq!(pair.transport.relayed_len(), 0);
    }

    #[tokio::test]
    async fn access_loss_during_direct_send_failure_suppresses_relay() {
        let mut pair = established_worker_pair([0xAB; 32], [0xCB; 32]).await;
        pair.transport
            .connected
            .lock()
            .unwrap()
            .insert(pair.b_overlay_hex.clone());
        pair.transport.set_fail_send(true);
        pair.transport.set_relay_result(Ok(true));
        let (entered_rx, release_tx, exited_rx) = pair.transport.arm_gate(FakeGateMethod::Send);
        dispatch_test_message(&mut pair, "access loss during send");
        wait_gate(entered_rx).await;

        pair.worker.host.set_locked();
        pair.worker.revalidate(unix_now()).await;
        assert!(pair.worker.engine.is_none(), "lock must drop the engine");

        let _ = release_tx.send(());
        wait_gate(exited_rx).await;
        tokio::task::yield_now().await;
        assert_eq!(pair.transport.sent_len(), 1, "the blocked direct send ran");
        assert_eq!(pair.transport.relayed_len(), 0);
    }

    #[test]
    fn chat_status_serializes_snake_case() {
        let status = ChatStatus {
            state: ChatAccessState::Ineligible,
            message: "hold VTR".into(),
            required_sats: 100,
            balance_sats: 50,
            restore_required: true,
        };
        let value = serde_json::to_value(&status).unwrap();
        assert_eq!(
            value,
            serde_json::json!({
                "state": "ineligible",
                "message": "hold VTR",
                "required_sats": 100,
                "balance_sats": 50,
                "restore_required": true,
            })
        );
        let round_trip: ChatStatus = serde_json::from_value(value).unwrap();
        assert_eq!(round_trip, status);
    }
}
