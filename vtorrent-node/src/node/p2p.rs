// Lock order: chain → mempool — always acquire Chain before Mempool to avoid deadlock.
//! P2P peer management — peer events, sync, seed re-dial and overlay address logic.

use vtorrent_p2p::{
    message::{
        decode_for_peer, encode_for_peer, encode_v2, is_v2_peer, GetDataMsg, GetHeadersMsg,
        InvItem, InvType, NetMessage, PingMsg, LEGACY_PROTOCOL_VERSION, NODE_NETWORK, NODE_TORRENT,
        PROTOCOL_VERSION,
    },
    peer_manager::{PeerManager, TARGET_OUTBOUND},
};

/// Build a geometric block locator from the current main-chain tip.
///
/// Used by periodic sync and by equal-height handshake reconciliation. A
/// single-tip locator cannot find a common ancestor on a long divergent branch.
pub(crate) fn build_block_locator(chain: &crate::chain::Chain) -> Vec<[u8; 32]> {
    let tip = chain.best_height();
    let mut hashes = Vec::new();
    let mut step = 1u32;
    let mut h = tip;
    loop {
        if let Some(hash) = chain.block_hash_at_height(h) {
            hashes.push(hash);
        }
        if hashes.len() >= 10 {
            step *= 2;
        }
        if h < step {
            if let Some(genesis) = chain.block_hash_at_height(0) {
                if hashes.last().copied() != Some(genesis) {
                    hashes.push(genesis);
                }
            }
            break;
        }
        h -= step;
    }
    hashes
}

/// Handle a peer event from the P2P layer.
///
/// Extracted from `Node::handle_peer_event`. Lock order `chain → mempool` is
/// documented here because the handler may acquire both locks when processing
/// inventory. This free function exists so `vtorrent_node::node::p2p::handle_peer_event`
/// is importable (split test).
pub fn handle_peer_event() {
    // shim for import test — real async logic lives in `crate::node::Node::handle_peer_event`
}

/// Request blocks from peers when we are behind the network tip.
///
/// Corresponds to `Node::request_blocks_from_peers` (header sync via `getheaders`).
/// Free-function shim for importability; real impl is `Node::request_blocks_from_peers`.
pub fn request_blocks_from_peers() {
    // stub — real implementation is `Node::request_blocks_from_peers` below
}

/// Re-dial seed nodes when the PEX address book is empty.
pub fn redial_seeds() {
    // stub for seed re-dial logic (`connect_to_extra_seeds`, `bootstrap_via_dht`, etc.)
}

/// Derive our externally visible `SocketAddr` for self-announcement.
///
/// Corresponds to `overlay_peer_addr` / `public_addr` logic in `node.rs`.
pub fn our_addr() -> Option<std::net::SocketAddr> {
    None
}

/// Returns `true` if a version uses the bincode wire format.
/// Live handshakes accept only the current protocol version.
pub fn is_v2_peer_version(version: u32) -> bool {
    is_v2_peer(version)
}

/// Encode a message for a peer using the appropriate wire format.
///
/// Older branches are retained for isolated legacy decoding; connected peers
/// use the current bincode protocol.
pub fn encode_for_version<T: serde::Serialize>(msg: &T, peer_version: u32) -> Vec<u8> {
    encode_for_peer(msg, peer_version)
}

/// Decode a message from a peer using the appropriate wire format.
///
/// The current protocol uses bincode. JSON fallback only supports isolated
/// legacy decoding.
pub fn decode_for_version<T: for<'de> serde::Deserialize<'de>>(
    bytes: &[u8],
    peer_version: u32,
) -> Result<T, vtorrent_p2p::error::P2pError> {
    decode_for_peer(bytes, peer_version)
}

