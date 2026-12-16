use std::net::SocketAddr;

use tokio::sync::mpsc;
use vtorrent_overlay::{Endpoint, Overlay};
use vtorrent_p2p::message::NetMessage;

use crate::error::{NodeError, Result};

use super::OverlayIngress;

/// Outer chat ingress frame limit from the chat wire spec
/// (`docs/superpowers/specs/2026-12-16-chat-wire-design.md`), matching
/// `vtorrent-chat`'s `MAX_CHAT_FRAME`.
pub(crate) const MAX_CHAT_FRAME: usize = 1_131;

/// Capacity of the bounded overlay-to-chat ingress channel.
pub(crate) const CHAT_INGRESS_CAPACITY: usize = 256;

/// Authenticated overlay chat datagram queued for the chat worker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverlayChatDatagram {
    pub from_node_id: String,
    pub payload: Vec<u8>,
}

/// Wrap an inner chat frame in the overlay `"chat"` NetMessage envelope.
pub fn encode_chat_netmessage(frame: &[u8]) -> Vec<u8> {
    super::overlay::encode_overlay_message(&NetMessage::new("chat", frame.to_vec()))
}

/// Unwrap an inner chat frame from an overlay `"chat"` NetMessage envelope.
pub fn decode_chat_netmessage(bytes: &[u8]) -> Option<Vec<u8>> {
    let message = super::overlay::decode_overlay_message(bytes).ok()?;
    is_chat_command(&message).then_some(message.payload)
}

/// Overlay transport handle exposed to the chat worker.
#[derive(Clone)]
pub struct ChatOverlay {
    overlay: Overlay,
    node_id: String,
}

impl ChatOverlay {
    pub fn new(overlay: Overlay) -> Self {
        let node_id = overlay.keypair.node_id();
        Self { overlay, node_id }
    }

    pub fn node_id(&self) -> &str {
        &self.node_id
    }

    pub fn endpoint(&self) -> Option<SocketAddr> {
        self.overlay.our_endpoint().map(|endpoint| endpoint.addr)
    }

    pub async fn connect(&self, node_id: &str, endpoint: SocketAddr) -> Result<()> {
        let endpoint = Endpoint::new(node_id.to_string(), endpoint);
        self.connect_endpoint(&endpoint).await
    }

    pub async fn connect_endpoint(&self, endpoint: &Endpoint) -> Result<()> {
        self.overlay
            .connect(endpoint)
            .await
            .map_err(|error| NodeError::Chain(format!("Overlay connect failed: {error}")))
    }

    pub async fn send(&self, node_id: &str, payload: &[u8]) -> Result<()> {
        self.overlay
            .send(node_id, payload)
            .await
            .map_err(|error| NodeError::Chain(format!("Overlay send failed: {error}")))
    }

    pub async fn is_connected(&self, node_id: &str) -> bool {
        self.overlay.is_connected(node_id).await
    }

    pub async fn known_endpoint(&self, node_id: &str) -> Option<Endpoint> {
        self.overlay
            .known_endpoints()
            .await
            .into_iter()
            .find(|endpoint| endpoint.node_id == node_id)
    }

    pub async fn connect_known(&self, node_id: &str) -> Result<bool> {
        match self.known_endpoint(node_id).await {
            Some(endpoint) => {
                self.connect_endpoint(&endpoint).await?;
                Ok(true)
            }
            None => Ok(false),
        }
    }
}

/// Destination for a decoded overlay `NetMessage`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OverlayMessageRoute {
    Chat,
    Chain,
}

fn is_chat_command(msg: &NetMessage) -> bool {
    msg.command == *b"chat\0\0\0\0\0\0\0\0"
}

pub(crate) async fn route_overlay_message(
    msg: NetMessage,
    from_node_id: String,
    chat_tx: Option<&mpsc::Sender<OverlayChatDatagram>>,
    chain_tx: &mpsc::Sender<OverlayIngress>,
) -> OverlayMessageRoute {
    if is_chat_command(&msg) {
        if msg.payload.len() > MAX_CHAT_FRAME {
            tracing::debug!(
                peer = %from_node_id,
                bytes = msg.payload.len(),
                "Dropping oversize overlay chat frame"
            );
            return OverlayMessageRoute::Chat;
        }
        let Some(chat_tx) = chat_tx else {
            tracing::debug!(
                peer = %from_node_id,
                "Dropping overlay chat frame: chat ingress is not enabled"
            );
            return OverlayMessageRoute::Chat;
        };
        let datagram = OverlayChatDatagram {
            from_node_id,
            payload: msg.payload,
        };
        match chat_tx.try_send(datagram) {
            Ok(()) => {}
            Err(mpsc::error::TrySendError::Full(_)) => {
                tracing::debug!("Dropping overlay chat frame: chat ingress queue is full");
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {
                tracing::debug!("Dropping overlay chat frame: chat ingress channel closed");
            }
        }
        OverlayMessageRoute::Chat
    } else {
        if chain_tx
            .send(OverlayIngress::Message {
                node_id: from_node_id,
                msg,
            })
            .await
            .is_err()
        {
            tracing::debug!("Overlay ingress channel closed");
        }
        OverlayMessageRoute::Chain
    }
}
