use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use tokio::sync::oneshot;

use vtorrent_chat::{
    existing_profiles, ChatError, ChatIdentity, ChatNetwork, ChatProfile, ChatProofPayload,
    ChatRoute, ChatService, ChatStore, MagnetCard, StoredMessage, ThreadFilter, ThreadRef,
    ThreadSummary, CHAT_PROOF_VERSION,
};
use vtorrent_chat_runtime::{ChatAccess, ChatStatus};
use vtorrent_core::keys::PrivateKey;
use vtorrent_rpc::handlers::wallet::{qualifying_vtr_balance, require_vtr_holding};
use vtorrent_rpc::state::AppState as RpcAppState;
use zeroize::Zeroizing;

pub use vtorrent_chat_runtime::ChatAccessState;

use crate::chat_runtime::{AddressProofPreview, AddressProofSent, ChatCommand};
use crate::error::{Result, TauriError};
use crate::state::AppState;

/// Chat status without any contact or message content.
pub(crate) type ChatStatusResult = ChatStatus;

#[tauri::command]
pub async fn get_chat_status(state: tauri::State<'_, AppState>) -> Result<ChatStatus> {
    get_chat_status_impl(state.inner()).await
}

#[tauri::command]
pub async fn enable_chat(state: tauri::State<'_, AppState>) -> Result<ChatProfile> {
    enable_chat_impl(state.inner(), unix_now()).await
}

#[tauri::command]
pub async fn disable_chat(state: tauri::State<'_, AppState>) -> Result<()> {
    disable_chat_impl(state.inner(), unix_now()).await
}

#[tauri::command]
pub async fn get_chat_profile(state: tauri::State<'_, AppState>) -> Result<ChatProfile> {
    get_chat_profile_impl(state.inner(), unix_now()).await
}

#[tauri::command]
pub async fn rotate_chat_invitation(state: tauri::State<'_, AppState>) -> Result<ChatProfile> {
    rotate_chat_invitation_impl(state.inner(), unix_now()).await
}

#[tauri::command]
pub async fn import_chat_contact(
    state: tauri::State<'_, AppState>,
    qr: String,
    alias: Option<String>,
    replace: bool,
) -> Result<ChatProfile> {
    import_chat_contact_impl(state.inner(), &qr, alias.as_deref(), replace, unix_now()).await
}

#[tauri::command]
pub async fn confirm_chat_contact_endpoint(
    state: tauri::State<'_, AppState>,
    signing_key: String,
) -> Result<ChatProfile> {
    confirm_chat_contact_endpoint_impl(state.inner(), signing_key, unix_now()).await
}

#[tauri::command]
pub async fn remove_chat_contact(
    state: tauri::State<'_, AppState>,
    signing_key: String,
) -> Result<ChatProfile> {
    remove_chat_contact_impl(state.inner(), &signing_key, unix_now()).await
}

#[tauri::command]
pub async fn block_chat_identity(
    state: tauri::State<'_, AppState>,
    signing_key: String,
) -> Result<ChatProfile> {
    block_chat_identity_impl(state.inner(), &signing_key, unix_now()).await
}

#[tauri::command]
pub async fn unblock_chat_identity(
    state: tauri::State<'_, AppState>,
    signing_key: String,
) -> Result<ChatProfile> {
    unblock_chat_identity_impl(state.inner(), &signing_key, unix_now()).await
}

#[tauri::command]
pub async fn request_chat_contact(
    state: tauri::State<'_, AppState>,
    signing_key: String,
) -> Result<ChatProfile> {
    request_chat_contact_impl(state.inner(), signing_key).await
}

#[tauri::command]
pub async fn accept_chat_request(
    state: tauri::State<'_, AppState>,
    signing_key: String,
) -> Result<ChatProfile> {
    accept_chat_request_impl(state.inner(), signing_key).await
}

#[tauri::command]
pub async fn decline_chat_request(
    state: tauri::State<'_, AppState>,
    signing_key: String,
) -> Result<ChatProfile> {
    decline_chat_request_impl(state.inner(), signing_key).await
}

#[tauri::command]
pub async fn send_chat_message(
    state: tauri::State<'_, AppState>,
    signing_key: String,
    body: String,
    thread: Option<ThreadRef>,
    magnet: Option<MagnetCard>,
) -> Result<StoredMessage> {
    send_chat_message_impl(state.inner(), signing_key, body, thread, magnet).await
}

#[tauri::command]
pub async fn list_chat_messages(
    state: tauri::State<'_, AppState>,
    signing_key: String,
    limit: Option<usize>,
    before: Option<u64>,
    filter: Option<ThreadFilter>,
) -> Result<Vec<StoredMessage>> {
    list_chat_messages_impl(
        state.inner(),
        &signing_key,
        limit,
        before,
        filter,
        unix_now(),
    )
    .await
}

#[tauri::command]
pub async fn list_chat_threads(
    state: tauri::State<'_, AppState>,
    signing_key: String,
) -> Result<Vec<ThreadSummary>> {
    list_chat_threads_impl(state.inner(), &signing_key, unix_now()).await
}

#[tauri::command]
pub async fn mute_chat_contact(
    state: tauri::State<'_, AppState>,
    signing_key: String,
    muted: bool,
) -> Result<ChatProfile> {
    mute_chat_contact_impl(state.inner(), &signing_key, muted, unix_now()).await
}

#[tauri::command]
pub async fn set_chat_presence_enabled(
    state: tauri::State<'_, AppState>,
    signing_key: String,
    enabled: bool,
) -> Result<ChatProfile> {
    set_chat_presence_enabled_impl(state.inner(), &signing_key, enabled, unix_now()).await
}

#[tauri::command]
pub async fn prepare_chat_address_proof(
    state: tauri::State<'_, AppState>,
    contact_signing_key: String,
    address: String,
) -> Result<AddressProofPreview> {
    prepare_chat_address_proof_impl(state.inner(), contact_signing_key, address).await
}

#[tauri::command]
pub async fn send_chat_address_proof(
    state: tauri::State<'_, AppState>,
    contact_signing_key: String,
    address: String,
    challenge: String,
    issued_at: u64,
    expires_at: u64,
) -> Result<AddressProofSent> {
    send_chat_address_proof_impl(
        state.inner(),
        contact_signing_key,
        address,
        challenge,
        issued_at,
        expires_at,
    )
    .await
}

