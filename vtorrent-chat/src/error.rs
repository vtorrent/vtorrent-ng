use thiserror::Error;

/// Errors from chat identity, contact, storage, and access handling.
#[derive(Debug, Error)]
pub enum ChatError {
    #[error("invalid chat contact code: {0}")]
    InvalidQr(String),
    #[error("chat invitation has expired")]
    Expired,
    #[error("chat contact code belongs to another network")]
    WrongNetwork,
    #[error("chat contact signature is invalid")]
    BadSignature,
    #[error("wallet is locked")]
    Locked,
    #[error("chat is disabled")]
    Disabled,
    #[error("{0}")]
    Ineligible(String),
    #[error("chat data exists but this wallet cannot open it; restore the matching wallet backup or move the chat directory aside: {0}")]
    OrphanedStore(String),
    #[error("chat contact was not found")]
    ContactNotFound,
    #[error("chat identity is blocked")]
    Blocked,
    #[error("identity changed: saved contact has a different chat key")]
    IdentityChanged,
    #[error("chat contact limit reached")]
    LimitReached,
    #[error("invalid contact alias")]
    InvalidAlias,
    #[error("chat store is corrupt: {0}")]
    Corrupt(String),
    #[error("chat I/O error: {0}")]
    Io(String),
    #[error("chat serialization error: {0}")]
    Serialization(String),
    #[error("chat Noise protocol error: {0}")]
    Noise(String),
    #[error("chat message authentication failed")]
    Decrypt,
    #[error("chat message replay detected")]
    Replay,
    #[error("chat session nonce exhausted")]
    SessionExhausted,
    #[error("chat rate limit exceeded")]
    RateLimited,
}

impl From<std::io::Error> for ChatError {
    fn from(error: std::io::Error) -> Self {
        ChatError::Io(error.to_string())
    }
}

impl From<serde_json::Error> for ChatError {
    fn from(error: serde_json::Error) -> Self {
        ChatError::Serialization(error.to_string())
    }
}

/// Result type used by the chat crate.
pub type Result<T> = std::result::Result<T, ChatError>;
