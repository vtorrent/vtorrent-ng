//! Outgoing overlay endpoint discovery and connect scheduling.

use std::net::SocketAddr;

use vtorrent_overlay::Endpoint;

#[allow(dead_code)] // consumed by the Task 4 scheduler
/// Where a candidate endpoint came from. Higher ranks may not be overwritten
/// by lower-ranked sources.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum OverlayCandidateSource {
    Dht = 0,
    Pex = 1,
    Github = 2,
    Manual = 3,
}

/// A discovered overlay endpoint. `endpoint` is `None` for a DHT address whose
/// node ID is learned during the handshake.
#[allow(dead_code)] // consumed by the Task 4 scheduler
#[derive(Debug, Clone)]
pub(crate) struct OverlayCandidate {
    pub endpoint: Option<Endpoint>,
    pub addr: SocketAddr,
    pub source: OverlayCandidateSource,
}