pub(crate) async fn get_chat_status_impl(state: &AppState) -> Result<ChatStatusResult> {
    let rpc = {
        let guard = state.node.lock().await;
        match guard.as_ref() {
            Some(handle) => handle.command_rpc(),
            None => {
                return Ok(ChatStatus {
                    state: ChatAccessState::Offline,
                    message: "Start the node to use chat.".into(),
                    required_sats: 0,
                    balance_sats: 0,
                    restore_required: false,
                });
            }
        }
    };
    let required = rpc.vtr_min_holding_sats;
    let wallet_present = state
        .wallet
        .lock()
        .map(|wallet| wallet.is_some())
        .unwrap_or(false)
        && state
            .wallet_path
            .lock()
            .map(|path| path.is_some())
            .unwrap_or(false);
    if !wallet_present || !rpc.is_wallet_unlocked().await {
        return Ok(ChatStatus {
            state: ChatAccessState::Locked,
            message: "Unlock your wallet to use chat.".into(),
            required_sats: required,
            balance_sats: 0,
            restore_required: false,
        });
    }
    let balance = qualifying_vtr_balance(&rpc).await;
    if balance < required {
        return Ok(ChatStatus {
            state: ChatAccessState::Ineligible,
            message: format!(
                "Using chat requires holding at least {:.2} VTR; this wallet has {:.2} VTR. Staked and delegated VTR count.",
                required as f64 / 100_000_000.0,
                balance as f64 / 100_000_000.0,
            ),
            required_sats: required,
            balance_sats: balance,
            restore_required: false,
        });
    }
    let network = chat_network(&rpc);
    let app_data_dir = state
        .app_data_dir
        .lock()
        .unwrap()
        .clone()
        .ok_or_else(|| TauriError::Internal("app data directory is not set".into()))?;
    let existing = existing_profiles(&app_data_dir, network)?;
    let secrets = {
        let wallet = state
            .wallet
            .lock()
            .map_err(|_| TauriError::Internal("wallet lock poisoned".into()))?;
        wallet
            .as_ref()
            .ok_or(TauriError::WalletLocked)?
            .chat_secrets(network)
            .cloned()
    };
    let Some(secrets) = secrets else {
        if !existing.is_empty() {
            return Ok(ChatStatus {
                state: ChatAccessState::Disabled,
                message: orphan_message(&app_data_dir, network),
                required_sats: required,
                balance_sats: balance,
                restore_required: true,
            });
        }
        return Ok(ChatStatus {
            state: ChatAccessState::Disabled,
            message: "Chat is not enabled.".into(),
            required_sats: required,
            balance_sats: balance,
            restore_required: false,
        });
    };
    if !profiles_match(&existing, Some(&secrets.profile_id)) {
        return Ok(ChatStatus {
            state: ChatAccessState::Disabled,
            message: orphan_message(&app_data_dir, network),
            required_sats: required,
            balance_sats: balance,
            restore_required: true,
        });
    }
    let store = ChatStore::new(&app_data_dir, network, &secrets)?;
    if !store.exists() {
        return Ok(ChatStatus {
            state: ChatAccessState::Disabled,
            message: "Chat is not enabled.".into(),
            required_sats: required,
            balance_sats: balance,
            restore_required: false,
        });
    }
    let chat_state = store.load(unix_now())?;
    let (state, message) = if chat_state.enabled {
        (ChatAccessState::Enabled, "Chat is enabled.")
    } else {
        (ChatAccessState::Disabled, "Chat is not enabled.")
    };
    Ok(ChatStatus {
        state,
        message: message.into(),
        required_sats: required,
        balance_sats: balance,
        restore_required: false,
    })
}

pub(crate) async fn chat_access(state: &AppState) -> Result<ChatAccess> {
    let rpc = state.command_rpc().await?;
    if !rpc.is_wallet_unlocked().await {
        return Err(TauriError::WalletLocked);
    }
    require_vtr_holding(&rpc, "Using chat")
        .await
        .map_err(TauriError::Chat)?;
    let network = chat_network(&rpc);
    let _ = state
        .app_data_dir
        .lock()
        .unwrap()
        .clone()
        .ok_or_else(|| TauriError::Internal("app data directory is not set".into()))?;
    Ok(ChatAccess { network })
}

pub(crate) fn build_chat_service_for_access(
    state: &AppState,
    access: &ChatAccess,
    now: u64,
    create: bool,
    route: Option<ChatRoute>,
) -> Result<ChatService> {
    let app_data_dir = state
        .app_data_dir
        .lock()
        .unwrap()
        .clone()
        .ok_or_else(|| TauriError::Internal("app data directory is not set".into()))?;
    build_chat_service(state, access.network, &app_data_dir, now, create, route)
}

async fn worker_sender(state: &AppState) -> Option<tokio::sync::mpsc::Sender<ChatCommand>> {
    let mut worker = state.chat_worker.lock().await;
    let sender = worker.as_ref().map(|handle| handle.sender());
    match sender {
        Some(sender) if !sender.is_closed() => Some(sender),
        Some(_) => {
            *worker = None;
            None
        }
        None => None,
    }
}

fn worker_stopped() -> TauriError {
    TauriError::Chat("chat worker is not running".into())
}

async fn await_worker<T>(reply: oneshot::Receiver<vtorrent_chat_runtime::Result<T>>) -> Result<T> {
    reply
        .await
        .map_err(|_| TauriError::Chat("chat worker stopped".into()))?
        .map_err(TauriError::from)
}

fn chat_offline() -> TauriError {
    TauriError::Chat("chat is offline/unavailable".into())
}

async fn enable_chat_impl(state: &AppState, now: u64) -> Result<ChatProfile> {
    if let Some(sender) = worker_sender(state).await {
        let (reply, rx) = oneshot::channel();
        sender
            .send(ChatCommand::Enable { reply })
            .await
            .map_err(|_| worker_stopped())?;
        return await_worker(rx).await;
    }
    let _guard = state.chat_lock.lock().await;
    let service = chat_service(state, now, true).await?;
    service.enable(now).map_err(TauriError::from)
}

async fn disable_chat_impl(state: &AppState, now: u64) -> Result<()> {
    if let Some(sender) = worker_sender(state).await {
        let (reply, rx) = oneshot::channel();
        sender
            .send(ChatCommand::Disable { reply })
            .await
            .map_err(|_| worker_stopped())?;
        return await_worker(rx).await;
    }
    let _guard = state.chat_lock.lock().await;
    disable_chat_locked(state, now).await
}

pub(crate) async fn disable_chat_locked(state: &AppState, now: u64) -> Result<()> {
    let rpc = state.command_rpc().await?;
    if !rpc.is_wallet_unlocked().await {
        return Err(TauriError::WalletLocked);
    }
    let network = chat_network(&rpc);
    let app_data_dir = state
        .app_data_dir
        .lock()
        .unwrap()
        .clone()
        .ok_or_else(|| TauriError::Internal("app data directory is not set".into()))?;
    let secrets = {
        let wallet = state
            .wallet
            .lock()
            .map_err(|_| TauriError::Internal("wallet lock poisoned".into()))?;
        wallet
            .as_ref()
            .ok_or(TauriError::WalletLocked)?
            .chat_secrets(network)
            .cloned()
    };
    let Some(secrets) = secrets else {
        return Ok(());
    };
    let store = ChatStore::new(&app_data_dir, network, &secrets)?;
    if !store.exists() {
        return Ok(());
    }
    let identity = ChatIdentity::from_secrets(&secrets)?;
    let service = ChatService::new(identity, store);
    service.disable(now).map_err(TauriError::from)
}

async fn get_chat_profile_impl(state: &AppState, now: u64) -> Result<ChatProfile> {
    if let Some(sender) = worker_sender(state).await {
        let (reply, rx) = oneshot::channel();
        sender
            .send(ChatCommand::Profile { reply })
            .await
            .map_err(|_| worker_stopped())?;
        return await_worker(rx).await;
    }
    let _guard = state.chat_lock.lock().await;
    let service = chat_service(state, now, false).await?;
    service.profile(now).map_err(TauriError::from)
}

async fn rotate_chat_invitation_impl(state: &AppState, now: u64) -> Result<ChatProfile> {
    if let Some(sender) = worker_sender(state).await {
        let (reply, rx) = oneshot::channel();
        sender
            .send(ChatCommand::RotateInvitation { reply })
            .await
            .map_err(|_| worker_stopped())?;
        return await_worker(rx).await;
    }
    let _guard = state.chat_lock.lock().await;
    let service = chat_service(state, now, false).await?;
    service.rotate_invitation(now).map_err(TauriError::from)
}

async fn import_chat_contact_impl(
    state: &AppState,
    qr: &str,
    alias: Option<&str>,
    replace: bool,
    now: u64,
) -> Result<ChatProfile> {
    if let Some(sender) = worker_sender(state).await {
        let (reply, rx) = oneshot::channel();
        sender
            .send(ChatCommand::ImportContact {
                qr: qr.to_string(),
                alias: alias.map(str::to_string),
                replace,
                reply,
            })
            .await
            .map_err(|_| worker_stopped())?;
        return await_worker(rx).await;
    }
    let _guard = state.chat_lock.lock().await;
    let service = chat_service(state, now, false).await?;
    service
        .import_contact(qr, alias, replace, now)
        .map_err(TauriError::from)
}

