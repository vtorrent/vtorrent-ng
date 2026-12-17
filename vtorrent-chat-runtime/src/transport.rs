use std::net::SocketAddr;

use vtorrent_node::node::{encode_chat_netmessage, ChatOverlay};

use crate::BoxFuture;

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
    fn send_relayed<'a>(
        &'a self,
        _target_node_id: &'a str,
        _payload: Vec<u8>,
    ) -> BoxFuture<'a, std::result::Result<bool, String>> {
        Box::pin(async { Ok(false) })
    }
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
    fn known_endpoint<'a>(&'a self, _node_id: &'a str) -> BoxFuture<'a, Option<SocketAddr>> {
        Box::pin(async { None })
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
            let wrapped = encode_chat_netmessage(&payload);
            self.overlay
                .send(node_id, &wrapped)
                .await
                .map_err(|error| error.to_string())
        })
    }

    fn send_relayed<'a>(
        &'a self,
        target_node_id: &'a str,
        payload: Vec<u8>,
    ) -> BoxFuture<'a, std::result::Result<bool, String>> {
        Box::pin(async move {
            self.overlay
                .send_chat_relay(target_node_id, &payload)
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

    fn known_endpoint<'a>(&'a self, node_id: &'a str) -> BoxFuture<'a, Option<SocketAddr>> {
        Box::pin(async move {
            self.overlay
                .known_endpoint(node_id)
                .await
                .map(|endpoint| endpoint.addr)
        })
    }
}
