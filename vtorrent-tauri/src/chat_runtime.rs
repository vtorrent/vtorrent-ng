use std::collections::HashMap;
use std::future::Future;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tauri::{AppHandle, Emitter, Manager, Runtime};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::{interval, timeout, MissedTickBehavior};

use vtorrent_chat::{
    ChatDatagram, ChatEngine, ChatError, ChatEvent, ChatNetwork, ChatProfile, ChatRoute,
    StoredMessage,
};
use vtorrent_node::node::{ChatOverlay, OverlayChatDatagram};

use crate::commands::chat::{
    build_chat_service_for_access, chat_access, disable_chat_locked, ChatAccess,
};
use crate::error::{Result, TauriError};
use crate::state::AppState;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const SEND_TIMEOUT: Duration = Duration::from_secs(5);

/// Boxed future used by the chat transport trait.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Minimal overlay transport used by the chat worker.
pub trait ChatTransport: Send + Sync {
    fn node_id(&self) -> String;
    fn endpoint(&self) -> Option<SocketAddr>;
    fn is_connected<'a>(
        &'a self,
        node_id: &'a str,
    ) -> BoxFuture<'a, std::result::Result<bool, String>>;
    fn send<'a>(
        &'a self,
        node_id: &'a str,
        payload: Vec<u8>,
    ) -> BoxFuture<'a, std::result::Result<(), String>>;
    fn connect<'a>(
        &'a self,
        node_id: &'a str,
        endpoint: SocketAddr,
    ) -> BoxFuture<'a, std::result::Result<(), String>>;
    fn connect_known<'a>(
        &'a self,
        _node_id: &'a str,
    ) -> BoxFuture<'a, std::result::Result<bool, String>> {
        Box::pin(async { Ok(true) })
    }
}

/// Production chat transport over the node's overlay handle.
pub struct OverlayTransport {
    overlay: ChatOverlay,
}

impl OverlayTransport {
    pub fn new(overlay: ChatOverlay) -> Self {
        Self { overlay }
    }
}

impl ChatTransport for OverlayTransport {
    fn node_id(&self) -> String {
        self.overlay.node_id().to_string()
    }

    fn endpoint(&self) -> Option<SocketAddr> {
        self.overlay.endpoint()
    }

    fn is_connected<'a>(
        &'a self,
        node_id: &'a str,
    ) -> BoxFuture<'a, std::result::Result<bool, String>> {
        Box::pin(async move { Ok(self.overlay.is_connected(node_id).await) })
    }

    fn send<'a>(
        &'a self,
        node_id: &'a str,
        payload: Vec<u8>,
    ) -> BoxFuture<'a, std::result::Result<(), String>> {
        Box::pin(async move {
            let wrapped = vtorrent_node::node::encode_chat_netmessage(&payload);
            self.overlay
                .send(node_id, &wrapped)
                .await
                .map_err(|error| error.to_string())
        })
    }

    fn connect<'a>(
        &'a self,
        node_id: &'a str,
        endpoint: SocketAddr,
    ) -> BoxFuture<'a, std::result::Result<(), String>> {
        Box::pin(async move {
            self.overlay
                .connect(node_id, endpoint)
                .await
                .map_err(|error| error.to_string())
        })
    }

    fn connect_known<'a>(
        &'a self,
        node_id: &'a str,
    ) -> BoxFuture<'a, std::result::Result<bool, String>> {
        Box::pin(async move {
            self.overlay
                .connect_known(node_id)
                .await
                .map_err(|error| error.to_string())
        })
    }
}

/// Command sent to the running chat worker.
pub enum ChatCommand {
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
        reply: oneshot::Sender<Result<StoredMessage>>,
    },
    List {
        signing_key: String,
        limit: usize,
        before: Option<u64>,
        reply: oneshot::Sender<Result<Vec<StoredMessage>>>,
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
    SendProof {
        signing_key: String,
        payload: Vec<u8>,
        reply: oneshot::Sender<Result<()>>,
    },
    Stop,
}

/// Handle to the running chat worker.
#[derive(Clone)]
pub struct ChatWorkerHandle {
    tx: mpsc::Sender<ChatCommand>,
    #[cfg(test)]
    probe: Arc<WorkerProbe>,
}

impl ChatWorkerHandle {
    pub fn sender(&self) -> mpsc::Sender<ChatCommand> {
        self.tx.clone()
    }

    #[cfg(test)]
    pub fn engine_active_for_test(&self) -> bool {
        self.probe.active.load(Ordering::SeqCst)
    }

    #[cfg(test)]
    pub fn engine_sessions_for_test(&self) -> usize {
        self.probe.sessions.load(Ordering::SeqCst)
    }
}

#[cfg(test)]
#[derive(Default)]
pub(crate) struct WorkerProbe {
    active: std::sync::atomic::AtomicBool,
    sessions: std::sync::atomic::AtomicUsize,
}

/// Spawn the production worker and watch the node's overlay handle.
pub fn start_chat_worker<R: Runtime + 'static>(
    app: AppHandle<R>,
    chat_rx: mpsc::Receiver<OverlayChatDatagram>,
    mut overlay_watch: watch::Receiver<Option<ChatOverlay>>,
) -> ChatWorkerHandle {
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
    spawn_chat_worker(app, chat_rx, transport_rx)
}