async fn confirm_chat_contact_endpoint_impl(
    state: &AppState,
    signing_key: String,
    now: u64,
) -> Result<ChatProfile> {
    if let Some(sender) = worker_sender(state).await {
        let (reply, rx) = oneshot::channel();
        sender
            .send(ChatCommand::ConfirmEndpoint { signing_key, reply })
            .await
            .map_err(|_| worker_stopped())?;
        return await_worker(rx).await;
    }
    let _guard = state.chat_lock.lock().await;
    let service = chat_service(state, now, false).await?;
    service.profile(now).map_err(TauriError::from)?;
    service
        .confirm_endpoint(&signing_key, now)
        .map_err(TauriError::from)
}

async fn remove_chat_contact_impl(
    state: &AppState,
    signing_key: &str,
    now: u64,
) -> Result<ChatProfile> {
    if let Some(sender) = worker_sender(state).await {
        let (reply, rx) = oneshot::channel();
        sender
            .send(ChatCommand::RemoveContact {
                signing_key: signing_key.to_string(),
                reply,
            })
            .await
            .map_err(|_| worker_stopped())?;
        return await_worker(rx).await;
    }
    let _guard = state.chat_lock.lock().await;
    let service = chat_service(state, now, false).await?;
    service
        .remove_contact(signing_key, now)
        .map_err(TauriError::from)
}

async fn block_chat_identity_impl(
    state: &AppState,
    signing_key: &str,
    now: u64,
) -> Result<ChatProfile> {
    if let Some(sender) = worker_sender(state).await {
        let (reply, rx) = oneshot::channel();
        sender
            .send(ChatCommand::Block {
                signing_key: signing_key.to_string(),
                reply,
            })
            .await
            .map_err(|_| worker_stopped())?;
        return await_worker(rx).await;
    }
    let _guard = state.chat_lock.lock().await;
    let service = chat_service(state, now, false).await?;
    service.block(signing_key, now).map_err(TauriError::from)
}

async fn unblock_chat_identity_impl(
    state: &AppState,
    signing_key: &str,
    now: u64,
) -> Result<ChatProfile> {
    if let Some(sender) = worker_sender(state).await {
        let (reply, rx) = oneshot::channel();
        sender
            .send(ChatCommand::Unblock {
                signing_key: signing_key.to_string(),
                reply,
            })
            .await
            .map_err(|_| worker_stopped())?;
        return await_worker(rx).await;
    }
    let _guard = state.chat_lock.lock().await;
    let service = chat_service(state, now, false).await?;
    service.unblock(signing_key, now).map_err(TauriError::from)
}

async fn request_chat_contact_impl(state: &AppState, signing_key: String) -> Result<ChatProfile> {
    let Some(sender) = worker_sender(state).await else {
        return Err(chat_offline());
    };
    let (reply, rx) = oneshot::channel();
    sender
        .send(ChatCommand::Request { signing_key, reply })
        .await
        .map_err(|_| worker_stopped())?;
    await_worker(rx).await
}

async fn accept_chat_request_impl(state: &AppState, signing_key: String) -> Result<ChatProfile> {
    let Some(sender) = worker_sender(state).await else {
        return Err(chat_offline());
    };
    let (reply, rx) = oneshot::channel();
    sender
        .send(ChatCommand::Accept { signing_key, reply })
        .await
        .map_err(|_| worker_stopped())?;
    await_worker(rx).await
}

async fn decline_chat_request_impl(state: &AppState, signing_key: String) -> Result<ChatProfile> {
    let Some(sender) = worker_sender(state).await else {
        return Err(chat_offline());
    };
    let (reply, rx) = oneshot::channel();
    sender
        .send(ChatCommand::Decline { signing_key, reply })
        .await
        .map_err(|_| worker_stopped())?;
    await_worker(rx).await
}

async fn send_chat_message_impl(
    state: &AppState,
    signing_key: String,
    body: String,
    thread: Option<ThreadRef>,
    magnet: Option<MagnetCard>,
) -> Result<StoredMessage> {
    let Some(sender) = worker_sender(state).await else {
        return Err(chat_offline());
    };
    let (reply, rx) = oneshot::channel();
    sender
        .send(ChatCommand::Send {
            signing_key,
            body,
            thread,
            magnet,
            reply,
        })
        .await
        .map_err(|_| worker_stopped())?;
    await_worker(rx).await
}

async fn list_chat_messages_impl(
    state: &AppState,
    signing_key: &str,
    limit: Option<usize>,
    before: Option<u64>,
    filter: Option<ThreadFilter>,
    now: u64,
) -> Result<Vec<StoredMessage>> {
    let limit = limit
        .unwrap_or(50)
        .clamp(1, vtorrent_chat::MAX_MESSAGES_PER_CONTACT);
    let filter = filter.unwrap_or(ThreadFilter::All);
    if let Some(sender) = worker_sender(state).await {
        let (reply, rx) = oneshot::channel();
        sender
            .send(ChatCommand::List {
                signing_key: signing_key.to_string(),
                limit,
                before,
                filter,
                reply,
            })
            .await
            .map_err(|_| worker_stopped())?;
        return await_worker(rx).await;
    }
    let _guard = state.chat_lock.lock().await;
    let service = chat_service(state, now, false).await?;
    service.profile(now).map_err(TauriError::from)?;
    service
        .list_messages(signing_key, limit, before, filter)
        .map_err(TauriError::from)
}

async fn list_chat_threads_impl(
    state: &AppState,
    signing_key: &str,
    now: u64,
) -> Result<Vec<ThreadSummary>> {
    if let Some(sender) = worker_sender(state).await {
        let (reply, rx) = oneshot::channel();
        sender
            .send(ChatCommand::ListThreads {
                signing_key: signing_key.to_string(),
                reply,
            })
            .await
            .map_err(|_| worker_stopped())?;
        return await_worker(rx).await;
    }
    let _guard = state.chat_lock.lock().await;
    let service = chat_service(state, now, false).await?;
    service.profile(now).map_err(TauriError::from)?;
    service.list_threads(signing_key).map_err(TauriError::from)
}

async fn mute_chat_contact_impl(
    state: &AppState,
    signing_key: &str,
    muted: bool,
    now: u64,
) -> Result<ChatProfile> {
    if let Some(sender) = worker_sender(state).await {
        let (reply, rx) = oneshot::channel();
        sender
            .send(ChatCommand::SetMuted {
                signing_key: signing_key.to_string(),
                muted,
                reply,
            })
            .await
            .map_err(|_| worker_stopped())?;
        return await_worker(rx).await;
    }
    let _guard = state.chat_lock.lock().await;
    let service = chat_service(state, now, false).await?;
    service.profile(now).map_err(TauriError::from)?;
    service
        .set_muted(signing_key, muted, now)
        .map_err(TauriError::from)?;
    service.profile(now).map_err(TauriError::from)
}

async fn set_chat_presence_enabled_impl(
    state: &AppState,
    signing_key: &str,
    enabled: bool,
    now: u64,
) -> Result<ChatProfile> {
    if let Some(sender) = worker_sender(state).await {
        let (reply, rx) = oneshot::channel();
        sender
            .send(ChatCommand::SetPresence {
                signing_key: signing_key.to_string(),
                enabled,
                reply,
            })
            .await
            .map_err(|_| worker_stopped())?;
        return await_worker(rx).await;
    }
    let _guard = state.chat_lock.lock().await;
    let service = chat_service(state, now, false).await?;
    service.profile(now).map_err(TauriError::from)?;
    service
        .set_presence_enabled(signing_key, enabled, now)
        .map_err(TauriError::from)?;
    service.profile(now).map_err(TauriError::from)
}

async fn prepare_chat_address_proof_impl(
    state: &AppState,
    contact_signing_key: String,
    address: String,
) -> Result<AddressProofPreview> {
    let Some(sender) = worker_sender(state).await else {
        return Err(chat_offline());
    };
    let (reply, rx) = oneshot::channel();
    sender
        .send(ChatCommand::PrepareProof {
            contact_signing_key,
            address,
            reply,
        })
        .await
        .map_err(|_| worker_stopped())?;
    await_worker(rx).await
}

