//! Encrypted peer-to-peer chat identity, contact records, and local storage.

pub mod contact;
pub mod error;
pub mod identity;

pub use contact::{
    parse_contact_qr, ContactRecord, VerifiedContact, CLOCK_SKEW_SECS, CONTACT_DOMAIN,
    CONTACT_QR_PREFIX, INVITATION_TTL_SECS, MAX_QR_LEN,
};
pub use error::{ChatError, Result};
pub use identity::{ChatIdentity, ChatNetwork, ChatSecrets, MAX_ALIAS_BYTES};
