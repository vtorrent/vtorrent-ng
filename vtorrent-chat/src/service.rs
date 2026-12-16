use rand::rngs::OsRng;
use rand::RngCore;
use serde::{Deserialize, Serialize};

use crate::contact::{parse_contact_qr, INVITATION_TTL_SECS};
use crate::error::{ChatError, Result};
use crate::identity::{ChatIdentity, ChatNetwork};
use crate::model::{
    validate_alias, BlockedIdentity, ChatContact, ChatState, Invitation, MAX_BLOCKS, MAX_CONTACTS,
};
use crate::store::ChatStore;

/// Sanitized chat profile returned to the desktop API.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChatProfile {
    pub network: String,
    pub signing_key: String,
    pub noise_key: String,
    pub fingerprint: String,
    pub enabled: bool,
    pub qr: Option<String>,
    pub qr_expires_at: Option<u64>,
    pub contacts: Vec<ChatContact>,
    pub blocks: Vec<BlockedIdentity>,
}

impl std::fmt::Debug for ChatProfile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChatProfile")
            .field("network", &self.network)
            .field("signing_key", &self.signing_key)
            .field("noise_key", &self.noise_key)
            .field("fingerprint", &self.fingerprint)
            .field("enabled", &self.enabled)
            .field("qr", &self.qr.as_ref().map(|_| "[REDACTED]"))
            .field("qr_expires_at", &self.qr_expires_at)
            .field("contacts", &self.contacts)
            .field("blocks", &self.blocks)
            .finish()
    }
}

/// Local chat contact operations over one profile store.
pub struct ChatService {
    identity: ChatIdentity,
    store: ChatStore,
}

impl ChatService {
    /// Build a service for one identity and encrypted profile store.
    pub fn new(identity: ChatIdentity, store: ChatStore) -> Self {
        Self { identity, store }
    }

    /// Network this service belongs to.
    pub fn network(&self) -> ChatNetwork {
        self.store.network()
    }

    /// Return the enabled profile, creating an invitation when needed.
    pub fn profile(&self, now: u64) -> Result<ChatProfile> {
        let mut state = self.store.load(now)?;
        if !state.enabled {
            return Err(ChatError::Disabled);
        }
        if state
            .invitation
            .as_ref()
            .is_none_or(|invitation| invitation.expires_at <= now)
        {
            issue_invitation(&mut state, now);
            self.store.save(&state)?;
        }
        self.build_profile(&state, now)
    }

    /// Enable chat and issue a fresh invitation when the old one is missing or expired.
    pub fn enable(&self, now: u64) -> Result<ChatProfile> {
        let mut state = self.store.load(now)?;
        state.enabled = true;
        if state
            .invitation
            .as_ref()
            .is_none_or(|invitation| invitation.expires_at <= now)
        {
            issue_invitation(&mut state, now);
        }
        state.touch(now);
        self.store.save(&state)?;
        self.build_profile(&state, now)
    }

    /// Disable chat and revoke the current invitation.
    pub fn disable(&self, now: u64) -> Result<()> {
        let mut state = self.store.load(now)?;
        state.enabled = false;
        state.invitation = None;
        state.touch(now);
        self.store.save(&state)
    }

    /// Replace the active invitation with a fresh one.
    pub fn rotate_invitation(&self, now: u64) -> Result<ChatProfile> {
        let mut state = self.store.load(now)?;
        if !state.enabled {
            return Err(ChatError::Disabled);
        }
        issue_invitation(&mut state, now);
        state.touch(now);
        self.store.save(&state)?;
        self.build_profile(&state, now)
    }