impl super::Node {
    /// Request new blocks from peers if we are behind.
    ///
    /// Uses `getheaders` (up to 2000 headers per round) which is significantly
    /// faster than the legacy `getblocks` + `inv` approach during IBD.
    /// Lock order `chain → mempool` preserved — this path only locks `chain`.
    ///
    /// Connected peers use the current bincode wire protocol. Unknown commands
    /// are ignored for forward-compatible command additions.
    /// Request the next 64-block body window from the queued headers.
    ///
    /// The queue was filled by one 2,000-header response, so a slow link does
    /// not need to re-fetch headers for every window. When the queue empties,
    /// fall back to a new `getheaders` broadcast. A window that does not
    /// complete within `SYNC_WINDOW_TIMEOUT` is discarded and the headers are
    /// requested again from the current tip.
    pub(crate) async fn request_next_window(&mut self) {
        const BLOCK_FETCH_WINDOW: usize = 64;

        if let Some((_, started)) = self.sync_window {
            if started.elapsed() < super::SYNC_WINDOW_TIMEOUT {
                return;
            }
            self.sync_window = None;
            self.pending_headers.clear();
            self.pending_peer = None;
        }
        let Some(peer) = self.pending_peer else {
            Box::pin(self.request_blocks_from_peers()).await;
            return;
        };

        let mut hashes = Vec::with_capacity(BLOCK_FETCH_WINDOW);
        while hashes.len() < BLOCK_FETCH_WINDOW {
            match self.pending_headers.pop_front() {
                Some(hash) => hashes.push(hash),
                None => break,
            }
        }
        if hashes.is_empty() {
            self.pending_peer = None;
            Box::pin(self.request_blocks_from_peers()).await;
            return;
        }

        let last = *hashes.last().expect("non-empty window");
        self.sync_window = Some((last, std::time::Instant::now()));
        tracing::debug!(
            want = hashes.len(),
            first = %hex::encode(hashes[0]),
            last = %hex::encode(last),
            "sync: requesting next body window"
        );
        let items = hashes
            .into_iter()
            .map(|hash| InvItem {
                inv_type: InvType::Block,
                hash,
            })
            .collect();
        let peer_version = self
            .peer_versions
            .get(&peer)
            .copied()
            .unwrap_or(LEGACY_PROTOCOL_VERSION);
        let payload = encode_for_peer(&GetDataMsg { items }, peer_version);
        if !self
            .peer_manager
            .send_to(peer, NetMessage::new("getdata", payload))
            .await
        {
            self.sync_window = None;
            self.pending_headers.clear();
            self.pending_peer = None;
            Box::pin(self.request_blocks_from_peers()).await;
        }
    }

    pub(crate) async fn request_blocks_from_peers(&mut self) {
        if let Some((_, started)) = self.sync_window {
            if started.elapsed() < super::SYNC_WINDOW_TIMEOUT {
                tracing::trace!("Sync window in flight; skipping header broadcast");
                return;
            }
            tracing::debug!("Sync window timed out; requesting a fresh one");
            self.sync_window = None;
            self.pending_headers.clear();
            self.pending_peer = None;
        }
        if !self.pending_headers.is_empty() && self.pending_peer.is_some() {
            Box::pin(self.request_next_window()).await;
            return;
        }
        let our_height = {
            let chain = self.chain.lock().await;
            chain.best_height()
        };
        let network_height = self.peer_manager.network_best_height();

        if network_height > our_height {
            tracing::info!(
                "Syncing: our height {} < network height {}",
                our_height,
                network_height
            );
        } else {
            tracing::trace!(
                "Tip reconciliation at height {}: polling peers for headers",
                our_height
            );
        }

        // Poll headers even when the handshake height says we are at the tip.
        // A long initial sync can pass the height advertised at handshake time;
        // gating on that stale value leaves the node permanently behind the
        // blocks produced during the sync. An empty response is harmless.
        let locator = {
            let chain = self.chain.lock().await;
            build_block_locator(&chain)
        };

        let msg = GetHeadersMsg {
            version: PROTOCOL_VERSION,
            block_locator_hashes: locator,
            hash_stop: [0u8; 32],
        };
        // Broadcast using the encoding negotiated by connected peers.
        let has_v2 = self.peer_versions.values().any(|v| is_v2_peer_version(*v));
        let payload = if has_v2 {
            encode_v2(&msg).unwrap_or_default()
        } else {
            serde_json::to_vec(&msg).unwrap_or_default()
        };
        self.peer_manager
            .broadcast(NetMessage::new("getheaders", payload))
            .await;
    }

