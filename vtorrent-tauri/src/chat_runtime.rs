#[cfg(test)]
use std::net::SocketAddr;
use std::sync::Arc;

use tauri::{AppHandle, Emitter, Manager, Runtime};
use tokio::sync::{mpsc, watch};

use vtorrent_chat::{ChatNetwork, ChatRoute, ChatService};
#[cfg(test)]
use vtorrent_chat_runtime::ChatTransport;
use vtorrent_chat_runtime::{
    BoxFuture, ChatAccess, ChatEventSink, ChatHost, ChatRuntimeError, ChatStatus, WalletSnapshot,
};
use vtorrent_node::node::{ChatOverlay, OverlayChatDatagram};

use crate::commands::chat::{
    build_chat_service_for_access, chat_access, disable_chat_locked, get_chat_status_impl,
};
use crate::state::AppState;

pub use vtorrent_chat_runtime::{
    AddressProofMessage, AddressProofPreview, AddressProofSent, ChatCommand, ChatRuntimeHandle,
};

pub type ChatWorkerHandle = ChatRuntimeHandle;
type ChatRuntimeResult<T> = vtorrent_chat_runtime::Result<T>;

pub struct TauriChatHost<R: Runtime + 'static> {
    app: AppHandle<R>,
}

impl<R: Runtime + 'static> TauriChatHost<R> {
    pub fn new(app: AppHandle<R>) -> Self {
        Self { app }
    }
}

impl<R: Runtime + 'static> ChatHost for TauriChatHost<R> {
    fn status<'a>(&'a self, _now: u64) -> BoxFuture<'a, ChatRuntimeResult<ChatStatus>> {
        let app = self.app.clone();
        Box::pin(async move {
            let state = app.state::<AppState>();
            get_chat_status_impl(state.inner())
                .await
                .map_err(ChatRuntimeError::from)
        })
    }

    fn access<'a>(&'a self, _now: u64) -> BoxFuture<'a, ChatRuntimeResult<ChatAccess>> {
        let app = self.app.clone();
        Box::pin(async move {
            let state = app.state::<AppState>();
            chat_access(state.inner())
                .await
                .map_err(ChatRuntimeError::from)
        })
    }

    fn build_service<'a>(
        &'a self,
        access: &'a ChatAccess,
        now: u64,
        create: bool,
        route: Option<ChatRoute>,
    ) -> BoxFuture<'a, ChatRuntimeResult<ChatService>> {
        let app = self.app.clone();
        Box::pin(async move {
            let state = app.state::<AppState>();
            build_chat_service_for_access(state.inner(), access, now, create, route)
                .map_err(ChatRuntimeError::from)
        })
    }

    fn disable<'a>(&'a self, now: u64) -> BoxFuture<'a, ChatRuntimeResult<()>> {
        let app = self.app.clone();
        Box::pin(async move {
            let state = app.state::<AppState>();
            disable_chat_locked(state.inner(), now)
                .await
                .map_err(ChatRuntimeError::from)
        })
    }

    fn wallet_snapshot<'a>(
        &'a self,
        network: ChatNetwork,
    ) -> BoxFuture<'a, ChatRuntimeResult<WalletSnapshot>> {
        let app = self.app.clone();
        Box::pin(async move {
            let state = app.state::<AppState>();
            let sends = state.chat_sends.lock().await.clone();
            let wallet_path = state.wallet_path.lock().ok().and_then(|path| path.clone());
            let profile_id = state.wallet.lock().ok().and_then(|wallet| {
                wallet.as_ref().and_then(|wallet| {
                    wallet
                        .chat_secrets(network)
                        .map(|secrets| secrets.profile_id.clone())
                })
            });
            Ok(WalletSnapshot {
                wallet_path,
                network: Some(network),
                profile_id,
                sends,
            })
        })
    }
}

pub struct TauriEventSink<R: Runtime + 'static> {
    app: AppHandle<R>,
}

impl<R: Runtime + 'static> TauriEventSink<R> {
    pub fn new(app: AppHandle<R>) -> Self {
        Self { app }
    }
}

impl<R: Runtime + 'static> ChatEventSink for TauriEventSink<R> {
    fn emit_unread(&self, contact_signing_key: &str, alias: Option<&str>) {
        let payload = serde_json::json!({
            "contact_signing_key": contact_signing_key,
            "alias": alias,
            "count": 1,
        });
        let _ = self.app.emit("chat-unread", payload);
    }

    fn emit_address_proof(&self, contact_signing_key: &str, address: &str, verified_at: u64) {
        let payload = serde_json::json!({
            "kind": "address_proof",
            "contact_signing_key": contact_signing_key,
            "address": address,
            "verified_at": verified_at,
        });
        let _ = self.app.emit("chat-event", payload);
    }
}