    /// Verify and save a contact code, storing only the invitation digest.
    pub fn import_contact(
        &self,
        qr: &str,
        alias: Option<&str>,
        replace: bool,
        now: u64,
    ) -> Result<ChatProfile> {
        let verified = parse_contact_qr(qr, now, self.store.network())?;
        let signing_key = hex::encode(verified.record.signing_key);
        let mut state = self.store.load(now)?;
        if state
            .blocks
            .iter()
            .any(|block| block.signing_key == signing_key)
        {
            return Err(ChatError::Blocked);
        }
        let alias = normalize_alias(alias)?;
        let noise_key = hex::encode(verified.record.noise_key);
        let overlay_node_id = verified.record.overlay_node_id.map(hex::encode);
        let endpoint = verified
            .record
            .endpoint
            .map(|endpoint| endpoint.to_string());
        let invitation_digest = hex::encode(verified.invitation_digest);

        if let Some(existing) = state
            .contacts
            .iter_mut()
            .find(|contact| contact.signing_key == signing_key)
        {
            let changed = existing.noise_key != noise_key
                || existing.overlay_node_id != overlay_node_id
                || existing.endpoint != endpoint;
            if changed && !replace {
                return Err(ChatError::IdentityChanged);
            }
            existing.noise_key = noise_key;
            existing.overlay_node_id = overlay_node_id;
            existing.endpoint = endpoint;
            existing.invitation_digest = invitation_digest;
            if alias.is_some() {
                existing.alias = alias;
            }
        } else {
            if state.contacts.len() >= MAX_CONTACTS {
                return Err(ChatError::LimitReached);
            }
            state.contacts.push(ChatContact {
                signing_key,
                noise_key,
                overlay_node_id,
                endpoint,
                alias,
                invitation_digest,
                added_at: now,
                invitation_token: None,
                outgoing_request: false,
                incoming_request: false,
                accepted_incoming: false,
                accepted_outgoing: false,
                request_id: None,
                muted: false,
                presence_enabled: false,
                last_seen_at: None,
                verified_address: None,
                verified_at: None,
            });
        }
        state.touch(now);
        self.store.save(&state)?;
        self.build_profile(&state, now)
    }

    /// Remove a saved contact.
    pub fn remove_contact(&self, signing_key: &str, now: u64) -> Result<ChatProfile> {
        let signing_key = validate_signing_key(signing_key)?;
        let mut state = self.store.load(now)?;
        let before = state.contacts.len();
        state
            .contacts
            .retain(|contact| contact.signing_key != signing_key);
        if state.contacts.len() == before {
            return Err(ChatError::ContactNotFound);
        }
        state.touch(now);
        self.store.save(&state)?;
        self.build_profile(&state, now)
    }

    /// Block an identity and remove it from saved contacts.
    pub fn block(&self, signing_key: &str, now: u64) -> Result<ChatProfile> {
        let signing_key = validate_signing_key(signing_key)?;
        let mut state = self.store.load(now)?;
        state
            .contacts
            .retain(|contact| contact.signing_key != signing_key);
        if !state
            .blocks
            .iter()
            .any(|block| block.signing_key == signing_key)
        {
            if state.blocks.len() >= MAX_BLOCKS {
                return Err(ChatError::LimitReached);
            }
            state.blocks.push(BlockedIdentity {
                signing_key: signing_key.clone(),
                blocked_at: now,
            });
        }
        state.touch(now);
        self.store.save(&state)?;
        self.build_profile(&state, now)
    }

    /// Remove an identity from the block list. Idempotent.
    pub fn unblock(&self, signing_key: &str, now: u64) -> Result<ChatProfile> {
        let signing_key = validate_signing_key(signing_key)?;
        let mut state = self.store.load(now)?;
        state
            .blocks
            .retain(|block| block.signing_key != signing_key);
        state.touch(now);
        self.store.save(&state)?;
        self.build_profile(&state, now)
    }

    fn build_profile(&self, state: &ChatState, now: u64) -> Result<ChatProfile> {
        let qr = self.invitation_qr(state, now)?;
        let qr_expires_at = if qr.is_some() {
            state
                .invitation
                .as_ref()
                .map(|invitation| invitation.expires_at)
        } else {
            None
        };
        Ok(ChatProfile {
            network: self.store.network().as_str().to_string(),
            signing_key: hex::encode(self.identity.signing_public()),
            noise_key: hex::encode(self.identity.noise_public()),
            fingerprint: self.identity.fingerprint(self.store.network()),
            enabled: state.enabled,
            qr,
            qr_expires_at,
            contacts: state.contacts.clone(),
            blocks: state.blocks.clone(),
        })
    }

    fn invitation_qr(&self, state: &ChatState, now: u64) -> Result<Option<String>> {
        let Some(invitation) = state
            .invitation
            .as_ref()
            .filter(|invitation| invitation.expires_at > now)
        else {
            return Ok(None);
        };
        let token: [u8; 32] = hex::decode(&invitation.token)
            .map_err(|_| ChatError::Corrupt("invalid invitation token".into()))?
            .try_into()
            .map_err(|_| ChatError::Corrupt("invalid invitation token".into()))?;
        Ok(Some(self.identity.contact_qr_with_token(
            self.store.network(),
            None,
            None,
            token,
            invitation.issued_at,
            invitation.expires_at,
        )?))
    }
}