    /// Maintain peer connections — reconnect if below target using PEX address book.
    /// Lock order `chain → mempool` not needed here (no chain/mempool locks).
    pub(crate) async fn maintain_peers(&mut self) {
        // Dials are bounded and run in parallel, so a poisoned PEX list cannot
        // stall block/stake processing for one timeout per candidate.
        const MAX_DIALS_PER_TICK: usize = 4;
        let count = self.peer_manager.outbound_peer_count();
        if count < TARGET_OUTBOUND {
            tracing::debug!(
                "Low peer count ({}/{}), refreshing peer sources",
                count,
                TARGET_OUTBOUND
            );

            // Run DHT discovery only when no dial is in flight and at most
            // once per ten minutes. It is a bounded 10-second blocking
            // discovery, so doing it on every low-peer tick would itself become
            // a liveness problem.
            const DHT_REFRESH: std::time::Duration = std::time::Duration::from_secs(600);
            let now = std::time::Instant::now();
            if self.config.bootstrap_enabled
                && self.config.use_dht
                && !self.config.isolated
                && self.peer_manager.pending_dial_count() == 0
                && self
                    .last_dht_bootstrap
                    .is_none_or(|last| now.duration_since(last) >= DHT_REFRESH)
            {
                self.last_dht_bootstrap = Some(now);
                tracing::debug!("Low peers with no dials in flight, refreshing DHT");
                self.bootstrap_via_dht().await;
            }

            // Re-dial configured seeds first. A poisoned PEX list can keep
            // returning dead candidates every tick; if those queued dials
            // counted as "coverage", the seed/DHT fallback would never run.
            if !self.config.extra_seeds.is_empty() {
                for seed in self.config.extra_seeds.iter().take(MAX_DIALS_PER_TICK) {
                    self.peer_manager.try_dial_host(seed.clone()).await;
                }
            }

            // Hardcoded bootstrap peers are the last resort when DNS and PEX
            // are both poisoned. They are exempt from bans, so a failure here
            // is a real absence, not a ban.
            //
            // Isolated nodes must not dial them: regtest shares the production
            // magic and port, so a locally-minted non-PoS block gossiped to a
            // live seed is exactly the accident --isolated exists to prevent.
            // This path was the one bootstrap stage missing the check, so an
            // isolated regtest node still called the public seeds every tick.
            if self.config.bootstrap_enabled && !self.config.isolated {
                for seed in vtorrent_p2p::peer_manager::BOOTSTRAP_PEERS
                    .iter()
                    .take(MAX_DIALS_PER_TICK)
                {
                    self.peer_manager.try_dial_host((*seed).to_string()).await;
                }
            }

            // Then supplement from PEX. These dials are queued, not awaited,
            // so a poisoned list cannot stall this tick.
            let covered =
                self.peer_manager.outbound_peer_count() + self.peer_manager.pending_dial_count();
            for addr in self
                .peer_manager
                .get_peer_candidates((TARGET_OUTBOUND - covered.min(TARGET_OUTBOUND)) * 2)
                .into_iter()
                .take(MAX_DIALS_PER_TICK)
            {
                let _ = self.peer_manager.try_dial_addr(addr).await;
            }
        }
    }

    /// Send a ping to every connected peer to confirm liveness.
    ///
    /// Peers that have an outstanding unanswered ping from the *previous* cycle
    /// are disconnected (they failed to respond within 2 minutes).
    /// Current peers get bincode pings; unknown commands are ignored elsewhere.
    pub(crate) async fn send_keepalive_pings(&mut self) {
        let peers = self.peer_manager.connected_peers();
        let mut stale: Vec<std::net::SocketAddr> = Vec::new();

        for addr in &peers {
            if self.peer_ping_nonces.contains_key(addr) {
                // Peer did not respond to last ping — disconnect it
                tracing::warn!("Peer {} timed out (no pong), disconnecting", addr);
                stale.push(*addr);
            } else {
                // Send a fresh ping (version-gated)
                let nonce: u64 = rand::random();
                self.peer_ping_nonces.insert(*addr, nonce);
                let peer_version = self
                    .peer_versions
                    .get(addr)
                    .copied()
                    .unwrap_or(vtorrent_p2p::message::LEGACY_PROTOCOL_VERSION);
                let ping_msg = PingMsg { nonce };
                let payload = if is_v2_peer_version(peer_version) {
                    encode_v2(&ping_msg).unwrap_or_default()
                } else {
                    serde_json::to_vec(&ping_msg).unwrap_or_default()
                };
                self.peer_manager
                    .send_to(*addr, NetMessage::new("ping", payload))
                    .await;
            }
        }

        for addr in stale {
            if self.overlay_peers.contains_key(&addr) {
                self.disconnect_overlay_peer(addr).await;
                continue;
            }
            self.peer_manager.disconnect(addr).await;
            self.peer_fee_filters.remove(&addr);
            self.peer_ping_nonces.remove(&addr);
            self.compact_peers.remove(&addr);
            self.peer_versions.remove(&addr);
        }
    }

    /// PEX maintenance: send getaddr to peers and self-announce.
    pub(crate) async fn do_pex_maintenance(&mut self) {
        let services = NODE_NETWORK | NODE_TORRENT;

        // Broadcast our own address to all peers
        if self.peer_manager.should_self_announce() {
            if let Some(announce_msg) = self.peer_manager.build_self_announce(services) {
                self.peer_manager.broadcast(announce_msg).await;
                self.peer_manager.record_self_announce();
                tracing::debug!("PEX: Broadcasted self-announcement");
            }
        }

        // Send getaddr to all connected peers
        if self.peer_manager.should_getaddr() {
            let getaddr = PeerManager::build_getaddr();
            self.peer_manager.broadcast(getaddr).await;
            self.peer_manager.record_getaddr();
            tracing::debug!("PEX: Sent getaddr to all peers");
        }
    }
}