/// Spawn the chat worker with a transport watch (used directly by tests).
pub fn spawn_chat_worker<R: Runtime + 'static>(
    app: AppHandle<R>,
    chat_rx: mpsc::Receiver<OverlayChatDatagram>,
    transport_watch: watch::Receiver<Option<Arc<dyn ChatTransport>>>,
) -> ChatWorkerHandle {
    let (command_tx, command_rx) = mpsc::channel(64);
    #[cfg(test)]
    let probe = Arc::new(WorkerProbe::default());
    let worker = Worker {
        app,
        engine: None,
        engine_route: None,
        engine_snapshot: None,
        transport: None,
        generation: Arc::new(AtomicU64::new(0)),
        connect_guards: Arc::new(std::sync::Mutex::new(HashMap::new())),
        #[cfg(test)]
        probe: Arc::clone(&probe),
    };
    tokio::spawn(worker.run(chat_rx, transport_watch, command_rx));
    ChatWorkerHandle {
        tx: command_tx,
        #[cfg(test)]
        probe,
    }
}

struct Outbound {
    to_node_id: String,
    payload: Vec<u8>,
    endpoint: Option<SocketAddr>,
}

#[derive(Clone, PartialEq, Eq)]
struct WalletSnapshot {
    wallet_path: Option<PathBuf>,
    profile_id: Option<String>,
}

fn current_wallet_snapshot(state: &AppState, network: ChatNetwork) -> WalletSnapshot {
    let wallet_path = state.wallet_path.lock().ok().and_then(|path| path.clone());
    let profile_id = state.wallet.lock().ok().and_then(|wallet| {
        wallet.as_ref().and_then(|wallet| {
            wallet
                .chat_secrets(network)
                .map(|secrets| secrets.profile_id.clone())
        })
    });
    WalletSnapshot {
        wallet_path,
        profile_id,
    }
}

fn offline_error() -> TauriError {
    TauriError::Chat("chat is offline/unavailable".into())
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

struct Worker<R: Runtime + 'static> {
    app: AppHandle<R>,
    engine: Option<ChatEngine>,
    engine_route: Option<ChatRoute>,
    engine_snapshot: Option<WalletSnapshot>,
    transport: Option<Arc<dyn ChatTransport>>,
    generation: Arc<AtomicU64>,
    connect_guards: Arc<std::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>>,
    #[cfg(test)]
    probe: Arc<WorkerProbe>,
}

