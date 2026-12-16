//! Encrypted peer-to-peer chat identity, contact records, and local storage.

pub mod contact;
pub mod engine;
pub mod error;
pub mod identity;
pub mod model;
pub mod noise;
pub mod proof;
pub mod reassembly;
pub mod service;
pub mod session;
pub mod store;
pub mod structured;
pub mod wire;

pub use contact::{
    invitation_digest, parse_contact_qr, ContactRecord, VerifiedContact, CLOCK_SKEW_SECS,
    CONTACT_DOMAIN, CONTACT_QR_PREFIX, INVITATION_TTL_SECS, MAX_QR_LEN,
};
pub use engine::{
    ChatDatagram, ChatEngine, ChatEngineOutput, ChatEvent, ChatPeerEndpoint, EngineStats,
    MAX_BYTES_PER_MINUTE_GLOBAL, MAX_BYTES_PER_MINUTE_PER_PEER, MAX_FRAMES_PER_MINUTE_GLOBAL,
    MAX_FRAMES_PER_MINUTE_PER_PEER, MAX_HANDSHAKES_PER_MINUTE_GLOBAL,
    MAX_HANDSHAKES_PER_MINUTE_PER_PEER,
};
pub use error::{ChatError, Result};
pub use identity::{ChatIdentity, ChatNetwork, ChatSecrets, MAX_ALIAS_BYTES};
pub use model::{
    BlockedIdentity, ChatContact, ChatState, DeliveryState, Direction, Invitation, SeenMessageId,
    SeenProof, StoredMessage, CHAT_STATE_VERSION, MAX_BLOCKS, MAX_CONTACTS,
    MAX_MESSAGES_PER_CONTACT, MAX_SEEN_PER_CONTACT, MAX_SEEN_PROOFS_PER_CONTACT,
    MAX_SEEN_PROOFS_TOTAL, MAX_SEEN_TOTAL, MAX_STORED_BODY_BYTES, MAX_TOTAL_MESSAGES,
    SEEN_RETENTION_SECS,
};
pub use noise::{validate_x25519_public, Handshake};
pub use proof::{
    address_proof_message, validate_address_proof_window, ChatProofPayload, VerifiedAddressProof,
    ADDRESS_PROOF_MAX_TTL_SECS, CHAT_PROOF_VERSION,
};
pub use reassembly::{Reassembler, ReassemblyOutcome};
pub use service::{
    is_global_endpoint, ChatContactView, ChatPeer, ChatProfile, ChatRoute, ChatService,
    IncomingMessageOutcome, IncomingRequestOutcome, MAX_MESSAGES_PER_MINUTE_PER_CONTACT,
    MAX_PENDING_REQUESTS,
};
pub use session::{ReplayWindow, Session};
pub use store::{existing_profiles, ChatStore};
pub use structured::{
    MagnetCard, StructuredMessage, ThreadFilter, ThreadRef, ThreadSummary, CHAT_STRUCTURED_VERSION,
    MAX_MAGNET_NAME_BYTES, MAX_MAGNET_URI_BYTES, MAX_THREAD_LABEL_BYTES, MAX_TRADE_REFERENCE_BYTES,
};
pub use wire::{
    ChatIdentityAssertion, HandshakePayload, OuterFrame, TransportFrame, TransportKind,
    CHAT_WIRE_VERSION, FLAG_STRUCTURED, MAX_CHAT_DATAGRAM, MAX_CHAT_FRAME, MAX_CLOCK_SKEW_SECS,
    MAX_FRAGMENTS, MAX_FRAGMENT_BODY, MAX_IDENTITY_TTL_SECS, MAX_MESSAGE_BODY,
};
