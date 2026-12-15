use std::collections::HashSet;
use std::fmt;
use std::net::SocketAddr;

use serde::{Deserialize, Serialize};

use crate::contact::INVITATION_TTL_SECS;
use crate::error::{ChatError, Result};
use crate::identity::MAX_ALIAS_BYTES;

/// Current on-disk chat state version.
pub const CHAT_STATE_VERSION: u32 = 1;
/// Maximum saved contacts per profile.
pub const MAX_CONTACTS: usize = 500;
/// Maximum blocked identities per profile.
pub const MAX_BLOCKS: usize = 1_000;

/// A pending or active contact invitation issued by this profile.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Invitation {
    /// Hex-encoded 32-byte invitation token.
    pub token: String,
    pub issued_at: u64,
    pub expires_at: u64,
}

impl fmt::Debug for Invitation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Invitation")
            .field("token", &"[REDACTED]")
            .field("issued_at", &self.issued_at)
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

/// A locally saved chat contact.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ChatContact {
    /// Hex-encoded compressed secp256k1 signing key.
    pub signing_key: String,
    /// Hex-encoded X25519 Noise key.
    pub noise_key: String,
    /// Optional hex-encoded overlay node identifier.
    pub overlay_node_id: Option<String>,
    /// Optional `ip:port` endpoint shared by the contact.
    pub endpoint: Option<String>,
    /// Local display name. Never sent to the contact.
    pub alias: Option<String>,
    /// Digest of the invitation used to add this contact.
    pub invitation_digest: String,
    pub added_at: u64,
}

/// A blocked chat identity.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct BlockedIdentity {
    /// Hex-encoded compressed secp256k1 signing key.
    pub signing_key: String,
    pub blocked_at: u64,
}

/// Encrypted chat profile state.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ChatState {
    pub version: u32,
    pub enabled: bool,
    pub profile_id: String,
    pub invitation: Option<Invitation>,
    pub contacts: Vec<ChatContact>,
    pub blocks: Vec<BlockedIdentity>,
    pub created_at: u64,
    pub updated_at: u64,
}

impl fmt::Debug for ChatState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChatState")
            .field("version", &self.version)
            .field("enabled", &self.enabled)
            .field("profile_id", &self.profile_id)
            .field(
                "invitation",
                &self.invitation.as_ref().map(|_| "[REDACTED]"),
            )
            .field("contacts", &self.contacts)
            .field("blocks", &self.blocks)
            .field("created_at", &self.created_at)
            .field("updated_at", &self.updated_at)
            .finish()
    }
}

impl ChatState {
    /// Create an empty, disabled profile.
    pub fn new(profile_id: &str, now: u64) -> Self {
        Self {
            version: CHAT_STATE_VERSION,
            enabled: false,
            profile_id: profile_id.to_string(),
            invitation: None,
            contacts: Vec::new(),
            blocks: Vec::new(),
            created_at: now,
            updated_at: now,
        }
    }

    /// Update the modification timestamp.
    pub fn touch(&mut self, now: u64) {
        self.updated_at = now;
    }

    /// Validate the state before saving or after loading.
    pub fn validate(&self) -> Result<()> {
        if self.version != CHAT_STATE_VERSION {
            return Err(ChatError::Corrupt(format!(
                "unsupported chat state version {}",
                self.version
            )));
        }
        validate_hex::<16>(&self.profile_id, "profile id")?;
        if let Some(invitation) = &self.invitation {
            validate_hex::<32>(&invitation.token, "invitation token")?;
            if invitation.expires_at <= invitation.issued_at
                || invitation.expires_at - invitation.issued_at > INVITATION_TTL_SECS
            {
                return Err(ChatError::Corrupt("invalid invitation lifetime".into()));
            }
        }
        if self.contacts.len() > MAX_CONTACTS {
            return Err(ChatError::LimitReached);
        }
        if self.blocks.len() > MAX_BLOCKS {
            return Err(ChatError::LimitReached);
        }
        let mut contact_keys = HashSet::with_capacity(self.contacts.len());
        for contact in &self.contacts {
            validate_hex::<33>(&contact.signing_key, "contact signing key")?;
            validate_hex::<32>(&contact.noise_key, "contact Noise key")?;
            if let Some(overlay) = &contact.overlay_node_id {
                validate_hex::<32>(overlay, "contact overlay node id")?;
            }
            if let Some(endpoint) = &contact.endpoint {
                endpoint
                    .parse::<SocketAddr>()
                    .map_err(|_| ChatError::Corrupt("invalid contact endpoint".into()))?;
            }
            validate_alias(contact.alias.as_deref())?;
            validate_hex::<32>(&contact.invitation_digest, "invitation digest")?;
            if !contact_keys.insert(contact.signing_key.as_str()) {
                return Err(ChatError::Corrupt("duplicate contact key".into()));
            }
        }
        let mut block_keys = HashSet::with_capacity(self.blocks.len());
        for block in &self.blocks {
            validate_hex::<33>(&block.signing_key, "blocked signing key")?;
            if !block_keys.insert(block.signing_key.as_str()) {
                return Err(ChatError::Corrupt("duplicate blocked key".into()));
            }
            if contact_keys.contains(block.signing_key.as_str()) {
                return Err(ChatError::Corrupt(
                    "identity is both a contact and a block".into(),
                ));
            }
        }
        Ok(())
    }
}

