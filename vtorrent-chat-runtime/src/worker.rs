use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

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
        connect_guards: Arc::new(std::sync::Mutex::new(HashMap::new())),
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
    connect_guards: Arc<std::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>>,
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

    fn connect_guard(&self, node_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut guards = self
            .connect_guards
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        guards
            .entry(node_id.to_string())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }

    fn dispatch(&self, outbox: Vec<Outbound>) {
        if outbox.is_empty() {
            return;
        }
        let Some(transport) = self.transport.clone() else {
            return;
        };
        let generation = Arc::clone(&self.generation);
        let current_generation = generation.load(Ordering::SeqCst);
        for outbound in outbox {
            let transport = Arc::clone(&transport);
            let generation = Arc::clone(&generation);
            let connect_guard = self.connect_guard(&outbound.to_node_id);
            tokio::spawn(async move {
                if generation.load(Ordering::SeqCst) != current_generation {
                    return;
                }
                let connect_lock = connect_guard.lock().await;
                if generation.load(Ordering::SeqCst) != current_generation {
                    return;
                }
                if outbound.endpoint.is_some_and(|endpoint| {
                    !is_global_endpoint(endpoint) && !outbound.endpoint_confirmed
                }) {
                    return;
                }
                let already_connected = timeout(
                    CONNECT_TIMEOUT,
                    transport.is_connected(&outbound.to_node_id),
                )
                .await
                .is_ok_and(|result| matches!(result, Ok(true)));
                if !already_connected {
                    let mut connected = false;
                    if let Some(endpoint) = outbound.endpoint {
                        connected = timeout(
                            CONNECT_TIMEOUT,
                            transport.connect(&outbound.to_node_id, endpoint),
                        )
                        .await
                        .is_ok_and(|result| result.is_ok());
                    }
                    if !connected {
                        let known = timeout(
                            CONNECT_TIMEOUT,
                            transport.known_endpoint(&outbound.to_node_id),
                        )
                        .await
                        .ok()
                        .flatten();
                        let known_allowed = match known {
                            Some(endpoint) => {
                                outbound.endpoint_confirmed || is_global_endpoint(endpoint)
                            }
                            None => outbound.endpoint_confirmed,
                        };
                        if !known_allowed {
                            return;
                        }
                        connected = timeout(
                            CONNECT_TIMEOUT,
                            transport.connect_known(&outbound.to_node_id),
                        )
                        .await
                        .is_ok_and(|result| matches!(result, Ok(true)));
                    }
                    if !connected || generation.load(Ordering::SeqCst) != current_generation {
                        return;
                    }
                }
                drop(connect_lock);
                if generation.load(Ordering::SeqCst) != current_generation {
                    return;
                }
                let _ = timeout(
                    SEND_TIMEOUT,
                    transport.send(&outbound.to_node_id, outbound.payload),
                )
                .await;
            });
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
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use tokio::sync::{mpsc, oneshot, watch};

    use vtorrent_chat::{
        ChatContact, ChatError, ChatIdentity, ChatNetwork, ChatProfile, ChatRoute, ChatSecrets,
        ChatService, ChatState, ChatStore, DeliveryState, Direction, StoredMessage, ThreadFilter,
        ThreadSummary,
    };
    use vtorrent_node::node::{ChatOverlay, OverlayChatDatagram};

    use super::{spawn_chat_runtime, ChatCommand, ChatRuntimeHandle};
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

    struct FakeTransport {
        node_id: String,
        endpoint: Option<SocketAddr>,
        sent: Mutex<Vec<(String, Vec<u8>)>>,
        connects: Mutex<Vec<(String, Option<SocketAddr>)>>,
        connected: Mutex<HashSet<String>>,
    }

    impl FakeTransport {
        fn new(overlay: [u8; 32], endpoint: Option<SocketAddr>) -> Self {
            Self {
                node_id: hex::encode(overlay),
                endpoint,
                sent: Mutex::new(Vec::new()),
                connects: Mutex::new(Vec::new()),
                connected: Mutex::new(HashSet::new()),
            }
        }

        fn sent_len(&self) -> usize {
            self.sent.lock().unwrap().len()
        }

        fn connect_count(&self) -> usize {
            self.connects.lock().unwrap().len()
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
            let connected = self.connected.lock().unwrap().contains(node_id);
            Box::pin(async move { Ok(connected) })
        }

        fn send<'a>(
            &'a self,
            node_id: &'a str,
            payload: Vec<u8>,
        ) -> BoxFuture<'a, std::result::Result<(), String>> {
            self.sent
                .lock()
                .unwrap()
                .push((node_id.to_string(), payload));
            Box::pin(async { Ok(()) })
        }

        fn connect<'a>(
            &'a self,
            node_id: &'a str,
            endpoint: SocketAddr,
        ) -> BoxFuture<'a, std::result::Result<(), String>> {
            self.connects
                .lock()
                .unwrap()
                .push((node_id.to_string(), Some(endpoint)));
            self.connected.lock().unwrap().insert(node_id.to_string());
            Box::pin(async { Ok(()) })
        }

        fn connect_known<'a>(
            &'a self,
            node_id: &'a str,
        ) -> BoxFuture<'a, std::result::Result<bool, String>> {
            self.connects
                .lock()
                .unwrap()
                .push((node_id.to_string(), None));
            self.connected.lock().unwrap().insert(node_id.to_string());
            Box::pin(async { Ok(true) })
        }

        fn known_endpoint<'a>(&'a self, _node_id: &'a str) -> BoxFuture<'a, Option<SocketAddr>> {
            Box::pin(async { None })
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