impl<R: Runtime + 'static> Worker<R> {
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
        #[cfg(test)]
        {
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
        state: &AppState,
        now: u64,
        outbox: &mut Vec<Outbound>,
        events: &mut Vec<ChatEvent>,
    ) -> Result<ChatAccess> {
        let access = match chat_access(state).await {
            Ok(access) => access,
            Err(error) => {
                self.drop_engine();
                return Err(error);
            }
        };
        let snapshot = current_wallet_snapshot(state, access.network);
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
                match build_chat_service_for_access(state, &access, now, false, Some(route)) {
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
                    Err(TauriError::Chat(message))
                        if message == ChatError::Disabled.to_string() => {}
                    Err(error) => return Err(error),
                }
            }
        }
        self.refresh_probe();
        Ok(access)
    }

    fn enqueue_engine_datagrams(&self, datagrams: Vec<ChatDatagram>, outbox: &mut Vec<Outbound>) {
        for datagram in datagrams {
            let endpoint = self
                .engine
                .as_ref()
                .and_then(|engine| engine.peer_endpoint(&datagram.to_node_id));
            outbox.push(Outbound {
                to_node_id: datagram.to_node_id,
                payload: datagram.payload,
                endpoint,
            });
        }
    }

    fn require_route(&self) -> Result<ChatRoute> {
        self.current_route().ok_or_else(offline_error)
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

    fn emit_events(&self, events: Vec<ChatEvent>) {
        for event in events {
            let payload = match event {
                ChatEvent::Unread {
                    contact_signing_key,
                } => serde_json::json!({
                    "kind": "unread",
                    "contact_signing_key": contact_signing_key,
                }),
                ChatEvent::AddressProof {
                    contact_signing_key,
                    address,
                    verified_at,
                } => serde_json::json!({
                    "kind": "address_proof",
                    "contact_signing_key": contact_signing_key,
                    "address": address,
                    "verified_at": verified_at,
                }),
            };
            let _ = self.app.emit("chat-event", payload);
        }
    }

    async fn require_engine(
        &mut self,
        state: &AppState,
        access: &ChatAccess,
        now: u64,
    ) -> Result<&mut ChatEngine> {
        if self.engine.is_none() {
            let enabled = match build_chat_service_for_access(state, access, now, false, None) {
                Ok(service) => match service.profile(now) {
                    Ok(_) => true,
                    Err(ChatError::Disabled) => false,
                    Err(error) => return Err(error.into()),
                },
                Err(TauriError::Chat(message)) if message == ChatError::Disabled.to_string() => {
                    false
                }
                Err(error) => return Err(error),
            };
            if !enabled {
                return Err(TauriError::from(ChatError::Disabled));
            }
            return Err(offline_error());
        }
        Ok(self.engine.as_mut().expect("engine is present"))
    }

    async fn handle_command(&mut self, command: ChatCommand, now: u64) {
        if matches!(command, ChatCommand::Stop) {
            self.drop_engine();
            return;
        }
        let app = self.app.clone();
        let state = app.state::<AppState>();
        let mut outbox = Vec::new();
        let mut events = Vec::new();
        let guard = state.chat_lock.lock().await;
        match command {
            ChatCommand::Stop => unreachable!("stop is handled before locking"),
            ChatCommand::Enable { reply } => {
                let result = self
                    .cmd_enable(state.inner(), now, &mut outbox, &mut events)
                    .await;
                let _ = reply.send(result);
            }
            ChatCommand::Disable { reply } => {
                self.drop_engine();
                let result = disable_chat_locked(state.inner(), now).await;
                let _ = reply.send(result);
            }
            ChatCommand::Profile { reply } => {
                let result = self
                    .cmd_profile(state.inner(), now, &mut outbox, &mut events)
                    .await;
                let _ = reply.send(result);
            }
            ChatCommand::RotateInvitation { reply } => {
                let result = self
                    .cmd_rotate(state.inner(), now, &mut outbox, &mut events)
                    .await;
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
                        state.inner(),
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
            ChatCommand::RemoveContact { signing_key, reply } => {
                let result = self
                    .cmd_remove(state.inner(), &signing_key, now, &mut outbox, &mut events)
                    .await;
                let _ = reply.send(result);
            }
            ChatCommand::Block { signing_key, reply } => {
                let result = self
                    .cmd_block(state.inner(), &signing_key, now, &mut outbox, &mut events)
                    .await;
                let _ = reply.send(result);
            }
            ChatCommand::Unblock { signing_key, reply } => {
                let result = self
                    .cmd_unblock(state.inner(), &signing_key, now, &mut outbox, &mut events)
                    .await;
                let _ = reply.send(result);
            }
            ChatCommand::Request { signing_key, reply } => {
                let result = self
                    .cmd_request(state.inner(), &signing_key, now, &mut outbox, &mut events)
                    .await;
                let _ = reply.send(result);
            }
            ChatCommand::Accept { signing_key, reply } => {
                let result = self
                    .cmd_accept(state.inner(), &signing_key, now, &mut outbox, &mut events)
                    .await;
                let _ = reply.send(result);
            }
            ChatCommand::Decline { signing_key, reply } => {
                let result = self
                    .cmd_decline(state.inner(), &signing_key, now, &mut outbox, &mut events)
                    .await;
                let _ = reply.send(result);
            }
            ChatCommand::Send {
                signing_key,
                body,
                reply,
            } => {
                let result = self
                    .cmd_send(
                        state.inner(),
                        &signing_key,
                        &body,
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
                reply,
            } => {
                let result = self
                    .cmd_list(
                        state.inner(),
                        &signing_key,
                        limit,
                        before,
                        now,
                        &mut outbox,
                        &mut events,
                    )
                    .await;
                let _ = reply.send(result);
            }
            ChatCommand::SetMuted {
                signing_key,
                muted,
                reply,
            } => {
                let result = self
                    .cmd_set_muted(
                        state.inner(),
                        &signing_key,
                        muted,
                        now,
                        &mut outbox,
                        &mut events,
                    )
                    .await;
                let _ = reply.send(result);
            }
            ChatCommand::SetPresence {
                signing_key,
                enabled,
                reply,
            } => {
                let result = self
                    .cmd_set_presence(
                        state.inner(),
                        &signing_key,
                        enabled,
                        now,
                        &mut outbox,
                        &mut events,
                    )
                    .await;
                let _ = reply.send(result);
            }
            ChatCommand::SendProof {
                signing_key: _,
                payload: _,
                reply,
            } => {
                let result = match self
                    .prepare(state.inner(), now, &mut outbox, &mut events)
                    .await
                {
                    Ok(access) => match self.require_route() {
                        Ok(_) => match self.require_engine(state.inner(), &access, now).await {
                            Ok(_) => Err(TauriError::Chat(
                                "address proof is not available yet".into(),
                            )),
                            Err(error) => Err(error),
                        },
                        Err(error) => Err(error),
                    },
                    Err(error) => Err(error),
                };
                let _ = reply.send(result);
            }
        }
        drop(guard);
        self.dispatch(outbox);
        self.emit_events(events);
    }

    async fn cmd_enable(
        &mut self,
        state: &AppState,
        now: u64,
        outbox: &mut Vec<Outbound>,
        events: &mut Vec<ChatEvent>,
    ) -> Result<ChatProfile> {
        let access = self.prepare(state, now, outbox, events).await?;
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
        let service = build_chat_service_for_access(state, &access, now, true, Some(route))?;
        let profile = service.enable(now).map_err(TauriError::from)?;
        let mut engine = ChatEngine::from_service(service, route);
        let output = engine.tick(now).map_err(TauriError::from)?;
        self.engine_route = Some(route);
        self.engine_snapshot = Some(current_wallet_snapshot(state, access.network));
        self.engine = Some(engine);
        self.enqueue_engine_datagrams(output.datagrams, outbox);
        events.extend(output.events);
        self.refresh_probe();
        Ok(profile)
    }

    async fn cmd_profile(
        &mut self,
        state: &AppState,
        now: u64,
        outbox: &mut Vec<Outbound>,
        events: &mut Vec<ChatEvent>,
    ) -> Result<ChatProfile> {
        let access = self.prepare(state, now, outbox, events).await?;
        let route = self.require_route()?;
        if let Some(engine) = self.engine.as_ref() {
            let profile = engine.profile(now)?;
            self.refresh_probe();
            return Ok(profile);
        }
        let service = build_chat_service_for_access(state, &access, now, false, Some(route))?;
        let profile = service.profile(now).map_err(TauriError::from)?;
        Ok(profile)
    }

    async fn cmd_rotate(
        &mut self,
        state: &AppState,
        now: u64,
        outbox: &mut Vec<Outbound>,
        events: &mut Vec<ChatEvent>,
    ) -> Result<ChatProfile> {
        let access = self.prepare(state, now, outbox, events).await?;
        let route = self.require_route()?;
        if let Some(engine) = self.engine.as_ref() {
            let profile = engine.rotate_invitation(now)?;
            self.refresh_probe();
            return Ok(profile);
        }
        let service = build_chat_service_for_access(state, &access, now, false, Some(route))?;
        service.profile(now).map_err(TauriError::from)?;
        service.rotate_invitation(now).map_err(TauriError::from)
    }

    #[allow(clippy::too_many_arguments)]
    async fn cmd_import(
        &mut self,
        state: &AppState,
        qr: &str,
        alias: Option<&str>,
        replace: bool,
        now: u64,
        outbox: &mut Vec<Outbound>,
        events: &mut Vec<ChatEvent>,
    ) -> Result<ChatProfile> {
        let access = self.prepare(state, now, outbox, events).await?;
        let route = self.require_route()?;
        if let Some(engine) = self.engine.as_ref() {
            let profile = engine.import_contact(qr, alias, replace, now)?;
            self.refresh_probe();
            return Ok(profile);
        }
        let service = build_chat_service_for_access(state, &access, now, false, Some(route))?;
        service.profile(now).map_err(TauriError::from)?;
        service
            .import_contact(qr, alias, replace, now)
            .map_err(TauriError::from)
    }

    async fn cmd_remove(
        &mut self,
        state: &AppState,
        signing_key: &str,
        now: u64,
        outbox: &mut Vec<Outbound>,
        events: &mut Vec<ChatEvent>,
    ) -> Result<ChatProfile> {
        let access = self.prepare(state, now, outbox, events).await?;
        let route = self.require_route()?;
        if self.engine.is_some() {
            let profile = {
                let engine = self.engine.as_mut().expect("engine is present");
                engine.remove_contact(signing_key, now)?
            };
            self.refresh_probe();
            return Ok(profile);
        }
        let service = build_chat_service_for_access(state, &access, now, false, Some(route))?;
        service.profile(now).map_err(TauriError::from)?;
        service
            .remove_contact(signing_key, now)
            .map_err(TauriError::from)
    }

    async fn cmd_block(
        &mut self,
        state: &AppState,
        signing_key: &str,
        now: u64,
        outbox: &mut Vec<Outbound>,
        events: &mut Vec<ChatEvent>,
    ) -> Result<ChatProfile> {
        let access = self.prepare(state, now, outbox, events).await?;
        let route = self.require_route()?;
        if self.engine.is_some() {
            let profile = {
                let engine = self.engine.as_mut().expect("engine is present");
                engine.block(signing_key, now)?
            };
            self.refresh_probe();
            return Ok(profile);
        }
        let service = build_chat_service_for_access(state, &access, now, false, Some(route))?;
        service.profile(now).map_err(TauriError::from)?;
        service.block(signing_key, now).map_err(TauriError::from)
    }

    async fn cmd_unblock(
        &mut self,
        state: &AppState,
        signing_key: &str,
        now: u64,
        outbox: &mut Vec<Outbound>,
        events: &mut Vec<ChatEvent>,
    ) -> Result<ChatProfile> {
        let access = self.prepare(state, now, outbox, events).await?;
        let route = self.require_route()?;
        if self.engine.is_some() {
            let profile = {
                let engine = self.engine.as_mut().expect("engine is present");
                engine.unblock(signing_key, now)?
            };
            self.refresh_probe();
            return Ok(profile);
        }
        let service = build_chat_service_for_access(state, &access, now, false, Some(route))?;
        service.profile(now).map_err(TauriError::from)?;
        service.unblock(signing_key, now).map_err(TauriError::from)
    }

    async fn cmd_request(
        &mut self,
        state: &AppState,
        signing_key: &str,
        now: u64,
        outbox: &mut Vec<Outbound>,
        events: &mut Vec<ChatEvent>,
    ) -> Result<ChatProfile> {
        let access = self.prepare(state, now, outbox, events).await?;
        self.require_route()?;
        let (profile, datagrams) = {
            let engine = self.require_engine(state, &access, now).await?;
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
        state: &AppState,
        signing_key: &str,
        now: u64,
        outbox: &mut Vec<Outbound>,
        events: &mut Vec<ChatEvent>,
    ) -> Result<ChatProfile> {
        let access = self.prepare(state, now, outbox, events).await?;
        self.require_route()?;
        let (profile, datagrams) = {
            let engine = self.require_engine(state, &access, now).await?;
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
        state: &AppState,
        signing_key: &str,
        now: u64,
        outbox: &mut Vec<Outbound>,
        events: &mut Vec<ChatEvent>,
    ) -> Result<ChatProfile> {
        let access = self.prepare(state, now, outbox, events).await?;
        self.require_route()?;
        let (profile, datagrams) = {
            let engine = self.require_engine(state, &access, now).await?;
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
        state: &AppState,
        signing_key: &str,
        body: &str,
        now: u64,
        outbox: &mut Vec<Outbound>,
        events: &mut Vec<ChatEvent>,
    ) -> Result<StoredMessage> {
        let access = self.prepare(state, now, outbox, events).await?;
        self.require_route()?;
        let (stored, datagrams) = {
            let engine = self.require_engine(state, &access, now).await?;
            let (stored, datagrams) = engine.queue_message(signing_key, body, now)?;
            (stored, datagrams)
        };
        self.enqueue_engine_datagrams(datagrams, outbox);
        self.refresh_probe();
        Ok(stored)
    }

    #[allow(clippy::too_many_arguments)]
    async fn cmd_list(
        &mut self,
        state: &AppState,
        signing_key: &str,
        limit: usize,
        before: Option<u64>,
        now: u64,
        outbox: &mut Vec<Outbound>,
        events: &mut Vec<ChatEvent>,
    ) -> Result<Vec<StoredMessage>> {
        let limit = limit.clamp(1, vtorrent_chat::MAX_MESSAGES_PER_CONTACT);
        let access = self.prepare(state, now, outbox, events).await?;
        if let Some(engine) = self.engine.as_ref() {
            let messages = engine
                .list_messages(signing_key, limit, before)
                .map_err(TauriError::from)?;
            self.refresh_probe();
            return Ok(messages);
        }
        let service = build_chat_service_for_access(state, &access, now, false, None)?;
        service.profile(now).map_err(TauriError::from)?;
        service
            .list_messages(signing_key, limit, before)
            .map_err(TauriError::from)
    }

    #[allow(clippy::too_many_arguments)]
    async fn cmd_set_muted(
        &mut self,
        state: &AppState,
        signing_key: &str,
        muted: bool,
        now: u64,
        outbox: &mut Vec<Outbound>,
        events: &mut Vec<ChatEvent>,
    ) -> Result<ChatProfile> {
        let access = self.prepare(state, now, outbox, events).await?;
        let route = self.require_route()?;
        if let Some(engine) = self.engine.as_ref() {
            engine.set_muted(signing_key, muted, now)?;
            let profile = engine.profile(now)?;
            self.refresh_probe();
            return Ok(profile);
        }
        let service = build_chat_service_for_access(state, &access, now, false, Some(route))?;
        service.profile(now).map_err(TauriError::from)?;
        service
            .set_muted(signing_key, muted, now)
            .map_err(TauriError::from)?;
        service.profile(now).map_err(TauriError::from)
    }

    #[allow(clippy::too_many_arguments)]
    async fn cmd_set_presence(
        &mut self,
        state: &AppState,
        signing_key: &str,
        enabled: bool,
        now: u64,
        outbox: &mut Vec<Outbound>,
        events: &mut Vec<ChatEvent>,
    ) -> Result<ChatProfile> {
        let access = self.prepare(state, now, outbox, events).await?;
        let route = self.require_route()?;
        if let Some(engine) = self.engine.as_ref() {
            engine.set_presence_enabled(signing_key, enabled, now)?;
            let profile = engine.profile(now)?;
            self.refresh_probe();
            return Ok(profile);
        }
        let service = build_chat_service_for_access(state, &access, now, false, Some(route))?;
        service.profile(now).map_err(TauriError::from)?;
        service
            .set_presence_enabled(signing_key, enabled, now)
            .map_err(TauriError::from)?;
        service.profile(now).map_err(TauriError::from)
    }

    async fn handle_ingress(&mut self, datagram: OverlayChatDatagram, now: u64) {
        let app = self.app.clone();
        let state = app.state::<AppState>();
        let mut outbox = Vec::new();
        let mut events = Vec::new();
        let guard = state.chat_lock.lock().await;
        match self
            .prepare(state.inner(), now, &mut outbox, &mut events)
            .await
        {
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
        drop(guard);
        self.dispatch(outbox);
        self.emit_events(events);
    }

    async fn tick_engine(&mut self, now: u64) {
        if self.engine.is_none() {
            return;
        }
        let app = self.app.clone();
        let state = app.state::<AppState>();
        let mut outbox = Vec::new();
        let mut events = Vec::new();
        let guard = state.chat_lock.lock().await;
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
        drop(guard);
        self.dispatch(outbox);
        self.emit_events(events);
    }

    async fn revalidate(&mut self, now: u64) {
        let app = self.app.clone();
        let state = app.state::<AppState>();
        let mut outbox = Vec::new();
        let mut events = Vec::new();
        let guard = state.chat_lock.lock().await;
        if let Err(error) = self
            .prepare(state.inner(), now, &mut outbox, &mut events)
            .await
        {
            tracing::debug!("chat access revalidation failed: {}", error);
        }
        self.refresh_probe();
        drop(guard);
        self.dispatch(outbox);
        self.emit_events(events);
    }
}

#[cfg(test)]
pub struct ChannelTransport {
    node_id: String,
    endpoint: Option<SocketAddr>,
    sent: mpsc::UnboundedSender<(String, Vec<u8>)>,
    connects: std::sync::Mutex<Vec<(String, Option<SocketAddr>)>>,
    connected: std::sync::Mutex<std::collections::HashSet<String>>,
}

#[cfg(test)]
impl ChannelTransport {
    pub fn new(
        node_id: impl Into<String>,
        endpoint: Option<SocketAddr>,
    ) -> (Self, mpsc::UnboundedReceiver<(String, Vec<u8>)>) {
        let (sent, sent_rx) = mpsc::unbounded_channel();
        (
            Self {
                node_id: node_id.into(),
                endpoint,
                sent,
                connects: std::sync::Mutex::new(Vec::new()),
                connected: std::sync::Mutex::new(std::collections::HashSet::new()),
            },
            sent_rx,
        )
    }
}

#[cfg(test)]
impl ChatTransport for ChannelTransport {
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
        let node_id = node_id.to_string();
        let sent = self.sent.clone();
        Box::pin(async move {
            sent.send((node_id, payload))
                .map_err(|_| "test transport channel closed".into())
        })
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
}

#[cfg(test)]
mod tests {
    use std::net::SocketAddr;
    use std::sync::Arc;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use tauri::Manager;
    use tokio::sync::{mpsc, oneshot, watch};

    use super::*;
    use crate::commands::chat::{
        block_chat_identity, disable_chat, enable_chat, get_chat_profile, import_chat_contact,
        list_chat_messages, mute_chat_contact, request_chat_contact, rotate_chat_invitation,
        send_chat_message, set_chat_presence_enabled,
    };
    use crate::state::{AppState, NodeHandle};

    fn unix_now() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs()
    }

    fn mock_app() -> tauri::App<tauri::test::MockRuntime> {
        let app = tauri::test::mock_builder()
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .unwrap();
        app.manage(AppState::new());
        app
    }

    fn install_wallet(state: &AppState, dir: &std::path::Path) {
        let path = dir.join("wallet.json");
        let wallet = vtorrent_wallet::wallet::Wallet::create("test-passphrase").unwrap();
        wallet.save(&path).unwrap();
        *state.wallet.lock().unwrap() = Some(wallet);
        *state.wallet_path.lock().unwrap() = Some(path);
    }

    async fn install_node(
        state: &AppState,
        holding_sats: u64,
        unlocked: bool,
    ) -> vtorrent_rpc::state::AppState {
        let mut rpc = vtorrent_rpc::state::AppState::new();
        rpc.vtr_min_holding_sats = holding_sats;
        rpc.vtr_min_holding_age_secs = 0;
        rpc.public_testnet = true;
        rpc.regtest = true;
        if unlocked {
            *rpc.wallet_unlock_expiry.write().await = Some(0);
        }
        *state.node.lock().await = Some(NodeHandle {
            rpc_state: rpc.clone(),
            network: "vtorrent-testnet".into(),
            start_time: std::time::Instant::now(),
            mempool_path: None,
            stop: tokio::sync::watch::channel(false).0,
            incentive_shutdown: None,
        });
        rpc
    }

    async fn unlocked_test_app(
        holding_sats: u64,
    ) -> (
        tauri::App<tauri::test::MockRuntime>,
        tempfile::TempDir,
        vtorrent_rpc::state::AppState,
    ) {
        let app = mock_app();
        let dir = tempfile::tempdir().unwrap();
        let state = app.state::<AppState>();
        state.set_app_data_dir(dir.path().to_path_buf());
        install_wallet(state.inner(), dir.path());
        let rpc = install_node(state.inner(), holding_sats, true).await;
        (app, dir, rpc)
    }

    fn second_engine(
        seed: u8,
        overlay: [u8; 32],
        now: u64,
    ) -> (vtorrent_chat::ChatEngine, String, tempfile::TempDir) {
        let secrets = vtorrent_chat::ChatSecrets::from_parts(
            [seed; 16],
            [seed.wrapping_add(1); 32],
            [seed.wrapping_add(2); 32],
            [seed.wrapping_add(3); 32],
            1,
        );
        let identity = vtorrent_chat::ChatIdentity::from_secrets(&secrets).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let store = vtorrent_chat::ChatStore::new(
            dir.path(),
            vtorrent_chat::ChatNetwork::Testnet,
            &secrets,
        )
        .unwrap();
        let route = vtorrent_chat::ChatRoute {
            overlay_node_id: overlay,
            endpoint: Some("127.0.0.1:22529".parse().unwrap()),
        };
        let mut engine = vtorrent_chat::ChatEngine::new(identity, store, route);
        engine.enable(now).unwrap();
        (engine, hex::encode(overlay), dir)
    }

    async fn spawn_test_worker(
        app: &tauri::App<tauri::test::MockRuntime>,
        transport: Option<Arc<dyn ChatTransport>>,
    ) -> (
        ChatWorkerHandle,
        mpsc::Sender<vtorrent_node::node::OverlayChatDatagram>,
        watch::Sender<Option<Arc<dyn ChatTransport>>>,
    ) {
        let (chat_tx, chat_rx) = mpsc::channel(16);
        let (transport_tx, transport_rx) = watch::channel(transport);
        let handle = spawn_chat_worker(app.handle().clone(), chat_rx, transport_rx);
        *app.state::<AppState>().chat_worker.lock().await = Some(handle.clone());
        (handle, chat_tx, transport_tx)
    }

    async fn recv_frame(rx: &mut mpsc::UnboundedReceiver<(String, Vec<u8>)>) -> (String, Vec<u8>) {
        tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("timed out waiting for a transport send")
            .expect("transport channel closed")
    }

    fn drain_frames(rx: &mut mpsc::UnboundedReceiver<(String, Vec<u8>)>) {
        while rx.try_recv().is_ok() {}
    }

    async fn worker_send(
        handle: &ChatWorkerHandle,
        signing_key: &str,
        body: &str,
    ) -> crate::error::Result<vtorrent_chat::StoredMessage> {
        let (reply, rx) = oneshot::channel();
        handle
            .sender()
            .send(ChatCommand::Send {
                signing_key: signing_key.to_string(),
                body: body.to_string(),
                reply,
            })
            .await
            .unwrap();
        rx.await.unwrap()
    }

    async fn worker_accept(
        handle: &ChatWorkerHandle,
        signing_key: &str,
    ) -> crate::error::Result<vtorrent_chat::ChatProfile> {
        let (reply, rx) = oneshot::channel();
        handle
            .sender()
            .send(ChatCommand::Accept {
                signing_key: signing_key.to_string(),
                reply,
            })
            .await
            .unwrap();
        rx.await.unwrap()
    }

    #[tokio::test]
    async fn worker_drops_engine_on_lock_and_returns_locked() {
        let (app, _dir, rpc) = unlocked_test_app(0).await;
        let state = app.state::<AppState>();
        let overlay = [0xB1u8; 32];
        let overlay_hex = hex::encode(overlay);
        let endpoint: SocketAddr = "127.0.0.1:22526".parse().unwrap();
        let (transport, _sent_rx) = ChannelTransport::new(overlay_hex.clone(), Some(endpoint));
        let transport = Arc::new(transport) as Arc<dyn ChatTransport>;
        let (handle, _chat_tx, _transport_tx) = spawn_test_worker(&app, Some(transport)).await;

        let profile = enable_chat(state.clone()).await.unwrap();
        assert!(profile.enabled);
        assert_eq!(
            profile.overlay_node_id.as_deref(),
            Some(overlay_hex.as_str())
        );
        assert_eq!(
            profile.endpoint.as_deref(),
            Some(endpoint.to_string().as_str())
        );
        let profile = get_chat_profile(state.clone()).await.unwrap();
        assert!(profile.enabled);
        assert_eq!(
            profile.overlay_node_id.as_deref(),
            Some(overlay_hex.as_str())
        );
        assert!(handle.engine_active_for_test());
        assert_eq!(handle.engine_sessions_for_test(), 0);

        *rpc.wallet_unlock_expiry.write().await = None;
        let error = worker_send(&handle, &"00".repeat(33), "hello")
            .await
            .unwrap_err();
        assert!(error.to_string().contains("locked"), "{error}");
        assert!(!handle.engine_active_for_test());
        assert_eq!(handle.engine_sessions_for_test(), 0);
    }

    #[tokio::test]
    async fn worker_rebuilds_engine_after_unlock_and_receives_ingress() {
        let (app, _dir, rpc) = unlocked_test_app(0).await;
        let state = app.state::<AppState>();
        let overlay = [0xB2u8; 32];
        let overlay_hex = hex::encode(overlay);
        let endpoint: SocketAddr = "127.0.0.1:22527".parse().unwrap();
        let (transport, mut sent_rx) = ChannelTransport::new(overlay_hex.clone(), Some(endpoint));
        let transport = Arc::new(transport) as Arc<dyn ChatTransport>;
        let (handle, chat_tx, _transport_tx) = spawn_test_worker(&app, Some(transport)).await;
        let now = unix_now();

        let profile = enable_chat(state.clone()).await.unwrap();
        let qr = profile.qr.clone().unwrap();
        let worker_key = profile.signing_key.clone();

        let b_overlay = [0xC2u8; 32];
        let b_overlay_hex = hex::encode(b_overlay);
        let (mut b_engine, _, _b_dir) = second_engine(0x55, b_overlay, now);
        b_engine
            .import_contact(&qr, Some("Worker"), false, now + 1)
            .unwrap();
        let request = b_engine.request_contact(&worker_key, now + 2).unwrap();
        assert_eq!(request.len(), 1);
        chat_tx
            .send(vtorrent_node::node::OverlayChatDatagram {
                from_node_id: b_overlay_hex.clone(),
                payload: request[0].payload.clone(),
            })
            .await
            .unwrap();
        let (to, reply_payload) = recv_frame(&mut sent_rx).await;
        assert_eq!(to, b_overlay_hex);
        assert!(handle.engine_active_for_test());
        assert_eq!(handle.engine_sessions_for_test(), 1);
        b_engine
            .handle_datagram(&overlay_hex, &reply_payload, now + 2)
            .unwrap();

        *rpc.wallet_unlock_expiry.write().await = None;
        let error = get_chat_profile(state.clone()).await.unwrap_err();
        assert!(error.to_string().contains("locked"), "{error}");
        assert!(!handle.engine_active_for_test());
        assert_eq!(handle.engine_sessions_for_test(), 0);
        drain_frames(&mut sent_rx);

        *rpc.wallet_unlock_expiry.write().await = Some(0);
        let request2 = b_engine.request_contact(&worker_key, now + 3).unwrap();
        chat_tx
            .send(vtorrent_node::node::OverlayChatDatagram {
                from_node_id: b_overlay_hex.clone(),
                payload: request2[0].payload.clone(),
            })
            .await
            .unwrap();
        let (to2, reply2) = recv_frame(&mut sent_rx).await;
        assert_eq!(to2, b_overlay_hex);
        assert_ne!(
            reply2, reply_payload,
            "fresh engine must redo the handshake"
        );
        assert!(handle.engine_active_for_test());
        assert_eq!(handle.engine_sessions_for_test(), 1);
    }

    #[tokio::test]
    async fn send_message_requires_enabled_chat_and_route() {
        let (app, _dir, _rpc) = unlocked_test_app(0).await;
        let state = app.state::<AppState>();
        enable_chat(state.clone()).await.unwrap();
        let (handle, _chat_tx, _transport_tx) = spawn_test_worker(&app, None).await;

        for error in [
            enable_chat(state.clone()).await.unwrap_err(),
            get_chat_profile(state.clone()).await.unwrap_err(),
            worker_send(&handle, &"00".repeat(33), "hello")
                .await
                .unwrap_err(),
        ] {
            let message = error.to_string();
            assert!(
                message.contains("offline") || message.contains("unavailable"),
                "{message}"
            );
        }

        let (app, _dir, _rpc) = unlocked_test_app(0).await;
        let state = app.state::<AppState>();
        let overlay = [0xB3u8; 32];
        let overlay_hex = hex::encode(overlay);
        let endpoint: SocketAddr = "127.0.0.1:22528".parse().unwrap();
        let (transport, mut sent_rx) = ChannelTransport::new(overlay_hex.clone(), Some(endpoint));
        let channel = Arc::new(transport);
        let transport = channel.clone() as Arc<dyn ChatTransport>;
        let (handle, chat_tx, _transport_tx) = spawn_test_worker(&app, Some(transport)).await;
        let now = unix_now();

        let error = worker_send(&handle, &"00".repeat(33), "hello")
            .await
            .unwrap_err();
        assert!(error.to_string().contains("disabled"), "{error}");

        let profile = enable_chat(state.clone()).await.unwrap();
        let qr = profile.qr.clone().unwrap();
        let worker_key = profile.signing_key.clone();

        let b_overlay = [0xC3u8; 32];
        let b_overlay_hex = hex::encode(b_overlay);
        let (mut b_engine, _, _b_dir) = second_engine(0x66, b_overlay, now);
        let b_qr = b_engine.profile(now).unwrap().qr.unwrap();
        import_chat_contact(state.clone(), b_qr, Some("B".into()), false)
            .await
            .unwrap();
        b_engine
            .import_contact(&qr, Some("Worker"), false, now + 1)
            .unwrap();
        let b_key = b_engine.profile(now + 1).unwrap().signing_key;
        let request = b_engine.request_contact(&worker_key, now + 2).unwrap();
        chat_tx
            .send(vtorrent_node::node::OverlayChatDatagram {
                from_node_id: b_overlay_hex.clone(),
                payload: request[0].payload.clone(),
            })
            .await
            .unwrap();
        let (to, reply) = recv_frame(&mut sent_rx).await;
        assert_eq!(to, b_overlay_hex);
        b_engine
            .handle_datagram(&overlay_hex, &reply, now + 2)
            .unwrap();

        let accepted = worker_accept(&handle, &b_key).await.unwrap();
        assert!(accepted
            .contacts
            .iter()
            .any(|contact| contact.signing_key == b_key && contact.accepted_incoming));
        let (to_accept, accept_frame) = recv_frame(&mut sent_rx).await;
        assert_eq!(to_accept, b_overlay_hex);
        match vtorrent_chat::wire::OuterFrame::decode(&accept_frame).unwrap() {
            vtorrent_chat::wire::OuterFrame::Transport { .. } => {}
            other => panic!("expected transport accept frame, got {other:?}"),
        }
        b_engine
            .handle_datagram(&overlay_hex, &accept_frame, now + 3)
            .unwrap();

        let stored = worker_send(&handle, &b_key, "hello").await.unwrap();
        assert_eq!(stored.body, "hello");
        assert_eq!(stored.contact_signing_key, b_key);
        let (to_message, message_frame) = recv_frame(&mut sent_rx).await;
        assert_eq!(to_message, b_overlay_hex);
        match vtorrent_chat::wire::OuterFrame::decode(&message_frame).unwrap() {
            vtorrent_chat::wire::OuterFrame::Transport { .. } => {}
            other => panic!("expected transport message frame, got {other:?}"),
        }
        assert!(channel
            .connects
            .lock()
            .unwrap()
            .iter()
            .any(|(node_id, target)| node_id == &b_overlay_hex
                && *target == Some("127.0.0.1:22529".parse().unwrap())));

        let second = worker_send(&handle, &b_key, "second").await.unwrap();
        assert_eq!(second.body, "second");
        let (to_second, _) = recv_frame(&mut sent_rx).await;
        assert_eq!(to_second, b_overlay_hex);
        let connect_count = channel
            .connects
            .lock()
            .unwrap()
            .iter()
            .filter(|(node_id, _)| node_id == &b_overlay_hex)
            .count();
        assert_eq!(
            connect_count, 1,
            "already-connected peer must not be re-punched for a second send"
        );
    }

    #[tokio::test]
    async fn worker_returns_offline_when_overlay_is_lost() {
        let (app, _dir, _rpc) = unlocked_test_app(0).await;
        let state = app.state::<AppState>();
        let overlay = [0xB4u8; 32];
        let overlay_hex = hex::encode(overlay);
        let endpoint: SocketAddr = "127.0.0.1:22531".parse().unwrap();
        let (transport, _sent_rx) = ChannelTransport::new(overlay_hex.clone(), Some(endpoint));
        let transport = Arc::new(transport) as Arc<dyn ChatTransport>;
        let (handle, _chat_tx, transport_tx) = spawn_test_worker(&app, Some(transport)).await;

        let profile = enable_chat(state.clone()).await.unwrap();
        assert_eq!(
            profile.overlay_node_id.as_deref(),
            Some(overlay_hex.as_str())
        );
        let own_key = profile.signing_key.clone();
        assert!(handle.engine_active_for_test());
        assert!(get_chat_profile(state.clone()).await.is_ok());

        transport_tx.send(None).unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while handle.engine_active_for_test() {
            assert!(
                tokio::time::Instant::now() < deadline,
                "worker did not drop its engine when the overlay disappeared"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }

        let offline = |error: crate::error::TauriError| {
            let message = error.to_string();
            assert!(
                message.contains("offline") || message.contains("unavailable"),
                "{message}"
            );
        };
        offline(get_chat_profile(state.clone()).await.unwrap_err());
        offline(enable_chat(state.clone()).await.unwrap_err());
        offline(rotate_chat_invitation(state.clone()).await.unwrap_err());
        offline(
            request_chat_contact(state.clone(), own_key.clone())
                .await
                .unwrap_err(),
        );
        offline(
            mute_chat_contact(state.clone(), own_key.clone(), true)
                .await
                .unwrap_err(),
        );
        offline(
            set_chat_presence_enabled(state.clone(), own_key.clone(), true)
                .await
                .unwrap_err(),
        );
        offline(
            block_chat_identity(state.clone(), own_key.clone())
                .await
                .unwrap_err(),
        );
        offline(
            send_chat_message(state.clone(), own_key.clone(), "hello".into())
                .await
                .unwrap_err(),
        );

        let messages = list_chat_messages(state.clone(), own_key.clone(), None, None)
            .await
            .unwrap();
        assert!(messages.is_empty());

        disable_chat(state.clone()).await.unwrap();
        offline(get_chat_profile(state.clone()).await.unwrap_err());
        let error = list_chat_messages(state.clone(), own_key, None, None)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("disabled"), "{error}");
    }
}