/// Validate a local contact alias.
pub fn validate_alias(alias: Option<&str>) -> Result<()> {
    let Some(alias) = alias else {
        return Ok(());
    };
    if alias.len() > MAX_ALIAS_BYTES || alias.chars().any(is_unsafe_alias_char) {
        return Err(ChatError::InvalidAlias);
    }
    Ok(())
}

fn is_unsafe_alias_char(value: char) -> bool {
    value.is_control()
        || matches!(
            value,
            '\u{061C}'
                | '\u{200B}'..='\u{200F}'
                | '\u{202A}'..='\u{202E}'
                | '\u{2060}'..='\u{2069}'
                | '\u{FEFF}'
                | '\u{FFF9}'..='\u{FFFB}'
                | '\u{E0000}'..='\u{E007F}'
        )
}

fn validate_hex<const N: usize>(value: &str, label: &str) -> Result<()> {
    let bytes =
        hex::decode(value).map_err(|_| ChatError::Corrupt(format!("invalid {label}: not hex")))?;
    if bytes.len() != N {
        return Err(ChatError::Corrupt(format!("{label} must be {N} bytes")));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::tests::test_secrets;

    fn contact(signing_key: [u8; 33]) -> ChatContact {
        ChatContact {
            signing_key: hex::encode(signing_key),
            noise_key: hex::encode([0x33; 32]),
            overlay_node_id: None,
            endpoint: None,
            alias: Some("Alice".into()),
            invitation_digest: hex::encode([0x44; 32]),
            added_at: 1,
        }
    }

    #[test]
    fn new_state_is_disabled_and_empty() {
        let secrets = test_secrets();
        let state = ChatState::new(&secrets.profile_id, 42);
        assert_eq!(state.version, CHAT_STATE_VERSION);
        assert!(!state.enabled);
        assert!(state.invitation.is_none());
        assert!(state.contacts.is_empty());
        assert!(state.blocks.is_empty());
        assert_eq!(state.created_at, 42);
        state.validate().unwrap();
    }

    #[test]
    fn validate_rejects_duplicate_contacts_and_bad_keys() {
        let secrets = test_secrets();
        let mut state = ChatState::new(&secrets.profile_id, 1);
        state.contacts.push(contact([0x55; 33]));
        state.contacts.push(contact([0x55; 33]));
        assert!(state.validate().is_err());

        let mut state = ChatState::new(&secrets.profile_id, 1);
        state.contacts.push(contact([0x55; 33]));
        state.contacts[0].noise_key = "not-hex".into();
        assert!(state.validate().is_err());
    }

    #[test]
    fn validate_rejects_control_characters_in_aliases() {
        let secrets = test_secrets();
        let mut state = ChatState::new(&secrets.profile_id, 1);
        state.contacts.push(contact([0x55; 33]));
        state.contacts[0].alias = Some("bad\u{7}alias".into());
        assert!(state.validate().is_err());
        state.contacts[0].alias = Some("spoof\u{202E}txt".into());
        assert!(state.validate().is_err());
        state.contacts[0].alias = Some("x".repeat(MAX_ALIAS_BYTES + 1));
        assert!(state.validate().is_err());
    }

    #[test]
    fn debug_redacts_invitation_token() {
        let secrets = test_secrets();
        let mut state = ChatState::new(&secrets.profile_id, 1);
        let token = "ab".repeat(32);
        state.invitation = Some(Invitation {
            token: token.clone(),
            issued_at: 1,
            expires_at: 2,
        });
        let debug = format!("{state:?}");
        assert!(!debug.contains(&token));
        assert!(debug.contains("REDACTED"));
    }

    #[test]
    fn validate_rejects_a_contact_that_is_also_blocked() {
        let secrets = test_secrets();
        let mut state = ChatState::new(&secrets.profile_id, 1);
        let key = [0x55; 33];
        state.contacts.push(contact(key));
        state.blocks.push(BlockedIdentity {
            signing_key: hex::encode(key),
            blocked_at: 2,
        });
        assert!(state.validate().is_err());
    }
}