pub fn start_chat_worker<R: Runtime + 'static>(
    app: AppHandle<R>,
    chat_rx: mpsc::Receiver<OverlayChatDatagram>,
    overlay_watch: watch::Receiver<Option<ChatOverlay>>,
) -> ChatRuntimeHandle {
    vtorrent_chat_runtime::start_chat_runtime(
        Arc::new(TauriChatHost::new(app.clone())),
        chat_rx,
        overlay_watch,
        Arc::new(TauriEventSink::new(app)),
    )
}

#[cfg(test)]
pub fn spawn_chat_worker<R: Runtime + 'static>(
    app: AppHandle<R>,
    chat_rx: mpsc::Receiver<OverlayChatDatagram>,
    transport_watch: watch::Receiver<Option<Arc<dyn ChatTransport>>>,
) -> ChatRuntimeHandle {
    vtorrent_chat_runtime::spawn_chat_runtime(
        Arc::new(TauriChatHost::new(app.clone())),
        chat_rx,
        transport_watch,
        Arc::new(TauriEventSink::new(app)),
    )
}
#[cfg(test)]
pub struct ChannelTransport {
    node_id: String,
    endpoint: Option<SocketAddr>,
    known_endpoint: Option<SocketAddr>,
    sent: mpsc::UnboundedSender<(String, Vec<u8>)>,
    connects: std::sync::Mutex<Vec<(String, Option<SocketAddr>)>>,
    connected: std::sync::Mutex<std::collections::HashSet<String>>,
    send_gate: std::sync::Mutex<
        Option<(
            tokio::sync::oneshot::Sender<()>,
            tokio::sync::oneshot::Receiver<()>,
        )>,
    >,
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
                known_endpoint: None,
                sent,
                connects: std::sync::Mutex::new(Vec::new()),
                connected: std::sync::Mutex::new(std::collections::HashSet::new()),
                send_gate: std::sync::Mutex::new(None),
            },
            sent_rx,
        )
    }

    pub fn with_known_endpoint(mut self, endpoint: Option<SocketAddr>) -> Self {
        self.known_endpoint = endpoint;
        self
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
            let gate = self.send_gate.lock().unwrap().take();
            if let Some((entered, release)) = gate {
                let _ = entered.send(());
                let _ = release.await;
            }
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

    fn known_endpoint<'a>(&'a self, _node_id: &'a str) -> BoxFuture<'a, Option<SocketAddr>> {
        let endpoint = self.known_endpoint;
        Box::pin(async move { endpoint })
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
        block_chat_identity, confirm_chat_contact_endpoint, disable_chat, enable_chat,
        get_chat_profile, import_chat_contact, list_chat_messages, list_chat_threads,
        mute_chat_contact, prepare_chat_address_proof, request_chat_contact,
        rotate_chat_invitation, send_chat_address_proof, send_chat_message,
        set_chat_presence_enabled,
    };
    use crate::state::{AppState, NodeHandle};
    use tauri::Listener;
    use vtorrent_chat::{ChatEvent, MagnetCard, ThreadFilter, ThreadRef};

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
        rpc.chat_sends = state.chat_sends.clone();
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
            tasks: Default::default(),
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
        let handle = vtorrent_chat_runtime::spawn_chat_runtime(
            Arc::new(TauriChatHost::new(app.handle().clone())),
            chat_rx,
            transport_rx,
            Arc::new(TauriEventSink::new(app.handle().clone())),
        );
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
                thread: None,
                magnet: None,
                reply,
            })
            .await
            .unwrap();
        rx.await.unwrap().map_err(crate::error::TauriError::from)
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
        rx.await.unwrap().map_err(crate::error::TauriError::from)
    }

    struct AcceptedWorker {
        app: tauri::App<tauri::test::MockRuntime>,
        _dir: tempfile::TempDir,
        _b_dir: tempfile::TempDir,
        _rpc: vtorrent_rpc::state::AppState,
        _handle: ChatWorkerHandle,
        transport: Arc<ChannelTransport>,
        chat_tx: mpsc::Sender<vtorrent_node::node::OverlayChatDatagram>,
        _transport_tx: watch::Sender<Option<Arc<dyn ChatTransport>>>,
        sent_rx: mpsc::UnboundedReceiver<(String, Vec<u8>)>,
        b_engine: vtorrent_chat::ChatEngine,
        b_overlay_hex: String,
        worker_overlay_hex: String,
        worker_key: String,
        b_key: String,
        address: String,
    }

    async fn accepted_worker_fixture(
        overlay: [u8; 32],
        b_seed: u8,
        b_overlay: [u8; 32],
    ) -> AcceptedWorker {
        let (app, dir, rpc) = unlocked_test_app(0).await;
        let state = app.state::<AppState>();
        let address = state
            .wallet
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .default_address()
            .unwrap()
            .to_string();
        let worker_overlay_hex = hex::encode(overlay);
        let endpoint: SocketAddr = "127.0.0.1:22540".parse().unwrap();
        let (transport, mut sent_rx) =
            ChannelTransport::new(worker_overlay_hex.clone(), Some(endpoint));
        let transport = Arc::new(transport);
        let (handle, chat_tx, transport_tx) =
            spawn_test_worker(&app, Some(transport.clone())).await;
        let now = unix_now();
        let profile = enable_chat(state.clone()).await.unwrap();
        let worker_key = profile.signing_key.clone();
        let (mut b_engine, b_overlay_hex, b_dir) = second_engine(b_seed, b_overlay, now);
        let b_profile = b_engine.profile(now).unwrap();
        let b_qr = b_profile.qr.unwrap();
        let b_key = b_profile.signing_key;
        import_chat_contact(state.clone(), b_qr, Some("Bob".into()), false)
            .await
            .unwrap();
        confirm_chat_contact_endpoint(state.clone(), b_key.clone())
            .await
            .unwrap();
        request_chat_contact(state.clone(), b_key.clone())
            .await
            .unwrap();
        let (to_request, request_frame) = recv_frame(&mut sent_rx).await;
        assert_eq!(to_request, b_overlay_hex);
        let b_out = b_engine
            .handle_datagram(&worker_overlay_hex, &request_frame, now + 2)
            .unwrap();
        assert_eq!(b_out.datagrams.len(), 1);
        chat_tx
            .send(vtorrent_node::node::OverlayChatDatagram {
                from_node_id: b_overlay_hex.clone(),
                payload: b_out.datagrams[0].payload.clone(),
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
        let accept = b_engine.accept_contact(&worker_key, now + 3).unwrap();
        assert_eq!(accept.len(), 1);
        chat_tx
            .send(vtorrent_node::node::OverlayChatDatagram {
                from_node_id: b_overlay_hex.clone(),
                payload: accept[0].payload.clone(),
            })
            .await
            .unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        loop {
            let profile = get_chat_profile(state.clone()).await.unwrap();
            if profile
                .contacts
                .iter()
                .any(|contact| contact.signing_key == b_key && contact.accepted_outgoing)
            {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "worker contact was not marked accepted"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        AcceptedWorker {
            app,
            _dir: dir,
            _b_dir: b_dir,
            _rpc: rpc,
            _handle: handle,
            transport,
            chat_tx,
            _transport_tx: transport_tx,
            sent_rx,
            b_engine,
            b_overlay_hex,
            worker_overlay_hex,
            worker_key,
            b_key,
            address,
        }
    }

    #[tokio::test]
    async fn worker_prepares_and_sends_address_proof_only_after_confirmation() {
        let mut fixture = accepted_worker_fixture([0xB5; 32], 0x77, [0xC5; 32]).await;
        let preview = prepare_chat_address_proof(
            fixture.app.state::<AppState>(),
            fixture.b_key.clone(),
            fixture.address.clone(),
        )
        .await
        .unwrap();
        assert_eq!(preview.challenge_hex.len(), 32);
        assert_eq!(preview.expires_at, preview.issued_at + 3_600);
        let expected = format!(
            "vtorrent-chat-address-proof-v1\nvtorrent-testnet\n{}\n{}\n{}\n{}\n{}\n{}",
            fixture.worker_key,
            fixture.b_key,
            fixture.address,
            preview.challenge_hex,
            preview.issued_at,
            preview.expires_at,
        );
        assert_eq!(preview.message, expected);
        assert!(
            fixture.sent_rx.try_recv().is_err(),
            "prepare must not send or sign"
        );

        let foreign_address = vtorrent_wallet::wallet::Wallet::create("other-passphrase")
            .unwrap()
            .default_address()
            .unwrap()
            .to_string();
        let error = send_chat_address_proof(
            fixture.app.state::<AppState>(),
            fixture.b_key.clone(),
            foreign_address,
            preview.challenge_hex.clone(),
            preview.issued_at,
            preview.expires_at,
        )
        .await
        .unwrap_err();
        assert!(
            error.to_string().contains("owned") || error.to_string().contains("wallet"),
            "{error}"
        );
        assert!(fixture.sent_rx.try_recv().is_err());

        let error = send_chat_address_proof(
            fixture.app.state::<AppState>(),
            fixture.b_key.clone(),
            fixture.address.clone(),
            "not-a-challenge".into(),
            preview.issued_at,
            preview.expires_at,
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("challenge"), "{error}");
        assert!(fixture.sent_rx.try_recv().is_err());

        let sent = send_chat_address_proof(
            fixture.app.state::<AppState>(),
            fixture.b_key.clone(),
            fixture.address.clone(),
            preview.challenge_hex.clone(),
            preview.issued_at,
            preview.expires_at,
        )
        .await
        .unwrap();
        assert_eq!(sent.address, fixture.address);
        assert_eq!(sent.message, expected);
        let (to_proof, proof_frame) = recv_frame(&mut fixture.sent_rx).await;
        assert_eq!(to_proof, fixture.b_overlay_hex);
        let handled_at = unix_now();
        let output = fixture
            .b_engine
            .handle_datagram(&fixture.worker_overlay_hex, &proof_frame, handled_at)
            .unwrap();
        assert!(output.datagrams.is_empty());
        let verified_at = match output.events.as_slice() {
            [ChatEvent::AddressProof {
                contact_signing_key,
                address,
                verified_at,
            }] => {
                assert_eq!(contact_signing_key, &fixture.worker_key);
                assert_eq!(address, &fixture.address);
                *verified_at
            }
            other => panic!("expected address proof event, got {other:?}"),
        };
        assert_eq!(verified_at, handled_at);
        let profile = fixture.b_engine.profile(handled_at).unwrap();
        let contact = profile
            .contacts
            .iter()
            .find(|contact| contact.signing_key == fixture.worker_key)
            .unwrap();
        assert_eq!(
            contact.verified_address.as_deref(),
            Some(fixture.address.as_str())
        );
        assert_eq!(contact.verified_at, Some(handled_at));
        assert!(fixture
            .b_engine
            .list_messages(&fixture.worker_key, 50, None, ThreadFilter::All)
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn worker_emits_generic_unread_events_and_suppresses_muted_contacts() {
        let mut fixture = accepted_worker_fixture([0xB6; 32], 0x78, [0xC6; 32]).await;
        let (unread_tx, mut unread_rx) = mpsc::unbounded_channel();
        let _listener_id = fixture.app.listen_any("chat-unread", move |event| {
            let _ = unread_tx.send(event.payload().to_string());
        });
        let now = unix_now();
        let (_, frames) = fixture
            .b_engine
            .queue_message(&fixture.worker_key, "super secret body", now + 5)
            .unwrap();
        for datagram in frames {
            fixture
                .chat_tx
                .send(vtorrent_node::node::OverlayChatDatagram {
                    from_node_id: fixture.b_overlay_hex.clone(),
                    payload: datagram.payload,
                })
                .await
                .unwrap();
        }
        let payload = tokio::time::timeout(Duration::from_secs(2), unread_rx.recv())
            .await
            .expect("timed out waiting for chat-unread")
            .expect("unread channel closed");
        let value: serde_json::Value = serde_json::from_str(&payload).unwrap();
        assert_eq!(value["contact_signing_key"], fixture.b_key);
        assert_eq!(value["alias"], "Bob");
        assert_eq!(value["count"], 1);
        assert!(value.get("body").is_none());
        assert!(!payload.contains("super secret body"));

        mute_chat_contact(fixture.app.state::<AppState>(), fixture.b_key.clone(), true)
            .await
            .unwrap();
        let (_, muted_frames) = fixture
            .b_engine
            .queue_message(&fixture.worker_key, "muted secret body", now + 6)
            .unwrap();
        for datagram in muted_frames {
            fixture
                .chat_tx
                .send(vtorrent_node::node::OverlayChatDatagram {
                    from_node_id: fixture.b_overlay_hex.clone(),
                    payload: datagram.payload,
                })
                .await
                .unwrap();
        }
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        loop {
            let messages = list_chat_messages(
                fixture.app.state::<AppState>(),
                fixture.b_key.clone(),
                None,
                None,
                None,
            )
            .await
            .unwrap();
            if messages.len() >= 2 {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "muted message was not stored"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(unread_rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn worker_emits_address_proof_events_and_stores_verified_address() {
        let mut fixture = accepted_worker_fixture([0xB7; 32], 0x79, [0xC7; 32]).await;
        let (proof_tx, mut proof_rx) = mpsc::unbounded_channel();
        let _listener_id = fixture.app.listen_any("chat-event", move |event| {
            let _ = proof_tx.send(event.payload().to_string());
        });
        let wallet_key = vtorrent_core::keys::PrivateKey::from_bytes([0x61; 32], true).unwrap();
        let address = vtorrent_core::message::sign_message(&wallet_key, "address")
            .unwrap()
            .address;
        let now = unix_now();
        let from: [u8; 33] = hex::decode(&fixture.b_key).unwrap().try_into().unwrap();
        let to: [u8; 33] = hex::decode(&fixture.worker_key)
            .unwrap()
            .try_into()
            .unwrap();
        let mut payload = vtorrent_chat::ChatProofPayload {
            version: vtorrent_chat::CHAT_PROOF_VERSION,
            network: vtorrent_chat::ChatNetwork::Testnet,
            from_signing_key: from,
            to_signing_key: to,
            address: address.clone(),
            challenge: [0x47; 16],
            issued_at: now,
            expires_at: now + 3_600,
            signature_b64: String::new(),
        };
        let message = payload.domain_message();
        payload.signature_b64 = vtorrent_core::message::sign_message(&wallet_key, &message)
            .unwrap()
            .signature;
        let encoded = payload.encode().unwrap();
        let frames = fixture
            .b_engine
            .send_proof(&fixture.worker_key, encoded, now)
            .unwrap();
        assert_eq!(frames.len(), 1);
        fixture
            .chat_tx
            .send(vtorrent_node::node::OverlayChatDatagram {
                from_node_id: fixture.b_overlay_hex.clone(),
                payload: frames[0].payload.clone(),
            })
            .await
            .unwrap();
        let payload_text = tokio::time::timeout(Duration::from_secs(2), proof_rx.recv())
            .await
            .expect("timed out waiting for chat-event")
            .expect("chat-event channel closed");
        let value: serde_json::Value = serde_json::from_str(&payload_text).unwrap();
        assert_eq!(value["kind"], "address_proof");
        assert_eq!(value["contact_signing_key"], fixture.b_key);
        assert_eq!(value["address"], address);
        assert!(value["verified_at"].is_u64());
        assert!(value.get("body").is_none());
        assert!(value.get("message").is_none());
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        loop {
            let profile = get_chat_profile(fixture.app.state::<AppState>())
                .await
                .unwrap();
            let contact = profile
                .contacts
                .iter()
                .find(|contact| contact.signing_key == fixture.b_key)
                .unwrap();
            if contact.verified_address.as_deref() == Some(address.as_str()) {
                assert!(contact.verified_at.is_some());
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "worker did not store the verified address"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    #[tokio::test]
    async fn desktop_lock_cancels_chat_while_node_shutdown_is_waiting() {
        let mut fixture = accepted_worker_fixture([0xA1; 32], 0x52, [0xB2; 32]).await;
        let state = fixture.app.state::<AppState>();
        let (entered, waiting) = oneshot::channel();
        let (release, held) = oneshot::channel();
        *fixture.transport.send_gate.lock().unwrap() = Some((entered, held));
        worker_send(&fixture._handle, &fixture.b_key, "waiting")
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(2), waiting)
            .await
            .unwrap()
            .unwrap();
        let lifecycle = state.node_lifecycle.lock().await;
        let lock = crate::commands::wallet::lock_wallet(state.clone());
        tokio::pin!(lock);
        assert!(tokio::time::timeout(Duration::from_millis(50), &mut lock)
            .await
            .is_err());
        assert!(state.wallet.lock().unwrap().is_none());
        assert!(
            release.send(()).is_err(),
            "stalled send outlived wallet access"
        );
        drop(lifecycle);
        lock.await.unwrap();
        assert!(fixture.sent_rx.try_recv().is_err());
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
        let locked_prepare =
            prepare_chat_address_proof(state.clone(), "00".repeat(33), "not-an-address".into())
                .await
                .unwrap_err();
        assert!(
            locked_prepare.to_string().contains("locked"),
            "{locked_prepare}"
        );
        let now = unix_now();
        let locked_send = send_chat_address_proof(
            state.clone(),
            "00".repeat(33),
            "not-an-address".into(),
            "00".repeat(16),
            now,
            now + 3_600,
        )
        .await
        .unwrap_err();
        assert!(locked_send.to_string().contains("locked"), "{locked_send}");
    }

    #[tokio::test]
    async fn worker_drops_engine_on_eligibility_loss() {
        let (app, _dir, _rpc) = unlocked_test_app(0).await;
        let state = app.state::<AppState>();
        let overlay = [0xBDu8; 32];
        let overlay_hex = hex::encode(overlay);
        let endpoint: SocketAddr = "127.0.0.1:22535".parse().unwrap();
        let (transport, _sent_rx) = ChannelTransport::new(overlay_hex, Some(endpoint));
        let transport = Arc::new(transport) as Arc<dyn ChatTransport>;
        let (handle, _chat_tx, _transport_tx) = spawn_test_worker(&app, Some(transport)).await;

        let profile = enable_chat(state.clone()).await.unwrap();
        assert!(profile.enabled);
        assert!(handle.engine_active_for_test());

        {
            let mut guard = state.node.lock().await;
            guard.as_mut().unwrap().rpc_state.vtr_min_holding_sats = 1;
        }
        let error = get_chat_profile(state.clone()).await.unwrap_err();
        assert!(
            error.to_string().contains("requires holding at least"),
            "{error}"
        );
        assert!(!handle.engine_active_for_test());

        {
            let mut guard = state.node.lock().await;
            guard.as_mut().unwrap().rpc_state.vtr_min_holding_sats = 0;
        }
        let profile = get_chat_profile(state.clone()).await.unwrap();
        assert!(profile.enabled);
        assert!(handle.engine_active_for_test());
    }

    #[tokio::test]
    async fn worker_rebuilds_engine_after_unlock_and_receives_ingress() {
        let (app, _dir, rpc) = unlocked_test_app(0).await;
        let state = app.state::<AppState>();
        let overlay = [0xB2u8; 32];
        let overlay_hex = hex::encode(overlay);
        let endpoint: SocketAddr = "127.0.0.1:22527".parse().unwrap();
        let (transport, mut sent_rx) = ChannelTransport::new(overlay_hex.clone(), Some(endpoint));
        let channel = Arc::new(transport);
        let (handle, chat_tx, _transport_tx) = spawn_test_worker(&app, Some(channel.clone())).await;
        let now = unix_now();

        let profile = enable_chat(state.clone()).await.unwrap();
        let qr = profile.qr.clone().unwrap();
        let worker_key = profile.signing_key.clone();

        let b_overlay = [0xC2u8; 32];
        let b_overlay_hex = hex::encode(b_overlay);
        channel
            .connected
            .lock()
            .unwrap()
            .insert(b_overlay_hex.clone());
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
        assert!(channel.connects.lock().unwrap().is_empty());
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
        let imported = import_chat_contact(state.clone(), b_qr, Some("B".into()), false)
            .await
            .unwrap();
        let b_key = imported.contacts[0].signing_key.clone();
        confirm_chat_contact_endpoint(state.clone(), b_key.clone())
            .await
            .unwrap();
        b_engine
            .import_contact(&qr, Some("Worker"), false, now + 1)
            .unwrap();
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
    async fn worker_skips_unconfirmed_local_endpoint_until_confirmed() {
        let (app, _dir, _rpc) = unlocked_test_app(0).await;
        let state = app.state::<AppState>();
        let overlay = [0xB8u8; 32];
        let overlay_hex = hex::encode(overlay);
        let endpoint: SocketAddr = "127.0.0.1:22532".parse().unwrap();
        let (transport, mut sent_rx) = ChannelTransport::new(overlay_hex.clone(), Some(endpoint));
        let channel = Arc::new(transport);
        let transport = channel.clone() as Arc<dyn ChatTransport>;
        let (_handle, _chat_tx, _transport_tx) = spawn_test_worker(&app, Some(transport)).await;
        let now = unix_now();
        enable_chat(state.clone()).await.unwrap();

        let (b_engine, b_overlay_hex, _b_dir) = second_engine(0x7A, [0xC8; 32], now);
        let b_profile = b_engine.profile(now).unwrap();
        let b_qr = b_profile.qr.unwrap();
        let b_key = b_profile.signing_key;
        let imported = import_chat_contact(state.clone(), b_qr, Some("Bob".into()), false)
            .await
            .unwrap();
        assert_eq!(
            imported.contacts[0].endpoint.as_deref(),
            Some("127.0.0.1:22529")
        );
        assert!(!imported.contacts[0].endpoint_confirmed);

        request_chat_contact(state.clone(), b_key.clone())
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(
            channel.connects.lock().unwrap().is_empty(),
            "worker dialed an unconfirmed local endpoint"
        );
        assert!(sent_rx.try_recv().is_err());

        let confirmed = confirm_chat_contact_endpoint(state.clone(), b_key.clone())
            .await
            .unwrap();
        assert!(confirmed.contacts[0].endpoint_confirmed);
        request_chat_contact(state.clone(), b_key.clone())
            .await
            .unwrap();
        let (to, _) = recv_frame(&mut sent_rx).await;
        assert_eq!(to, b_overlay_hex);
        assert!(channel
            .connects
            .lock()
            .unwrap()
            .iter()
            .any(|(node_id, target)| node_id == &b_overlay_hex
                && *target == Some("127.0.0.1:22529".parse().unwrap())));
    }

    #[tokio::test]
    async fn worker_skips_unconfirmed_known_local_endpoint() {
        let (app, _dir, _rpc) = unlocked_test_app(0).await;
        let state = app.state::<AppState>();
        let overlay = [0xB9u8; 32];
        let overlay_hex = hex::encode(overlay);
        let endpoint: SocketAddr = "127.0.0.1:22533".parse().unwrap();
        let known: SocketAddr = "127.0.0.1:22534".parse().unwrap();
        let (transport, mut sent_rx) = ChannelTransport::new(overlay_hex.clone(), Some(endpoint));
        let transport = transport.with_known_endpoint(Some(known));
        let channel = Arc::new(transport);
        let transport = channel.clone() as Arc<dyn ChatTransport>;
        let (_handle, _chat_tx, _transport_tx) = spawn_test_worker(&app, Some(transport)).await;
        let now = unix_now();
        enable_chat(state.clone()).await.unwrap();
        let (b_engine, b_overlay_hex, _b_dir) = second_engine(0x7B, [0xC9; 32], now);
        let b_profile = b_engine.profile(now).unwrap();
        let b_qr = b_profile.qr.unwrap();
        let b_key = b_profile.signing_key;
        import_chat_contact(state.clone(), b_qr, Some("Bob".into()), false)
            .await
            .unwrap();

        let secrets = state
            .wallet
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .chat_secrets(ChatNetwork::Testnet)
            .unwrap()
            .clone();
        let app_data_dir = state.app_data_dir.lock().unwrap().clone().unwrap();
        let store =
            vtorrent_chat::ChatStore::new(&app_data_dir, ChatNetwork::Testnet, &secrets).unwrap();
        let mut chat_state = store.load(now).unwrap();
        assert_eq!(chat_state.contacts.len(), 1);
        chat_state.contacts[0].endpoint = None;
        chat_state.contacts[0].endpoint_confirmed = false;
        chat_state.touch(now);
        store.save(&chat_state).unwrap();

        request_chat_contact(state.clone(), b_key.clone())
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(
            channel.connects.lock().unwrap().is_empty(),
            "worker dialed an unconfirmed known local endpoint"
        );
        assert!(sent_rx.try_recv().is_err());

        confirm_chat_contact_endpoint(state.clone(), b_key.clone())
            .await
            .unwrap();
        request_chat_contact(state.clone(), b_key.clone())
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(channel.connects.lock().unwrap().is_empty());
        assert!(sent_rx.try_recv().is_err());
        channel
            .connected
            .lock()
            .unwrap()
            .insert(b_overlay_hex.clone());
        request_chat_contact(state.clone(), b_key).await.unwrap();
        let (to, _) = recv_frame(&mut sent_rx).await;
        assert_eq!(to, b_overlay_hex);
        assert!(channel.connects.lock().unwrap().is_empty());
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
            confirm_chat_contact_endpoint(state.clone(), own_key.clone())
                .await
                .unwrap_err(),
        );
        offline(
            block_chat_identity(state.clone(), own_key.clone())
                .await
                .unwrap_err(),
        );
        offline(
            send_chat_message(state.clone(), own_key.clone(), "hello".into(), None, None)
                .await
                .unwrap_err(),
        );
        offline(
            prepare_chat_address_proof(state.clone(), own_key.clone(), "not-an-address".into())
                .await
                .unwrap_err(),
        );
        offline(
            send_chat_address_proof(
                state.clone(),
                own_key.clone(),
                "not-an-address".into(),
                "00".repeat(16),
                unix_now(),
                unix_now() + 3_600,
            )
            .await
            .unwrap_err(),
        );

        let messages = list_chat_messages(state.clone(), own_key.clone(), None, None, None)
            .await
            .unwrap();
        assert!(messages.is_empty());

        disable_chat(state.clone()).await.unwrap();
        offline(get_chat_profile(state.clone()).await.unwrap_err());
        let error = list_chat_messages(state.clone(), own_key, None, None, None)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("disabled"), "{error}");
    }

    #[tokio::test]
    async fn worker_sends_structured_thread_and_magnet_and_lists_filtered() {
        let mut fixture = accepted_worker_fixture([0xBA; 32], 0x7C, [0xCA; 32]).await;
        let info_hash = "ab".repeat(20);
        let thread = ThreadRef::Torrent {
            info_hash: info_hash.clone(),
            name: Some("Linux ISO".into()),
        };
        let card = MagnetCard {
            info_hash: info_hash.clone(),
            name: "Linux ISO".into(),
            total_size: Some(4096),
            magnet: format!("magnet:?xt=urn:btih:{info_hash}&dn=Linux%20ISO"),
        };
        let state = fixture.app.state::<AppState>();
        let stored = send_chat_message(
            state.clone(),
            fixture.b_key.clone(),
            "check this".into(),
            Some(thread.clone()),
            Some(card.clone()),
        )
        .await
        .unwrap();
        assert_eq!(stored.body, "check this");
        assert_eq!(stored.thread.as_ref(), Some(&thread));
        assert_eq!(
            stored.thread.as_ref().and_then(ThreadRef::label),
            Some("Linux ISO")
        );
        assert_eq!(stored.magnet.as_ref(), Some(&card));

        let (to, frame) = recv_frame(&mut fixture.sent_rx).await;
        assert_eq!(to, fixture.b_overlay_hex);
        let now = unix_now();
        fixture
            .b_engine
            .handle_datagram(&fixture.worker_overlay_hex, &frame, now)
            .unwrap();
        let received = fixture
            .b_engine
            .list_messages(&fixture.worker_key, 50, None, ThreadFilter::All)
            .unwrap();
        assert_eq!(received.len(), 1);
        assert_eq!(received[0].body, "check this");
        assert_eq!(received[0].thread.as_ref(), Some(&thread));
        assert_eq!(received[0].magnet.as_ref(), Some(&card));

        let filtered = list_chat_messages(
            state.clone(),
            fixture.b_key.clone(),
            None,
            None,
            Some(ThreadFilter::Thread {
                thread: thread.clone(),
            }),
        )
        .await
        .unwrap();
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].message_id, stored.message_id);
        let main = list_chat_messages(
            state.clone(),
            fixture.b_key.clone(),
            None,
            None,
            Some(ThreadFilter::Main),
        )
        .await
        .unwrap();
        assert!(main.is_empty());

        let summaries = list_chat_threads(state, fixture.b_key.clone())
            .await
            .unwrap();
        assert_eq!(summaries.len(), 1);
        assert_eq!(summaries[0].thread, thread);
        assert_eq!(summaries[0].last_message_at, stored.timestamp);
    }

    #[tokio::test]
    async fn plain_send_without_optional_args_still_sends_plain_text() {
        let mut fixture = accepted_worker_fixture([0xBB; 32], 0x7D, [0xCB; 32]).await;
        let state = fixture.app.state::<AppState>();
        let stored = send_chat_message(
            state.clone(),
            fixture.b_key.clone(),
            "plain".into(),
            None,
            None,
        )
        .await
        .unwrap();
        assert_eq!(stored.body, "plain");
        assert!(stored.thread.is_none());
        assert!(stored.magnet.is_none());

        let (to, frame) = recv_frame(&mut fixture.sent_rx).await;
        assert_eq!(to, fixture.b_overlay_hex);
        let now = unix_now();
        fixture
            .b_engine
            .handle_datagram(&fixture.worker_overlay_hex, &frame, now)
            .unwrap();
        let received = fixture
            .b_engine
            .list_messages(&fixture.worker_key, 50, None, ThreadFilter::All)
            .unwrap();
        assert_eq!(received.len(), 1);
        assert_eq!(received[0].body, "plain");
        assert!(received[0].thread.is_none());
        assert!(received[0].magnet.is_none());
    }

    #[tokio::test]
    async fn structured_command_errors_do_not_echo_payload() {
        let fixture = accepted_worker_fixture([0xBC; 32], 0x7E, [0xCC; 32]).await;
        let state = fixture.app.state::<AppState>();
        let marker = "SECRET_MARKER";
        let bad_magnet = MagnetCard {
            info_hash: "cd".repeat(20),
            name: "Bad".into(),
            total_size: None,
            magnet: format!("magnet://{marker}"),
        };
        let error = send_chat_message(
            state.clone(),
            fixture.b_key.clone(),
            "hello".into(),
            None,
            Some(bad_magnet),
        )
        .await
        .unwrap_err();
        let message = error.to_string();
        assert!(!message.contains(marker), "{message}");
        assert!(!message.contains("magnet://"), "{message}");

        let bad_thread = ThreadRef::Torrent {
            info_hash: "cd".repeat(20),
            name: Some(format!("{marker}\u{0007}")),
        };
        let error = send_chat_message(
            state.clone(),
            fixture.b_key.clone(),
            "hello".into(),
            Some(bad_thread),
            None,
        )
        .await
        .unwrap_err();
        let message = error.to_string();
        assert!(!message.contains(marker), "{message}");
    }
}
