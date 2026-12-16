use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use vtorrent_chat::ChatNetwork;

/// Errors returned by the shared chat runtime and its host adapters.
#[derive(Debug, thiserror::Error)]
pub enum ChatRuntimeError {
    #[error(transparent)]
    Chat(#[from] vtorrent_chat::ChatError),
    #[error("wallet is locked")]
    Locked,
    #[error("chat is offline/unavailable")]
    Offline,
    #[error("{0}")]
    Ineligible(String),
    #[error("{0}")]
    Wallet(String),
    #[error("{0}")]
    Node(String),
    #[error("{0}")]
    Internal(String),
}

/// Chat access state reported to callers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatAccessState {
    Locked,
    Offline,
    Ineligible,
    Disabled,
    Enabled,
}

/// Chat status without any contact or message content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatStatus {
    pub state: ChatAccessState,
    pub message: String,
    pub required_sats: u64,
    pub balance_sats: u64,
    pub restore_required: bool,
}

/// Resolved chat access for the active network.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatAccess {
    pub network: ChatNetwork,
}

/// Wallet identity snapshot used to detect wallet or profile changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WalletSnapshot {
    pub wallet_path: Option<PathBuf>,
    pub network: Option<ChatNetwork>,
    pub profile_id: Option<String>,
}

/// Exact address-proof message awaiting explicit user confirmation.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct AddressProofPreview {
    pub challenge_hex: String,
    pub issued_at: u64,
    pub expires_at: u64,
    pub message: String,
}

/// Result of sending a confirmed address proof.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct AddressProofSent {
    pub address: String,
    pub message: String,
}

/// Worker-recomputed address-proof message and its signing identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddressProofMessage {
    pub message: String,
    pub sender_signing_key: [u8; 33],
    pub network: ChatNetwork,
}
