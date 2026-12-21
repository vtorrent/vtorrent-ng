/// vtorrent-overlay — Lightweight NAT traversal overlay for vTorrent nodes
///
/// Architecture:
/// ┌─────────────────────────────────────────────────────────────────────┐
/// │  Application layer  (vtorrent-node / vtorrent-daemon)               │
/// ├─────────────────────────────────────────────────────────────────────┤
/// │  Overlay layer      (this crate)                                    │
/// │  ┌──────────┐  ┌──────────────┐  ┌──────────────┐  ┌────────────┐ │
/// │  │  STUN    │  │  Hole punch  │  │  Rendezvous  │  │  Relay     │ │
/// │  │  (ext IP)│  │  (NAT bypass)│  │  (DHT/PEX)   │  │  (fallback)│ │
/// │  └──────────┘  └──────────────┘  └──────────────┘  └────────────┘ │
/// │  ┌──────────────────────────────────────────────────────────────┐  │
/// │  │  Encrypted transport  (X25519 + ChaCha20-Poly1305)           │  │
/// │  └──────────────────────────────────────────────────────────────┘  │
/// └─────────────────────────────────────────────────────────────────────┘
///
/// Key properties:
/// - Zero central infrastructure required
/// - Works through NAT, CGNAT, and most firewalls
/// - End-to-end encrypted (hybrid X25519 + ML-KEM-768 + ChaCha20, pure Rust)
/// - Falls back to TCP relay through a mutual peer when UDP is blocked
/// - Node identity is a Curve25519 public key (32 bytes)
pub mod crypto;
pub mod endpoint;
pub mod error;
pub mod holepunch;
pub mod overlay;
pub mod relay;
pub mod rendezvous;
pub mod stun;

pub use endpoint::Endpoint;
pub use error::OverlayError;
pub use holepunch::ConnectionId;
pub use overlay::{Overlay, OverlayConfig, OverlayEvent};
pub use relay::{
    ChatRelayOutcome, CHAT_RELAY_BYTES_GLOBAL_PER_MINUTE, CHAT_RELAY_BYTES_PER_PEER_PER_MINUTE,
    CHAT_RELAY_FRAMES_GLOBAL_PER_MINUTE, CHAT_RELAY_FRAMES_PER_PEER_PER_MINUTE,
    CHAT_RELAY_MAX_CANDIDATES, CHAT_RELAY_MAX_ROUTES, CHAT_RELAY_ROUTE_TTL_SECS,
    MAX_CHAT_RELAY_FRAME, MAX_CHAT_RELAY_PACKET, TAG_CHAT_RELAY_DECLINE, TAG_CHAT_RELAY_FORWARD,
    TAG_CHAT_RELAY_REQUEST,
};
