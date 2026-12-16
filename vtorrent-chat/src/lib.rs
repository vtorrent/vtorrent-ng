//! Encrypted peer-to-peer chat identity, contact records, and local storage.

pub mod contact;
pub mod error;
pub mod identity;
pub mod model;
pub mod noise;
pub mod service;
pub mod session;
pub mod store;

pub use contact::{
    parse_contact_qr, ContactRecord, VerifiedContact, CLOCK_SKEW_SECS, CONTACT_DOMAIN,
    CONTACT_QR_PREFIX, INVITATION_TTL_SECS, MAX_QR_LEN,
};
pub use error::{ChatError, Result};
pub use identity::{ChatIdentity, ChatNetwork, ChatSecrets, MAX_ALIAS_BYTES};
pub use model::{
    BlockedIdentity, ChatContact, ChatState, Invitation, CHAT_STATE_VERSION, MAX_BLOCKS,
    MAX_CONTACTS,
};
pub use noise::{validate_x25519_public, Handshake};
pub use service::{ChatProfile, ChatService};
pub use session::{ReplayWindow, Session};
pub use store::{existing_profiles, ChatStore};
