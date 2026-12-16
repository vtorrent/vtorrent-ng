use serde::Serialize;
use thiserror::Error;

#[derive(Debug, Error, Serialize)]
#[serde(tag = "type", content = "message")]
pub enum TauriError {
    #[error("Wallet migration error: {0}")]
    Migration(String),

    #[error("Wallet error: {0}")]
    Wallet(String),

    #[error("Invalid input: {0}")]
    InvalidInput(String),

    #[error("Wallet is locked")]
    WalletLocked,

    #[error("Wallet not initialized")]
    WalletNotInitialized,

    #[error("2FA verification failed")]
    TwoFAFailed,

    #[error("IO error: {0}")]
    Io(String),

    #[error("Node error: {0}")]
    NodeError(String),

    #[error("Torrent error: {0}")]
    Torrent(String),

    #[error("Not found: {0}")]
    NotFound(String),

    #[error("BTC repair pending: {0}")]
    BtcRepairPending(String),

    #[error("BTC assisted recovery required: {0}")]
    BtcAssistedRecovery(String),

    #[error("BTC state missing: {0}")]
    BtcStateMissing(String),

    #[error("Unauthorized: {0}")]
    Unauthorized(String),

    #[error("Internal error: {0}")]
    Internal(String),

    #[error("Chat error: {0}")]
    Chat(String),
}

impl From<vtorrent_migrate::error::MigrateError> for TauriError {
    fn from(e: vtorrent_migrate::error::MigrateError) -> Self {
        TauriError::Migration(e.to_string())
    }
}

impl From<vtorrent_wallet::error::WalletError> for TauriError {
    fn from(e: vtorrent_wallet::error::WalletError) -> Self {
        TauriError::Wallet(e.to_string())
    }
}

impl From<vtorrent_chat::ChatError> for TauriError {
    fn from(error: vtorrent_chat::ChatError) -> Self {
        TauriError::Chat(error.to_string())
    }
}

impl From<vtorrent_chat_runtime::ChatRuntimeError> for TauriError {
    fn from(error: vtorrent_chat_runtime::ChatRuntimeError) -> Self {
        use vtorrent_chat_runtime::ChatRuntimeError;
        match error {
            ChatRuntimeError::Chat(error) => TauriError::from(error),
            ChatRuntimeError::Locked => Self::WalletLocked,
            ChatRuntimeError::Offline => Self::Chat("chat is offline/unavailable".into()),
            ChatRuntimeError::Ineligible(message) => Self::Chat(message),
            ChatRuntimeError::Wallet(message) => Self::Wallet(message),
            ChatRuntimeError::Node(message) => Self::NodeError(message),
            ChatRuntimeError::Internal(message) => Self::Internal(message),
        }
    }
}

impl From<TauriError> for vtorrent_chat_runtime::ChatRuntimeError {
    fn from(error: TauriError) -> Self {
        use vtorrent_chat_runtime::ChatRuntimeError;
        match error {
            TauriError::WalletLocked | TauriError::WalletNotInitialized => ChatRuntimeError::Locked,
            TauriError::NodeError(message) => ChatRuntimeError::Node(message),
            TauriError::Wallet(message) => ChatRuntimeError::Wallet(message),
            TauriError::Internal(message) => ChatRuntimeError::Internal(message),
            TauriError::Chat(message) => {
                if message == vtorrent_chat::ChatError::Disabled.to_string() {
                    ChatRuntimeError::Chat(vtorrent_chat::ChatError::Disabled)
                } else {
                    ChatRuntimeError::Ineligible(message)
                }
            }
            other => ChatRuntimeError::Internal(other.to_string()),
        }
    }
}

pub type Result<T> = std::result::Result<T, TauriError>;

