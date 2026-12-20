//! Peer lifecycle and overlay ingress handling.
//!
//! Extracted from `node/mod.rs`: the `PeerEvent` dispatcher (handshake,
//! message routing, disconnect cleanup) and the authenticated overlay ingress
//! path that bridges overlay sessions into the same P2P command pipeline.

use std::net::SocketAddr;
use tokio::sync::mpsc;
use vtorrent_p2p::{
    compact::CompactBlockPeerState,
    message::{
        encode_for_peer, encode_v2, is_v2_peer, NetMessage, OverlayAddrMsg, SendCmpctMsg,
        VersionMsg, PROTOCOL_VERSION,
    },
    peer::{PeerCommand, PeerEvent},
    peer_manager::PeerManager,
};

use crate::{
    error::{NodeError, Result},
    events::NodeEvent,
};

use super::{
    overlay::{encode_overlay_message, overlay_peer_addr},
    Node, OverlayIngress,
};

/// Whether a completed handshake should trigger a tip reconciliation.
///
/// Height alone cannot distinguish two equal-height peers: after a partition
/// both sides can be at the same height on different tips. Asking for headers
/// at equal height makes the peer return its divergent branch, which then
/// reaches the fork-choice rule.
fn should_reconcile_tips(peer_height: u32, our_height: u32) -> bool {
    peer_height >= our_height
}

impl Node {
    /// Share our overlay endpoint and a few fresh peers with a connected peer.
    pub(crate) async fn send_overlay_addrs(&self, peer_addr: SocketAddr) {
        let Some(overlay) = self.overlay.as_ref() else {
            return;
        };
        let Some(our) = overlay.our_endpoint() else {
            return;
        };
        let mut endpoints = vec![our.to_wire()];
        for endpoint in overlay
            .known_endpoints()
            .await
            .into_iter()
            .take(OverlayAddrMsg::MAX_ENDPOINTS - 1)
        {
            if endpoint.node_id != our.node_id {
                endpoints.push(endpoint.to_wire());
            }
        }
        let message = OverlayAddrMsg { endpoints };
        let peer_version = self
            .peer_versions
            .get(&peer_addr)
            .copied()
            .unwrap_or(PROTOCOL_VERSION);
        let payload = encode_for_peer(&message, peer_version);
        let _ = self
            .peer_manager
            .send_to(peer_addr, NetMessage::new("overlayaddr", payload))
            .await;
    }

