use vtorrent_chat::{ChatNetwork, ChatRoute, ChatService};

use crate::types::{ChatAccess, ChatStatus, WalletSnapshot};
use crate::{BoxFuture, Result};

/// Wallet and store adapter used by the shared chat worker.
pub trait ChatHost: Send + Sync + 'static {
    fn status<'a>(&'a self, now: u64) -> BoxFuture<'a, Result<ChatStatus>>;
    fn access<'a>(&'a self, now: u64) -> BoxFuture<'a, Result<ChatAccess>>;
    fn build_service<'a>(
        &'a self,
        access: &'a ChatAccess,
        now: u64,
        create: bool,
        route: Option<ChatRoute>,
    ) -> BoxFuture<'a, Result<ChatService>>;
    fn disable<'a>(&'a self, now: u64) -> BoxFuture<'a, Result<()>>;
    fn wallet_snapshot<'a>(&'a self, network: ChatNetwork)
        -> BoxFuture<'a, Result<WalletSnapshot>>;
}

/// Consumer for runtime notification events.
pub trait ChatEventSink: Send + Sync + 'static {
    fn emit_unread(&self, contact_signing_key: &str, alias: Option<&str>);
    fn emit_address_proof(&self, contact_signing_key: &str, address: &str, verified_at: u64);
}

/// Event sink that discards all runtime notifications.
pub struct NoopEventSink;

impl ChatEventSink for NoopEventSink {
    fn emit_unread(&self, _contact_signing_key: &str, _alias: Option<&str>) {}

    fn emit_address_proof(&self, _contact_signing_key: &str, _address: &str, _verified_at: u64) {}
}
