use super::Node;
use crate::node::overlay_discovery::{OverlayCandidate, OverlayCandidateSource};
use vtorrent_overlay::Endpoint;
use vtorrent_p2p::dht::{
    discover_overlay_peers_via_github, discover_peers_via_doh, discover_peers_via_github,
    DhtBootstrap, NodeId,
};
use vtorrent_p2p::peer_manager::{DialSource, DEFAULT_PORT, TARGET_OUTBOUND};

pub(crate) async fn bootstrap_via_dht(node: &mut Node) {
    tracing::info!("Starting parallel DHT + Cloudflare DoH bootstrap...");

    let port = node
        .config
        .listen_addr
        .split(':')
        .next_back()
        .and_then(|p| p.parse::<u16>().ok())
        .unwrap_or(DEFAULT_PORT);

    let dht_task = tokio::task::spawn_blocking(move || {
        let dht = DhtBootstrap::new();
        dht.discover_peers()
    });

    let doh_task = tokio::task::spawn_blocking(move || discover_peers_via_doh(port));

    let (dht_peers, doh_peers) = tokio::join!(dht_task, doh_task);

    let dht_peers = dht_peers.unwrap_or_default();
    let doh_peers = doh_peers.unwrap_or_default();

    tracing::info!(
        "Bootstrap complete: DHT={} candidates, DoH={} candidates",
        dht_peers.len(),
        doh_peers.len()
    );

    if !dht_peers.is_empty() {
        node.peer_manager.add_dht_peers(dht_peers);
    }
    if !doh_peers.is_empty() {
        node.peer_manager.add_dht_peers(doh_peers);
    }

    if node.peer_manager.addr_book.is_empty() {
        tracing::warn!("Both DHT and DoH bootstrap returned no peers");
        return;
    }

    let candidates = node.peer_manager.get_peer_candidates(TARGET_OUTBOUND);
    for addr in candidates {
        tracing::info!("Bootstrap: Connecting to peer candidate {}", addr);
        let _ = node
            .peer_manager
            .try_dial_addr_with_source(addr, DialSource::Trusted)
            .await;
    }
}

pub(crate) async fn dht_announce(node: &Node) {
    let port = node
        .config
        .listen_addr
        .split(':')
        .next_back()
        .and_then(|p| p.parse::<u16>().ok())
        .unwrap_or(DEFAULT_PORT);

    let dht = DhtBootstrap::new();
    tokio::task::spawn_blocking(move || {
        dht.announce(port);
    });
}

pub(crate) async fn connect_to_extra_seeds(node: &mut Node) {
    for seed in node.config.extra_seeds.clone() {
        tracing::info!("Connecting to extra seed: {}", seed);
        node.peer_manager.try_dial_host(seed).await;
    }
}

pub(crate) async fn bootstrap_via_github(node: &mut Node) {
    let port = node
        .config
        .listen_addr
        .split(':')
        .next_back()
        .and_then(|p| p.parse::<u16>().ok())
        .unwrap_or(DEFAULT_PORT);

    let peers = tokio::task::spawn_blocking(move || discover_peers_via_github(port))
        .await
        .unwrap_or_else(|e| {
            tracing::warn!("GitHub bootstrap task failed: {}", e);
            Vec::new()
        });

    if peers.is_empty() {
        tracing::debug!("GitHub bootstrap: no peers returned");
        return;
    }

    tracing::info!("GitHub bootstrap: {} peer candidates found", peers.len());
    node.peer_manager.add_dht_peers(peers);

    let candidates = node.peer_manager.get_peer_candidates(TARGET_OUTBOUND);
    for addr in candidates {
        tracing::info!("GitHub: Connecting to peer candidate {}", addr);
        let _ = node
            .peer_manager
            .try_dial_addr_with_source(addr, DialSource::Trusted)
            .await;
    }
}

pub(crate) async fn connect_to_dns_seeds(node: &mut Node) {
    use vtorrent_p2p::peer_manager::DNS_SEEDS;
    let seeds: Vec<String> = DNS_SEEDS
        .iter()
        .map(|s| format!("{}:{}", s, DEFAULT_PORT))
        .collect();

    for seed in seeds {
        tracing::info!("Connecting to DNS seed (fallback): {}", seed);
        node.peer_manager.try_dial_host(seed).await;
    }
}

fn enqueue_overlay_candidate(
    tx: &tokio::sync::mpsc::Sender<OverlayCandidate>,
    candidate: OverlayCandidate,
) {
    let _ = tx.try_send(candidate);
}

/// Fetch overlay seed lines and enqueue them when a node ID is present.
pub(crate) async fn bootstrap_overlay_via_github(
    tx: &tokio::sync::mpsc::Sender<OverlayCandidate>,
    allow_private: bool,
) {
    let peers = tokio::task::spawn_blocking(discover_overlay_peers_via_github)
        .await
        .unwrap_or_else(|error| {
            tracing::warn!("Overlay GitHub bootstrap task failed: {}", error);
            Vec::new()
        });
    for (addr, node_id) in peers.into_iter().take(64) {
        if !allow_private && !vtorrent_overlay::endpoint::is_public_addr(addr) {
            continue;
        }
        let endpoint = Endpoint::new(node_id, addr);
        enqueue_overlay_candidate(
            tx,
            OverlayCandidate {
                addr: endpoint.addr,
                endpoint: Some(endpoint),
                source: OverlayCandidateSource::Github,
            },
        );
    }
}

/// Announce the overlay UDP port under the overlay DHT info-hash.
pub(crate) async fn overlay_dht_announce(overlay: &vtorrent_overlay::Overlay) {
    let Some(port) = overlay.our_endpoint().map(|endpoint| endpoint.addr.port()) else {
        return;
    };
    tokio::task::spawn_blocking(move || {
        let dht = DhtBootstrap::with_infohash(NodeId::overlay_infohash());
        dht.announce_for(&NodeId::overlay_infohash(), port);
    });
}

/// Query the overlay DHT info-hash and enqueue unknown-address candidates.
pub(crate) async fn overlay_dht_discover(
    tx: &tokio::sync::mpsc::Sender<OverlayCandidate>,
    allow_private: bool,
) {
    let peers = tokio::task::spawn_blocking(|| {
        let dht = DhtBootstrap::with_infohash(NodeId::overlay_infohash());
        dht.discover_peers_for(&NodeId::overlay_infohash())
    })
    .await
    .unwrap_or_else(|error| {
        tracing::warn!("Overlay DHT discovery task failed: {}", error);
        Vec::new()
    });
    for addr in peers.into_iter().take(8) {
        if !allow_private && !vtorrent_overlay::endpoint::is_public_addr(addr) {
            continue;
        }
        enqueue_overlay_candidate(
            tx,
            OverlayCandidate {
                endpoint: None,
                addr,
                source: OverlayCandidateSource::Dht,
            },
        );
    }
}