    /// Handle a peer lifecycle event: handshake, message, or disconnect.
    pub(crate) async fn handle_peer_event(&mut self, event: PeerEvent) -> Result<()> {
        match event {
            PeerEvent::HandshakeComplete { peer_addr, version } => {
                if version.version != PROTOCOL_VERSION {
                    tracing::warn!(
                        "Disconnecting peer {} with incompatible protocol version {}",
                        peer_addr,
                        version.version
                    );
                    self.peer_manager.disconnect(peer_addr).await;
                    return Ok(());
                }
                // Cap the user agent: it is an unbounded peer-supplied string
                // that gets stored and logged per peer.
                let user_agent: String = version.user_agent.chars().take(128).collect();
                tracing::info!(
                    "Peer {} handshake complete: {} (height {}) v{}",
                    peer_addr,
                    user_agent,
                    version.start_height,
                    version.version
                );
                // Track the exact version accepted by the hard-boundary handshake.
                self.peer_versions.insert(peer_addr, version.version);
                self.emit(NodeEvent::PeerConnected {
                    addr: peer_addr,
                    user_agent,
                    version: version.version,
                    height: version.start_height,
                });
                // Negotiate compact block relay (BIP-152)
                // We use low-bandwidth mode (0) by default; high-bandwidth (1) is for the 3 fastest peers
                let sendcmpct_payload = if is_v2_peer(version.version) {
                    encode_v2(&SendCmpctMsg {
                        high_bandwidth: false,
                        version: 1,
                    })
                    .unwrap_or_default()
                } else {
                    match serde_json::to_vec(&SendCmpctMsg {
                        high_bandwidth: false,
                        version: 1,
                    }) {
                        Ok(p) => p,
                        Err(e) => {
                            tracing::warn!("Failed to serialize sendcmpct: {}", e);
                            return Ok(());
                        }
                    }
                };
                self.peer_manager
                    .send_to(peer_addr, NetMessage::new("sendcmpct", sendcmpct_payload))
                    .await;
                // Track compact block state for this peer
                self.compact_peers
                    .insert(peer_addr, CompactBlockPeerState::default());
                self.send_overlay_addrs(peer_addr).await;
                // Ask peer for blocks if they are ahead of us
                let (our_height, locator) = {
                    let chain = self.chain.lock().await;
                    (
                        chain.best_height(),
                        crate::node::p2p::build_block_locator(&chain),
                    )
                };
                if should_reconcile_tips(version.start_height, our_height) {
                    let msg_payload = vtorrent_p2p::message::GetHeadersMsg {
                        version: PROTOCOL_VERSION,
                        block_locator_hashes: locator,
                        hash_stop: [0u8; 32],
                    };
                    let payload = if is_v2_peer(version.version) {
                        encode_v2(&msg_payload).unwrap_or_default()
                    } else {
                        serde_json::to_vec(&msg_payload).unwrap_or_default()
                    };
                    let msg = NetMessage::new("getheaders", payload);
                    self.peer_manager.send_to(peer_addr, msg).await;
                }

                // Immediately request peer's address list (PEX bootstrap)
                if self.peer_manager.should_getaddr() {
                    let getaddr = PeerManager::build_getaddr();
                    self.peer_manager.send_to(peer_addr, getaddr).await;
                    self.peer_manager.record_getaddr();
                }
            }

            PeerEvent::Message { peer_addr, msg } => {
                self.handle_message(peer_addr, msg).await?;
            }

            PeerEvent::Disconnected { peer_addr } => {
                tracing::info!("Peer {} disconnected", peer_addr);
                self.emit(NodeEvent::PeerDisconnected { addr: peer_addr });
                // Clean up per-peer state
                self.compact_peers.remove(&peer_addr);
                self.peer_fee_filters.remove(&peer_addr);
                self.peer_ping_nonces.remove(&peer_addr);
                self.peer_msg_counts.remove(&peer_addr);
                self.peer_data_msg_counts.remove(&peer_addr);
                self.peer_overlay_addr_counts.remove(&peer_addr);
                self.peer_versions.remove(&peer_addr);
                self.peer_served_bytes
                    .remove(&crate::node::handler::egress_budget_key(peer_addr));
            }
        }
        Ok(())
    }

