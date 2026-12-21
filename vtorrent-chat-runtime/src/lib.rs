//! Shared async chat runtime for desktop and daemon clients.

pub mod host;
pub mod transport;
pub mod types;
pub mod worker;

pub use host::{ChatEventSink, ChatHost, NoopEventSink};
pub use transport::{ChatTransport, OverlayTransport};
pub use types::{
    AddressProofMessage, AddressProofPreview, AddressProofSent, ChatAccess, ChatAccessState,
    ChatRuntimeError, ChatSendScope, ChatStatus, WalletSnapshot,
};
pub use worker::{spawn_chat_runtime, start_chat_runtime, ChatCommand, ChatRuntimeHandle};

use std::future::Future;
use std::pin::Pin;

/// Boxed future used by runtime host and transport traits.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;
/// Runtime result type.
pub type Result<T> = std::result::Result<T, ChatRuntimeError>;