async fn send_chat_address_proof_impl(
    state: &AppState,
    contact_signing_key: String,
    address: String,
    challenge: String,
    issued_at: u64,
    expires_at: u64,
) -> Result<AddressProofSent> {
    let Some(sender) = worker_sender(state).await else {
        return Err(chat_offline());
    };
    let (reply, rx) = oneshot::channel();
    sender
        .send(ChatCommand::ProofMessage {
            contact_signing_key: contact_signing_key.clone(),
            address: address.clone(),
            challenge_hex: challenge.clone(),
            issued_at,
            expires_at,
            reply,
        })
        .await
        .map_err(|_| worker_stopped())?;
    let proof = await_worker(rx).await?;

    let signed = {
        let _selection = state.lock_wallet_selection()?;
        let wallet_guard = state
            .wallet
            .lock()
            .map_err(|_| TauriError::Internal("wallet lock poisoned".into()))?;
        let wallet = wallet_guard.as_ref().ok_or(TauriError::WalletLocked)?;
        let wif = wallet.wif_for_address(&address).ok_or_else(|| {
            TauriError::Chat("address is not owned by the unlocked wallet".into())
        })?;
        let wif = Zeroizing::new(wif.to_string());
        let key = PrivateKey::from_wif(wif.as_str())
            .map_err(|error| TauriError::Chat(format!("invalid wallet key: {error}")))?;
        vtorrent_core::message::sign_message(&key, &proof.message)
            .map_err(|error| TauriError::Chat(format!("could not sign address proof: {error}")))?
    };

    let to_signing_key: [u8; 33] = hex::decode(&contact_signing_key)
        .ok()
        .and_then(|bytes| bytes.try_into().ok())
        .ok_or_else(|| {
            TauriError::from(ChatError::Serialization(
                "invalid contact signing key".into(),
            ))
        })?;
    let challenge_bytes: [u8; 16] = hex::decode(&challenge)
        .ok()
        .and_then(|bytes| bytes.try_into().ok())
        .ok_or_else(|| {
            TauriError::from(ChatError::Serialization(
                "address proof challenge must be 32 hex characters".into(),
            ))
        })?;
    let payload = ChatProofPayload {
        version: CHAT_PROOF_VERSION,
        network: proof.network,
        from_signing_key: proof.sender_signing_key,
        to_signing_key,
        address: address.clone(),
        challenge: challenge_bytes,
        issued_at,
        expires_at,
        signature_b64: signed.signature,
    };
    let encoded = payload.encode()?;
    let (reply, rx) = oneshot::channel();
    sender
        .send(ChatCommand::SendProof {
            contact_signing_key,
            payload: encoded,
            reply,
        })
        .await
        .map_err(|_| worker_stopped())?;
    await_worker(rx).await?;
    Ok(AddressProofSent {
        address,
        message: proof.message,
    })
}

async fn chat_service(state: &AppState, now: u64, create: bool) -> Result<ChatService> {
    chat_service_with_route(state, now, create, None).await
}

async fn chat_service_with_route(
    state: &AppState,
    now: u64,
    create: bool,
    route: Option<ChatRoute>,
) -> Result<ChatService> {
    let access = chat_access(state).await?;
    build_chat_service_for_access(state, &access, now, create, route)
}

fn build_chat_service(
    state: &AppState,
    network: ChatNetwork,
    app_data_dir: &Path,
    now: u64,
    create: bool,
    route: Option<ChatRoute>,
) -> Result<ChatService> {
    let _selection = state.lock_wallet_selection()?;
    let wallet_path = state
        .wallet_path
        .lock()
        .map_err(|_| TauriError::Internal("wallet path lock poisoned".into()))?
        .clone()
        .ok_or(TauriError::WalletLocked)?;
    let mut wallet_guard = state
        .wallet
        .lock()
        .map_err(|_| TauriError::Internal("wallet lock poisoned".into()))?;
    let wallet = wallet_guard.as_mut().ok_or(TauriError::WalletLocked)?;
    let existing = existing_profiles(app_data_dir, network)?;
    let secrets = match wallet.chat_secrets(network) {
        Some(current) => {
            if !profiles_match(&existing, Some(&current.profile_id)) {
                return Err(orphan_error(app_data_dir, network));
            }
            current.clone()
        }
        None if create => {
            if !profiles_match(&existing, None) {
                return Err(orphan_error(app_data_dir, network));
            }
            let (secrets, created) = wallet.ensure_chat_secrets(network, now)?;
            if created {
                #[cfg(test)]
                if let Some(probe) = state.chat_secret_save_probe.lock().unwrap().take() {
                    probe();
                }
                if let Err(error) = wallet.save(&wallet_path) {
                    if wallet
                        .chat_secrets(network)
                        .is_some_and(|current| current.profile_id == secrets.profile_id)
                    {
                        wallet.remove_chat_secrets(network);
                    }
                    return Err(error.into());
                }
                if wallet
                    .chat_secrets(network)
                    .is_none_or(|current| current.profile_id != secrets.profile_id)
                {
                    return Err(TauriError::from(ChatError::Corrupt(
                        "chat keys were not persisted in the wallet".into(),
                    )));
                }
            }
            secrets
        }
        None => {
            if !profiles_match(&existing, None) {
                return Err(orphan_error(app_data_dir, network));
            }
            return Err(TauriError::from(ChatError::Disabled));
        }
    };
    let identity = ChatIdentity::from_secrets(&secrets)?;
    let store = ChatStore::new(app_data_dir, network, &secrets)?;
    Ok(match route {
        Some(route) => ChatService::with_route(identity, store, route),
        None => ChatService::new(identity, store),
    })
}

fn profiles_match(existing: &[String], wallet_profile: Option<&str>) -> bool {
    existing.is_empty()
        || wallet_profile.is_some_and(|profile| existing.iter().all(|item| item == profile))
}

fn orphan_message(app_data_dir: &Path, network: ChatNetwork) -> String {
    ChatError::OrphanedStore(
        app_data_dir
            .join("chat")
            .join(network.as_str())
            .display()
            .to_string(),
    )
    .to_string()
}

fn orphan_error(app_data_dir: &Path, network: ChatNetwork) -> TauriError {
    TauriError::from(ChatError::OrphanedStore(
        app_data_dir
            .join("chat")
            .join(network.as_str())
            .display()
            .to_string(),
    ))
}