impl From<vtorrent_rpc::error::RpcError> for TauriError {
    fn from(error: vtorrent_rpc::error::RpcError) -> Self {
        use vtorrent_rpc::error::RpcError;
        match error {
            RpcError::NotFound(message) => Self::NotFound(message),
            RpcError::BadRequest(message) => Self::InvalidInput(message),
            RpcError::Unauthorized(message) | RpcError::Forbidden(message) => {
                Self::Unauthorized(message)
            }
            RpcError::Internal(message) => Self::Internal(message),
            RpcError::WalletLocked => Self::WalletLocked,
            RpcError::NodeError(message) => Self::NodeError(message),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chat_runtime_errors_map_to_tauri_errors() {
        use vtorrent_chat_runtime::ChatRuntimeError;

        assert!(matches!(
            TauriError::from(ChatRuntimeError::Locked),
            TauriError::WalletLocked
        ));
        let offline = TauriError::from(ChatRuntimeError::Offline);
        assert!(matches!(
            &offline,
            TauriError::Chat(message) if message == "chat is offline/unavailable"
        ));
        let node = TauriError::from(ChatRuntimeError::Node("node down".into()));
        assert!(matches!(
            &node,
            TauriError::NodeError(message) if message == "node down"
        ));
        let ineligible = TauriError::from(ChatRuntimeError::Ineligible("hold VTR".into()));
        assert!(matches!(
            &ineligible,
            TauriError::Chat(message) if message == "hold VTR"
        ));
        let chat = TauriError::from(ChatRuntimeError::Chat(
            vtorrent_chat::ChatError::Ineligible("contact is not accepted".into()),
        ));
        assert!(matches!(
            &chat,
            TauriError::Chat(message) if message == "contact is not accepted"
        ));
        let wallet = TauriError::from(ChatRuntimeError::Wallet("wallet failed".into()));
        assert!(matches!(
            &wallet,
            TauriError::Wallet(message) if message == "wallet failed"
        ));
        let internal = TauriError::from(ChatRuntimeError::Internal("internal failed".into()));
        assert!(matches!(
            &internal,
            TauriError::Internal(message) if message == "internal failed"
        ));
    }

    #[test]
    fn tauri_errors_map_to_chat_runtime_errors() {
        use vtorrent_chat_runtime::ChatRuntimeError;

        assert!(matches!(
            ChatRuntimeError::from(TauriError::WalletLocked),
            ChatRuntimeError::Locked
        ));
        assert!(matches!(
            ChatRuntimeError::from(TauriError::WalletNotInitialized),
            ChatRuntimeError::Locked
        ));
        let node = ChatRuntimeError::from(TauriError::NodeError("node down".into()));
        assert!(matches!(node, ChatRuntimeError::Node(message) if message == "node down"));
        let wallet = ChatRuntimeError::from(TauriError::Wallet("wallet failed".into()));
        assert!(matches!(wallet, ChatRuntimeError::Wallet(message) if message == "wallet failed"));
        let internal = ChatRuntimeError::from(TauriError::Internal("internal failed".into()));
        assert!(matches!(
            internal,
            ChatRuntimeError::Internal(message) if message == "internal failed"
        ));
        let chat = ChatRuntimeError::from(TauriError::Chat("contact is not accepted".into()));
        assert!(matches!(
            chat,
            ChatRuntimeError::Ineligible(message) if message == "contact is not accepted"
        ));
        let disabled = TauriError::from(vtorrent_chat::ChatError::Disabled);
        assert!(matches!(
            &disabled,
            TauriError::Chat(message) if message == "chat is disabled"
        ));
        assert!(matches!(
            ChatRuntimeError::from(disabled),
            ChatRuntimeError::Chat(vtorrent_chat::ChatError::Disabled)
        ));
        let round_trip = TauriError::from(ChatRuntimeError::from(TauriError::Chat(
            "contact is not accepted".into(),
        )));
        assert!(matches!(
            &round_trip,
            TauriError::Chat(message) if message == "contact is not accepted"
        ));
    }

    #[test]
    fn btc_recovery_errors_serialize_with_stable_type_tags() {
        for (error, tag) in [
            (
                TauriError::BtcRepairPending("pending".into()),
                "BtcRepairPending",
            ),
            (
                TauriError::BtcAssistedRecovery("conflict".into()),
                "BtcAssistedRecovery",
            ),
            (
                TauriError::BtcStateMissing("missing".into()),
                "BtcStateMissing",
            ),
        ] {
            let value = serde_json::to_value(error).unwrap();
            assert_eq!(value["type"], tag);
            assert!(value["message"].is_string());
        }
    }
}
