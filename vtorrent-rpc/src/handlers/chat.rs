use std::sync::Arc;

use axum::{
    extract::{rejection::JsonRejection, State},
    Json,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::oneshot;
use vtorrent_chat::{
    ChatError, ChatProfile, ChatProofPayload, MagnetCard, StoredMessage, ThreadFilter, ThreadRef,
    ThreadSummary, CHAT_PROOF_VERSION, MAX_MESSAGES_PER_CONTACT,
};
use vtorrent_chat_runtime::{
    AddressProofSent, ChatAccessState, ChatCommand, ChatRuntimeError, ChatStatus,
};
use vtorrent_core::keys::PrivateKey;

use crate::error::{RpcError, RpcResult};
use crate::state::AppState;

type RuntimeReply<T> = vtorrent_chat_runtime::Result<T>;

fn chat_json<T>(payload: Result<Json<T>, JsonRejection>) -> RpcResult<T> {
    payload
        .map(|Json(value)| value)
        .map_err(|_| RpcError::BadRequest("invalid chat request body".into()))
}

fn validate_proof_address(address: &str) -> RpcResult<()> {
    if address.is_empty()
        || address.len() > 128
        || address.chars().any(char::is_control)
        || vtorrent_core::address::Address::parse(address).is_err()
    {
        return Err(RpcError::BadRequest("invalid chat proof address".into()));
    }
    Ok(())
}

#[derive(Debug, Clone, Deserialize)]
pub struct ChatSigningKeyRequest {
    pub signing_key: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ChatImportContactRequest {
    pub qr: String,
    pub alias: Option<String>,
    #[serde(default)]
    pub replace: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ChatMuteRequest {
    pub signing_key: String,
    pub muted: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ChatPresenceRequest {
    pub signing_key: String,
    pub enabled: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ChatSendMessageRequest {
    pub signing_key: String,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub thread: Option<ThreadRef>,
    #[serde(default)]
    pub magnet: Option<MagnetCard>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ChatListMessagesRequest {
    pub signing_key: String,
    pub limit: Option<usize>,
    pub before: Option<u64>,
    #[serde(default)]
    pub filter: Option<ThreadFilter>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ChatPrepareProofRequest {
    pub contact_signing_key: String,
    pub address: String,
}

#[derive(Debug, Default, Deserialize)]
pub struct ChatIdentityRequest {
    #[serde(default)]
    pub address: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct ChatIdentityResponse {
    pub address: Option<String>,
    pub primary_address: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ChatSendProofRequest {
    pub contact_signing_key: String,
    pub address: String,
    pub challenge_hex: String,
    pub issued_at: u64,
    pub expires_at: u64,
}

fn map_runtime_error(error: ChatRuntimeError) -> RpcError {
    match error {
        ChatRuntimeError::Locked => RpcError::WalletLocked,
        ChatRuntimeError::Offline => RpcError::BadRequest("chat is offline/unavailable".into()),
        ChatRuntimeError::Ineligible(message) => RpcError::BadRequest(message),
        ChatRuntimeError::Chat(ChatError::Locked) => RpcError::WalletLocked,
        ChatRuntimeError::Chat(ChatError::Ineligible(message)) => RpcError::BadRequest(message),
        ChatRuntimeError::Chat(ChatError::Disabled) => {
            RpcError::BadRequest("chat is disabled".into())
        }
        ChatRuntimeError::Chat(error) => RpcError::BadRequest(error.to_string()),
        ChatRuntimeError::Wallet(message) | ChatRuntimeError::Node(message) => {
            RpcError::BadRequest(message)
        }
        ChatRuntimeError::Internal(message) => RpcError::Internal(message),
    }
}

async fn dispatch<T>(
    state: &AppState,
    build: impl FnOnce(oneshot::Sender<RuntimeReply<T>>) -> ChatCommand,
) -> RpcResult<T> {
    let sender = {
        let slot = state.chat_runtime.read().await;
        match slot.as_ref() {
            Some(handle) => handle.sender(),
            None => return Err(RpcError::BadRequest("chat is offline/unavailable".into())),
        }
    };
    let (reply, rx) = oneshot::channel();
    sender
        .send(build(reply))
        .await
        .map_err(|_| RpcError::BadRequest("chat is offline/unavailable".into()))?;
    rx.await
        .map_err(|_| RpcError::BadRequest("chat is offline/unavailable".into()))?
        .map_err(map_runtime_error)
}

/// GET /api/v1/chat/identity
pub async fn get_chat_identity(
    State(state): State<Arc<AppState>>,
) -> RpcResult<Json<ChatIdentityResponse>> {
    Ok(Json(ChatIdentityResponse {
        address: state.chat_identity.read().await.clone(),
        primary_address: state.wallet_change_address.read().await.clone(),
    }))
}

/// POST /api/v1/chat/identity
pub async fn set_chat_identity(
    State(state): State<Arc<AppState>>,
    Json(req): Json<ChatIdentityRequest>,
) -> RpcResult<Json<ChatIdentityResponse>> {
    let _wallet_operation = state.wallet_operation_lock.lock().await;
    let _wallet_chat = state.wallet_chat_lock.lock().await;
    if !state.wallet_unlocked_under_lock().await {
        return Err(RpcError::WalletLocked);
    }
    let primary = state.wallet_change_address.read().await.clone();
    let requested = req
        .address
        .map(|address| address.trim().to_string())
        .filter(|address| !address.is_empty());
    if let Some(address) = requested.as_deref() {
        if primary.as_deref() != Some(address)
            && crate::handlers::wallet::wallet_signing_key_for_v_address(&state, address)
                .await
                .is_none()
        {
            return Err(RpcError::BadRequest(
                "address is not owned by the unlocked wallet".into(),
            ));
        }
    }
    let selected = requested.filter(|address| primary.as_deref() != Some(address.as_str()));
    *state.chat_identity.write().await = selected.clone();
    Ok(Json(ChatIdentityResponse {
        address: selected,
        primary_address: primary,
    }))
}

/// GET /api/v1/chat/status
pub async fn get_chat_status(State(state): State<Arc<AppState>>) -> RpcResult<Json<ChatStatus>> {
    if state.chat_runtime.read().await.is_none() {
        return Ok(Json(ChatStatus {
            state: ChatAccessState::Offline,
            message: "Start the node to use chat.".into(),
            required_sats: state.vtr_min_holding_sats,
            balance_sats: 0,
            restore_required: false,
        }));
    }
    let status = dispatch(&state, |reply| ChatCommand::Status { reply }).await?;
    Ok(Json(status))
}

/// POST /api/v1/chat/enable
pub async fn enable_chat(State(state): State<Arc<AppState>>) -> RpcResult<Json<ChatProfile>> {
    let profile = dispatch(&state, |reply| ChatCommand::Enable { reply }).await?;
    Ok(Json(profile))
}

/// POST /api/v1/chat/disable
pub async fn disable_chat(State(state): State<Arc<AppState>>) -> RpcResult<Json<Value>> {
    dispatch::<()>(&state, |reply| ChatCommand::Disable { reply }).await?;
    Ok(Json(json!({ "success": true })))
}

/// GET /api/v1/chat/profile
pub async fn get_chat_profile(State(state): State<Arc<AppState>>) -> RpcResult<Json<ChatProfile>> {
    let profile = dispatch(&state, |reply| ChatCommand::Profile { reply }).await?;
    Ok(Json(profile))
}

/// POST /api/v1/chat/invitation/rotate
pub async fn rotate_chat_invitation(
    State(state): State<Arc<AppState>>,
) -> RpcResult<Json<ChatProfile>> {
    let profile = dispatch(&state, |reply| ChatCommand::RotateInvitation { reply }).await?;
    Ok(Json(profile))
}

/// POST /api/v1/chat/contacts/import
pub async fn import_chat_contact(
    State(state): State<Arc<AppState>>,
    payload: Result<Json<ChatImportContactRequest>, JsonRejection>,
) -> RpcResult<Json<ChatProfile>> {
    let req = chat_json(payload)?;
    let profile = dispatch(&state, |reply| ChatCommand::ImportContact {
        qr: req.qr,
        alias: req.alias,
        replace: req.replace,
        reply,
    })
    .await?;
    Ok(Json(profile))
}

/// POST /api/v1/chat/contacts/confirm-endpoint
pub async fn confirm_chat_contact_endpoint(
    State(state): State<Arc<AppState>>,
    payload: Result<Json<ChatSigningKeyRequest>, JsonRejection>,
) -> RpcResult<Json<ChatProfile>> {
    let req = chat_json(payload)?;
    let profile = dispatch(&state, |reply| ChatCommand::ConfirmEndpoint {
        signing_key: req.signing_key,
        reply,
    })
    .await?;
    Ok(Json(profile))
}

/// POST /api/v1/chat/contacts/remove
pub async fn remove_chat_contact(
    State(state): State<Arc<AppState>>,
    payload: Result<Json<ChatSigningKeyRequest>, JsonRejection>,
) -> RpcResult<Json<ChatProfile>> {
    let req = chat_json(payload)?;
    let profile = dispatch(&state, |reply| ChatCommand::RemoveContact {
        signing_key: req.signing_key,
        reply,
    })
    .await?;
    Ok(Json(profile))
}

/// POST /api/v1/chat/contacts/block
pub async fn block_chat_identity(
    State(state): State<Arc<AppState>>,
    payload: Result<Json<ChatSigningKeyRequest>, JsonRejection>,
) -> RpcResult<Json<ChatProfile>> {
    let req = chat_json(payload)?;
    let profile = dispatch(&state, |reply| ChatCommand::Block {
        signing_key: req.signing_key,
        reply,
    })
    .await?;
    Ok(Json(profile))
}

/// POST /api/v1/chat/contacts/unblock
pub async fn unblock_chat_identity(
    State(state): State<Arc<AppState>>,
    payload: Result<Json<ChatSigningKeyRequest>, JsonRejection>,
) -> RpcResult<Json<ChatProfile>> {
    let req = chat_json(payload)?;
    let profile = dispatch(&state, |reply| ChatCommand::Unblock {
        signing_key: req.signing_key,
        reply,
    })
    .await?;
    Ok(Json(profile))
}

/// POST /api/v1/chat/contacts/request
pub async fn request_chat_contact(
    State(state): State<Arc<AppState>>,
    payload: Result<Json<ChatSigningKeyRequest>, JsonRejection>,
) -> RpcResult<Json<ChatProfile>> {
    let req = chat_json(payload)?;
    let profile = dispatch(&state, |reply| ChatCommand::Request {
        signing_key: req.signing_key,
        reply,
    })
    .await?;
    Ok(Json(profile))
}

/// POST /api/v1/chat/contacts/accept
pub async fn accept_chat_request(
    State(state): State<Arc<AppState>>,
    payload: Result<Json<ChatSigningKeyRequest>, JsonRejection>,
) -> RpcResult<Json<ChatProfile>> {
    let req = chat_json(payload)?;
    let profile = dispatch(&state, |reply| ChatCommand::Accept {
        signing_key: req.signing_key,
        reply,
    })
    .await?;
    Ok(Json(profile))
}

/// POST /api/v1/chat/contacts/decline
pub async fn decline_chat_request(
    State(state): State<Arc<AppState>>,
    payload: Result<Json<ChatSigningKeyRequest>, JsonRejection>,
) -> RpcResult<Json<ChatProfile>> {
    let req = chat_json(payload)?;
    let profile = dispatch(&state, |reply| ChatCommand::Decline {
        signing_key: req.signing_key,
        reply,
    })
    .await?;
    Ok(Json(profile))
}

/// POST /api/v1/chat/contacts/mute
pub async fn mute_chat_contact(
    State(state): State<Arc<AppState>>,
    payload: Result<Json<ChatMuteRequest>, JsonRejection>,
) -> RpcResult<Json<ChatProfile>> {
    let req = chat_json(payload)?;
    let profile = dispatch(&state, |reply| ChatCommand::SetMuted {
        signing_key: req.signing_key,
        muted: req.muted,
        reply,
    })
    .await?;
    Ok(Json(profile))
}

/// POST /api/v1/chat/contacts/presence
pub async fn set_chat_presence_enabled(
    State(state): State<Arc<AppState>>,
    payload: Result<Json<ChatPresenceRequest>, JsonRejection>,
) -> RpcResult<Json<ChatProfile>> {
    let req = chat_json(payload)?;
    let profile = dispatch(&state, |reply| ChatCommand::SetPresence {
        signing_key: req.signing_key,
        enabled: req.enabled,
        reply,
    })
    .await?;
    Ok(Json(profile))
}

/// POST /api/v1/chat/messages/send
pub async fn send_chat_message(
    State(state): State<Arc<AppState>>,
    payload: Result<Json<ChatSendMessageRequest>, JsonRejection>,
) -> RpcResult<Json<StoredMessage>> {
    let req = chat_json(payload)?;
    let message = dispatch(&state, |reply| ChatCommand::Send {
        signing_key: req.signing_key,
        body: req.body,
        thread: req.thread,
        magnet: req.magnet,
        reply,
    })
    .await?;
    Ok(Json(message))
}

/// POST /api/v1/chat/messages/list
pub async fn list_chat_messages(
    State(state): State<Arc<AppState>>,
    payload: Result<Json<ChatListMessagesRequest>, JsonRejection>,
) -> RpcResult<Json<Vec<StoredMessage>>> {
    let req = chat_json(payload)?;
    let limit = req.limit.unwrap_or(50).clamp(1, MAX_MESSAGES_PER_CONTACT);
    let filter = req.filter.unwrap_or(ThreadFilter::All);
    let messages = dispatch(&state, |reply| ChatCommand::List {
        signing_key: req.signing_key,
        limit,
        before: req.before,
        filter,
        reply,
    })
    .await?;
    Ok(Json(messages))
}

/// POST /api/v1/chat/threads/list
pub async fn list_chat_threads(
    State(state): State<Arc<AppState>>,
    payload: Result<Json<ChatSigningKeyRequest>, JsonRejection>,
) -> RpcResult<Json<Vec<ThreadSummary>>> {
    let req = chat_json(payload)?;
    let threads = dispatch(&state, |reply| ChatCommand::ListThreads {
        signing_key: req.signing_key,
        reply,
    })
    .await?;
    Ok(Json(threads))
}

/// POST /api/v1/chat/proofs/prepare
pub async fn prepare_chat_address_proof(
    State(state): State<Arc<AppState>>,
    payload: Result<Json<ChatPrepareProofRequest>, JsonRejection>,
) -> RpcResult<Json<vtorrent_chat_runtime::AddressProofPreview>> {
    let req = chat_json(payload)?;
    let preview = dispatch(&state, |reply| ChatCommand::PrepareProof {
        contact_signing_key: req.contact_signing_key,
        address: req.address,
        reply,
    })
    .await?;
    Ok(Json(preview))
}

/// POST /api/v1/chat/proofs/send
pub async fn send_chat_address_proof(
    State(state): State<Arc<AppState>>,
    payload: Result<Json<ChatSendProofRequest>, JsonRejection>,
) -> RpcResult<Json<AddressProofSent>> {
    let req = chat_json(payload)?;
    let proof = dispatch(&state, |reply| ChatCommand::ProofMessage {
        contact_signing_key: req.contact_signing_key.clone(),
        address: req.address.clone(),
        challenge_hex: req.challenge_hex.clone(),
        issued_at: req.issued_at,
        expires_at: req.expires_at,
        reply,
    })
    .await?;

    let to_signing_key: [u8; 33] = hex::decode(&req.contact_signing_key)
        .ok()
        .and_then(|bytes| bytes.try_into().ok())
        .ok_or_else(|| RpcError::BadRequest("invalid contact signing key".into()))?;
    let challenge: [u8; 16] = hex::decode(&req.challenge_hex)
        .ok()
        .and_then(|bytes| bytes.try_into().ok())
        .ok_or_else(|| {
            RpcError::BadRequest("address proof challenge must be 32 hex characters".into())
        })?;
    validate_proof_address(&req.address)?;

    let wif = {
        let _guard = state.wallet_chat_lock.lock().await;
        if !state.wallet_unlocked_under_lock().await {
            return Err(RpcError::WalletLocked);
        }
        crate::handlers::wallet::wallet_wif_for_address(&state, &req.address)
            .await
            .ok_or_else(|| {
                RpcError::BadRequest("address is not owned by the unlocked wallet".into())
            })?
    };
    let key = PrivateKey::from_wif(wif.as_str())
        .map_err(|_| RpcError::Internal("wallet key decode failed".into()))?;
    let signed = vtorrent_core::message::sign_message(&key, &proof.message)
        .map_err(|_| RpcError::Internal("address proof signing failed".into()))?;

    let payload = ChatProofPayload {
        version: CHAT_PROOF_VERSION,
        network: proof.network,
        from_signing_key: proof.sender_signing_key,
        to_signing_key,
        address: req.address.clone(),
        challenge,
        issued_at: req.issued_at,
        expires_at: req.expires_at,
        signature_b64: signed.signature,
    };
    let encoded = payload
        .encode()
        .map_err(|error| map_runtime_error(ChatRuntimeError::Chat(error)))?;
    dispatch::<()>(&state, |reply| ChatCommand::SendProof {
        contact_signing_key: req.contact_signing_key,
        payload: encoded,
        reply,
    })
    .await?;
    Ok(Json(AddressProofSent {
        address: req.address,
        message: proof.message,
    }))
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, HashSet};
    use std::io::ErrorKind;
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use tokio::net::UdpSocket;
    use tokio::sync::{mpsc, oneshot, watch};
    use tower::ServiceExt;

    use vtorrent_chat::{
        ChatContact, ChatEngine, ChatError, ChatEvent, ChatIdentity, ChatNetwork, ChatProfile,
        ChatRoute, ChatSecrets, ChatStore, DeliveryState, Direction, MagnetCard, StoredMessage,
        ThreadFilter, ThreadRef, ThreadSummary,
    };
    use vtorrent_chat_runtime::{
        spawn_chat_runtime, start_chat_runtime, BoxFuture, ChatCommand, ChatHost, ChatRuntimeError,
        ChatRuntimeHandle, ChatTransport, NoopEventSink, OverlayTransport,
    };
    use vtorrent_core::keys::PrivateKey;
    use vtorrent_node::node::{decode_chat_netmessage, ChatOverlay, OverlayChatDatagram};
    use vtorrent_overlay::{Overlay, OverlayEvent};
    use zeroize::Zeroizing;

    use crate::chat_host::RpcChatHost;
    use crate::handlers::wallet::unlock_with_passphrase;
    use crate::handlers::HotWalletData;
    use crate::server::build_router;
    use crate::state::AppState;

    const PASS: &str = "chat-rpc-pass";
    const NETWORK: ChatNetwork = ChatNetwork::Testnet;

    fn unix_now() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs()
    }

    async fn wallet_state(
        dir: &Path,
        threshold: u64,
        unlocked: bool,
    ) -> (AppState, String, String) {
        let mut state = AppState::new();
        state.chat_data_dir = Some(dir.to_path_buf());
        state.chat_network = Some(NETWORK);
        state.vtr_min_holding_sats = threshold;
        state.vtr_min_holding_age_secs = 0;
        state.wallet_path = Some(dir.join("wallet.json"));
        state.download_dir = Arc::new(tokio::sync::RwLock::new(dir.join("downloads")));
        let key = PrivateKey::from_bytes([0x42; 32], true).unwrap();
        let wif = key.to_wif(198);
        let address = vtorrent_core::message::sign_message(&key, "chat rpc test")
            .unwrap()
            .address;
        let data = HotWalletData {
            version: 3,
            wif: Zeroizing::new(wif.clone()),
            pq_seed: Some(Zeroizing::new(hex::encode(
                crate::handlers::derive_hot_wallet_pq_seed(&wif),
            ))),
            otp_secret: None,
            last_totp_step: None,
            chat_secrets: BTreeMap::new(),
            watch_only: Vec::new(),
            watch_only_xpubs: Vec::new(),
            extra_keys: Vec::new(),
        };
        let plaintext = Zeroizing::new(serde_json::to_vec(&data).unwrap());
        *state.wallet_encrypted.write().await =
            Some(vtorrent_wallet::encryption::encrypt_wallet(&plaintext, PASS).unwrap());
        if unlocked {
            unlock_with_passphrase(&state, PASS, None, 0).await.unwrap();
            assert_eq!(
                state.wallet_change_address.read().await.as_deref(),
                Some(address.as_str())
            );
        }
        (state, wif, address)
    }

    struct TestTransport {
        node_id: String,
        endpoint: Option<SocketAddr>,
        sent: mpsc::UnboundedSender<(String, Vec<u8>)>,
        connected: Mutex<HashSet<String>>,
        gate: Mutex<Option<(oneshot::Sender<StalledOperation>, oneshot::Receiver<()>)>>,
    }

    impl TestTransport {
        fn new(overlay: [u8; 32]) -> (Self, mpsc::UnboundedReceiver<(String, Vec<u8>)>) {
            let (sent, rx) = mpsc::unbounded_channel();
            (
                Self {
                    node_id: hex::encode(overlay),
                    endpoint: Some("127.0.0.1:22549".parse().unwrap()),
                    sent,
                    connected: Mutex::new(HashSet::new()),
                    gate: Mutex::new(None),
                },
                rx,
            )
        }

        async fn wait_if_gated(&self, operation: StalledOperation) {
            let gate = self.gate.lock().unwrap().take();
            if let Some((entered, release)) = gate {
                let _ = entered.send(operation);
                let _ = release.await;
            }
        }
    }

    impl ChatTransport for TestTransport {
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
            let sent = self.sent.clone();
            let node_id = node_id.to_string();
            Box::pin(async move {
                self.wait_if_gated(StalledOperation::Direct).await;
                sent.send((node_id, payload))
                    .map_err(|_| "test transport closed".to_string())
            })
        }

        fn connect<'a>(
            &'a self,
            node_id: &'a str,
            _endpoint: SocketAddr,
        ) -> BoxFuture<'a, std::result::Result<(), String>> {
            Box::pin(async move {
                self.wait_if_gated(StalledOperation::Dial).await;
                self.connected.lock().unwrap().insert(node_id.to_string());
                Ok(())
            })
        }

        fn send_relayed<'a>(
            &'a self,
            _node_id: &'a str,
            _payload: Vec<u8>,
        ) -> BoxFuture<'a, std::result::Result<bool, String>> {
            Box::pin(async move {
                self.wait_if_gated(StalledOperation::Relay).await;
                Ok(false)
            })
        }

        fn known_endpoint<'a>(&'a self, _node_id: &'a str) -> BoxFuture<'a, Option<SocketAddr>> {
            Box::pin(async { None })
        }
    }

    async fn install_runtime(
        state: &AppState,
        transport: Option<Arc<dyn ChatTransport>>,
    ) -> (
        ChatRuntimeHandle,
        mpsc::Sender<vtorrent_node::node::OverlayChatDatagram>,
        watch::Sender<Option<Arc<dyn ChatTransport>>>,
    ) {
        let (chat_tx, chat_rx) = mpsc::channel(64);
        let (transport_tx, transport_rx) = watch::channel(transport);
        let handle = spawn_chat_runtime(
            Arc::new(RpcChatHost::new(state)),
            chat_rx,
            transport_rx,
            Arc::new(NoopEventSink),
        );
        *state.chat_runtime.write().await = Some(handle.clone());
        (handle, chat_tx, transport_tx)
    }

    async fn stop_current_runtime(state: &AppState) {
        let old = state.chat_runtime.write().await.take();
        if let Some(handle) = old {
            let _ = handle.sender().send(ChatCommand::Stop).await;
        }
    }

    async fn request(
        state: &AppState,
        method: &str,
        uri: &str,
        body: Option<serde_json::Value>,
        api_key: Option<&str>,
    ) -> (StatusCode, serde_json::Value, String) {
        let app = build_router(state.clone());
        let mut builder = Request::builder().method(method).uri(uri);
        if let Some(key) = api_key {
            builder = builder.header("x-api-key", key);
        }
        let body_bytes = match body {
            Some(value) => {
                builder = builder.header("content-type", "application/json");
                serde_json::to_vec(&value).unwrap()
            }
            None => Vec::new(),
        };
        let response = app
            .oneshot(builder.body(Body::from(body_bytes)).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let text = String::from_utf8_lossy(&bytes).to_string();
        let json = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
        (status, json, text)
    }

    async fn get_key(
        state: &AppState,
        uri: &str,
        key: Option<&str>,
    ) -> (StatusCode, serde_json::Value) {
        let (status, body, _) = request(state, "GET", uri, None, key).await;
        (status, body)
    }

    async fn post_key(
        state: &AppState,
        uri: &str,
        body: serde_json::Value,
        key: Option<&str>,
    ) -> (StatusCode, serde_json::Value, String) {
        request(state, "POST", uri, Some(body), key).await
    }

    async fn get(state: &AppState, uri: &str) -> (StatusCode, serde_json::Value) {
        get_key(state, uri, None).await
    }

    async fn post(
        state: &AppState,
        uri: &str,
        body: serde_json::Value,
    ) -> (StatusCode, serde_json::Value) {
        let (status, body, _) = post_key(state, uri, body, None).await;
        (status, body)
    }

    struct RemoteIdentity {
        key: String,
        qr: String,
    }

    fn remote_identity(seed: u8, now: u64) -> RemoteIdentity {
        let secrets = ChatSecrets::from_parts(
            [seed; 16],
            [seed.wrapping_add(1); 32],
            [seed.wrapping_add(2); 32],
            [seed.wrapping_add(3); 32],
            now,
        );
        let identity = ChatIdentity::from_secrets(&secrets).unwrap();
        let overlay = [seed.wrapping_add(9); 32];
        let endpoint: SocketAddr = "127.0.0.1:22551".parse().unwrap();
        let qr = identity
            .contact_qr(NETWORK, Some(overlay), Some(endpoint), now)
            .unwrap();
        RemoteIdentity {
            key: hex::encode(identity.signing_public()),
            qr,
        }
    }

    async fn mutate_contact<F: FnOnce(&mut ChatContact)>(
        state: &AppState,
        contact_key: &str,
        now: u64,
        update: F,
    ) {
        let dir = state.chat_data_dir.as_ref().unwrap().clone();
        let secrets = state
            .chat_secrets
            .read()
            .await
            .get(NETWORK.as_str())
            .cloned()
            .expect("chat secrets");
        let store = ChatStore::new(&dir, NETWORK, &secrets).unwrap();
        let mut chat_state = store.load(now).unwrap();
        let contact = chat_state
            .contacts
            .iter_mut()
            .find(|contact| contact.signing_key == contact_key)
            .expect("contact exists");
        update(contact);
        chat_state.touch(now);
        store.save(&chat_state).unwrap();
    }

    async fn drain_frames(rx: &mut mpsc::UnboundedReceiver<(String, Vec<u8>)>) {
        while rx.try_recv().is_ok() {}
    }

    async fn recv_frame(rx: &mut mpsc::UnboundedReceiver<(String, Vec<u8>)>) -> (String, Vec<u8>) {
        tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("timed out waiting for transport frame")
            .expect("transport channel closed")
    }

    fn funded_regtest_chain(script: Vec<u8>, value: u64) -> vtorrent_node::chain::Chain {
        use vtorrent_node::block::{Block, BlockHeader, Transaction, TxInput, TxOutput, TxType};
        use vtorrent_node::consensus::compute_stake_modifier;
        use vtorrent_node::genesis::GENESIS_BITS;

        let mut chain = vtorrent_node::chain::Chain::new_regtest().unwrap();
        let prev = chain.best_hash().unwrap();
        let prev_modifier = chain.get_header(&prev).unwrap().stake_modifier;
        let height = 1u32;
        let transactions = vec![Transaction {
            version: 1,
            tx_type: TxType::Coinbase,
            inputs: vec![TxInput {
                prev_txid: [0u8; 32],
                prev_vout: u32::MAX,
                script_sig: vec![height as u8],
                sequence: u32::MAX,
            }],
            outputs: vec![TxOutput {
                value,
                script_pubkey: script,
            }],
            lock_time: height,
            claim_address: None,
            claim_signature: None,
            auth: Vec::new(),
        }];
        let mut block = Block {
            header: BlockHeader {
                version: 1,
                prev_block_hash: prev,
                merkle_root: [0u8; 32],
                utxo_root: [0u8; 32],
                timestamp: 1_700_000_000 + height,
                bits: GENESIS_BITS,
                nonce: height,
                stake_modifier: compute_stake_modifier(prev_modifier, &prev),
            },
            transactions,
        };
        block.header.merkle_root = block.compute_merkle_root();
        chain.add_block(block).unwrap();
        chain
    }

    async fn seed_local_history(state: &AppState) -> String {
        let now = unix_now();
        let network = state.chat_network.unwrap_or(NETWORK);
        let host = RpcChatHost::new(state);
        let access = host.access(now).await.unwrap();
        let service = host.build_service(&access, now, true, None).await.unwrap();
        service.enable(now).unwrap();
        let dir = state.chat_data_dir.as_ref().unwrap().clone();
        let secrets = state
            .chat_secrets
            .read()
            .await
            .get(network.as_str())
            .cloned()
            .unwrap();
        let store = ChatStore::new(&dir, network, &secrets).unwrap();
        let mut chat_state = store.load(now).unwrap();
        let remote_secrets =
            ChatSecrets::from_parts([0x91; 16], [0x92; 32], [0x93; 32], [0x94; 32], now);
        let remote_identity = ChatIdentity::from_secrets(&remote_secrets).unwrap();
        let contact_key = hex::encode(remote_identity.signing_public());
        chat_state.contacts.push(ChatContact {
            signing_key: contact_key.clone(),
            noise_key: hex::encode(remote_identity.noise_public()),
            overlay_node_id: Some(hex::encode([0x95; 32])),
            endpoint: None,
            endpoint_confirmed: false,
            alias: Some("Local".into()),
            invitation_digest: hex::encode([0x96; 32]),
            added_at: now,
            invitation_token: None,
            outgoing_request: true,
            incoming_request: false,
            accepted_incoming: false,
            accepted_outgoing: true,
            request_id: None,
            outgoing_request_id: Some(hex::encode([0x97; 16])),
            muted: false,
            presence_enabled: false,
            last_seen_at: None,
            verified_address: None,
            verified_at: None,
        });
        chat_state.messages.push(StoredMessage {
            message_id: hex::encode([0x31; 16]),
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
        chat_state.touch(now);
        store.save(&chat_state).unwrap();
        contact_key
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum StalledOperation {
        Direct,
        Dial,
        Relay,
    }

    async fn check_daemon_revocation(operation: StalledOperation, expire: bool) {
        let dir = tempfile::tempdir().unwrap();
        let (state, _, _) = wallet_state(dir.path(), 0, true).await;
        let key = seed_local_history(&state).await;
        mutate_contact(&state, &key, unix_now(), |c| {
            c.endpoint_confirmed = true;
            if matches!(operation, StalledOperation::Dial) {
                c.endpoint = Some("127.0.0.1:22550".into());
            }
        })
        .await;
        let (transport, mut sent) = TestTransport::new([0x47; 32]);
        let peer = hex::encode([0x95; 32]);
        if matches!(operation, StalledOperation::Direct) {
            transport.connected.lock().unwrap().insert(peer.clone());
        }
        let host = RpcChatHost::new(&state);
        let before = host.wallet_snapshot(NETWORK).await.unwrap();
        let (entered, waiting) = oneshot::channel();
        let (release, held) = oneshot::channel();
        *transport.gate.lock().unwrap() = Some((entered, held));
        let transport = Arc::new(transport);
        let (runtime, _chat, _watch) = install_runtime(&state, Some(transport.clone())).await;
        runtime_command(&runtime, |reply| ChatCommand::Send {
            signing_key: key,
            body: "waiting".into(),
            thread: None,
            magnet: None,
            reply,
        })
        .await
        .unwrap();
        let stalled = tokio::time::timeout(Duration::from_secs(2), waiting)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stalled, operation);
        assert!(!release.is_closed());
        tokio::time::timeout(Duration::from_secs(2), async {
            if expire {
                *state.wallet_unlock_expiry.write().await = Some(1);
                assert!(matches!(
                    host.access(unix_now()).await,
                    Err(ChatRuntimeError::Locked)
                ));
            } else {
                state.lock_wallet().await;
            }
        })
        .await
        .unwrap();
        assert!(
            release.send(()).is_err(),
            "pre-lock send was still live after lock returned"
        );
        assert!(sent.try_recv().is_err());
        if matches!(operation, StalledOperation::Dial) {
            assert!(!transport.connected.lock().unwrap().contains(&peer));
        }
        transport.connected.lock().unwrap().insert(peer.clone());
        unlock_with_passphrase(&state, PASS, None, 0).await.unwrap();
        let after = host.wallet_snapshot(NETWORK).await.unwrap();
        assert!(before.profile_id.is_some() && before.profile_id == after.profile_id);
        assert!(
            before != after,
            "reopening the same profile reused the old send authority"
        );
        runtime_command(&runtime, |reply| ChatCommand::Profile { reply })
            .await
            .unwrap();
        assert!(runtime.engine_active_for_test());
        let (target, _) = tokio::time::timeout(Duration::from_secs(2), sent.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(target, peer);
        stop_current_runtime(&state).await;
    }

    #[tokio::test]
    async fn daemon_lock_drains_stalled_chat_before_returning() {
        check_daemon_revocation(StalledOperation::Direct, false).await;
    }

    #[tokio::test]
    async fn daemon_lock_cancels_stalled_dial_before_reopening_the_same_profile() {
        check_daemon_revocation(StalledOperation::Dial, false).await;
    }

    #[tokio::test]
    async fn daemon_lock_cancels_stalled_relay_before_reopening_the_same_profile() {
        check_daemon_revocation(StalledOperation::Relay, false).await;
    }

    #[tokio::test]
    async fn expiry_detected_by_detached_chat_host_drains_direct_send() {
        check_daemon_revocation(StalledOperation::Direct, true).await;
    }

    #[tokio::test]
    async fn chat_routes_require_api_key_and_return_status_states() {
        let dir = tempfile::tempdir().unwrap();
        let (mut state, _, _) = wallet_state(dir.path(), 1000, false).await;
        state.rpc_api_key = Some("chat-key".into());

        let (status, _, _) = request(&state, "GET", "/api/v1/chat/status", None, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let (status, _, _) =
            request(&state, "GET", "/api/v1/chat/status", None, Some("wrong")).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let (status, body) = get_key(&state, "/api/v1/chat/status", Some("chat-key")).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["state"], "offline");
        assert_eq!(body["message"], "Start the node to use chat.");
        assert_eq!(body["required_sats"], 1000);
        assert_eq!(body["balance_sats"], 0);
        assert_eq!(body["restore_required"], false);

        let _runtime = install_runtime(&state, None).await;
        let (status, body) = get_key(&state, "/api/v1/chat/status", Some("chat-key")).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["state"], "locked");
        assert_eq!(body["message"], "Unlock your wallet to use chat.");

        unlock_with_passphrase(&state, PASS, None, 0).await.unwrap();
        let (status, body) = get_key(&state, "/api/v1/chat/status", Some("chat-key")).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["state"], "ineligible");
        assert!(body["message"]
            .as_str()
            .unwrap()
            .contains("Using chat requires holding at least"));
        assert_eq!(body["required_sats"], 1000);
        assert_eq!(body["balance_sats"], 0);

        state.vtr_min_holding_sats = 0;
        stop_current_runtime(&state).await;
        let _runtime = install_runtime(&state, None).await;
        let (status, body) = get_key(&state, "/api/v1/chat/status", Some("chat-key")).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["state"], "disabled");
        assert_eq!(body["message"], "Chat is not enabled.");

        let (status, _, _) =
            post_key(&state, "/api/v1/chat/enable", serde_json::json!({}), None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let (status, _, _) = post_key(
            &state,
            "/api/v1/chat/enable",
            serde_json::json!({}),
            Some("chat-key"),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        // Enable needs an overlay transport; status transitions are independent
        // of the worker's route and still report disabled here.
        let (status, body) = get_key(&state, "/api/v1/chat/status", Some("chat-key")).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["state"], "disabled");

        let (transport, _sent_rx) = TestTransport::new([0xB0; 32]);
        stop_current_runtime(&state).await;
        let _runtime = install_runtime(&state, Some(Arc::new(transport))).await;
        let (status, body, _) = post_key(
            &state,
            "/api/v1/chat/enable",
            serde_json::json!({}),
            Some("chat-key"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let (status, body) = get_key(&state, "/api/v1/chat/status", Some("chat-key")).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["state"], "enabled");
        assert_eq!(body["message"], "Chat is enabled.");
    }

    #[tokio::test]
    async fn chat_routes_enable_profile_disable_and_thread_listing() {
        let dir = tempfile::tempdir().unwrap();
        let (mut state, _, _) = wallet_state(dir.path(), 0, true).await;
        let (transport, _sent_rx) = TestTransport::new([0xB1; 32]);
        let _runtime = install_runtime(&state, Some(Arc::new(transport))).await;

        assert!(state.chat_secrets.read().await.is_empty());
        let (status, profile) = post(&state, "/api/v1/chat/enable", serde_json::json!({})).await;
        assert_eq!(status, StatusCode::OK, "{profile}");
        assert!(dir.path().join("wallet.json").is_file());
        assert!(state
            .chat_secrets
            .read()
            .await
            .contains_key(NETWORK.as_str()));
        assert_eq!(profile["enabled"], true);
        assert!(profile["qr"].as_str().unwrap().starts_with("vtrchat1:"));
        let worker_key = profile["signing_key"].as_str().unwrap().to_string();

        let (status, fetched) = get(&state, "/api/v1/chat/profile").await;
        assert_eq!(status, StatusCode::OK, "{fetched}");
        assert_eq!(fetched["signing_key"], worker_key);

        let (status, threads) = post(
            &state,
            "/api/v1/chat/threads/list",
            serde_json::json!({ "signing_key": worker_key }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{threads}");
        assert_eq!(threads, serde_json::json!([]));

        state.vtr_min_holding_sats = 1;
        stop_current_runtime(&state).await;
        let (transport, _sent_rx) = TestTransport::new([0xB2; 32]);
        let _runtime = install_runtime(&state, Some(Arc::new(transport))).await;

        let (status, _) = post(&state, "/api/v1/chat/disable", serde_json::json!({})).await;
        assert_eq!(status, StatusCode::OK);

        let (status, body) = get(&state, "/api/v1/chat/status").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["state"], "ineligible");

        state.vtr_min_holding_sats = 0;
        stop_current_runtime(&state).await;
        let _runtime = install_runtime(&state, None).await;
        let (status, body) = get(&state, "/api/v1/chat/status").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["state"], "disabled");

        state.vtr_min_holding_sats = 1;
        stop_current_runtime(&state).await;
        let _runtime = install_runtime(&state, None).await;
        let (status, body) = post(&state, "/api/v1/chat/enable", serde_json::json!({})).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert!(body["message"]
            .as_str()
            .unwrap()
            .contains("Using chat requires holding at least"));

        let history_dir = tempfile::tempdir().unwrap();
        let (history_state, _, _) = wallet_state(history_dir.path(), 0, true).await;
        let contact_key = seed_local_history(&history_state).await;
        let _history_runtime = install_runtime(&history_state, None).await;
        let (status, messages) = post(
            &history_state,
            "/api/v1/chat/messages/list",
            serde_json::json!({ "signing_key": contact_key }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{messages}");
        assert_eq!(messages.as_array().unwrap().len(), 1);
        assert_eq!(messages[0]["body"], "stored locally");
    }

    #[tokio::test]
    async fn chat_routes_contact_and_message_shapes() {
        let dir = tempfile::tempdir().unwrap();
        let (state, _, _) = wallet_state(dir.path(), 0, true).await;
        let (transport, _sent_rx) = TestTransport::new([0xB3; 32]);
        let _runtime = install_runtime(&state, Some(Arc::new(transport))).await;
        let now = unix_now();

        let (status, profile) = post(&state, "/api/v1/chat/enable", serde_json::json!({})).await;
        assert_eq!(status, StatusCode::OK, "{profile}");

        let remote = remote_identity(0x55, now);
        let (status, profile) = post(
            &state,
            "/api/v1/chat/contacts/import",
            serde_json::json!({
                "qr": remote.qr,
                "alias": "Bob",
                "replace": false,
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{profile}");
        assert_eq!(profile["contacts"].as_array().unwrap().len(), 1);
        assert_eq!(profile["contacts"][0]["signing_key"], remote.key);
        assert_eq!(profile["contacts"][0]["alias"], "Bob");

        let (status, profile) = post(
            &state,
            "/api/v1/chat/contacts/confirm-endpoint",
            serde_json::json!({ "signing_key": remote.key }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{profile}");
        assert_eq!(profile["contacts"][0]["endpoint_confirmed"], true);

        let (status, profile) = post(
            &state,
            "/api/v1/chat/contacts/request",
            serde_json::json!({ "signing_key": remote.key }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{profile}");
        assert_eq!(profile["contacts"][0]["outgoing_request"], true);

        mutate_contact(&state, &remote.key, now, |contact| {
            contact.outgoing_request = false;
            contact.outgoing_request_id = None;
            contact.incoming_request = true;
            contact.request_id = Some(hex::encode([0x33; 16]));
            contact.accepted_incoming = false;
            contact.accepted_outgoing = false;
        })
        .await;
        let (status, profile) = post(
            &state,
            "/api/v1/chat/contacts/accept",
            serde_json::json!({ "signing_key": remote.key }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{profile}");
        assert_eq!(profile["contacts"][0]["accepted_incoming"], true);

        let (status, profile) = post(
            &state,
            "/api/v1/chat/contacts/mute",
            serde_json::json!({ "signing_key": remote.key, "muted": true }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{profile}");
        assert_eq!(profile["contacts"][0]["muted"], true);

        let (status, profile) = post(
            &state,
            "/api/v1/chat/contacts/presence",
            serde_json::json!({ "signing_key": remote.key, "enabled": true }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{profile}");
        assert_eq!(profile["contacts"][0]["presence_enabled"], true);

        let (status, sent) = post(
            &state,
            "/api/v1/chat/messages/send",
            serde_json::json!({ "signing_key": remote.key, "body": "hello main" }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{sent}");
        assert_eq!(sent["body"], "hello main");
        assert_eq!(sent["contact_signing_key"], remote.key);
        assert!(sent["thread"].is_null());
        assert!(sent["magnet"].is_null());

        let info_hash = "ab".repeat(20);
        let magnet = format!("magnet:?xt=urn:btih:{info_hash}&dn=Linux%20ISO");
        let (status, sent) = post(
            &state,
            "/api/v1/chat/messages/send",
            serde_json::json!({
                "signing_key": remote.key,
                "body": "",
                "magnet": {
                    "info_hash": info_hash,
                    "name": "Linux ISO",
                    "total_size": 1234,
                    "magnet": magnet,
                },
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{sent}");
        assert_eq!(sent["body"], "");
        assert_eq!(sent["magnet"]["info_hash"], info_hash);

        let (status, sent) = post(
            &state,
            "/api/v1/chat/messages/send",
            serde_json::json!({
                "signing_key": remote.key,
                "body": "thread body",
                "thread": {
                    "kind": "torrent",
                    "info_hash": info_hash,
                    "name": "Linux ISO",
                },
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{sent}");
        assert_eq!(sent["thread"]["info_hash"], info_hash);

        let marker = "MARKER_SECRET_BODY";
        for payload in [
            serde_json::json!({
                "signing_key": remote.key,
                "body": "",
                "thread": { "kind": "torrent", "info_hash": marker },
            }),
            serde_json::json!({
                "signing_key": remote.key,
                "body": marker,
                "magnet": {
                    "info_hash": marker,
                    "name": "x",
                    "magnet": format!("magnet:?xt=urn:btih:{marker}"),
                },
            }),
            serde_json::json!({
                "signing_key": remote.key,
                "body": "",
                "thread": { "kind": "torrent", "info_hash": info_hash },
            }),
        ] {
            let (status, _, text) =
                post_key(&state, "/api/v1/chat/messages/send", payload, None).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{text}");
            assert!(!text.contains(marker), "error echoed payload: {text}");
        }

        let (status, messages) = post(
            &state,
            "/api/v1/chat/messages/list",
            serde_json::json!({ "signing_key": remote.key }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{messages}");
        assert_eq!(messages.as_array().unwrap().len(), 3);

        let (status, messages) = post(
            &state,
            "/api/v1/chat/messages/list",
            serde_json::json!({
                "signing_key": remote.key,
                "filter": { "scope": "main" },
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{messages}");
        assert_eq!(messages.as_array().unwrap().len(), 2);
        assert!(messages
            .as_array()
            .unwrap()
            .iter()
            .all(|message| message["thread"].is_null()));

        let (status, messages) = post(
            &state,
            "/api/v1/chat/messages/list",
            serde_json::json!({
                "signing_key": remote.key,
                "filter": {
                    "scope": "thread",
                    "thread": { "kind": "torrent", "info_hash": info_hash },
                },
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{messages}");
        assert_eq!(messages.as_array().unwrap().len(), 1);
        assert_eq!(messages[0]["body"], "thread body");

        let (status, messages) = post(
            &state,
            "/api/v1/chat/messages/list",
            serde_json::json!({ "signing_key": remote.key, "limit": 0 }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{messages}");
        assert_eq!(messages.as_array().unwrap().len(), 1);

        let (status, messages) = post(
            &state,
            "/api/v1/chat/messages/list",
            serde_json::json!({ "signing_key": remote.key, "limit": 1000000 }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{messages}");
        assert_eq!(messages.as_array().unwrap().len(), 3);

        let (status, summaries) = post(
            &state,
            "/api/v1/chat/threads/list",
            serde_json::json!({ "signing_key": remote.key }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{summaries}");
        assert_eq!(summaries.as_array().unwrap().len(), 1);
        assert_eq!(summaries[0]["thread"]["kind"], "torrent");
        assert_eq!(summaries[0]["thread"]["info_hash"], info_hash);
        assert_eq!(summaries[0]["thread"]["name"], "Linux ISO");
        assert!(summaries[0]["last_message_at"].is_u64());

        assert!(state
            .torrent_sessions
            .read()
            .await
            .list_sessions()
            .is_empty());

        let second = remote_identity(0x65, now);
        let (status, profile) = post(
            &state,
            "/api/v1/chat/contacts/import",
            serde_json::json!({ "qr": second.qr }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{profile}");
        mutate_contact(&state, &second.key, now, |contact| {
            contact.outgoing_request = false;
            contact.outgoing_request_id = None;
            contact.incoming_request = true;
            contact.request_id = Some(hex::encode([0x44; 16]));
        })
        .await;
        let (status, profile) = post(
            &state,
            "/api/v1/chat/contacts/decline",
            serde_json::json!({ "signing_key": second.key }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{profile}");
        let declined = profile["contacts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|contact| contact["signing_key"] == second.key)
            .unwrap();
        assert_eq!(declined["incoming_request"], false);

        let (status, profile) = post(
            &state,
            "/api/v1/chat/contacts/block",
            serde_json::json!({ "signing_key": remote.key }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{profile}");
        assert!(profile["contacts"]
            .as_array()
            .unwrap()
            .iter()
            .all(|contact| contact["signing_key"] != remote.key));
        assert_eq!(profile["blocks"][0]["signing_key"], remote.key);

        let (status, profile) = post(
            &state,
            "/api/v1/chat/contacts/unblock",
            serde_json::json!({ "signing_key": remote.key }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{profile}");
        assert_eq!(profile["blocks"], serde_json::json!([]));

        let (status, profile) = post(
            &state,
            "/api/v1/chat/contacts/import",
            serde_json::json!({ "qr": remote.qr }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{profile}");
        let (status, profile) = post(
            &state,
            "/api/v1/chat/contacts/remove",
            serde_json::json!({ "signing_key": remote.key }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{profile}");
        assert!(profile["contacts"]
            .as_array()
            .unwrap()
            .iter()
            .all(|contact| contact["signing_key"] != remote.key));
    }

    #[tokio::test]
    async fn chat_routes_reject_malformed_or_unknown_json_without_echo() {
        let dir = tempfile::tempdir().unwrap();
        let (state, _, _) = wallet_state(dir.path(), 0, true).await;
        let info_hash = "ab".repeat(20);
        let marker_kind = "MARKER_UNKNOWN_THREAD_KIND";
        let marker_scope = "MARKER_UNKNOWN_FILTER_SCOPE";
        let marker_type = "MARKER_WRONG_FIELD_TYPE";
        let cases = vec![
            (
                "/api/v1/chat/messages/send",
                serde_json::json!({
                    "signing_key": "00".repeat(33),
                    "body": "",
                    "thread": {"kind": marker_kind, "info_hash": info_hash},
                }),
                marker_kind,
            ),
            (
                "/api/v1/chat/messages/list",
                serde_json::json!({
                    "signing_key": "00".repeat(33),
                    "filter": {"scope": marker_scope},
                }),
                marker_scope,
            ),
            (
                "/api/v1/chat/messages/list",
                serde_json::json!({
                    "signing_key": "00".repeat(33),
                    "limit": marker_type,
                }),
                marker_type,
            ),
        ];
        for (uri, payload, marker) in cases {
            let (status, body, text) = post_key(&state, uri, payload, None).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{uri}: {text}");
            assert_eq!(
                body["message"], "invalid chat request body",
                "{uri}: {body}"
            );
            assert!(!text.contains(marker), "{uri} echoed payload: {text}");
        }
    }

    #[tokio::test]
    async fn regtest_runtime_serves_local_history_and_disables_without_overlay() {
        let dir = tempfile::tempdir().unwrap();
        let (mut state, _, _) = wallet_state(dir.path(), 0, true).await;
        state.chat_network = Some(ChatNetwork::Regtest);
        let contact_key = seed_local_history(&state).await;
        let _runtime = install_runtime(&state, None).await;

        let (status, body) = get(&state, "/api/v1/chat/status").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["state"], "enabled");
        assert_eq!(body["restore_required"], false);

        let (status, messages) = post(
            &state,
            "/api/v1/chat/messages/list",
            serde_json::json!({ "signing_key": contact_key }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{messages}");
        assert_eq!(messages.as_array().unwrap().len(), 1);
        assert_eq!(messages[0]["body"], "stored locally");

        let (status, threads) = post(
            &state,
            "/api/v1/chat/threads/list",
            serde_json::json!({ "signing_key": contact_key }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{threads}");

        let (status, body) = post(&state, "/api/v1/chat/enable", serde_json::json!({})).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(body["message"], "chat is offline/unavailable");

        let (status, body) = post(&state, "/api/v1/chat/disable", serde_json::json!({})).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["success"], true);
        let (status, body) = get(&state, "/api/v1/chat/status").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["state"], "disabled");
        assert_eq!(body["restore_required"], false);
    }

    #[tokio::test]
    async fn runtime_drops_engine_on_holding_eligibility_loss() {
        let dir = tempfile::tempdir().unwrap();
        let (state, _, address) = wallet_state(dir.path(), 1, true).await;
        let script = vtorrent_wallet::tx_builder::output_script_for_address(&address).unwrap();
        *state.chain.lock().await = funded_regtest_chain(script, 1_000_000);
        let (transport, _sent_rx) = TestTransport::new([0xB7; 32]);
        let (handle, _chat_tx, _transport_tx) =
            install_runtime(&state, Some(Arc::new(transport))).await;

        let (status, profile) = post(&state, "/api/v1/chat/enable", serde_json::json!({})).await;
        assert_eq!(status, StatusCode::OK, "{profile}");
        assert!(handle.engine_active_for_test());

        *state.chain.lock().await = vtorrent_node::chain::Chain::new_regtest().unwrap();
        let (status, body) = post(
            &state,
            "/api/v1/chat/messages/list",
            serde_json::json!({ "signing_key": "00".repeat(33) }),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert!(
            body["message"]
                .as_str()
                .is_some_and(|message| message.contains("requires holding at least")),
            "{body}"
        );
        assert!(!handle.engine_active_for_test());
    }

    #[tokio::test]
    async fn import_overwrite_drops_runtime_engine_and_chat_state() {
        let dir = tempfile::tempdir().unwrap();
        let (state, _, _) = wallet_state(dir.path(), 0, true).await;
        let (transport, _sent_rx) = TestTransport::new([0xB8; 32]);
        let (handle, _chat_tx, _transport_tx) =
            install_runtime(&state, Some(Arc::new(transport))).await;
        let (status, profile) = post(&state, "/api/v1/chat/enable", serde_json::json!({})).await;
        assert_eq!(status, StatusCode::OK, "{profile}");
        assert!(handle.engine_active_for_test());

        let new_key = PrivateKey::from_bytes([0x43; 32], true).unwrap();
        let (status, body, _) = post_key(
            &state,
            "/api/v1/wallet/import",
            serde_json::json!({
                "wif": new_key.to_wif(198),
                "passphrase": "new-chat-passphrase",
                "overwrite": true,
                "current_passphrase": PASS,
            }),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(state.chat_secrets.read().await.is_empty());
        assert!(state.hot_wallet_passphrase.read().await.is_none());
        assert!(state.wallet_wif.read().await.is_none());
        assert!(state.wallet_unlock_expiry.read().await.is_none());

        let (status, body) = get(&state, "/api/v1/chat/profile").await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
        assert!(!handle.engine_active_for_test());
    }

    #[tokio::test]
    async fn chat_routes_send_holding_gate_and_no_download_route() {
        let dir = tempfile::tempdir().unwrap();
        let (mut state, _, _) = wallet_state(dir.path(), 0, true).await;
        let (transport, _sent_rx) = TestTransport::new([0xB4; 32]);
        let _runtime = install_runtime(&state, Some(Arc::new(transport))).await;
        let (status, profile) = post(&state, "/api/v1/chat/enable", serde_json::json!({})).await;
        assert_eq!(status, StatusCode::OK, "{profile}");
        let signing_key = profile["signing_key"].as_str().unwrap().to_string();

        state.vtr_min_holding_sats = 1;
        stop_current_runtime(&state).await;
        let (transport, _sent_rx2) = TestTransport::new([0xB5; 32]);
        let _runtime = install_runtime(&state, Some(Arc::new(transport))).await;

        let (status, body) = get(&state, "/api/v1/chat/status").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["state"], "ineligible");

        let (status, body) = get(&state, "/api/v1/chat/profile").await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert!(body["message"]
            .as_str()
            .unwrap()
            .contains("Using chat requires holding at least"));

        let info_hash = "cd".repeat(20);
        let routes: Vec<(&str, serde_json::Value)> = vec![
            ("/api/v1/chat/enable", serde_json::json!({})),
            ("/api/v1/chat/invitation/rotate", serde_json::json!({})),
            (
                "/api/v1/chat/contacts/import",
                serde_json::json!({ "qr": "vtrchat1:invalid" }),
            ),
            (
                "/api/v1/chat/contacts/confirm-endpoint",
                serde_json::json!({ "signing_key": signing_key }),
            ),
            (
                "/api/v1/chat/contacts/remove",
                serde_json::json!({ "signing_key": signing_key }),
            ),
            (
                "/api/v1/chat/contacts/block",
                serde_json::json!({ "signing_key": signing_key }),
            ),
            (
                "/api/v1/chat/contacts/unblock",
                serde_json::json!({ "signing_key": signing_key }),
            ),
            (
                "/api/v1/chat/contacts/request",
                serde_json::json!({ "signing_key": signing_key }),
            ),
            (
                "/api/v1/chat/contacts/accept",
                serde_json::json!({ "signing_key": signing_key }),
            ),
            (
                "/api/v1/chat/contacts/decline",
                serde_json::json!({ "signing_key": signing_key }),
            ),
            (
                "/api/v1/chat/contacts/mute",
                serde_json::json!({ "signing_key": signing_key, "muted": true }),
            ),
            (
                "/api/v1/chat/contacts/presence",
                serde_json::json!({ "signing_key": signing_key, "enabled": true }),
            ),
            (
                "/api/v1/chat/messages/send",
                serde_json::json!({
                    "signing_key": signing_key,
                    "body": "blocked",
                    "magnet": {
                        "info_hash": info_hash,
                        "name": "Blocked",
                        "magnet": format!("magnet:?xt=urn:btih:{info_hash}"),
                    },
                }),
            ),
            (
                "/api/v1/chat/messages/list",
                serde_json::json!({ "signing_key": signing_key }),
            ),
            (
                "/api/v1/chat/threads/list",
                serde_json::json!({ "signing_key": signing_key }),
            ),
            (
                "/api/v1/chat/proofs/prepare",
                serde_json::json!({ "contact_signing_key": signing_key, "address": "Vaddr" }),
            ),
            (
                "/api/v1/chat/proofs/send",
                serde_json::json!({
                    "contact_signing_key": signing_key,
                    "address": "Vaddr",
                    "challenge_hex": "00".repeat(16),
                    "issued_at": 1,
                    "expires_at": 2,
                }),
            ),
        ];
        for (uri, payload) in routes {
            let (status, body, _) = post_key(&state, uri, payload, None).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{uri}: {body}");
            assert!(
                body["message"]
                    .as_str()
                    .is_some_and(|message| message.contains("Using chat requires holding at least")),
                "{uri}: {body}"
            );
        }

        let (status, body) = post(&state, "/api/v1/chat/disable", serde_json::json!({})).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["success"], true);

        for method in ["GET", "POST"] {
            let (status, _, _) = request(&state, method, "/api/v1/chat/download", None, None).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{method} chat download");
        }

        let (_, owned_address) = {
            let key = PrivateKey::from_bytes([0x42; 32], true).unwrap();
            (
                key.to_wif(198),
                vtorrent_core::message::sign_message(&key, "chat rpc test")
                    .unwrap()
                    .address,
            )
        };
        let add_payload = serde_json::json!({
            "source": format!("magnet:?xt=urn:btih:{info_hash}&dn=Blocked"),
            "source_type": "magnet",
            "wallet_address": owned_address,
        });
        let (status, body, _) = post_key(&state, "/api/v1/torrent/add", add_payload, None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert!(
            body["message"]
                .as_str()
                .is_some_and(|message| message.contains("requires holding")),
            "{body}"
        );
        assert!(state
            .torrent_sessions
            .read()
            .await
            .list_sessions()
            .is_empty());

        state.vtr_min_holding_sats = 0;
        stop_current_runtime(&state).await;
        let _runtime = install_runtime(&state, None).await;
        let (status, body) = get(&state, "/api/v1/chat/status").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["state"], "disabled");
    }

    async fn accepted_worker_fixture() -> (
        AppState,
        tempfile::TempDir,
        tempfile::TempDir,
        ChatRuntimeHandle,
        ChatEngine,
        String,
        String,
        String,
        String,
        String,
        mpsc::UnboundedReceiver<(String, Vec<u8>)>,
        watch::Sender<Option<Arc<dyn ChatTransport>>>,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let (state, wif, _address) = wallet_state(dir.path(), 0, true).await;
        let worker_overlay = [0xB6; 32];
        let worker_overlay_hex = hex::encode(worker_overlay);
        let (transport, mut sent_rx) = TestTransport::new(worker_overlay);
        let (handle, chat_tx, transport_tx) =
            install_runtime(&state, Some(Arc::new(transport))).await;
        let now = unix_now();

        let (status, profile) = post(&state, "/api/v1/chat/enable", serde_json::json!({})).await;
        assert_eq!(status, StatusCode::OK, "{profile}");
        let worker_key = profile["signing_key"].as_str().unwrap().to_string();

        let b_secrets =
            ChatSecrets::from_parts([0x77; 16], [0x78; 32], [0x79; 32], [0x7a; 32], now);
        let b_identity = ChatIdentity::from_secrets(&b_secrets).unwrap();
        let b_dir = tempfile::tempdir().unwrap();
        let b_store = ChatStore::new(b_dir.path(), NETWORK, &b_secrets).unwrap();
        let b_overlay = [0xC6; 32];
        let b_overlay_hex = hex::encode(b_overlay);
        let b_route = ChatRoute {
            overlay_node_id: b_overlay,
            endpoint: Some("127.0.0.1:22552".parse().unwrap()),
        };
        let mut b_engine = ChatEngine::new(b_identity, b_store, b_route);
        let (b_profile, _) = b_engine.enable(now).unwrap();
        let b_key = b_profile.signing_key.clone();
        let b_qr = b_profile.qr.clone().unwrap();

        let (status, profile) = post(
            &state,
            "/api/v1/chat/contacts/import",
            serde_json::json!({ "qr": b_qr, "alias": "Bob", "replace": false }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{profile}");
        for route in [
            "/api/v1/chat/contacts/confirm-endpoint",
            "/api/v1/chat/contacts/request",
        ] {
            let (status, profile) =
                post(&state, route, serde_json::json!({ "signing_key": b_key })).await;
            assert_eq!(status, StatusCode::OK, "{route}: {profile}");
        }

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
                "worker did not establish session"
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
            let (status, profile) = get(&state, "/api/v1/chat/profile").await;
            assert_eq!(status, StatusCode::OK, "{profile}");
            let accepted = profile["contacts"]
                .as_array()
                .unwrap()
                .iter()
                .any(|contact| {
                    contact["signing_key"] == b_key && contact["accepted_outgoing"] == true
                });
            if accepted {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "worker did not record accepted contact"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }

        (
            state,
            dir,
            b_dir,
            handle,
            b_engine,
            worker_overlay_hex,
            worker_key,
            b_overlay_hex,
            b_key,
            wif,
            sent_rx,
            transport_tx,
        )
    }

    #[tokio::test]
    async fn chat_proof_routes_sign_only_owned_wallet_address() {
        let (
            state,
            _dir,
            _b_dir,
            _handle,
            mut b_engine,
            worker_overlay_hex,
            worker_key,
            b_overlay_hex,
            b_key,
            wif,
            mut sent_rx,
            _transport_tx,
        ) = accepted_worker_fixture().await;
        let address = state.wallet_change_address.read().await.clone().unwrap();
        drain_frames(&mut sent_rx).await;

        let (status, preview) = post(
            &state,
            "/api/v1/chat/proofs/prepare",
            serde_json::json!({
                "contact_signing_key": b_key,
                "address": address,
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{preview}");
        let challenge = preview["challenge_hex"].as_str().unwrap().to_string();
        let issued_at = preview["issued_at"].as_u64().unwrap();
        let expires_at = preview["expires_at"].as_u64().unwrap();
        assert_eq!(challenge.len(), 32);
        assert_eq!(expires_at, issued_at + 3_600);
        let expected = format!(
            "vtorrent-chat-address-proof-v1\nvtorrent-testnet\n{}\n{}\n{}\n{}\n{}\n{}",
            worker_key, b_key, address, challenge, issued_at, expires_at
        );
        assert_eq!(preview["message"], expected);

        let foreign_key = PrivateKey::from_bytes([0x71; 32], true).unwrap();
        let foreign_address = vtorrent_core::message::sign_message(&foreign_key, "foreign")
            .unwrap()
            .address;
        let (status, error, text) = post_key(
            &state,
            "/api/v1/chat/proofs/send",
            serde_json::json!({
                "contact_signing_key": b_key,
                "address": foreign_address,
                "challenge_hex": challenge,
                "issued_at": issued_at,
                "expires_at": expires_at,
            }),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
        assert!(
            error["message"]
                .as_str()
                .is_some_and(|message| message.contains("owned") || message.contains("wallet")),
            "{error}"
        );
        assert!(!text.contains(&wif));
        assert!(!text.contains(&challenge));
        assert!(!text.contains(worker_key.as_str()));

        let marker = "not-a-challenge-MARKER";
        let (status, error, text) = post_key(
            &state,
            "/api/v1/chat/proofs/send",
            serde_json::json!({
                "contact_signing_key": b_key,
                "address": address,
                "challenge_hex": marker,
                "issued_at": issued_at,
                "expires_at": expires_at,
            }),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
        assert!(
            error["message"]
                .as_str()
                .is_some_and(|message| message.contains("challenge")),
            "{error}"
        );
        assert!(!text.contains(marker));

        let before = b_engine.profile(unix_now()).unwrap();
        assert!(before
            .contacts
            .iter()
            .find(|contact| contact.signing_key == worker_key)
            .is_some_and(|contact| contact.verified_address.is_none()));

        let (status, sent) = post(
            &state,
            "/api/v1/chat/proofs/send",
            serde_json::json!({
                "contact_signing_key": b_key,
                "address": address,
                "challenge_hex": challenge,
                "issued_at": issued_at,
                "expires_at": expires_at,
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{sent}");
        assert_eq!(sent["address"], address);
        assert_eq!(sent["message"], expected);

        let (to_proof, proof_frame) = recv_frame(&mut sent_rx).await;
        assert_eq!(to_proof, b_overlay_hex);
        let handled_at = unix_now();
        let output = b_engine
            .handle_datagram(&worker_overlay_hex, &proof_frame, handled_at)
            .unwrap();
        let verified_at = match output.events.as_slice() {
            [ChatEvent::AddressProof {
                contact_signing_key,
                address: verified_address,
                verified_at,
            }] => {
                assert_eq!(contact_signing_key, &worker_key);
                assert_eq!(verified_address, &address);
                *verified_at
            }
            other => panic!("expected address proof event, got {other:?}"),
        };
        assert_eq!(verified_at, handled_at);
        let profile = b_engine.profile(handled_at).unwrap();
        let contact = profile
            .contacts
            .iter()
            .find(|contact| contact.signing_key == worker_key)
            .unwrap();
        assert_eq!(contact.verified_address.as_deref(), Some(address.as_str()));
        assert_eq!(contact.verified_at, Some(handled_at));
    }

    #[tokio::test]
    async fn chat_address_proof_accepts_extra_wallet_key() {
        let (
            state,
            _dir,
            _b_dir,
            _handle,
            _b_engine,
            _worker_overlay_hex,
            worker_key,
            b_overlay_hex,
            b_key,
            _wif,
            mut sent_rx,
            _transport_tx,
        ) = accepted_worker_fixture().await;
        let extra_wif = PrivateKey::from_bytes([0x73; 32], true)
            .unwrap()
            .to_wif(198);
        let extra_key =
            crate::handlers::derive_hot_wallet_key_material(&extra_wif, Some("Extra".into()))
                .unwrap();
        let extra_address = extra_key.address.clone();
        state.wallet_extra_keys.write().await.push(extra_key);
        drain_frames(&mut sent_rx).await;

        let (status, preview) = post(
            &state,
            "/api/v1/chat/proofs/prepare",
            serde_json::json!({
                "contact_signing_key": b_key,
                "address": extra_address,
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{preview}");
        let challenge = preview["challenge_hex"].as_str().unwrap().to_string();
        let issued_at = preview["issued_at"].as_u64().unwrap();
        let expires_at = preview["expires_at"].as_u64().unwrap();
        let expected = format!(
            "vtorrent-chat-address-proof-v1\nvtorrent-testnet\n{}\n{}\n{}\n{}\n{}\n{}",
            worker_key, b_key, extra_address, challenge, issued_at, expires_at
        );
        assert_eq!(preview["message"], expected);

        let (status, sent) = post(
            &state,
            "/api/v1/chat/proofs/send",
            serde_json::json!({
                "contact_signing_key": b_key,
                "address": extra_address,
                "challenge_hex": challenge,
                "issued_at": issued_at,
                "expires_at": expires_at,
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{sent}");
        assert_eq!(sent["address"], extra_address);
        assert_eq!(sent["message"], expected);
        let (to_proof, _) = recv_frame(&mut sent_rx).await;
        assert_eq!(to_proof, b_overlay_hex);
    }

    #[tokio::test]
    async fn chat_runtime_handle_missing_is_offline() {
        let mut state = AppState::new();
        state.vtr_min_holding_sats = 123;
        let (status, body) = get(&state, "/api/v1/chat/status").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["state"], "offline");
        assert_eq!(body["message"], "Start the node to use chat.");
        assert_eq!(body["required_sats"], 123);
        assert_eq!(body["balance_sats"], 0);
        assert_eq!(body["restore_required"], false);

        let (status, body) = get(&state, "/api/v1/chat/profile").await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(body["message"], "chat is offline/unavailable");

        let routes: Vec<(&str, serde_json::Value)> = vec![
            ("/api/v1/chat/enable", serde_json::json!({})),
            ("/api/v1/chat/disable", serde_json::json!({})),
            ("/api/v1/chat/invitation/rotate", serde_json::json!({})),
            (
                "/api/v1/chat/contacts/import",
                serde_json::json!({ "qr": "vtrchat1:invalid" }),
            ),
            (
                "/api/v1/chat/contacts/confirm-endpoint",
                serde_json::json!({ "signing_key": "00" }),
            ),
            (
                "/api/v1/chat/contacts/remove",
                serde_json::json!({ "signing_key": "00" }),
            ),
            (
                "/api/v1/chat/contacts/block",
                serde_json::json!({ "signing_key": "00" }),
            ),
            (
                "/api/v1/chat/contacts/unblock",
                serde_json::json!({ "signing_key": "00" }),
            ),
            (
                "/api/v1/chat/contacts/request",
                serde_json::json!({ "signing_key": "00" }),
            ),
            (
                "/api/v1/chat/contacts/accept",
                serde_json::json!({ "signing_key": "00" }),
            ),
            (
                "/api/v1/chat/contacts/decline",
                serde_json::json!({ "signing_key": "00" }),
            ),
            (
                "/api/v1/chat/contacts/mute",
                serde_json::json!({ "signing_key": "00", "muted": true }),
            ),
            (
                "/api/v1/chat/contacts/presence",
                serde_json::json!({ "signing_key": "00", "enabled": true }),
            ),
            (
                "/api/v1/chat/messages/send",
                serde_json::json!({ "signing_key": "00", "body": "hello" }),
            ),
            (
                "/api/v1/chat/messages/list",
                serde_json::json!({ "signing_key": "00" }),
            ),
            (
                "/api/v1/chat/threads/list",
                serde_json::json!({ "signing_key": "00" }),
            ),
            (
                "/api/v1/chat/proofs/prepare",
                serde_json::json!({ "contact_signing_key": "00", "address": "Vaddr" }),
            ),
            (
                "/api/v1/chat/proofs/send",
                serde_json::json!({
                    "contact_signing_key": "00",
                    "address": "Vaddr",
                    "challenge_hex": "00".repeat(16),
                    "issued_at": 1,
                    "expires_at": 2,
                }),
            ),
        ];
        for (uri, payload) in routes {
            let (status, body, _) = post_key(&state, uri, payload, None).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{uri}: {body}");
            assert_eq!(body["message"], "chat is offline/unavailable", "{uri}");
        }
    }

    macro_rules! wait_until {
        ($label:expr, $cond:expr) => {{
            let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
            loop {
                if $cond {
                    break;
                }
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "timed out waiting for {}",
                    $label
                );
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }};
    }

    const EPHEMERAL_LOOPBACK: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);

    async fn bind_chat_socket(addr: SocketAddr) -> std::io::Result<UdpSocket> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
        loop {
            match UdpSocket::bind(addr).await {
                Err(err) if addr.port() != 0 && err.kind() == ErrorKind::AddrInUse => {
                    let retry = tokio::time::Instant::now() + Duration::from_millis(20);
                    tokio::time::sleep_until(retry.min(deadline)).await;
                    if tokio::time::Instant::now() >= deadline {
                        return Err(err);
                    }
                }
                result => return result,
            }
        }
    }

    async fn start_chat_overlay(
        dir: &Path,
        name: &str,
        addr: SocketAddr,
    ) -> (Overlay, mpsc::Receiver<OverlayEvent>) {
        let socket = bind_chat_socket(addr)
            .await
            .unwrap_or_else(|e| panic!("bind {name} chat overlay at {addr}: {e}"));
        let bound = socket.local_addr().expect("bound chat overlay address");
        Overlay::start_loopback_for_test(socket, dir.join(format!("{name}.overlay.key")))
            .await
            .unwrap_or_else(|e| panic!("start {name} chat overlay at {bound}: {e}"))
    }

    async fn client_wallet_state(dir: &Path, seed: u8) -> AppState {
        let mut state = AppState::new();
        state.chat_data_dir = Some(dir.to_path_buf());
        state.chat_network = Some(NETWORK);
        state.vtr_min_holding_sats = 0;
        state.vtr_min_holding_age_secs = 0;
        state.wallet_path = Some(dir.join("wallet.json"));
        state.download_dir = Arc::new(tokio::sync::RwLock::new(dir.join("downloads")));
        let key = PrivateKey::from_bytes([seed; 32], true).unwrap();
        let wif = key.to_wif(198);
        let data = HotWalletData {
            version: 3,
            wif: Zeroizing::new(wif.clone()),
            pq_seed: Some(Zeroizing::new(hex::encode(
                crate::handlers::derive_hot_wallet_pq_seed(&wif),
            ))),
            otp_secret: None,
            last_totp_step: None,
            chat_secrets: BTreeMap::new(),
            watch_only: Vec::new(),
            watch_only_xpubs: Vec::new(),
            extra_keys: Vec::new(),
        };
        let plaintext = Zeroizing::new(serde_json::to_vec(&data).unwrap());
        *state.wallet_encrypted.write().await =
            Some(vtorrent_wallet::encryption::encrypt_wallet(&plaintext, PASS).unwrap());
        unlock_with_passphrase(&state, PASS, None, 0).await.unwrap();
        crate::chat_wallet::ensure_chat_secrets(&state, NETWORK, unix_now())
            .await
            .expect("prepare the wallet identity before timed overlay commands");
        assert!(dir.join("wallet.json").is_file());
        state
    }

    struct TestClient {
        state: AppState,
        runtime: ChatRuntimeHandle,
        overlay_tx: watch::Sender<Option<ChatOverlay>>,
        chat_overlay: ChatOverlay,
        overlay: Overlay,
        forward_task: tokio::task::JoinHandle<()>,
        _dir: tempfile::TempDir,
    }

    impl Drop for TestClient {
        fn drop(&mut self) {
            let _ = self.runtime.sender().try_send(ChatCommand::Stop);
            self.forward_task.abort();
            self.overlay.shutdown();
        }
    }

    async fn start_client(name: &str, seed: u8) -> TestClient {
        let dir = tempfile::tempdir().unwrap();
        let state = client_wallet_state(dir.path(), seed).await;
        start_client_at(name, dir, state, EPHEMERAL_LOOPBACK).await
    }

    async fn start_client_at(
        name: &str,
        dir: tempfile::TempDir,
        state: AppState,
        addr: SocketAddr,
    ) -> TestClient {
        let (overlay, mut events) = start_chat_overlay(dir.path(), name, addr).await;
        let chat_overlay = ChatOverlay::new(overlay.clone());
        let (chat_tx, chat_rx) = mpsc::channel(64);
        let (overlay_tx, overlay_rx) = watch::channel(Some(chat_overlay.clone()));
        let runtime = start_chat_runtime(
            Arc::new(RpcChatHost::new(&state)),
            chat_rx,
            overlay_rx,
            Arc::new(NoopEventSink),
        );
        *state.chat_runtime.write().await = Some(runtime.clone());
        let forward_task = tokio::spawn(async move {
            while let Some(event) = events.recv().await {
                if let OverlayEvent::DataReceived {
                    from_node_id,
                    payload,
                    ..
                } = event
                {
                    let Some(inner) = decode_chat_netmessage(&payload) else {
                        continue;
                    };
                    if chat_tx
                        .send(OverlayChatDatagram {
                            from_node_id,
                            payload: inner,
                        })
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
            }
        });
        TestClient {
            state,
            runtime,
            overlay_tx,
            chat_overlay,
            overlay,
            forward_task,
            _dir: dir,
        }
    }

    async fn runtime_command<T>(
        handle: &ChatRuntimeHandle,
        make: impl FnOnce(oneshot::Sender<vtorrent_chat_runtime::Result<T>>) -> ChatCommand,
    ) -> vtorrent_chat_runtime::Result<T> {
        tokio::time::timeout(Duration::from_secs(5), async {
            let (reply, reply_rx) = oneshot::channel();
            handle
                .sender()
                .send(make(reply))
                .await
                .expect("runtime command channel open");
            reply_rx.await.expect("runtime reply channel open")
        })
        .await
        .expect("runtime command timed out")
    }

    trait RuntimeClient {
        fn runtime(&self) -> &ChatRuntimeHandle;
    }

    impl RuntimeClient for TestClient {
        fn runtime(&self) -> &ChatRuntimeHandle {
            &self.runtime
        }
    }

    async fn enable_client<C: RuntimeClient>(client: &C) -> ChatProfile {
        let profile = runtime_command(client.runtime(), |reply| ChatCommand::Enable { reply })
            .await
            .expect("enable chat");
        assert!(profile.enabled);
        assert!(client.runtime().engine_active_for_test());
        profile
    }

    async fn current_profile<C: RuntimeClient>(client: &C) -> ChatProfile {
        runtime_command(client.runtime(), |reply| ChatCommand::Profile { reply })
            .await
            .expect("chat profile")
    }

    async fn client_messages<C: RuntimeClient>(
        client: &C,
        signing_key: &str,
        filter: ThreadFilter,
    ) -> Vec<StoredMessage> {
        runtime_command(client.runtime(), |reply| ChatCommand::List {
            signing_key: signing_key.to_string(),
            limit: 100,
            before: None,
            filter,
            reply,
        })
        .await
        .expect("list messages")
    }

    async fn client_threads<C: RuntimeClient>(client: &C, signing_key: &str) -> Vec<ThreadSummary> {
        runtime_command(client.runtime(), |reply| ChatCommand::ListThreads {
            signing_key: signing_key.to_string(),
            reply,
        })
        .await
        .expect("list threads")
    }

    struct ConnectedPair {
        a: TestClient,
        b: TestClient,
        a_key: String,
        b_key: String,
    }

    async fn establish_contact<A: RuntimeClient, B: RuntimeClient>(
        a: &A,
        b: &B,
    ) -> (String, String) {
        let profile_a = enable_client(a).await;
        let profile_b = enable_client(b).await;
        assert!(profile_a.qr.is_some());
        let b_qr = profile_b.qr.clone().expect("B invitation QR");
        let a_key = profile_a.signing_key.clone();
        let b_key = profile_b.signing_key.clone();

        let imported = runtime_command(a.runtime(), |reply| ChatCommand::ImportContact {
            qr: b_qr,
            alias: Some("B".into()),
            replace: false,
            reply,
        })
        .await
        .expect("A imports B QR");
        let contact = imported
            .contacts
            .iter()
            .find(|contact| contact.signing_key == b_key)
            .expect("B contact");
        assert_eq!(contact.alias.as_deref(), Some("B"));
        assert!(
            !contact.endpoint_confirmed,
            "local endpoint requires explicit confirmation"
        );

        let confirmed = runtime_command(a.runtime(), |reply| ChatCommand::ConfirmEndpoint {
            signing_key: b_key.clone(),
            reply,
        })
        .await
        .expect("A confirms B endpoint");
        assert!(confirmed
            .contacts
            .iter()
            .any(|contact| contact.signing_key == b_key && contact.endpoint_confirmed));

        runtime_command(a.runtime(), |reply| ChatCommand::Request {
            signing_key: b_key.clone(),
            reply,
        })
        .await
        .expect("A requests B");

        wait_until!(
            "B sees incoming request",
            current_profile(b)
                .await
                .contacts
                .iter()
                .any(|contact| contact.signing_key == a_key && contact.incoming_request)
        );

        runtime_command(b.runtime(), |reply| ChatCommand::Accept {
            signing_key: a_key.clone(),
            reply,
        })
        .await
        .expect("B accepts A");

        wait_until!(
            "A sees accepted request",
            current_profile(a)
                .await
                .contacts
                .iter()
                .any(|contact| contact.signing_key == b_key && contact.accepted_outgoing)
        );

        (a_key, b_key)
    }

    async fn connected_pair() -> ConnectedPair {
        let a = start_client("a", 0x42).await;
        let b = start_client("b", 0x55).await;
        let (a_key, b_key) = establish_contact(&a, &b).await;
        ConnectedPair { a, b, a_key, b_key }
    }

    #[derive(Default)]
    struct TransportStats {
        direct_sends: AtomicUsize,
        blocked_direct_ops: AtomicUsize,
        relay_calls: AtomicUsize,
        relay_accepted: AtomicUsize,
    }

    struct DirectBlockedTransport {
        inner: OverlayTransport,
        blocked_peer: Mutex<Option<String>>,
        relay_enabled: AtomicBool,
        stats: Arc<TransportStats>,
        observed_relayed: Mutex<Vec<(String, Vec<u8>)>>,
    }

    impl DirectBlockedTransport {
        fn set_blocked_peer(&self, node_id: &str) {
            *self.blocked_peer.lock().unwrap() = Some(node_id.to_string());
        }

        fn set_relay_enabled(&self, enabled: bool) {
            self.relay_enabled.store(enabled, Ordering::SeqCst);
        }

        fn is_blocked(&self, node_id: &str) -> bool {
            self.blocked_peer.lock().unwrap().as_deref() == Some(node_id)
        }

        fn observed_relayed(&self) -> Vec<(String, Vec<u8>)> {
            self.observed_relayed.lock().unwrap().clone()
        }
    }

    impl ChatTransport for DirectBlockedTransport {
        fn node_id(&self) -> String {
            self.inner.node_id()
        }

        fn endpoint(&self) -> Option<SocketAddr> {
            self.inner.endpoint()
        }

        fn is_connected<'a>(
            &'a self,
            node_id: &'a str,
        ) -> BoxFuture<'a, std::result::Result<bool, String>> {
            if self.is_blocked(node_id) {
                self.stats.blocked_direct_ops.fetch_add(1, Ordering::SeqCst);
                return Box::pin(async { Ok(false) });
            }
            self.inner.is_connected(node_id)
        }

        fn send<'a>(
            &'a self,
            node_id: &'a str,
            payload: Vec<u8>,
        ) -> BoxFuture<'a, std::result::Result<(), String>> {
            if self.is_blocked(node_id) {
                self.stats.blocked_direct_ops.fetch_add(1, Ordering::SeqCst);
                return Box::pin(async { Err("direct chat blocked in relay test".into()) });
            }
            self.stats.direct_sends.fetch_add(1, Ordering::SeqCst);
            self.inner.send(node_id, payload)
        }

        fn send_relayed<'a>(
            &'a self,
            target_node_id: &'a str,
            payload: Vec<u8>,
        ) -> BoxFuture<'a, std::result::Result<bool, String>> {
            self.stats.relay_calls.fetch_add(1, Ordering::SeqCst);
            self.observed_relayed
                .lock()
                .unwrap()
                .push((target_node_id.to_string(), payload.clone()));
            if !self.relay_enabled.load(Ordering::SeqCst) {
                return Box::pin(async { Ok(false) });
            }
            let future = self.inner.send_relayed(target_node_id, payload);
            let stats = Arc::clone(&self.stats);
            Box::pin(async move {
                let result = future.await;
                if matches!(result, Ok(true)) {
                    stats.relay_accepted.fetch_add(1, Ordering::SeqCst);
                }
                result
            })
        }

        fn connect<'a>(
            &'a self,
            node_id: &'a str,
            endpoint: SocketAddr,
        ) -> BoxFuture<'a, std::result::Result<(), String>> {
            if self.is_blocked(node_id) {
                self.stats.blocked_direct_ops.fetch_add(1, Ordering::SeqCst);
                return Box::pin(async { Err("direct chat blocked in relay test".into()) });
            }
            self.inner.connect(node_id, endpoint)
        }

        fn known_endpoint<'a>(&'a self, node_id: &'a str) -> BoxFuture<'a, Option<SocketAddr>> {
            if self.is_blocked(node_id) {
                self.stats.blocked_direct_ops.fetch_add(1, Ordering::SeqCst);
                return Box::pin(async { None });
            }
            self.inner.known_endpoint(node_id)
        }
    }

    struct RelayClient {
        _state: AppState,
        runtime: ChatRuntimeHandle,
        _transport_tx: watch::Sender<Option<Arc<dyn ChatTransport>>>,
        transport: Arc<DirectBlockedTransport>,
        overlay: Overlay,
        chat_overlay: ChatOverlay,
        relayed_frames: Arc<Mutex<Vec<Vec<u8>>>>,
        forward_task: tokio::task::JoinHandle<()>,
        _dir: tempfile::TempDir,
    }

    impl RuntimeClient for RelayClient {
        fn runtime(&self) -> &ChatRuntimeHandle {
            &self.runtime
        }
    }

    impl Drop for RelayClient {
        fn drop(&mut self) {
            let _ = self.runtime.sender().try_send(ChatCommand::Stop);
            self.forward_task.abort();
            self.overlay.shutdown();
        }
    }

    async fn start_relay_client(name: &str, seed: u8) -> RelayClient {
        let dir = tempfile::tempdir().unwrap();
        let state = client_wallet_state(dir.path(), seed).await;
        let (overlay, mut events) = start_chat_overlay(dir.path(), name, EPHEMERAL_LOOPBACK).await;
        let chat_overlay = ChatOverlay::new(overlay.clone());
        let transport = Arc::new(DirectBlockedTransport {
            inner: OverlayTransport::new(chat_overlay.clone()),
            blocked_peer: Mutex::new(None),
            relay_enabled: AtomicBool::new(true),
            stats: Arc::new(TransportStats::default()),
            observed_relayed: Mutex::new(Vec::new()),
        });
        let (chat_tx, chat_rx) = mpsc::channel(64);
        let dyn_transport: Arc<dyn ChatTransport> = transport.clone();
        let (transport_tx, transport_rx) = watch::channel(Some(dyn_transport));
        let runtime = spawn_chat_runtime(
            Arc::new(RpcChatHost::new(&state)),
            chat_rx,
            transport_rx,
            Arc::new(NoopEventSink),
        );
        *state.chat_runtime.write().await = Some(runtime.clone());
        let relayed_frames = Arc::new(Mutex::new(Vec::new()));
        let captured = Arc::clone(&relayed_frames);
        let forward_task = tokio::spawn(async move {
            while let Some(event) = events.recv().await {
                let (from_node_id, payload) = match event {
                    OverlayEvent::DataReceived {
                        from_node_id,
                        payload,
                        ..
                    } => {
                        let Some(inner) = decode_chat_netmessage(&payload) else {
                            continue;
                        };
                        (from_node_id, inner)
                    }
                    OverlayEvent::RelayedChat {
                        from_node_id,
                        payload,
                    } => {
                        captured.lock().unwrap().push(payload.clone());
                        (from_node_id, payload)
                    }
                    _ => continue,
                };
                if chat_tx
                    .send(OverlayChatDatagram {
                        from_node_id,
                        payload,
                    })
                    .await
                    .is_err()
                {
                    break;
                }
            }
        });
        RelayClient {
            _state: state,
            runtime,
            _transport_tx: transport_tx,
            transport,
            overlay,
            chat_overlay,
            relayed_frames,
            forward_task,
            _dir: dir,
        }
    }

    struct RelayOverlay {
        overlay: Overlay,
        chat_overlay: ChatOverlay,
        node_id: String,
        addr: SocketAddr,
        drain_task: tokio::task::JoinHandle<()>,
        _dir: tempfile::TempDir,
    }

    impl Drop for RelayOverlay {
        fn drop(&mut self) {
            self.overlay.shutdown();
            self.drain_task.abort();
        }
    }

    async fn start_relay_overlay(name: &str) -> RelayOverlay {
        let dir = tempfile::tempdir().unwrap();
        let (overlay, mut events) = start_chat_overlay(dir.path(), name, EPHEMERAL_LOOPBACK).await;
        let chat_overlay = ChatOverlay::new(overlay.clone());
        let addr = chat_overlay.endpoint().expect("relay endpoint");
        let node_id = chat_overlay.node_id().to_string();
        let drain_task = tokio::spawn(async move { while events.recv().await.is_some() {} });
        RelayOverlay {
            overlay,
            chat_overlay,
            node_id,
            addr,
            drain_task,
            _dir: dir,
        }
    }

    async fn attach_client_to_relay(client: &RelayClient, relay: &RelayOverlay, client_id: &str) {
        client
            .chat_overlay
            .connect(&relay.node_id, relay.addr)
            .await
            .expect("client connects relay");
        wait_until!(
            "client sees relay session",
            client.overlay.is_connected(&relay.node_id).await
        );
        wait_until!(
            "relay sees client session",
            relay.overlay.is_connected(client_id).await
        );
    }

    async fn attach_relay_to_client(relay: &RelayOverlay, client: &RelayClient, client_id: &str) {
        let client_addr = client.chat_overlay.endpoint().expect("client endpoint");
        relay
            .chat_overlay
            .connect(client_id, client_addr)
            .await
            .expect("relay connects client");
        wait_until!(
            "relay sees client session",
            relay.overlay.is_connected(client_id).await
        );
        wait_until!(
            "client sees relay session",
            client.overlay.is_connected(&relay.node_id).await
        );
    }

    fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
        !needle.is_empty()
            && haystack
                .windows(needle.len())
                .any(|window| window == needle)
    }

    #[tokio::test]
    async fn shared_runtime_two_clients_exchange_structured_thread_over_real_overlay() {
        let pair = connected_pair().await;
        for client in [&pair.a, &pair.b] {
            assert_eq!(
                client.chat_overlay.endpoint(),
                Some(client.overlay.local_addr)
            );
        }
        let info_hash = "ab".repeat(20);
        let body = "magnet for you";
        let magnet = format!("magnet:?xt=urn:btih:{info_hash}&dn=Linux%20ISO");
        let thread = ThreadRef::Torrent {
            info_hash: info_hash.clone(),
            name: Some("Linux ISO".into()),
        };
        let card = MagnetCard {
            info_hash: info_hash.clone(),
            name: "Linux ISO".into(),
            total_size: Some(1234),
            magnet: magnet.clone(),
        };

        let stored = runtime_command(&pair.a.runtime, |reply| ChatCommand::Send {
            signing_key: pair.b_key.clone(),
            body: body.into(),
            thread: Some(thread),
            magnet: Some(card),
            reply,
        })
        .await
        .expect("A sends structured message");
        assert_eq!(stored.body, body);

        let filter = ThreadFilter::Thread {
            thread: ThreadRef::Torrent {
                info_hash: info_hash.clone(),
                name: Some("different label".into()),
            },
        };
        wait_until!(
            "B receives structured message",
            !client_messages(&pair.b, &pair.a_key, filter.clone())
                .await
                .is_empty()
        );

        let received = client_messages(&pair.b, &pair.a_key, filter).await;
        assert_eq!(received.len(), 1);
        assert_eq!(received[0].message_id, stored.message_id);
        assert_eq!(received[0].body, body);
        match received[0].thread.as_ref().expect("torrent thread") {
            ThreadRef::Torrent {
                info_hash: got,
                name,
            } => {
                assert_eq!(got, &info_hash);
                assert_eq!(name.as_deref(), Some("Linux ISO"));
            }
            other => panic!("unexpected thread: {other:?}"),
        }
        let got_card = received[0].magnet.as_ref().expect("magnet card");
        assert_eq!(got_card.info_hash, info_hash);
        assert_eq!(got_card.name, "Linux ISO");
        assert_eq!(got_card.total_size, Some(1234));
        assert_eq!(got_card.magnet, magnet);

        wait_until!(
            "A sees delivered message",
            client_messages(&pair.a, &pair.b_key, ThreadFilter::All)
                .await
                .iter()
                .any(|message| {
                    message.message_id == stored.message_id
                        && message.state == DeliveryState::Delivered
                })
        );

        for (client, contact_key) in [(&pair.a, &pair.b_key), (&pair.b, &pair.a_key)] {
            let threads = client_threads(client, contact_key).await;
            assert_eq!(threads.len(), 1);
            match &threads[0].thread {
                ThreadRef::Torrent { info_hash: got, .. } => assert_eq!(got, &info_hash),
                other => panic!("unexpected summary thread: {other:?}"),
            }
            let json = serde_json::to_string(&threads).unwrap();
            assert!(json.contains(&info_hash));
            assert!(!json.contains(body));
        }
    }

    #[tokio::test]
    async fn shared_runtime_two_clients_relay_structured_thread_through_third_overlay() {
        let relay = start_relay_overlay("relay").await;
        let relay2 = start_relay_overlay("relay2").await;
        let decliner = start_relay_overlay("decliner").await;
        for relay in [&relay, &relay2, &decliner] {
            assert_eq!(relay.addr, relay.overlay.local_addr);
        }
        let a = start_relay_client("a", 0x42).await;
        let b = start_relay_client("b", 0x55).await;
        let a_id = a.chat_overlay.node_id().to_string();
        let b_id = b.chat_overlay.node_id().to_string();
        a.transport.set_blocked_peer(&b_id);
        b.transport.set_blocked_peer(&a_id);

        // A reaches both relays plus a third relay that has no B session and
        // must send a real CHAT_RELAY_DECLINE. B reaches both relays.
        attach_client_to_relay(&a, &relay, &a_id).await;
        attach_client_to_relay(&a, &relay2, &a_id).await;
        attach_client_to_relay(&a, &decliner, &a_id).await;
        attach_relay_to_client(&relay, &b, &b_id).await;
        attach_relay_to_client(&relay2, &b, &b_id).await;
        assert!(
            !a.overlay.is_connected(&b_id).await,
            "A and B must not share a direct overlay session"
        );
        assert!(
            !b.overlay.is_connected(&a_id).await,
            "A and B must not share a direct overlay session"
        );
        assert!(
            !decliner.overlay.is_connected(&b_id).await,
            "decliner must not have a session to B"
        );
        assert_eq!(a.overlay.peer_count().await, 3);
        assert_eq!(b.overlay.peer_count().await, 2);

        let (a_key, b_key) = establish_contact(&a, &b).await;

        let a_candidates = a.overlay.chat_relay_candidates(&b_id).await;
        assert_eq!(
            a_candidates.len(),
            3,
            "A must fan out to both relays plus the declining relay"
        );
        assert!(a_candidates.contains(&relay.node_id));
        assert!(a_candidates.contains(&relay2.node_id));
        assert!(a_candidates.contains(&decliner.node_id));

        let info_hash = "ab".repeat(20);
        let body = "magnet for you";
        let thread_label = "Linux ISO";
        let magnet = format!("magnet:?xt=urn:btih:{info_hash}&dn=Linux%20ISO");
        let thread = ThreadRef::Torrent {
            info_hash: info_hash.clone(),
            name: Some(thread_label.into()),
        };
        let card = MagnetCard {
            info_hash: info_hash.clone(),
            name: thread_label.into(),
            total_size: Some(1234),
            magnet: magnet.clone(),
        };
        let a_requests_before = a.transport.observed_relayed().len();
        let b_frames_before = b.relayed_frames.lock().unwrap().len();
        let stored = runtime_command(&a.runtime, |reply| ChatCommand::Send {
            signing_key: b_key.clone(),
            body: body.into(),
            thread: Some(thread),
            magnet: Some(card),
            reply,
        })
        .await
        .expect("A sends structured message through relay");
        assert_eq!(stored.body, body);

        let filter = ThreadFilter::Thread {
            thread: ThreadRef::Torrent {
                info_hash: info_hash.clone(),
                name: Some("different label".into()),
            },
        };
        wait_until!("B observes the message forwarded by both relays", {
            let a_requests = a.transport.observed_relayed();
            let b_frames = b.relayed_frames.lock().unwrap();
            a_requests.len() > a_requests_before
                && a_requests[a_requests_before..]
                    .iter()
                    .any(|(target, payload)| {
                        target == &b_id
                            && b_frames[b_frames_before..]
                                .iter()
                                .filter(|frame| *frame == payload)
                                .count()
                                == 2
                    })
        });
        wait_until!(
            "B receives structured message through relay",
            !client_messages(&b, &a_key, filter.clone()).await.is_empty()
        );
        let received = client_messages(&b, &a_key, filter).await;
        assert_eq!(received.len(), 1);
        assert_eq!(received[0].message_id, stored.message_id);
        assert_eq!(received[0].body, body);
        match received[0].thread.as_ref().expect("torrent thread") {
            ThreadRef::Torrent {
                info_hash: got,
                name,
            } => {
                assert_eq!(got, &info_hash);
                assert_eq!(name.as_deref(), Some(thread_label));
            }
            other => panic!("unexpected thread: {other:?}"),
        }
        let got_card = received[0].magnet.as_ref().expect("magnet card");
        assert_eq!(got_card.info_hash, info_hash);
        assert_eq!(got_card.name, thread_label);
        assert_eq!(got_card.total_size, Some(1234));
        assert_eq!(got_card.magnet, magnet);

        wait_until!(
            "A sees delivered message through relay",
            client_messages(&a, &b_key, ThreadFilter::All)
                .await
                .iter()
                .any(|message| {
                    message.message_id == stored.message_id
                        && message.state == DeliveryState::Delivered
                })
        );
        for (client, contact_key) in [(&a, &b_key), (&b, &a_key)] {
            let threads = client_threads(client, contact_key).await;
            assert_eq!(threads.len(), 1);
            match &threads[0].thread {
                ThreadRef::Torrent { info_hash: got, .. } => assert_eq!(got, &info_hash),
                other => panic!("unexpected summary thread: {other:?}"),
            }
            let json = serde_json::to_string(&threads).unwrap();
            assert!(json.contains(&info_hash));
            assert!(!json.contains(body));
        }

        let learned_relay = b
            .overlay
            .learned_chat_relay(&a_id)
            .expect("B learned a reply route from the accepted forward");
        assert!(
            learned_relay == relay.node_id || learned_relay == relay2.node_id,
            "B learned route must be one of the forwarding relays, got {learned_relay}"
        );
        let b_candidates = b.overlay.chat_relay_candidates(&a_id).await;
        assert_eq!(
            b_candidates.first(),
            Some(&learned_relay),
            "learned relay route must be the first candidate on reply"
        );
        assert!(b_candidates.contains(&relay.node_id));
        assert!(b_candidates.contains(&relay2.node_id));
        assert!(!b_candidates.contains(&decliner.node_id));
        assert!(b_candidates.len() <= 3);

        let reply_body = "reply through learned relay route";
        let a_frames_before_reply = a.relayed_frames.lock().unwrap().len();
        let b_requests_before_reply = b.transport.observed_relayed().len();
        let reply = runtime_command(&b.runtime, |reply_tx| ChatCommand::Send {
            signing_key: a_key.clone(),
            body: reply_body.into(),
            thread: None,
            magnet: None,
            reply: reply_tx,
        })
        .await
        .expect("B replies through learned relay route");
        wait_until!("A observes the reply forwarded by both relays", {
            let b_requests = b.transport.observed_relayed();
            let a_frames = a.relayed_frames.lock().unwrap();
            b_requests.len() > b_requests_before_reply
                && b_requests[b_requests_before_reply..]
                    .iter()
                    .any(|(target, payload)| {
                        target == &a_id
                            && a_frames[a_frames_before_reply..]
                                .iter()
                                .filter(|frame| *frame == payload)
                                .count()
                                == 2
                    })
        });
        wait_until!(
            "A receives B reply through relay",
            client_messages(&a, &b_key, ThreadFilter::All)
                .await
                .iter()
                .any(|message| {
                    message.message_id == reply.message_id && message.body == reply_body
                })
        );
        wait_until!(
            "B sees reply delivered through relay",
            client_messages(&b, &a_key, ThreadFilter::All)
                .await
                .iter()
                .any(|message| {
                    message.message_id == reply.message_id
                        && message.state == DeliveryState::Delivered
                })
        );

        let b_history = client_messages(&b, &a_key, ThreadFilter::All).await;
        assert_eq!(
            b_history
                .iter()
                .filter(|message| message.message_id == stored.message_id)
                .count(),
            1,
            "relayed message must be stored exactly once"
        );
        assert_eq!(
            b_history
                .iter()
                .filter(|message| message.body == body)
                .count(),
            1,
            "relayed message body must not be duplicated"
        );
        let a_history = client_messages(&a, &b_key, ThreadFilter::All).await;
        assert_eq!(
            a_history
                .iter()
                .filter(|message| message.message_id == stored.message_id)
                .count(),
            1
        );

        assert!(a.transport.stats.blocked_direct_ops.load(Ordering::SeqCst) > 0);
        assert!(b.transport.stats.blocked_direct_ops.load(Ordering::SeqCst) > 0);
        assert!(a.transport.stats.relay_calls.load(Ordering::SeqCst) > 0);
        assert!(a.transport.stats.relay_accepted.load(Ordering::SeqCst) > 0);
        assert!(b.transport.stats.relay_calls.load(Ordering::SeqCst) > 0);
        assert!(b.transport.stats.relay_accepted.load(Ordering::SeqCst) > 0);

        let a_frames = a.relayed_frames.lock().unwrap().clone();
        let b_frames = b.relayed_frames.lock().unwrap().clone();
        assert!(!a_frames.is_empty(), "A must observe relayed frames from B");
        assert!(!b_frames.is_empty(), "B must observe relayed frames from A");
        for frames in [&a_frames, &b_frames] {
            for frame in frames {
                assert!(!frame.is_empty());
                for marker in [
                    body.as_bytes(),
                    thread_label.as_bytes(),
                    magnet.as_bytes(),
                    info_hash.as_bytes(),
                ] {
                    assert!(
                        !contains_subslice(frame, marker),
                        "relayed chat frame leaked plaintext marker {:?}",
                        String::from_utf8_lossy(marker)
                    );
                }
            }
        }

        let relay_calls_before = a.transport.stats.relay_calls.load(Ordering::SeqCst);
        a.transport.set_relay_enabled(false);
        let unavailable_body = "relay unavailable message";
        let unavailable = runtime_command(&a.runtime, |reply_tx| ChatCommand::Send {
            signing_key: b_key.clone(),
            body: unavailable_body.into(),
            thread: None,
            magnet: None,
            reply: reply_tx,
        })
        .await
        .expect("A queues message while relay unavailable");
        assert_eq!(unavailable.state, DeliveryState::Pending);
        wait_until!(
            "A attempts relay while relay unavailable",
            a.transport.stats.relay_calls.load(Ordering::SeqCst) > relay_calls_before
        );
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert_eq!(
            client_messages(&a, &b_key, ThreadFilter::All)
                .await
                .iter()
                .find(|message| message.message_id == unavailable.message_id)
                .expect("unavailable message stored")
                .state,
            DeliveryState::Pending,
            "unavailable relay must not produce false delivery"
        );
        assert!(client_messages(&b, &a_key, ThreadFilter::All)
            .await
            .iter()
            .all(|message| message.body != unavailable_body));
        a.transport.set_relay_enabled(true);

        // Real relay disconnect: stop both forwarding relays while the
        // declining relay remains active with no B session. Requests draw a
        // real CHAT_RELAY_DECLINE/no forward and the message stays pending.
        relay.overlay.shutdown();
        relay2.overlay.shutdown();
        let relay_calls_before = a.transport.stats.relay_calls.load(Ordering::SeqCst);
        let relay_accepted_before = a.transport.stats.relay_accepted.load(Ordering::SeqCst);
        let disconnected_body = "relay disconnected message";
        let disconnected = runtime_command(&a.runtime, |reply_tx| ChatCommand::Send {
            signing_key: b_key.clone(),
            body: disconnected_body.into(),
            thread: None,
            magnet: None,
            reply: reply_tx,
        })
        .await
        .expect("A queues message after relays disconnect");
        assert_eq!(disconnected.state, DeliveryState::Pending);
        wait_until!(
            "A attempts relay after relays disconnect",
            a.transport.stats.relay_calls.load(Ordering::SeqCst) > relay_calls_before
                && a.transport.stats.relay_accepted.load(Ordering::SeqCst) > relay_accepted_before
        );
        let observe_deadline = tokio::time::Instant::now() + Duration::from_millis(400);
        while tokio::time::Instant::now() < observe_deadline {
            tokio::time::sleep(Duration::from_millis(50)).await;
            let messages = client_messages(&a, &b_key, ThreadFilter::All).await;
            let pending_now = messages
                .iter()
                .find(|message| message.message_id == disconnected.message_id)
                .expect("disconnected message stored");
            assert_eq!(
                pending_now.state,
                DeliveryState::Pending,
                "real relay disconnect/decline must not produce false delivery"
            );
        }
        assert!(client_messages(&b, &a_key, ThreadFilter::All)
            .await
            .iter()
            .all(|message| message.body != disconnected_body));
    }

    #[tokio::test]
    async fn shared_runtime_direct_send_takes_priority_over_relay_through_wrapper() {
        let a = start_relay_client("direct-a", 0x42).await;
        let b = start_relay_client("direct-b", 0x55).await;
        for client in [&a, &b] {
            assert_eq!(
                client.chat_overlay.endpoint(),
                Some(client.overlay.local_addr)
            );
        }
        let a_id = a.chat_overlay.node_id().to_string();
        let b_id = b.chat_overlay.node_id().to_string();
        let b_addr = b.chat_overlay.endpoint().expect("B endpoint");
        a.chat_overlay
            .connect(&b_id, b_addr)
            .await
            .expect("A connects B directly");
        wait_until!(
            "A direct session with B",
            a.overlay.is_connected(&b_id).await
        );
        wait_until!(
            "B direct session with A",
            b.overlay.is_connected(&a_id).await
        );

        let (a_key, b_key) = establish_contact(&a, &b).await;
        let stored = runtime_command(&a.runtime, |reply_tx| ChatCommand::Send {
            signing_key: b_key.clone(),
            body: "direct priority".into(),
            thread: None,
            magnet: None,
            reply: reply_tx,
        })
        .await
        .expect("A sends direct priority message");
        wait_until!(
            "B receives direct priority message",
            client_messages(&b, &a_key, ThreadFilter::All)
                .await
                .iter()
                .any(|message| message.message_id == stored.message_id)
        );
        wait_until!(
            "A sees direct priority message delivered",
            client_messages(&a, &b_key, ThreadFilter::All)
                .await
                .iter()
                .any(|message| {
                    message.message_id == stored.message_id
                        && message.state == DeliveryState::Delivered
                })
        );

        assert!(a.transport.stats.direct_sends.load(Ordering::SeqCst) > 0);
        assert!(b.transport.stats.direct_sends.load(Ordering::SeqCst) > 0);
        assert_eq!(a.transport.stats.relay_calls.load(Ordering::SeqCst), 0);
        assert_eq!(b.transport.stats.relay_calls.load(Ordering::SeqCst), 0);
        assert_eq!(
            a.transport.stats.blocked_direct_ops.load(Ordering::SeqCst),
            0
        );
        assert_eq!(
            b.transport.stats.blocked_direct_ops.load(Ordering::SeqCst),
            0
        );
    }

    #[tokio::test(start_paused = true)]
    async fn receiver_restart_waits_for_its_address() {
        let dir = tempfile::tempdir().unwrap();
        let held = UdpSocket::bind(EPHEMERAL_LOOPBACK).await.unwrap();
        let addr = held.local_addr().unwrap();
        let release = async {
            tokio::time::sleep(Duration::from_millis(40)).await;
            drop(held);
        };
        let ((overlay, _events), ()) =
            tokio::join!(start_chat_overlay(dir.path(), "receiver", addr), release);
        assert_eq!(overlay.local_addr, addr);
        overlay.shutdown();
    }

    #[tokio::test(start_paused = true)]
    async fn receiver_restart_retries_every_20_ms() {
        for (hold_ms, expected_ms) in [(1, 20), (21, 40)] {
            let held = UdpSocket::bind(EPHEMERAL_LOOPBACK).await.unwrap();
            let addr = held.local_addr().unwrap();
            let release = async {
                tokio::time::sleep(Duration::from_millis(hold_ms)).await;
                drop(held);
            };
            let start = tokio::time::Instant::now();
            let (socket, ()) = tokio::join!(bind_chat_socket(addr), release);
            let socket = socket.unwrap();
            assert_eq!(socket.local_addr().unwrap(), addr);
            assert_eq!(start.elapsed(), Duration::from_millis(expected_ms));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn receiver_restart_reports_busy_address() {
        let held = UdpSocket::bind(EPHEMERAL_LOOPBACK).await.unwrap();
        let addr = held.local_addr().unwrap();
        let start = tokio::time::Instant::now();
        let err = tokio::time::timeout(Duration::from_millis(8_020), bind_chat_socket(addr))
            .await
            .expect("receiver bind exceeded its deadline")
            .unwrap_err();
        assert_eq!(err.kind(), ErrorKind::AddrInUse);
        assert!(start.elapsed() >= Duration::from_secs(8));
    }

    #[tokio::test]
    async fn receiver_overlay_restart_recovers_the_original_message_without_sender_restart() {
        let ConnectedPair {
            a,
            mut b,
            a_key,
            b_key,
        } = connected_pair().await;
        let peer = b.chat_overlay.node_id().to_owned();
        let endpoint = b.chat_overlay.endpoint().unwrap();
        let saved = b.state.clone();
        let dir = std::mem::replace(&mut b._dir, tempfile::tempdir().unwrap());
        let stopped = b.runtime.sender();
        drop(b);
        tokio::time::timeout(Duration::from_secs(3), stopped.closed())
            .await
            .unwrap();
        let b = start_client_at("b", dir, saved, endpoint).await;
        wait_until!("receiver chat active", b.runtime.engine_active_for_test());
        assert_eq!(b.chat_overlay.node_id(), peer);
        assert_eq!(b.chat_overlay.endpoint(), Some(endpoint));
        assert!(a.chat_overlay.is_connected(&peer).await);
        assert!(!b.chat_overlay.is_connected(a.chat_overlay.node_id()).await);
        assert!(a.runtime.engine_sessions_for_test() > 0);
        assert_eq!(b.runtime.engine_sessions_for_test(), 0);

        let sent = runtime_command(&a.runtime, |reply| ChatCommand::Send {
            signing_key: b_key.clone(),
            body: "after receiver restart".into(),
            thread: None,
            magnet: None,
            reply,
        })
        .await
        .unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(21);
        loop {
            let outgoing = client_messages(&a, &b_key, ThreadFilter::All).await;
            assert_eq!(outgoing.len(), 1);
            let current = &outgoing[0];
            assert_eq!(current.message_id, sent.message_id);
            if current.state == DeliveryState::Delivered || tokio::time::Instant::now() >= deadline
            {
                assert_eq!(current.state, DeliveryState::Delivered);
                assert!(matches!(current.attempts, 3 | 4));
                assert_eq!(current.next_retry_at, None);
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(b.chat_overlay.is_connected(a.chat_overlay.node_id()).await);
        let incoming = client_messages(&b, &a_key, ThreadFilter::All).await;
        assert_eq!(incoming.len(), 1);
        assert_eq!(incoming[0].message_id, sent.message_id);
        assert_eq!(incoming[0].body, sent.body);
    }

    #[tokio::test]
    async fn lock_disable_and_offline_recovery() {
        let pair = connected_pair().await;
        let baseline = runtime_command(&pair.a.runtime, |reply| ChatCommand::Send {
            signing_key: pair.b_key.clone(),
            body: "before lifecycle".into(),
            thread: None,
            magnet: None,
            reply,
        })
        .await
        .expect("A sends baseline");
        wait_until!(
            "B receives baseline",
            client_messages(&pair.b, &pair.a_key, ThreadFilter::All)
                .await
                .iter()
                .any(|message| message.message_id == baseline.message_id)
        );
        wait_until!(
            "A baseline delivered",
            client_messages(&pair.a, &pair.b_key, ThreadFilter::All)
                .await
                .iter()
                .any(|message| {
                    message.message_id == baseline.message_id
                        && message.state == DeliveryState::Delivered
                })
        );

        pair.a.state.lock_wallet().await;
        wait_until!(
            "A engine drops after lock",
            !pair.a.runtime.engine_active_for_test()
        );
        let profile: vtorrent_chat_runtime::Result<ChatProfile> =
            runtime_command(&pair.a.runtime, |reply| ChatCommand::Profile { reply }).await;
        assert!(
            matches!(profile, Err(ChatRuntimeError::Locked)),
            "{profile:?}"
        );
        let listed: vtorrent_chat_runtime::Result<Vec<StoredMessage>> =
            runtime_command(&pair.a.runtime, |reply| ChatCommand::List {
                signing_key: pair.b_key.clone(),
                limit: 50,
                before: None,
                filter: ThreadFilter::All,
                reply,
            })
            .await;
        assert!(
            matches!(listed, Err(ChatRuntimeError::Locked)),
            "{listed:?}"
        );

        unlock_with_passphrase(&pair.a.state, PASS, None, 0)
            .await
            .unwrap();
        let resumed = current_profile(&pair.a).await;
        assert!(resumed.enabled);
        assert!(pair.a.runtime.engine_active_for_test());

        pair.b.overlay_tx.send(None).unwrap();
        wait_until!(
            "B engine drops without transport",
            !pair.b.runtime.engine_active_for_test()
        );
        let offline_profile: vtorrent_chat_runtime::Result<ChatProfile> =
            runtime_command(&pair.b.runtime, |reply| ChatCommand::Profile { reply }).await;
        assert!(
            matches!(offline_profile, Err(ChatRuntimeError::Offline)),
            "{offline_profile:?}"
        );
        let offline_history = client_messages(&pair.b, &pair.a_key, ThreadFilter::All).await;
        assert_eq!(offline_history.len(), 1);
        assert_eq!(offline_history[0].body, "before lifecycle");

        let offline_message = runtime_command(&pair.a.runtime, |reply| ChatCommand::Send {
            signing_key: pair.b_key.clone(),
            body: "while B offline".into(),
            thread: None,
            magnet: None,
            reply,
        })
        .await
        .expect("A queues offline message");
        assert_eq!(offline_message.state, DeliveryState::Pending);
        assert!(client_messages(&pair.a, &pair.b_key, ThreadFilter::All)
            .await
            .iter()
            .any(|message| message.message_id == offline_message.message_id
                && message.state == DeliveryState::Pending));

        pair.b
            .overlay_tx
            .send(Some(pair.b.chat_overlay.clone()))
            .unwrap();
        wait_until!(
            "B engine resumes with transport",
            pair.b.runtime.engine_active_for_test()
        );
        wait_until!(
            "B receives offline message after retry",
            client_messages(&pair.b, &pair.a_key, ThreadFilter::All)
                .await
                .iter()
                .any(|message| message.message_id == offline_message.message_id)
        );
        wait_until!(
            "A sees offline message delivered",
            client_messages(&pair.a, &pair.b_key, ThreadFilter::All)
                .await
                .iter()
                .any(|message| {
                    message.message_id == offline_message.message_id
                        && message.state == DeliveryState::Delivered
                })
        );
        let history = client_messages(&pair.b, &pair.a_key, ThreadFilter::All).await;
        assert_eq!(
            history
                .iter()
                .filter(|message| message.body == "while B offline")
                .count(),
            1,
            "retry must deliver exactly once"
        );
        assert_eq!(history.len(), 2);

        runtime_command::<()>(&pair.b.runtime, |reply| ChatCommand::Disable { reply })
            .await
            .expect("B disables chat");
        assert!(!pair.b.runtime.engine_active_for_test());
        let store = ChatStore::new(
            pair.b.state.chat_data_dir.as_ref().unwrap(),
            NETWORK,
            &pair
                .b
                .state
                .chat_secrets
                .read()
                .await
                .get(NETWORK.as_str())
                .cloned()
                .expect("B chat secrets"),
        )
        .unwrap();
        assert!(!store.load(unix_now()).unwrap().enabled);
        let disabled_profile: vtorrent_chat_runtime::Result<ChatProfile> =
            runtime_command(&pair.b.runtime, |reply| ChatCommand::Profile { reply }).await;
        assert!(
            matches!(
                disabled_profile,
                Err(ChatRuntimeError::Chat(ChatError::Disabled))
            ),
            "{disabled_profile:?}"
        );
        let disabled_send: vtorrent_chat_runtime::Result<StoredMessage> =
            runtime_command(&pair.b.runtime, |reply| ChatCommand::Send {
                signing_key: pair.a_key.clone(),
                body: "should fail".into(),
                thread: None,
                magnet: None,
                reply,
            })
            .await;
        assert!(
            matches!(
                disabled_send,
                Err(ChatRuntimeError::Chat(ChatError::Disabled))
            ),
            "{disabled_send:?}"
        );

        let after_disable = runtime_command(&pair.a.runtime, |reply| ChatCommand::Send {
            signing_key: pair.b_key.clone(),
            body: "after disable".into(),
            thread: None,
            magnet: None,
            reply,
        })
        .await
        .expect("A queues message after B disable");
        wait_until!(
            "A after-disable message attempted",
            client_messages(&pair.a, &pair.b_key, ThreadFilter::All)
                .await
                .iter()
                .any(|message| message.message_id == after_disable.message_id
                    && message.attempts >= 1)
        );
        let stored = store.load(unix_now()).unwrap();
        let from_a: Vec<_> = stored
            .messages
            .into_iter()
            .filter(|message| message.contact_signing_key == pair.a_key)
            .collect();
        assert_eq!(from_a.len(), 2);
        assert!(from_a.iter().all(|message| message.body != "after disable"));
        assert_eq!(
            from_a
                .iter()
                .filter(|message| message.body == "while B offline")
                .count(),
            1
        );
    }
}
