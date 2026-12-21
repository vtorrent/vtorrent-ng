use std::net::SocketAddr;

use tokio::sync::mpsc;
use vtorrent_overlay::{ChatRelayOutcome, Endpoint, Overlay};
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

    pub async fn send_chat_relay(&self, node_id: &str, frame: &[u8]) -> Result<bool> {
        let outcome = self
            .overlay
            .send_chat_relay(node_id, frame)
            .await
            .map_err(|error| NodeError::Chain(format!("Overlay chat relay failed: {error}")))?;
        Ok(matches!(outcome, ChatRelayOutcome::Sent))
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

fn enqueue_chat_datagram(
    from_node_id: String,
    payload: Vec<u8>,
    chat_tx: Option<&mpsc::Sender<OverlayChatDatagram>>,
) {
    let Some(chat_tx) = chat_tx else {
        tracing::debug!(
            peer = %from_node_id,
            "Dropping overlay chat frame: chat ingress is not enabled"
        );
        return;
    };
    let datagram = OverlayChatDatagram {
        from_node_id,
        payload,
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
}

pub(crate) fn queue_relayed_chat(
    from_node_id: String,
    payload: Vec<u8>,
    chat_tx: Option<&mpsc::Sender<OverlayChatDatagram>>,
) {
    if payload.is_empty() || payload.len() > MAX_CHAT_FRAME {
        tracing::debug!("Dropping relayed chat frame: invalid length");
        return;
    }
    enqueue_chat_datagram(from_node_id, payload, chat_tx);
}

pub(crate) async fn route_overlay_message(
    msg: NetMessage,
    from_node_id: String,
    connection: vtorrent_overlay::ConnectionId,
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
        enqueue_chat_datagram(from_node_id, msg.payload, chat_tx);
        OverlayMessageRoute::Chat
    } else {
        if chain_tx
            .send(OverlayIngress::Message {
                node_id: from_node_id,
                connection,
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::node::OverlayIngress;

    #[tokio::test]
    async fn relayed_chat_routes_only_to_chat_ingress_with_source_id() {
        let (chat_tx, mut chat_rx) = mpsc::channel(CHAT_INGRESS_CAPACITY);
        let (chain_tx, mut chain_rx) = mpsc::channel::<OverlayIngress>(4);
        let source = "ab".repeat(32);
        let payload = vec![1, 2, 3, 4];

        queue_relayed_chat(source.clone(), payload.clone(), Some(&chat_tx));

        let datagram = chat_rx.try_recv().expect("relayed chat datagram queued");
        assert_eq!(datagram.from_node_id, source);
        assert_eq!(datagram.payload, payload);
        assert!(
            chain_rx.try_recv().is_err(),
            "relayed chat must not enter chain ingress"
        );
        drop(chain_tx);
    }

    #[tokio::test]
    async fn relayed_chat_drops_when_disabled_oversize_empty_or_full() {
        let source = "cd".repeat(32);

        queue_relayed_chat(source.clone(), vec![1, 2, 3], None);

        let (chat_tx, mut chat_rx) = mpsc::channel(1);
        queue_relayed_chat(source.clone(), Vec::new(), Some(&chat_tx));
        queue_relayed_chat(
            source.clone(),
            vec![0u8; MAX_CHAT_FRAME + 1],
            Some(&chat_tx),
        );
        assert!(
            chat_rx.try_recv().is_err(),
            "empty and oversize relayed frames must be dropped"
        );

        queue_relayed_chat(source.clone(), vec![7u8; MAX_CHAT_FRAME], Some(&chat_tx));
        let accepted = chat_rx
            .try_recv()
            .expect("exact max relayed frame accepted");
        assert_eq!(accepted.payload.len(), MAX_CHAT_FRAME);

        let filler = vec![1u8, 2];
        queue_relayed_chat(source.clone(), filler.clone(), Some(&chat_tx));
        queue_relayed_chat(source.clone(), vec![0xaa, 0xbb], Some(&chat_tx));
        let queued = chat_rx.try_recv().expect("filler queued");
        assert_eq!(queued.payload, filler);
        assert!(
            chat_rx.try_recv().is_err(),
            "overflowing relayed frame must be dropped without panicking"
        );

        let (closed_tx, closed_rx) = mpsc::channel::<OverlayChatDatagram>(1);
        drop(closed_rx);
        queue_relayed_chat(source, vec![9], Some(&closed_tx));
    }

    #[tokio::test]
    async fn direct_chat_netmessage_routing_still_works() {
        let (chat_tx, mut chat_rx) = mpsc::channel(4);
        let (chain_tx, mut chain_rx) = mpsc::channel(4);
        let peer = "ef".repeat(32);

        let route = route_overlay_message(
            NetMessage::new("chat", vec![5, 6, 7]),
            peer.clone(),
            vtorrent_overlay::ConnectionId::fresh(),
            Some(&chat_tx),
            &chain_tx,
        )
        .await;
        assert_eq!(route, OverlayMessageRoute::Chat);
        let datagram = chat_rx.try_recv().expect("direct chat datagram queued");
        assert_eq!(datagram.from_node_id, peer);
        assert_eq!(datagram.payload, vec![5, 6, 7]);
        assert!(chain_rx.try_recv().is_err());
    }
}