fn chat_network(rpc: &RpcAppState) -> ChatNetwork {
    rpc.chat_network.unwrap_or(if rpc.public_testnet {
        ChatNetwork::Testnet
    } else if rpc.regtest {
        ChatNetwork::Regtest
    } else {
        ChatNetwork::Mainnet
    })
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::time::{SystemTime, UNIX_EPOCH};

    use tauri::Manager;

    use super::*;
    use crate::state::NodeHandle;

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

    fn install_wallet(state: &AppState, dir: &Path) {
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
        rpc.chat_data_dir = state.app_data_dir.lock().unwrap().clone();
        rpc.chat_network = Some(vtorrent_rpc::state::chat_network_for_profile(
            rpc.public_testnet,
            false,
            rpc.regtest,
        ));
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

    fn valid_qr(seed: u8, network: vtorrent_chat::ChatNetwork) -> String {
        let secrets = vtorrent_chat::ChatSecrets::from_parts(
            [seed; 16],
            [seed.wrapping_add(1); 32],
            [seed.wrapping_add(2); 32],
            [seed.wrapping_add(3); 32],
            1,
        );
        let identity = vtorrent_chat::ChatIdentity::from_secrets(&secrets).unwrap();
        identity
            .contact_qr(network, None, None, unix_now())
            .unwrap()
    }

    #[tokio::test]
    async fn status_is_locked_without_an_unlocked_wallet() {
        let app = mock_app();
        let dir = tempfile::tempdir().unwrap();
        let state = app.state::<AppState>();
        state.set_app_data_dir(dir.path().to_path_buf());
        install_node(state.inner(), 0, false).await;
        let status = get_chat_status(app.state::<AppState>()).await.unwrap();
        assert!(matches!(status.state, ChatAccessState::Locked));
    }

    #[tokio::test]
    async fn zero_threshold_still_requires_an_unlocked_wallet() {
        let app = mock_app();
        let dir = tempfile::tempdir().unwrap();
        let state = app.state::<AppState>();
        state.set_app_data_dir(dir.path().to_path_buf());
        install_wallet(state.inner(), dir.path());
        install_node(state.inner(), 0, false).await;
        let status = get_chat_status(app.state::<AppState>()).await.unwrap();
        assert!(matches!(status.state, ChatAccessState::Locked));
    }

    #[tokio::test]
    async fn enable_persists_and_profile_returns_a_qr() {
        let (app, _dir, _rpc) = unlocked_test_app(0).await;
        let profile = enable_chat(app.state::<AppState>()).await.unwrap();
        assert!(profile.enabled);
        assert!(profile.qr.unwrap().starts_with("vtrchat1:"));
        let status = get_chat_status(app.state::<AppState>()).await.unwrap();
        assert!(matches!(status.state, ChatAccessState::Enabled));
    }

    #[tokio::test]
    async fn below_holding_is_rejected_before_the_store_is_created() {
        let (app, dir, _rpc) = unlocked_test_app(1).await;
        let error = enable_chat(app.state::<AppState>()).await.unwrap_err();
        assert!(error.to_string().contains("requires holding at least"));
        assert!(!dir.path().join("chat").exists());
    }

    #[tokio::test]
    async fn import_rejects_a_tampered_qr() {
        use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};

        let (app, _dir, _rpc) = unlocked_test_app(0).await;
        enable_chat(app.state::<AppState>()).await.unwrap();
        let qr = valid_qr(0x55, vtorrent_chat::ChatNetwork::Testnet);
        let mut payload = URL_SAFE_NO_PAD
            .decode(qr.trim_start_matches("vtrchat1:"))
            .unwrap();
        payload[2] ^= 0x01;
        let tampered = format!("vtrchat1:{}", URL_SAFE_NO_PAD.encode(payload));
        let error = import_chat_contact(app.state::<AppState>(), tampered, None, false)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("Chat error"));
        let profile = get_chat_profile(app.state::<AppState>()).await.unwrap();
        assert!(profile.contacts.is_empty());
    }

    #[tokio::test]
    async fn block_then_unblock_round_trip() {
        let (app, _dir, _rpc) = unlocked_test_app(0).await;
        enable_chat(app.state::<AppState>()).await.unwrap();
        let qr = valid_qr(0x55, vtorrent_chat::ChatNetwork::Testnet);
        let profile = import_chat_contact(
            app.state::<AppState>(),
            qr.clone(),
            Some("Bob".into()),
            false,
        )
        .await
        .unwrap();
        let key = profile.contacts[0].signing_key.clone();
        let profile = block_chat_identity(app.state::<AppState>(), key.clone())
            .await
            .unwrap();
        assert!(profile.contacts.is_empty());
        assert_eq!(profile.blocks.len(), 1);
        let profile = unblock_chat_identity(app.state::<AppState>(), key)
            .await
            .unwrap();
        assert!(profile.blocks.is_empty());
        let profile = import_chat_contact(app.state::<AppState>(), qr, None, false)
            .await
            .unwrap();
        assert_eq!(profile.contacts.len(), 1);
    }

    #[tokio::test]
    async fn profile_has_no_seed_fields() {
        let (app, _dir, _rpc) = unlocked_test_app(0).await;
        let profile = enable_chat(app.state::<AppState>()).await.unwrap();
        let json = serde_json::to_string(&profile).unwrap();
        assert!(!json.contains("signing_seed"));
        assert!(!json.contains("noise_seed"));
        assert!(!json.contains("history_key"));
    }

    #[test]
    fn thread_types_use_snake_case_ipc_json() {
        let hash = "ab".repeat(20);
        let filter: ThreadFilter = serde_json::from_value(serde_json::json!({
            "scope": "thread",
            "thread": {"kind": "torrent", "info_hash": hash, "name": "Linux ISO"},
        }))
        .unwrap();
        assert_eq!(
            serde_json::to_value(&filter).unwrap(),
            serde_json::json!({
                "scope": "thread",
                "thread": {"kind": "torrent", "info_hash": hash, "name": "Linux ISO"},
            })
        );
        assert!(serde_json::from_value::<ThreadFilter>(serde_json::json!({
            "scope": "all", "bogus": true
        }))
        .is_err());
        assert_eq!(
            serde_json::to_value(ThreadFilter::All).unwrap(),
            serde_json::json!({"scope": "all"})
        );
        assert_eq!(
            serde_json::to_value(ThreadFilter::Main).unwrap(),
            serde_json::json!({"scope": "main"})
        );

        let summary = ThreadSummary {
            thread: ThreadRef::Trade {
                reference: "order-1".into(),
                label: Some("VTR/BTC".into()),
            },
            last_message_at: 123,
        };
        assert_eq!(
            serde_json::to_value(&summary).unwrap(),
            serde_json::json!({
                "thread": {"kind": "trade", "reference": "order-1", "label": "VTR/BTC"},
                "last_message_at": 123,
            })
        );

        let card = MagnetCard {
            info_hash: hash.clone(),
            name: "Linux ISO".into(),
            total_size: Some(1234),
            magnet: format!("magnet:?xt=urn:btih:{hash}&dn=Linux%20ISO"),
        };
        assert_eq!(
            serde_json::to_value(&card).unwrap(),
            serde_json::json!({
                "info_hash": hash,
                "name": "Linux ISO",
                "total_size": 1234,
                "magnet": format!("magnet:?xt=urn:btih:{hash}&dn=Linux%20ISO"),
            })
        );
    }

    #[tokio::test]
    async fn missing_wallet_keys_with_existing_chat_data_fail_closed() {
        let (app, dir, _rpc) = unlocked_test_app(0).await;
        enable_chat(app.state::<AppState>()).await.unwrap();
        let chat_root = dir
            .path()
            .join("chat")
            .join(vtorrent_chat::ChatNetwork::Testnet.as_str());
        let before = std::fs::read_dir(&chat_root).unwrap().count();
        let state = app.state::<AppState>();
        *state.wallet.lock().unwrap() =
            Some(vtorrent_wallet::wallet::Wallet::create("test-passphrase").unwrap());
        let error = enable_chat(app.state::<AppState>()).await.unwrap_err();
        assert!(error.to_string().contains("chat data exists"));
        assert_eq!(std::fs::read_dir(&chat_root).unwrap().count(), before);
    }

    #[tokio::test]
    async fn failed_wallet_save_rolls_back_chat_keys_before_store_creation() {
        let (app, dir, _rpc) = unlocked_test_app(0).await;
        let state = app.state::<AppState>();
        let real_wallet_path = state.wallet_path.lock().unwrap().clone().unwrap();
        let blocker = dir.path().join("not-a-directory");
        std::fs::write(&blocker, b"x").unwrap();
        *state.wallet_path.lock().unwrap() = Some(blocker.join("wallet.json"));

        assert!(enable_chat(app.state::<AppState>()).await.is_err());
        assert!(!dir.path().join("chat").exists());

        let qr = valid_qr(0x55, vtorrent_chat::ChatNetwork::Testnet);
        let before = import_chat_contact_impl(state.inner(), &qr, None, false, unix_now()).await;
        assert!(before.is_err());
        assert!(!dir.path().join("chat").exists());

        *state.wallet_path.lock().unwrap() = Some(real_wallet_path.clone());
        let profile = enable_chat(app.state::<AppState>()).await.unwrap();
        assert!(profile.qr.is_some());
        let restored =
            vtorrent_wallet::wallet::Wallet::load(&real_wallet_path, "test-passphrase", None)
                .unwrap();
        assert!(restored
            .chat_secrets(vtorrent_chat::ChatNetwork::Testnet)
            .is_some());
    }

    #[tokio::test]
    async fn existing_profile_mismatch_fails_closed_even_with_wallet_keys() {
        let (app, dir, _rpc) = unlocked_test_app(0).await;
        let state = app.state::<AppState>();
        let network = vtorrent_chat::ChatNetwork::Testnet;
        let wallet_path = state.wallet_path.lock().unwrap().clone().unwrap();
        {
            let mut wallet = state.wallet.lock().unwrap();
            let wallet = wallet.as_mut().unwrap();
            let (_, created) = wallet.ensure_chat_secrets(network, unix_now()).unwrap();
            assert!(created);
            wallet.save(&wallet_path).unwrap();
        }
        let other = vtorrent_chat::ChatSecrets::from_parts(
            [0x99; 16], [0x91; 32], [0x92; 32], [0x93; 32], 1,
        );
        let other_store = vtorrent_chat::ChatStore::new(dir.path(), network, &other).unwrap();
        other_store
            .save(&vtorrent_chat::ChatState::new(&other.profile_id, 1))
            .unwrap();

        let status = get_chat_status(app.state::<AppState>()).await.unwrap();
        assert!(matches!(status.state, ChatAccessState::Disabled));
        assert!(status.restore_required);
        assert!(status.message.contains("chat data exists"));

        let error = enable_chat(app.state::<AppState>()).await.unwrap_err();
        assert!(error.to_string().contains("chat data exists"));
        assert_eq!(
            vtorrent_chat::existing_profiles(dir.path(), network).unwrap(),
            vec![other.profile_id]
        );
    }

    #[tokio::test]
    async fn ineligible_wallet_can_disable_chat() {
        let (app, _dir, _rpc) = unlocked_test_app(0).await;
        let state = app.state::<AppState>();
        enable_chat(state.clone()).await.unwrap();
        {
            let mut guard = state.node.lock().await;
            guard.as_mut().unwrap().rpc_state.vtr_min_holding_sats = 1;
        }
        let status = get_chat_status(state.clone()).await.unwrap();
        assert!(matches!(status.state, ChatAccessState::Ineligible));
        disable_chat(state.clone()).await.unwrap();
        {
            let mut guard = state.node.lock().await;
            guard.as_mut().unwrap().rpc_state.vtr_min_holding_sats = 0;
        }
        let status = get_chat_status(state.clone()).await.unwrap();
        assert!(matches!(status.state, ChatAccessState::Disabled));
        assert!(!status.restore_required);
        assert!(get_chat_profile(state).await.is_err());
    }

    #[tokio::test]
    async fn locked_wallet_cannot_disable_chat() {
        let (app, _dir, rpc) = unlocked_test_app(0).await;
        let state = app.state::<AppState>();
        enable_chat(state.clone()).await.unwrap();
        *rpc.wallet_unlock_expiry.write().await = None;
        let error = disable_chat(state).await.unwrap_err();
        assert!(error.to_string().contains("locked"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn wallet_switch_waits_for_chat_key_save() {
        use std::sync::{mpsc, Arc};
        use std::time::Duration;

        let state = Arc::new(AppState::new());
        let dir = tempfile::tempdir().unwrap();
        state.set_app_data_dir(dir.path().to_path_buf());
        install_wallet(state.as_ref(), dir.path());
        let _rpc = install_node(state.as_ref(), 0, true).await;
        let wallet_a_path = state.wallet_path.lock().unwrap().clone().unwrap();
        let wallet_b_path = dir.path().join("wallet-b.json");
        let wallet_b = vtorrent_wallet::wallet::Wallet::create("test-passphrase").unwrap();
        wallet_b.save(&wallet_b_path).unwrap();
        let wallet_b_address = wallet_b.default_address().unwrap().to_string();

        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        *state.chat_secret_save_probe.lock().unwrap() = Some(Box::new(move || {
            let _ = entered_tx.send(());
            release_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        }));

        let enable_state = Arc::clone(&state);
        let enable =
            tokio::spawn(async move { enable_chat_impl(enable_state.as_ref(), unix_now()).await });
        loop {
            match entered_rx.try_recv() {
                Ok(()) => break,
                Err(mpsc::TryRecvError::Empty) => {
                    tokio::time::sleep(Duration::from_millis(5)).await
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    panic!("enable task exited before the wallet save")
                }
            }
        }

        let switch_state = Arc::clone(&state);
        let switch = tokio::spawn(async move {
            let _selection = switch_state.lock_wallet_selection().unwrap();
            *switch_state.wallet.lock().unwrap() = Some(wallet_b);
            *switch_state.wallet_path.lock().unwrap() = Some(wallet_b_path);
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(
            !switch.is_finished(),
            "wallet switch ran during the chat key save"
        );

        release_tx.send(()).unwrap();
        let profile = enable.await.unwrap().unwrap();
        assert!(profile.enabled);
        switch.await.unwrap();
        assert_eq!(
            state
                .wallet
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .default_address(),
            Some(wallet_b_address.as_str())
        );
        let restored =
            vtorrent_wallet::wallet::Wallet::load(&wallet_a_path, "test-passphrase", None).unwrap();
        assert!(restored
            .chat_secrets(vtorrent_chat::ChatNetwork::Testnet)
            .is_some());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn concurrent_imports_are_serialized() {
        use std::sync::Arc;
        use std::time::Duration;

        let state = Arc::new(AppState::new());
        let dir = tempfile::tempdir().unwrap();
        state.set_app_data_dir(dir.path().to_path_buf());
        install_wallet(state.as_ref(), dir.path());
        let _rpc = install_node(state.as_ref(), 0, true).await;
        enable_chat_impl(state.as_ref(), unix_now()).await.unwrap();
        let first = valid_qr(0x55, vtorrent_chat::ChatNetwork::Testnet);
        let second = valid_qr(0x66, vtorrent_chat::ChatNetwork::Testnet);
        let now = unix_now();

        let held = state.chat_lock.lock().await;
        let import_state = Arc::clone(&state);
        let first_task = tokio::spawn(async move {
            import_chat_contact_impl(import_state.as_ref(), &first, None, false, now).await
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(
            !first_task.is_finished(),
            "import did not wait for the chat lock"
        );
        drop(held);
        first_task.await.unwrap().unwrap();

        import_chat_contact_impl(state.as_ref(), &second, None, false, now)
            .await
            .unwrap();
        let profile = get_chat_profile_impl(state.as_ref(), now).await.unwrap();
        assert_eq!(profile.contacts.len(), 2);
    }

    #[tokio::test]
    async fn mutation_rechecks_access_after_a_status_change() {
        let (app, _dir, rpc) = unlocked_test_app(0).await;
        enable_chat(app.state::<AppState>()).await.unwrap();
        let status = get_chat_status(app.state::<AppState>()).await.unwrap();
        assert!(matches!(status.state, ChatAccessState::Enabled));

        *rpc.wallet_unlock_expiry.write().await = None;
        let qr = valid_qr(0x55, vtorrent_chat::ChatNetwork::Testnet);
        let now = unix_now();
        let error =
            import_chat_contact_impl(app.state::<AppState>().inner(), &qr, None, false, now)
                .await
                .unwrap_err();
        assert!(error.to_string().contains("locked"));

        *rpc.wallet_unlock_expiry.write().await = Some(0);
        let profile = get_chat_profile(app.state::<AppState>()).await.unwrap();
        assert!(profile.contacts.is_empty());
    }

    #[tokio::test]
    async fn mutation_rechecks_holding_after_a_status_change() {
        let (app, _dir, _rpc) = unlocked_test_app(0).await;
        let state = app.state::<AppState>();
        enable_chat(state.clone()).await.unwrap();
        let status = get_chat_status(state.clone()).await.unwrap();
        assert!(matches!(status.state, ChatAccessState::Enabled));

        {
            let mut guard = state.node.lock().await;
            guard.as_mut().unwrap().rpc_state.vtr_min_holding_sats = 1;
        }
        let qr = valid_qr(0x55, vtorrent_chat::ChatNetwork::Testnet);
        let error = import_chat_contact_impl(state.inner(), &qr, None, false, unix_now())
            .await
            .unwrap_err();
        assert!(error.to_string().contains("requires holding at least"));

        {
            let mut guard = state.node.lock().await;
            guard.as_mut().unwrap().rpc_state.vtr_min_holding_sats = 0;
        }
        let profile = get_chat_profile(state).await.unwrap();
        assert!(profile.contacts.is_empty());
    }

    #[tokio::test]
    async fn worker_routes_profile_and_settings_with_overlay_route() {
        use crate::chat_runtime::{spawn_chat_worker, ChannelTransport};
        use std::sync::Arc;
        use vtorrent_chat_runtime::ChatTransport;

        let (app, _dir, _rpc) = unlocked_test_app(0).await;
        let state = app.state::<AppState>();
        let overlay = [0x77u8; 32];
        let overlay_hex = hex::encode(overlay);
        let endpoint: std::net::SocketAddr = "127.0.0.1:22530".parse().unwrap();
        let (transport, _sent_rx) = ChannelTransport::new(overlay_hex.clone(), Some(endpoint));
        let transport = Arc::new(transport) as Arc<dyn ChatTransport>;
        let (chat_tx, chat_rx) = tokio::sync::mpsc::channel(4);
        let (_transport_tx, transport_rx) = tokio::sync::watch::channel(Some(transport));
        let handle = spawn_chat_worker(app.handle().clone(), chat_rx, transport_rx);
        *state.chat_worker.lock().await = Some(handle);

        let profile = enable_chat(state.clone()).await.unwrap();
        assert_eq!(
            profile.overlay_node_id.as_deref(),
            Some(overlay_hex.as_str())
        );
        assert_eq!(
            profile.endpoint.as_deref(),
            Some(endpoint.to_string().as_str())
        );
        let profile = get_chat_profile(state.clone()).await.unwrap();
        let qr = profile.qr.unwrap();
        let parsed =
            vtorrent_chat::parse_contact_qr(&qr, unix_now(), vtorrent_chat::ChatNetwork::Testnet)
                .unwrap();
        assert_eq!(parsed.record.overlay_node_id, Some(overlay));
        assert_eq!(parsed.record.endpoint, Some(endpoint));

        let other_qr = valid_qr(0x55, vtorrent_chat::ChatNetwork::Testnet);
        let profile = import_chat_contact(state.clone(), other_qr, Some("Bob".into()), false)
            .await
            .unwrap();
        assert_eq!(profile.contacts.len(), 1);
        let key = profile.contacts[0].signing_key.clone();
        let profile = mute_chat_contact(state.clone(), key.clone(), true)
            .await
            .unwrap();
        assert!(profile.contacts[0].muted);
        let profile = set_chat_presence_enabled(state.clone(), key.clone(), true)
            .await
            .unwrap();
        assert!(profile.contacts[0].presence_enabled);
        let profile = block_chat_identity(state.clone(), key).await.unwrap();
        assert_eq!(profile.blocks.len(), 1);
        let blocked_key = profile.blocks[0].signing_key.clone();
        let profile = unblock_chat_identity(state.clone(), blocked_key)
            .await
            .unwrap();
        assert!(profile.blocks.is_empty());
        drop(chat_tx);
    }

    #[tokio::test]
    async fn rpc_chat_routes_dispatch_to_the_tauri_runtime_host() {
        use crate::chat_runtime::{spawn_chat_worker, ChannelTransport};
        use axum::body::Body;
        use axum::http::{Method, Request, StatusCode};
        use std::sync::Arc;
        use tower::ServiceExt;
        use vtorrent_chat_runtime::ChatTransport;

        let (app, _dir, rpc) = unlocked_test_app(0).await;
        let state = app.state::<AppState>();
        let (transport, _sent_rx) = ChannelTransport::new(
            hex::encode([0x77u8; 32]),
            Some("127.0.0.1:22530".parse().unwrap()),
        );
        let transport = Arc::new(transport) as Arc<dyn ChatTransport>;
        let (chat_tx, chat_rx) = tokio::sync::mpsc::channel(4);
        let (_transport_tx, transport_rx) = tokio::sync::watch::channel(Some(transport));
        let handle = spawn_chat_worker(app.handle().clone(), chat_rx, transport_rx);
        *state.chat_worker.lock().await = Some(handle.clone());
        *rpc.chat_runtime.write().await = Some(handle.clone());

        let profile = enable_chat(state.clone()).await.unwrap();
        assert!(profile.enabled);
        assert!(handle.engine_active_for_test());

        let router = vtorrent_rpc::server::build_router(rpc.clone());
        let send = |method: Method, uri: &str| {
            Request::builder()
                .method(method)
                .uri(uri)
                .body(Body::empty())
                .unwrap()
        };
        let read_json = |response: axum::response::Response| async move {
            let status = response.status();
            let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or_default();
            (status, body)
        };

        let (status, http_profile) = read_json(
            router
                .clone()
                .oneshot(send(Method::GET, "/api/v1/chat/profile"))
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(http_profile["signing_key"], profile.signing_key);

        let (status, http_status) = read_json(
            router
                .clone()
                .oneshot(send(Method::GET, "/api/v1/chat/status"))
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(http_status["state"], "enabled", "{http_status}");
        assert_eq!(http_status["restore_required"], false, "{http_status}");

        *rpc.wallet_unlock_expiry.write().await = None;
        let (status, http_status) = read_json(
            router
                .clone()
                .oneshot(send(Method::GET, "/api/v1/chat/status"))
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(http_status["state"], "locked", "{http_status}");
        assert_eq!(http_status["restore_required"], false, "{http_status}");

        *rpc.wallet_unlock_expiry.write().await = Some(0);
        {
            let mut guard = state.node.lock().await;
            guard.as_mut().unwrap().rpc_state.vtr_min_holding_sats = 1;
        }
        let (status, http_status) = read_json(
            router
                .clone()
                .oneshot(send(Method::GET, "/api/v1/chat/status"))
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(http_status["state"], "ineligible", "{http_status}");
        assert_eq!(http_status["restore_required"], false, "{http_status}");
        {
            let mut guard = state.node.lock().await;
            guard.as_mut().unwrap().rpc_state.vtr_min_holding_sats = 0;
        }

        let (status, disabled) = read_json(
            router
                .clone()
                .oneshot(send(Method::POST, "/api/v1/chat/disable"))
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{disabled}");
        assert_eq!(disabled["success"], true);
        let (status, http_status) = read_json(
            router
                .clone()
                .oneshot(send(Method::GET, "/api/v1/chat/status"))
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(http_status["state"], "disabled", "{http_status}");
        assert_eq!(http_status["restore_required"], false, "{http_status}");

        crate::commands::node::stop_node(state.clone())
            .await
            .unwrap();
        assert!(rpc.chat_runtime.read().await.is_none());
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
        while !handle.sender().is_closed() {
            assert!(
                tokio::time::Instant::now() < deadline,
                "stopping the node did not stop the chat worker"
            );
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }

        let (status, http_status) = read_json(
            router
                .oneshot(send(Method::GET, "/api/v1/chat/status"))
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(http_status["state"], "offline");
        drop(chat_tx);
    }

    #[tokio::test]
    async fn address_proof_commands_require_a_running_worker() {
        let (app, _dir, _rpc) = unlocked_test_app(0).await;
        let state = app.state::<AppState>();
        let now = unix_now();
        let error =
            prepare_chat_address_proof(state.clone(), "00".repeat(33), "not-an-address".into())
                .await
                .unwrap_err();
        assert!(
            error.to_string().contains("offline") || error.to_string().contains("unavailable"),
            "{error}"
        );
        let error = send_chat_address_proof(
            state.clone(),
            "00".repeat(33),
            "not-an-address".into(),
            "00".repeat(16),
            now,
            now + 3_600,
        )
        .await
        .unwrap_err();
        assert!(
            error.to_string().contains("offline") || error.to_string().contains("unavailable"),
            "{error}"
        );
    }

    #[tokio::test]
    async fn endpoint_confirmation_command_works_without_worker() {
        let (app, _dir, _rpc) = unlocked_test_app(0).await;
        let state = app.state::<AppState>();
        enable_chat(state.clone()).await.unwrap();
        let now = unix_now();
        let network = vtorrent_chat::ChatNetwork::Testnet;
        let make_qr = |seed: u8, endpoint: std::net::SocketAddr| {
            let secrets = vtorrent_chat::ChatSecrets::from_parts(
                [seed; 16],
                [seed.wrapping_add(1); 32],
                [seed.wrapping_add(2); 32],
                [seed.wrapping_add(3); 32],
                1,
            );
            let identity = vtorrent_chat::ChatIdentity::from_secrets(&secrets).unwrap();
            identity
                .contact_qr(network, Some([seed; 32]), Some(endpoint), now)
                .unwrap()
        };
        let local: std::net::SocketAddr = "192.168.1.9:22526".parse().unwrap();
        let local_qr = make_qr(0x55, local);
        let profile = import_chat_contact(state.clone(), local_qr, Some("Local".into()), false)
            .await
            .unwrap();
        let local_key = profile.contacts[0].signing_key.clone();
        assert!(!profile.contacts[0].endpoint_confirmed);
        let profile = confirm_chat_contact_endpoint(state.clone(), local_key)
            .await
            .unwrap();
        assert!(profile.contacts[0].endpoint_confirmed);

        let global: std::net::SocketAddr = "93.184.216.34:22526".parse().unwrap();
        let global_qr = make_qr(0x66, global);
        let profile = import_chat_contact(state.clone(), global_qr, Some("Global".into()), false)
            .await
            .unwrap();
        let contact = profile
            .contacts
            .iter()
            .find(|contact| contact.endpoint == Some(global.to_string()))
            .unwrap();
        assert!(contact.endpoint_confirmed);
    }

    #[tokio::test]
    async fn list_messages_enforces_access_and_enabled_chat() {
        let (app, _dir, rpc) = unlocked_test_app(0).await;
        let state = app.state::<AppState>();
        enable_chat(state.clone()).await.unwrap();
        let qr = valid_qr(0x55, vtorrent_chat::ChatNetwork::Testnet);
        let key = hex::encode(
            vtorrent_chat::parse_contact_qr(&qr, unix_now(), vtorrent_chat::ChatNetwork::Testnet)
                .unwrap()
                .record
                .signing_key,
        );
        let messages = list_chat_messages(state.clone(), key.clone(), None, None, None)
            .await
            .unwrap();
        assert!(messages.is_empty());
        let summaries = list_chat_threads(state.clone(), key.clone()).await.unwrap();
        assert!(summaries.is_empty());

        *rpc.wallet_unlock_expiry.write().await = None;
        let error = list_chat_messages(state.clone(), key.clone(), None, None, None)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("locked"), "{error}");
        let error = list_chat_threads(state.clone(), key.clone())
            .await
            .unwrap_err();
        assert!(error.to_string().contains("locked"), "{error}");
        *rpc.wallet_unlock_expiry.write().await = Some(0);

        disable_chat(state.clone()).await.unwrap();
        let error = list_chat_messages(state.clone(), key.clone(), None, None, None)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("disabled"), "{error}");
        let error = list_chat_threads(state, key).await.unwrap_err();
        assert!(error.to_string().contains("disabled"), "{error}");
    }

    #[tokio::test]
    async fn list_chat_threads_direct_fallback_returns_empty_for_new_contact() {
        let (app, _dir, rpc) = unlocked_test_app(0).await;
        let state = app.state::<AppState>();
        enable_chat(state.clone()).await.unwrap();
        let qr = valid_qr(0x55, vtorrent_chat::ChatNetwork::Testnet);
        let key = hex::encode(
            vtorrent_chat::parse_contact_qr(&qr, unix_now(), vtorrent_chat::ChatNetwork::Testnet)
                .unwrap()
                .record
                .signing_key,
        );
        let summaries = list_chat_threads(state.clone(), key.clone()).await.unwrap();
        assert!(summaries.is_empty());

        *rpc.wallet_unlock_expiry.write().await = None;
        let error = list_chat_threads(state.clone(), key.clone())
            .await
            .unwrap_err();
        assert!(error.to_string().contains("locked"), "{error}");
        *rpc.wallet_unlock_expiry.write().await = Some(0);

        disable_chat(state.clone()).await.unwrap();
        let error = list_chat_threads(state, key).await.unwrap_err();
        assert!(error.to_string().contains("disabled"), "{error}");
    }
}

#[cfg(test)]
mod stale_worker_tests {
    use super::*;
    use tauri::Manager;

    #[tokio::test]
    async fn stopped_worker_handle_clears_and_local_commands_fall_back() {
        let app = tauri::test::mock_builder()
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .unwrap();
        app.manage(AppState::new());
        let dir = tempfile::tempdir().unwrap();
        let state = app.state::<AppState>();
        state.set_app_data_dir(dir.path().to_path_buf());
        let path = dir.path().join("wallet.json");
        let wallet = vtorrent_wallet::wallet::Wallet::create("test-passphrase").unwrap();
        wallet.save(&path).unwrap();
        *state.wallet.lock().unwrap() = Some(wallet);
        *state.wallet_path.lock().unwrap() = Some(path);
        let mut rpc = vtorrent_rpc::state::AppState::new();
        rpc.vtr_min_holding_sats = 0;
        rpc.vtr_min_holding_age_secs = 0;
        rpc.public_testnet = true;
        rpc.regtest = true;
        rpc.chat_data_dir = Some(dir.path().to_path_buf());
        rpc.chat_network = Some(vtorrent_rpc::state::chat_network_for_profile(
            rpc.public_testnet,
            false,
            rpc.regtest,
        ));
        *rpc.wallet_unlock_expiry.write().await = Some(0);
        *state.node.lock().await = Some(crate::state::NodeHandle {
            rpc_state: rpc,
            network: "vtorrent-testnet".into(),
            start_time: std::time::Instant::now(),
            mempool_path: None,
            stop: tokio::sync::watch::channel(false).0,
            tasks: Default::default(),
        });

        let profile = enable_chat(state.clone()).await.unwrap();
        assert!(profile.enabled);
        let (chat_tx, chat_rx) = tokio::sync::mpsc::channel(4);
        let (_transport_tx, transport_rx) = tokio::sync::watch::channel(None);
        let handle =
            crate::chat_runtime::spawn_chat_worker(app.handle().clone(), chat_rx, transport_rx);
        *state.chat_worker.lock().await = Some(handle.clone());
        handle
            .sender()
            .send(vtorrent_chat_runtime::ChatCommand::Stop)
            .await
            .unwrap();
        handle.sender().closed().await;
        assert!(state.chat_worker.lock().await.is_some());

        let profile = get_chat_profile(state.clone()).await.unwrap();
        assert!(profile.enabled);
        assert!(
            state.chat_worker.lock().await.is_none(),
            "a closed worker handle must be cleared on detection"
        );

        let error = send_chat_message(state.clone(), "00".repeat(33), "hello".into(), None, None)
            .await
            .unwrap_err();
        assert!(
            error.to_string().contains("offline") || error.to_string().contains("unavailable"),
            "{error}"
        );
        drop(chat_tx);
    }
}