    /// Handle an authenticated overlay event through the same P2P command path
    /// used for TCP peers. Overlay sessions retain their own encryption and send
    /// bridge, while protocol semantics stay centralized in `handle_message`.
    pub(crate) async fn handle_overlay_ingress(&mut self, ingress: OverlayIngress) -> Result<()> {
        match ingress {
            OverlayIngress::PeerConnected { node_id } => {
                let peer_addr = overlay_peer_addr(&node_id)?;
                let overlay = self.overlay.clone().ok_or_else(|| {
                    NodeError::Chain("Received overlay peer event before overlay startup".into())
                })?;
                let known = self.overlay_peers.get(&peer_addr);
                if known.is_some_and(|id| *id != node_id) {
                    return Err(NodeError::Chain("Overlay peer address collision".into()));
                }
                if self.peer_manager.is_banned(peer_addr).await
                    || (known.is_some()
                        && !self.peer_manager.connected_peers().contains(&peer_addr))
                {
                    self.remove_overlay_peer(peer_addr);
                    return Ok(());
                }
                if known.is_some() {
                    self.peer_manager.remove_virtual_peer(peer_addr);
                    self.reset_overlay_handshake(peer_addr);
                }
                let (cmd_tx, mut cmd_rx) = mpsc::channel(64);
                self.peer_manager
                    .register_virtual_peer(
                        peer_addr,
                        format!("/vTorrent-overlay:{}/", &node_id[..8]),
                        cmd_tx,
                    )
                    .map_err(|e| {
                        NodeError::Chain(format!("Overlay peer registration failed: {}", e))
                    })?;
                let relay_node_id = node_id.clone();
                self.overlay_peers.insert(peer_addr, node_id);

                tokio::spawn(async move {
                    while let Some(command) = cmd_rx.recv().await {
                        if cmd_rx.is_closed() {
                            break;
                        }
                        match command {
                            PeerCommand::Send(msg) => {
                                let packet = encode_overlay_message(&msg);
                                if let Err(e) = overlay.send(&relay_node_id, &packet).await {
                                    tracing::debug!(peer = %relay_node_id, "Overlay send failed: {}", e);
                                    break;
                                }
                            }
                            PeerCommand::Disconnect => break,
                        }
                    }
                });

                let best_height = {
                    let chain = self.chain.lock().await;
                    chain.best_height()
                };
                let version = VersionMsg::new(best_height, &self.config.listen_addr);
                let payload = serde_json::to_vec(&version).map_err(|e| {
                    NodeError::Chain(format!("Overlay version serialization failed: {}", e))
                })?;
                self.peer_manager
                    .send_to(peer_addr, NetMessage::new("version", payload))
                    .await;
            }
            OverlayIngress::PeerDisconnected { node_id } => {
                if let Some(peer_addr) = self
                    .overlay_peers
                    .iter()
                    .find_map(|(addr, known_id)| (known_id == &node_id).then_some(*addr))
                {
                    self.remove_overlay_peer(peer_addr);
                }
            }
            OverlayIngress::Message { node_id, msg } => {
                let peer_addr = overlay_peer_addr(&node_id)?;
                if self.overlay_peers.get(&peer_addr) != Some(&node_id) {
                    tracing::debug!(peer = %node_id, "Ignoring message from unknown overlay peer");
                    return Ok(());
                }

                match msg.command_str() {
                    "version" => {
                        let version: VersionMsg =
                            vtorrent_p2p::message::decode_v2::<VersionMsg>(&msg.payload)
                                .or_else(|_| serde_json::from_slice(&msg.payload))
                                .map_err(|e| {
                                    NodeError::Chain(format!(
                                        "Invalid overlay version message: {}",
                                        e
                                    ))
                                })?;
                        self.peer_manager
                            .send_to(peer_addr, NetMessage::new("verack", Vec::new()))
                            .await;
                        if !self.overlay_handshaken.contains(&peer_addr) {
                            self.handle_peer_event(PeerEvent::HandshakeComplete {
                                peer_addr,
                                version,
                            })
                            .await?;
                            if self.peer_versions.contains_key(&peer_addr) {
                                self.overlay_handshaken.insert(peer_addr);
                            }
                        }
                    }
                    "verack" => {
                        tracing::trace!(peer = %node_id, "Overlay peer acknowledged version");
                    }
                    _ if !self.overlay_handshaken.contains(&peer_addr) => {
                        tracing::debug!(peer = %node_id, command = msg.command_str(), "Ignoring pre-handshake overlay message");
                    }
                    _ => self.handle_message(peer_addr, msg).await?,
                }
            }
        }
        Ok(())
    }

    fn remove_overlay_peer(&mut self, peer_addr: SocketAddr) {
        if self.overlay_peers.remove(&peer_addr).is_some() {
            self.peer_manager.remove_virtual_peer(peer_addr);
            self.reset_overlay_handshake(peer_addr);
            self.emit(NodeEvent::PeerDisconnected { addr: peer_addr });
        }
    }

    fn reset_overlay_handshake(&mut self, peer_addr: SocketAddr) {
        self.overlay_handshaken.remove(&peer_addr);
        self.compact_peers.remove(&peer_addr);
        self.peer_fee_filters.remove(&peer_addr);
        self.peer_ping_nonces.remove(&peer_addr);
        self.peer_versions.remove(&peer_addr);
    }
}

#[cfg(test)]
mod tests {
    use super::should_reconcile_tips;

    #[test]
    fn equal_height_peers_reconcile_tips() {
        assert!(should_reconcile_tips(10, 10));
        assert!(should_reconcile_tips(11, 10));
        assert!(!should_reconcile_tips(9, 10));
    }
}