fn issue_invitation(state: &mut ChatState, now: u64) {
    let mut token = [0u8; 32];
    OsRng.fill_bytes(&mut token);
    state.invitation = Some(Invitation {
        token: hex::encode(token),
        issued_at: now,
        expires_at: now.saturating_add(INVITATION_TTL_SECS),
        redeemed_by: None,
        redeemed_at: None,
    });
}

fn normalize_alias(alias: Option<&str>) -> Result<Option<String>> {
    let alias = alias
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    validate_alias(alias.as_deref())?;
    Ok(alias)
}

fn validate_signing_key(value: &str) -> Result<String> {
    let bytes =
        hex::decode(value).map_err(|_| ChatError::InvalidQr("invalid signing key".into()))?;
    if bytes.len() != 33 {
        return Err(ChatError::InvalidQr("invalid signing key".into()));
    }
    secp256k1::PublicKey::from_slice(&bytes)
        .map_err(|_| ChatError::InvalidQr("invalid signing key".into()))?;
    Ok(hex::encode(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::tests::test_secrets;
    use crate::identity::MAX_ALIAS_BYTES;
    use crate::identity::{ChatIdentity, ChatNetwork, ChatSecrets};
    use crate::model::MAX_CONTACTS;
    use crate::store::ChatStore;

    fn test_service() -> (ChatService, tempfile::TempDir) {
        test_service_with(&test_secrets())
    }

    fn test_service_with(secrets: &ChatSecrets) -> (ChatService, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let identity = ChatIdentity::from_secrets(secrets).unwrap();
        let store = ChatStore::new(dir.path(), ChatNetwork::Testnet, secrets).unwrap();
        (ChatService::new(identity, store), dir)
    }

    fn other_secrets(byte: u8) -> ChatSecrets {
        ChatSecrets::from_parts(
            [byte; 16],
            [byte.wrapping_add(1); 32],
            [byte.wrapping_add(2); 32],
            [byte.wrapping_add(3); 32],
            1,
        )
    }

    #[test]
    fn enable_persists_and_profile_creates_one_invitation() {
        let (service, _dir) = test_service();
        let profile = service.enable(1_000).unwrap();
        assert!(profile.enabled);
        let qr = profile.qr.unwrap();
        let again = service.profile(1_001).unwrap();
        assert_eq!(again.qr.as_deref(), Some(qr.as_str()));
    }

    #[test]
    fn import_contact_requires_confirmation_for_a_changed_key() {
        let alice_secrets =
            ChatSecrets::from_parts([0x11; 16], [0x22; 32], [0x33; 32], [0x44; 32], 1);
        let bob_secrets =
            ChatSecrets::from_parts([0x55; 16], [0x66; 32], [0x77; 32], [0x88; 32], 1);
        let (alice, _alice_dir) = test_service_with(&alice_secrets);
        let (bob, _bob_dir) = test_service_with(&bob_secrets);
        bob.enable(1_000).unwrap();
        let bob_qr = bob.profile(1_000).unwrap().qr.unwrap();
        alice
            .import_contact(&bob_qr, Some("Bob"), false, 1_001)
            .unwrap();

        let changed_secrets =
            ChatSecrets::from_parts([0x99; 16], [0x66; 32], [0xaa; 32], [0xbb; 32], 1);
        let changed = ChatIdentity::from_secrets(&changed_secrets).unwrap();
        let changed_qr = changed
            .contact_qr(ChatNetwork::Testnet, None, None, 1_002)
            .unwrap();
        let error = alice
            .import_contact(&changed_qr, None, false, 1_003)
            .unwrap_err();
        assert!(error.to_string().contains("identity changed"));
        let profile = alice
            .import_contact(&changed_qr, None, true, 1_004)
            .unwrap();
        assert_eq!(
            profile.contacts[0].noise_key,
            hex::encode(changed.noise_public())
        );
    }

    #[test]
    fn blocking_removes_and_prevents_reimport() {
        let (alice, _dir) = test_service();
        let (bob, _bob_dir) = test_service_with(&other_secrets(0x55));
        bob.enable(1_000).unwrap();
        let bob_qr = bob.profile(1_000).unwrap().qr.unwrap();
        let profile = alice
            .import_contact(&bob_qr, Some("Bob"), false, 1_001)
            .unwrap();
        let bob_key = profile.contacts[0].signing_key.clone();
        let profile = alice.block(&bob_key, 1_002).unwrap();
        assert!(profile.contacts.is_empty());
        assert_eq!(profile.blocks.len(), 1);
        assert!(alice.import_contact(&bob_qr, None, false, 1_003).is_err());
    }

    #[test]
    fn unblock_allows_reimport() {
        let (alice, _dir) = test_service();
        let (bob, _bob_dir) = test_service_with(&other_secrets(0x55));
        bob.enable(1_000).unwrap();
        let bob_qr = bob.profile(1_000).unwrap().qr.unwrap();
        let profile = alice.import_contact(&bob_qr, None, false, 1_001).unwrap();
        let bob_key = profile.contacts[0].signing_key.clone();
        alice.block(&bob_key, 1_002).unwrap();
        assert!(alice.unblock(&bob_key, 1_003).unwrap().blocks.is_empty());
        assert_eq!(
            alice
                .import_contact(&bob_qr, None, false, 1_004)
                .unwrap()
                .contacts
                .len(),
            1
        );
    }

    #[test]
    fn profile_does_not_expose_seeds() {
        let (service, _dir) = test_service();
        let profile = service.enable(1_000).unwrap();
        let json = serde_json::to_string(&profile).unwrap();
        assert!(!json.contains(&hex::encode([0x22; 32])));
        assert!(!json.contains(&hex::encode([0x33; 32])));
        assert!(!json.contains(&hex::encode([0x44; 32])));
        let debug = format!("{profile:?}");
        assert!(!debug.contains(profile.qr.as_deref().unwrap_or("")));
        assert!(debug.contains("REDACTED"));
    }

    #[test]
    fn oversized_or_control_character_alias_is_rejected() {
        let (alice, _dir) = test_service();
        let (bob, _bob_dir) = test_service_with(&other_secrets(0x55));
        bob.enable(1_000).unwrap();
        let bob_qr = bob.profile(1_000).unwrap().qr.unwrap();
        assert!(alice
            .import_contact(
                &bob_qr,
                Some(&"x".repeat(MAX_ALIAS_BYTES + 1)),
                false,
                1_001
            )
            .is_err());
        assert!(alice
            .import_contact(&bob_qr, Some("bad\u{7}alias"), false, 1_002)
            .is_err());
        assert_eq!(
            alice
                .import_contact(&bob_qr, Some("  Bob  "), false, 1_003)
                .unwrap()
                .contacts[0]
                .alias
                .as_deref(),
            Some("Bob")
        );
    }

    #[test]
    fn contact_cap_is_enforced() {
        let (alice, _dir) = test_service();
        for index in 0..=MAX_CONTACTS {
            let mut seed = [0x42u8; 32];
            seed[..4].copy_from_slice(&(index as u32).to_le_bytes());
            let secrets = ChatSecrets::from_parts([0x11; 16], seed, [0x33; 32], [0x44; 32], 1);
            let identity = ChatIdentity::from_secrets(&secrets).unwrap();
            let qr = identity
                .contact_qr(ChatNetwork::Testnet, None, None, 1_000)
                .unwrap();
            let result = alice.import_contact(&qr, None, false, 1_001);
            if index < MAX_CONTACTS {
                result.unwrap();
            } else {
                assert!(result.is_err());
            }
        }
    }

    #[test]
    fn disable_clears_the_invitation_and_re_enable_rotates() {
        let (service, _dir) = test_service();
        let first = service.enable(1_000).unwrap().qr.unwrap();
        service.disable(1_001).unwrap();
        assert!(service.profile(1_002).is_err());
        let second = service.enable(1_003).unwrap().qr.unwrap();
        assert_ne!(first, second);
    }

    #[test]
    fn uppercase_signing_key_blocks_the_saved_contact() {
        let (alice, _dir) = test_service();
        let (bob, _bob_dir) = test_service_with(&other_secrets(0x55));
        bob.enable(1_000).unwrap();
        let bob_qr = bob.profile(1_000).unwrap().qr.unwrap();
        let profile = alice
            .import_contact(&bob_qr, Some("Bob"), false, 1_001)
            .unwrap();
        let key = profile.contacts[0].signing_key.to_uppercase();
        let profile = alice.block(&key, 1_002).unwrap();
        assert!(profile.contacts.is_empty());
        assert_eq!(profile.blocks.len(), 1);
        assert_eq!(profile.blocks[0].signing_key, key.to_lowercase());
    }
}
