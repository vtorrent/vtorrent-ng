use std::collections::{HashMap, HashSet};
use std::fmt;
use std::net::SocketAddr;

use serde::{Deserialize, Serialize};

use crate::contact::INVITATION_TTL_SECS;
use crate::error::{ChatError, Result};
use crate::identity::MAX_ALIAS_BYTES;
use crate::structured::{MagnetCard, StructuredMessage, ThreadRef};
use crate::wire::MAX_MESSAGE_BODY;

/// Current on-disk chat state version.
pub const CHAT_STATE_VERSION: u32 = 3;
/// Maximum saved contacts per profile.
pub const MAX_CONTACTS: usize = 500;
/// Maximum blocked identities per profile.
pub const MAX_BLOCKS: usize = 1_000;
/// Maximum stored messages per contact.
pub const MAX_MESSAGES_PER_CONTACT: usize = 1_000;
/// Maximum stored messages per profile.
pub const MAX_TOTAL_MESSAGES: usize = 10_000;
/// Maximum total stored message body bytes per profile.
pub const MAX_STORED_BODY_BYTES: usize = 16 * 1024 * 1024;
/// Maximum seen message identifiers per contact.
pub const MAX_SEEN_PER_CONTACT: usize = 1_000;
/// Maximum seen message identifiers per profile.
pub const MAX_SEEN_TOTAL: usize = 50_000;
/// Maximum seen address proofs per contact.
pub const MAX_SEEN_PROOFS_PER_CONTACT: usize = 1_000;
/// Maximum seen address proofs per profile.
pub const MAX_SEEN_PROOFS_TOTAL: usize = 10_000;
/// Retention window for seen message identifiers.
pub const SEEN_RETENTION_SECS: u64 = 3_600;

const MAX_VERIFIED_ADDRESS_BYTES: usize = 128;

/// A pending or active contact invitation issued by this profile.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Invitation {
    /// Hex-encoded 32-byte invitation token.
    pub token: String,
    pub issued_at: u64,
    pub expires_at: u64,
    /// Hex-encoded signing key of the contact that redeemed the invitation.
    #[serde(default)]
    pub redeemed_by: Option<String>,
    /// Time the invitation was redeemed.
    #[serde(default)]
    pub redeemed_at: Option<u64>,
}

impl fmt::Debug for Invitation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Invitation")
            .field("token", &"[REDACTED]")
            .field("issued_at", &self.issued_at)
            .field("expires_at", &self.expires_at)
            .field("redeemed_by", &self.redeemed_by)
            .field("redeemed_at", &self.redeemed_at)
            .finish()
    }
}

/// A locally saved chat contact.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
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
    /// Whether a local-network endpoint was explicitly confirmed for dialing.
    #[serde(default)]
    pub endpoint_confirmed: bool,
    /// Local display name. Never sent to the contact.
    pub alias: Option<String>,
    /// Digest of the invitation used to add this contact.
    pub invitation_digest: String,
    pub added_at: u64,
    /// Hex-encoded invitation token saved by a scanned contact preview.
    #[serde(default)]
    pub invitation_token: Option<String>,
    #[serde(default)]
    pub outgoing_request: bool,
    #[serde(default)]
    pub incoming_request: bool,
    #[serde(default)]
    pub accepted_incoming: bool,
    #[serde(default)]
    pub accepted_outgoing: bool,
    /// Hex-encoded 16-byte incoming request identifier.
    #[serde(default)]
    pub request_id: Option<String>,
    /// Hex-encoded 16-byte outgoing request identifier.
    #[serde(default)]
    pub outgoing_request_id: Option<String>,
    #[serde(default)]
    pub muted: bool,
    #[serde(default)]
    pub presence_enabled: bool,
    #[serde(default)]
    pub last_seen_at: Option<u64>,
    #[serde(default)]
    pub verified_address: Option<String>,
    #[serde(default)]
    pub verified_at: Option<u64>,
}

impl fmt::Debug for ChatContact {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChatContact")
            .field("signing_key", &self.signing_key)
            .field("noise_key", &self.noise_key)
            .field("overlay_node_id", &self.overlay_node_id)
            .field("endpoint", &self.endpoint)
            .field("endpoint_confirmed", &self.endpoint_confirmed)
            .field("alias", &self.alias)
            .field("invitation_digest", &self.invitation_digest)
            .field("added_at", &self.added_at)
            .field(
                "invitation_token",
                &self.invitation_token.as_ref().map(|_| "[REDACTED]"),
            )
            .field("outgoing_request", &self.outgoing_request)
            .field("incoming_request", &self.incoming_request)
            .field("accepted_incoming", &self.accepted_incoming)
            .field("accepted_outgoing", &self.accepted_outgoing)
            .field("request_id", &self.request_id)
            .field("outgoing_request_id", &self.outgoing_request_id)
            .field("muted", &self.muted)
            .field("presence_enabled", &self.presence_enabled)
            .field("last_seen_at", &self.last_seen_at)
            .field("verified_address", &self.verified_address)
            .field("verified_at", &self.verified_at)
            .finish()
    }
}

/// Direction of a stored chat message relative to this profile.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    Incoming,
    Outgoing,
}

/// Local delivery state of an outgoing chat message.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryState {
    Pending,
    Delivered,
    Unconfirmed,
}

/// A stored chat message.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct StoredMessage {
    /// Hex-encoded 16-byte message identifier.
    pub message_id: String,
    /// Hex-encoded compressed secp256k1 signing key of the contact.
    pub contact_signing_key: String,
    pub direction: Direction,
    pub body: String,
    pub timestamp: u64,
    pub state: DeliveryState,
    pub attempts: u32,
    pub next_retry_at: Option<u64>,
    pub created_at: u64,
    pub updated_at: u64,
    /// Structured thread this message belongs to, when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread: Option<ThreadRef>,
    /// Structured magnet card shared by this message, when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub magnet: Option<MagnetCard>,
}

impl StoredMessage {
    /// Bytes this message accounts against the stored-body byte cap.
    pub fn storage_size(&self) -> usize {
        if self.thread.is_none() && self.magnet.is_none() {
            return self.body.len();
        }
        let structured =
            StructuredMessage::new(self.body.clone(), self.thread.clone(), self.magnet.clone());
        serde_json::to_vec(&structured)
            .map(|bytes| bytes.len())
            .unwrap_or(self.body.len())
    }
}

impl fmt::Debug for StoredMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StoredMessage")
            .field("message_id", &self.message_id)
            .field("contact_signing_key", &self.contact_signing_key)
            .field("direction", &self.direction)
            .field("body", &"[REDACTED]")
            .field("timestamp", &self.timestamp)
            .field("state", &self.state)
            .field("attempts", &self.attempts)
            .field("next_retry_at", &self.next_retry_at)
            .field("created_at", &self.created_at)
            .field("updated_at", &self.updated_at)
            .field("thread", &self.thread.as_ref().map(|_| "[REDACTED]"))
            .field("magnet", &self.magnet.as_ref().map(|_| "[REDACTED]"))
            .finish()
    }
}

/// A stored dedupe entry for an incoming message.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SeenMessageId {
    /// Hex-encoded 16-byte message identifier.
    pub message_id: String,
    /// Hex-encoded compressed secp256k1 signing key of the contact.
    pub contact_signing_key: String,
    pub seen_at: u64,
}

/// A bounded dedupe record for a verified address proof.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SeenProof {
    /// Hex-encoded compressed secp256k1 signing key of the contact.
    pub contact_signing_key: String,
    /// Hex-encoded 16-byte proof challenge.
    pub challenge: String,
    pub issued_at: u64,
    pub expires_at: u64,
    pub seen_at: u64,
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
    #[serde(default)]
    pub messages: Vec<StoredMessage>,
    #[serde(default)]
    pub seen: Vec<SeenMessageId>,
    #[serde(default)]
    pub seen_proofs: Vec<SeenProof>,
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
            .field("messages", &self.messages)
            .field("seen", &self.seen)
            .field("seen_proofs", &self.seen_proofs)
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
            messages: Vec::new(),
            seen: Vec::new(),
            seen_proofs: Vec::new(),
            created_at: now,
            updated_at: now,
        }
    }

    /// Update the modification timestamp.
    pub fn touch(&mut self, now: u64) {
        self.updated_at = now;
    }

    /// Upgrade a version 1 state to the current version, marking contacts unready.
    pub fn migrate_v1(&mut self) {
        if self.version != 1 {
            return;
        }
        self.version = CHAT_STATE_VERSION;
        for contact in &mut self.contacts {
            contact.invitation_token = None;
            contact.endpoint_confirmed = false;
            contact.outgoing_request = false;
            contact.incoming_request = false;
            contact.accepted_incoming = false;
            contact.accepted_outgoing = false;
            contact.request_id = None;
            contact.outgoing_request_id = None;
            contact.muted = false;
            contact.presence_enabled = false;
            contact.last_seen_at = None;
            contact.verified_address = None;
            contact.verified_at = None;
        }
        if let Some(invitation) = &mut self.invitation {
            invitation.redeemed_by = None;
            invitation.redeemed_at = None;
        }
        self.messages.clear();
        self.seen.clear();
        self.seen_proofs.clear();
    }

    /// Upgrade a version 2 state to version 3, preserving every field.
    pub fn migrate_v2(&mut self) {
        if self.version != 2 {
            return;
        }
        self.version = CHAT_STATE_VERSION;
    }

    /// Prune stale seen IDs and evict the oldest messages to enforce caps.
    pub fn enforce_retention(&mut self) {
        let cutoff = self.updated_at.saturating_sub(SEEN_RETENTION_SECS);
        self.seen.retain(|entry| entry.seen_at >= cutoff);

        let mut seen_by_contact: HashMap<&str, Vec<usize>> = HashMap::new();
        for (index, entry) in self.seen.iter().enumerate() {
            seen_by_contact
                .entry(entry.contact_signing_key.as_str())
                .or_default()
                .push(index);
        }
        let mut evict_seen = vec![false; self.seen.len()];
        for indices in seen_by_contact.values_mut() {
            if indices.len() > MAX_SEEN_PER_CONTACT {
                indices.sort_by_key(|&index| (self.seen[index].seen_at, index));
                let excess = indices.len() - MAX_SEEN_PER_CONTACT;
                for &index in &indices[..excess] {
                    evict_seen[index] = true;
                }
            }
        }
        drop(seen_by_contact);
        retain_without_drops(&mut self.seen, &evict_seen);

        if self.seen.len() > MAX_SEEN_TOTAL {
            let mut indices: Vec<usize> = (0..self.seen.len()).collect();
            indices.sort_by_key(|&index| (self.seen[index].seen_at, index));
            let excess = self.seen.len() - MAX_SEEN_TOTAL;
            let mut evict_seen = vec![false; self.seen.len()];
            for &index in &indices[..excess] {
                evict_seen[index] = true;
            }
            retain_without_drops(&mut self.seen, &evict_seen);
        }

        self.seen_proofs
            .retain(|proof| proof.expires_at > self.updated_at);
        let mut proofs_by_contact: HashMap<&str, Vec<usize>> = HashMap::new();
        for (index, proof) in self.seen_proofs.iter().enumerate() {
            proofs_by_contact
                .entry(proof.contact_signing_key.as_str())
                .or_default()
                .push(index);
        }
        let mut evict_proofs = vec![false; self.seen_proofs.len()];
        for indices in proofs_by_contact.values_mut() {
            if indices.len() > MAX_SEEN_PROOFS_PER_CONTACT {
                indices.sort_by_key(|&index| (self.seen_proofs[index].seen_at, index));
                let excess = indices.len() - MAX_SEEN_PROOFS_PER_CONTACT;
                for &index in &indices[..excess] {
                    evict_proofs[index] = true;
                }
            }
        }
        drop(proofs_by_contact);
        retain_without_drops(&mut self.seen_proofs, &evict_proofs);

        if self.seen_proofs.len() > MAX_SEEN_PROOFS_TOTAL {
            let mut indices: Vec<usize> = (0..self.seen_proofs.len()).collect();
            indices.sort_by_key(|&index| (self.seen_proofs[index].seen_at, index));
            let excess = self.seen_proofs.len() - MAX_SEEN_PROOFS_TOTAL;
            let mut evict_proofs = vec![false; self.seen_proofs.len()];
            for &index in &indices[..excess] {
                evict_proofs[index] = true;
            }
            retain_without_drops(&mut self.seen_proofs, &evict_proofs);
        }

        let mut messages_by_contact: HashMap<&str, Vec<usize>> = HashMap::new();
        for (index, message) in self.messages.iter().enumerate() {
            messages_by_contact
                .entry(message.contact_signing_key.as_str())
                .or_default()
                .push(index);
        }
        let mut evict_messages = vec![false; self.messages.len()];
        for indices in messages_by_contact.values_mut() {
            if indices.len() > MAX_MESSAGES_PER_CONTACT {
                indices.sort_by_key(|&index| {
                    let message = &self.messages[index];
                    (message.timestamp, message.created_at, index)
                });
                let excess = indices.len() - MAX_MESSAGES_PER_CONTACT;
                for &index in &indices[..excess] {
                    evict_messages[index] = true;
                }
            }
        }
        drop(messages_by_contact);
        retain_without_drops(&mut self.messages, &evict_messages);

        if self.messages.len() > MAX_TOTAL_MESSAGES {
            let mut indices: Vec<usize> = (0..self.messages.len()).collect();
            indices.sort_by_key(|&index| {
                let message = &self.messages[index];
                (message.timestamp, message.created_at, index)
            });
            let excess = self.messages.len() - MAX_TOTAL_MESSAGES;
            let mut evict_messages = vec![false; self.messages.len()];
            for &index in &indices[..excess] {
                evict_messages[index] = true;
            }
            retain_without_drops(&mut self.messages, &evict_messages);
        }

        let mut total_body_bytes = self.messages.iter().fold(0usize, |total, message| {
            total.saturating_add(message.storage_size())
        });
        if total_body_bytes > MAX_STORED_BODY_BYTES {
            let mut indices: Vec<usize> = (0..self.messages.len()).collect();
            indices.sort_by_key(|&index| {
                let message = &self.messages[index];
                (message.timestamp, message.created_at, index)
            });
            let mut evict_messages = vec![false; self.messages.len()];
            for &index in &indices {
                if total_body_bytes <= MAX_STORED_BODY_BYTES {
                    break;
                }
                evict_messages[index] = true;
                total_body_bytes =
                    total_body_bytes.saturating_sub(self.messages[index].storage_size());
            }
            retain_without_drops(&mut self.messages, &evict_messages);
        }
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
            if invitation.redeemed_by.is_some() != invitation.redeemed_at.is_some() {
                return Err(ChatError::Corrupt(
                    "incomplete invitation redemption".into(),
                ));
            }
            if let Some(redeemed_by) = &invitation.redeemed_by {
                validate_hex::<33>(redeemed_by, "invitation redeemer")?;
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
            validate_contact_request(contact)?;
            if let Some(token) = &contact.invitation_token {
                validate_hex::<32>(token, "contact invitation token")?;
            }
            if let Some(request_id) = &contact.request_id {
                validate_hex::<16>(request_id, "contact request id")?;
            }
            if let Some(request_id) = &contact.outgoing_request_id {
                validate_hex::<16>(request_id, "contact outgoing request id")?;
            }
            if contact.verified_address.is_some() != contact.verified_at.is_some() {
                return Err(ChatError::Corrupt(
                    "incomplete contact address verification".into(),
                ));
            }
            if let Some(address) = &contact.verified_address {
                if address.is_empty()
                    || address.len() > MAX_VERIFIED_ADDRESS_BYTES
                    || address.chars().any(char::is_control)
                {
                    return Err(ChatError::Corrupt(
                        "invalid verified contact address".into(),
                    ));
                }
            }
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
        validate_messages(&self.messages)?;
        validate_seen(&self.seen)?;
        validate_seen_proofs(&self.seen_proofs)?;
        Ok(())
    }
}

fn validate_contact_request(contact: &ChatContact) -> Result<()> {
    if contact.accepted_incoming && !contact.incoming_request {
        return Err(ChatError::Corrupt(
            "accepted incoming request without incoming request".into(),
        ));
    }
    if contact.accepted_outgoing && !contact.outgoing_request {
        return Err(ChatError::Corrupt(
            "accepted outgoing request without outgoing request".into(),
        ));
    }
    if contact.invitation_token.is_some()
        && (contact.accepted_incoming || contact.accepted_outgoing)
    {
        return Err(ChatError::Corrupt(
            "contact invitation token is present after acceptance".into(),
        ));
    }
    if contact.incoming_request && contact.request_id.is_none() {
        return Err(ChatError::Corrupt(
            "contact incoming request id is missing".into(),
        ));
    }
    if contact.outgoing_request && contact.outgoing_request_id.is_none() {
        return Err(ChatError::Corrupt(
            "contact outgoing request id is missing".into(),
        ));
    }
    Ok(())
}

fn validate_messages(messages: &[StoredMessage]) -> Result<()> {
    if messages.len() > MAX_TOTAL_MESSAGES {
        return Err(ChatError::LimitReached);
    }
    let mut counts: HashMap<&str, usize> = HashMap::new();
    let mut ids = HashSet::with_capacity(messages.len());
    let mut total_body_bytes = 0usize;
    for message in messages {
        validate_hex::<16>(&message.message_id, "message id")?;
        validate_hex::<33>(&message.contact_signing_key, "message contact signing key")?;
        if !ids.insert((
            message.contact_signing_key.as_str(),
            message.message_id.as_str(),
        )) {
            return Err(ChatError::Corrupt("duplicate chat message id".into()));
        }
        if message.thread.is_none() && message.magnet.is_none() {
            if message.body.is_empty() {
                return Err(ChatError::Corrupt("message body is empty".into()));
            }
            if message.body.len() > MAX_MESSAGE_BODY {
                return Err(ChatError::Corrupt("message body is too large".into()));
            }
        } else {
            let structured = StructuredMessage::new(
                message.body.clone(),
                message.thread.clone(),
                message.magnet.clone(),
            );
            structured
                .validate()
                .map_err(|error| ChatError::Corrupt(error.to_string()))?;
            structured
                .encode()
                .map_err(|error| ChatError::Corrupt(error.to_string()))?;
        }
        total_body_bytes = total_body_bytes.saturating_add(message.storage_size());
        let count = counts
            .entry(message.contact_signing_key.as_str())
            .or_default();
        *count += 1;
        if *count > MAX_MESSAGES_PER_CONTACT {
            return Err(ChatError::LimitReached);
        }
    }
    if total_body_bytes > MAX_STORED_BODY_BYTES {
        return Err(ChatError::LimitReached);
    }
    Ok(())
}

fn validate_seen(seen: &[SeenMessageId]) -> Result<()> {
    if seen.len() > MAX_SEEN_TOTAL {
        return Err(ChatError::LimitReached);
    }
    let mut counts: HashMap<&str, usize> = HashMap::new();
    let mut ids = HashSet::with_capacity(seen.len());
    for entry in seen {
        validate_hex::<16>(&entry.message_id, "seen message id")?;
        validate_hex::<33>(&entry.contact_signing_key, "seen contact signing key")?;
        if !ids.insert((
            entry.contact_signing_key.as_str(),
            entry.message_id.as_str(),
        )) {
            return Err(ChatError::Corrupt("duplicate seen message id".into()));
        }
        let count = counts
            .entry(entry.contact_signing_key.as_str())
            .or_default();
        *count += 1;
        if *count > MAX_SEEN_PER_CONTACT {
            return Err(ChatError::LimitReached);
        }
    }
    Ok(())
}

fn validate_seen_proofs(proofs: &[SeenProof]) -> Result<()> {
    if proofs.len() > MAX_SEEN_PROOFS_TOTAL {
        return Err(ChatError::LimitReached);
    }
    let mut counts: HashMap<&str, usize> = HashMap::new();
    let mut keys = HashSet::with_capacity(proofs.len());
    for proof in proofs {
        validate_hex::<33>(&proof.contact_signing_key, "seen proof contact signing key")?;
        validate_hex::<16>(&proof.challenge, "seen proof challenge")?;
        if proof.expires_at <= proof.issued_at
            || proof.expires_at - proof.issued_at > crate::proof::ADDRESS_PROOF_MAX_TTL_SECS
        {
            return Err(ChatError::Corrupt("invalid seen proof lifetime".into()));
        }
        if !keys.insert((
            proof.contact_signing_key.as_str(),
            proof.challenge.as_str(),
            proof.issued_at,
        )) {
            return Err(ChatError::Corrupt("duplicate seen proof".into()));
        }
        let count = counts
            .entry(proof.contact_signing_key.as_str())
            .or_default();
        *count += 1;
        if *count > MAX_SEEN_PROOFS_PER_CONTACT {
            return Err(ChatError::LimitReached);
        }
    }
    Ok(())
}

fn retain_without_drops<T>(items: &mut Vec<T>, evict: &[bool]) {
    debug_assert_eq!(items.len(), evict.len());
    if !evict.iter().any(|drop| *drop) {
        return;
    }
    let mut index = 0usize;
    items.retain(|_| {
        let keep = !evict[index];
        index += 1;
        keep
    });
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

pub(crate) fn is_unsafe_alias_char(value: char) -> bool {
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
    use crate::wire::MAX_MESSAGE_BODY;

    fn contact(signing_key: [u8; 33]) -> ChatContact {
        ChatContact {
            signing_key: hex::encode(signing_key),
            noise_key: hex::encode([0x33; 32]),
            overlay_node_id: None,
            endpoint: None,
            endpoint_confirmed: true,
            alias: Some("Alice".into()),
            invitation_digest: hex::encode([0x44; 32]),
            added_at: 1,
            invitation_token: None,
            outgoing_request: false,
            incoming_request: false,
            accepted_incoming: false,
            accepted_outgoing: false,
            request_id: None,
            outgoing_request_id: None,
            muted: false,
            presence_enabled: false,
            last_seen_at: None,
            verified_address: None,
            verified_at: None,
        }
    }

    fn message_id(index: u64) -> String {
        let mut bytes = [0u8; 16];
        bytes[..8].copy_from_slice(&index.to_be_bytes());
        hex::encode(bytes)
    }

    fn message(contact_key: &str, index: u64, body: &str, timestamp: u64) -> StoredMessage {
        StoredMessage {
            message_id: message_id(index),
            contact_signing_key: contact_key.to_string(),
            direction: Direction::Incoming,
            body: body.to_string(),
            timestamp,
            state: DeliveryState::Delivered,
            attempts: 0,
            next_retry_at: None,
            created_at: timestamp,
            updated_at: timestamp,
            thread: None,
            magnet: None,
        }
    }

    fn seen(contact_key: &str, index: u64, seen_at: u64) -> SeenMessageId {
        SeenMessageId {
            message_id: message_id(index),
            contact_signing_key: contact_key.to_string(),
            seen_at,
        }
    }

    #[test]
    fn new_state_is_disabled_and_empty() {
        let secrets = test_secrets();
        let state = ChatState::new(&secrets.profile_id, 42);
        assert_eq!(state.version, CHAT_STATE_VERSION);
        assert_eq!(state.version, 3);
        assert!(!state.enabled);
        assert!(state.invitation.is_none());
        assert!(state.contacts.is_empty());
        assert!(state.blocks.is_empty());
        assert!(state.messages.is_empty());
        assert!(state.seen.is_empty());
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
            redeemed_by: None,
            redeemed_at: None,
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

    #[test]
    fn migrate_v1_sets_version_and_clears_new_fields() {
        let secrets = test_secrets();
        let mut state = ChatState::new(&secrets.profile_id, 1);
        state.version = 1;
        state.contacts.push(contact([0x55; 33]));
        state.contacts[0].invitation_token = Some("ab".repeat(32));
        state.contacts[0].outgoing_request = true;
        state.contacts[0].incoming_request = true;
        state.contacts[0].accepted_incoming = true;
        state.contacts[0].accepted_outgoing = true;
        state.contacts[0].request_id = Some(hex::encode([0x66; 16]));
        state.contacts[0].muted = true;
        state.contacts[0].presence_enabled = true;
        state.contacts[0].last_seen_at = Some(5);
        state.contacts[0].verified_address = Some("Vabc".into());
        state.contacts[0].verified_at = Some(6);
        state.invitation = Some(Invitation {
            token: "cd".repeat(32),
            issued_at: 1,
            expires_at: 2,
            redeemed_by: Some(hex::encode([0x77; 33])),
            redeemed_at: Some(1),
        });
        let contact_key = hex::encode([0x55u8; 33]);
        state.messages.push(message(&contact_key, 1, "hello", 1));
        state.seen.push(seen(&contact_key, 1, 1));

        state.migrate_v1();

        assert_eq!(state.version, CHAT_STATE_VERSION);
        let migrated = &state.contacts[0];
        assert_eq!(migrated.signing_key, contact_key);
        assert_eq!(migrated.invitation_token, None);
        assert!(!migrated.outgoing_request);
        assert!(!migrated.incoming_request);
        assert!(!migrated.accepted_incoming);
        assert!(!migrated.accepted_outgoing);
        assert_eq!(migrated.request_id, None);
        assert_eq!(migrated.outgoing_request_id, None);
        assert!(!migrated.endpoint_confirmed);
        assert!(!migrated.muted);
        assert!(!migrated.presence_enabled);
        assert_eq!(migrated.last_seen_at, None);
        assert_eq!(migrated.verified_address, None);
        assert_eq!(migrated.verified_at, None);
        let invitation = state.invitation.as_ref().unwrap();
        assert_eq!(invitation.token, "cd".repeat(32));
        assert_eq!(invitation.redeemed_by, None);
        assert_eq!(invitation.redeemed_at, None);
        assert!(state.messages.is_empty());
        assert!(state.seen.is_empty());
        state.validate().unwrap();
    }

    #[test]
    fn validate_rejects_bad_request_flags_and_direction() {
        let secrets = test_secrets();
        let base = || {
            let mut state = ChatState::new(&secrets.profile_id, 1);
            state.contacts.push(contact([0x55; 33]));
            state
        };

        let mut state = base();
        state.contacts[0].invitation_token = Some("ab".repeat(32));
        state.validate().unwrap();

        let mut state = base();
        state.contacts[0].accepted_incoming = true;
        assert!(state.validate().is_err());

        let mut state = base();
        state.contacts[0].accepted_outgoing = true;
        assert!(state.validate().is_err());

        for (incoming, outgoing) in [(true, false), (false, true), (true, true)] {
            let mut state = base();
            state.contacts[0].incoming_request = incoming;
            state.contacts[0].outgoing_request = outgoing;
            assert!(state.validate().is_err());
            if incoming {
                state.contacts[0].request_id = Some(hex::encode([0x66; 16]));
            }
            if outgoing {
                state.contacts[0].outgoing_request_id = Some(hex::encode([0x67; 16]));
            }
            state.validate().unwrap();
        }

        let mut state = base();
        state.contacts[0].outgoing_request = true;
        state.contacts[0].accepted_outgoing = true;
        assert!(state.validate().is_err());
        state.contacts[0].outgoing_request_id = Some(hex::encode([0x66; 16]));
        state.validate().unwrap();

        let mut state = base();
        state.contacts[0].incoming_request = true;
        state.contacts[0].request_id = Some(hex::encode([0x66; 16]));
        state.contacts[0].outgoing_request = true;
        assert!(state.validate().is_err());
        state.contacts[0].outgoing_request_id = Some(hex::encode([0x67; 16]));
        state.validate().unwrap();

        let mut state = base();
        state.contacts[0].request_id = Some(hex::encode([0x66; 16]));
        state.contacts[0].outgoing_request_id = Some("zz".into());
        assert!(state.validate().is_err());

        let mut state = base();
        state.contacts[0].invitation_token = Some("not-hex".into());
        assert!(state.validate().is_err());

        let mut state = base();
        state.contacts[0].incoming_request = true;
        state.contacts[0].request_id = Some("zz".into());
        assert!(state.validate().is_err());
        state.contacts[0].request_id = Some(hex::encode([0x66; 16]));
        state.validate().unwrap();

        let mut state = base();
        state.contacts[0].verified_address = Some("Vabc".into());
        assert!(state.validate().is_err());

        assert!(serde_json::from_str::<Direction>("\"sideways\"").is_err());
        assert!(serde_json::from_str::<DeliveryState>("\"lost\"").is_err());

        let key = hex::encode([0x55; 33]);
        let stored = message(&key, 1, "hello", 5);
        let mut outgoing = stored.clone();
        outgoing.direction = Direction::Outgoing;
        outgoing.state = DeliveryState::Pending;
        let json = serde_json::to_value(&outgoing).unwrap();
        assert_eq!(json["direction"], "outgoing");
        assert_eq!(json["state"], "pending");

        let mut bad_state = json.clone();
        bad_state["state"] = serde_json::json!("lost");
        assert!(serde_json::from_value::<StoredMessage>(bad_state).is_err());
        let mut bad_direction = json.clone();
        bad_direction["direction"] = serde_json::json!("sideways");
        assert!(serde_json::from_value::<StoredMessage>(bad_direction).is_err());

        let mut state = base();
        state.messages.push(StoredMessage {
            direction: Direction::Outgoing,
            state: DeliveryState::Unconfirmed,
            ..stored
        });
        state.validate().unwrap();
    }

    #[test]
    fn validate_allows_pending_token_and_rejects_accepted_token() {
        let secrets = test_secrets();
        let base = || {
            let mut state = ChatState::new(&secrets.profile_id, 1);
            state.contacts.push(contact([0x55; 33]));
            state.contacts[0].request_id = Some(hex::encode([0x66; 16]));
            state.contacts[0].outgoing_request_id = Some(hex::encode([0x67; 16]));
            state.contacts[0].invitation_token = Some("ab".repeat(32));
            state
        };

        let mut state = base();
        state.contacts[0].outgoing_request = true;
        state.validate().unwrap();

        let mut state = base();
        state.contacts[0].incoming_request = true;
        state.contacts[0].outgoing_request = true;
        state.validate().unwrap();

        let mut state = base();
        state.contacts[0].incoming_request = true;
        state.contacts[0].accepted_incoming = true;
        assert!(state.validate().is_err());

        let mut state = base();
        state.contacts[0].outgoing_request = true;
        state.contacts[0].accepted_outgoing = true;
        assert!(state.validate().is_err());
    }

    #[test]
    fn messages_evict_oldest_at_count_and_byte_caps() {
        let secrets = test_secrets();
        let key = hex::encode([0x55u8; 33]);

        let mut state = ChatState::new(&secrets.profile_id, 1);
        state.updated_at = 1_000_000;
        for index in 0..(MAX_MESSAGES_PER_CONTACT + 50) {
            state
                .messages
                .push(message(&key, index as u64, "x", index as u64));
        }
        assert!(matches!(state.validate(), Err(ChatError::LimitReached)));
        state.enforce_retention();
        assert_eq!(state.messages.len(), MAX_MESSAGES_PER_CONTACT);
        assert_eq!(state.messages.first().unwrap().timestamp, 50);
        assert_eq!(state.messages.last().unwrap().timestamp, 1_049);
        state.validate().unwrap();

        let mut state = ChatState::new(&secrets.profile_id, 1);
        state.updated_at = 1_000_000;
        let mut index = 0u64;
        for contact_byte in 0..11u8 {
            let contact_key = hex::encode([0x10 + contact_byte; 33]);
            for _ in 0..950 {
                state
                    .messages
                    .push(message(&contact_key, index, "x", index));
                index += 1;
            }
        }
        assert_eq!(state.messages.len(), 10_450);
        assert!(matches!(state.validate(), Err(ChatError::LimitReached)));
        state.enforce_retention();
        assert_eq!(state.messages.len(), MAX_TOTAL_MESSAGES);
        assert_eq!(state.messages.first().unwrap().timestamp, 450);
        assert_eq!(state.messages.last().unwrap().timestamp, 10_449);
        state.validate().unwrap();

        let mut state = ChatState::new(&secrets.profile_id, 1);
        state.updated_at = 1_000_000;
        let big_body = "a".repeat(MAX_MESSAGE_BODY);
        let mut index = 0u64;
        for contact_byte in 0..3u8 {
            let contact_key = hex::encode([0x40 + contact_byte; 33]);
            for _ in 0..700 {
                state
                    .messages
                    .push(message(&contact_key, index, &big_body, index));
                index += 1;
            }
        }
        assert_eq!(state.messages.len(), 2_100);
        let total_bytes: usize = state.messages.iter().map(|m| m.body.len()).sum();
        assert!(total_bytes > MAX_STORED_BODY_BYTES);
        assert!(matches!(state.validate(), Err(ChatError::LimitReached)));
        state.enforce_retention();
        let total_bytes: usize = state.messages.iter().map(|m| m.body.len()).sum();
        assert_eq!(total_bytes, MAX_STORED_BODY_BYTES);
        assert_eq!(
            state.messages.len(),
            MAX_STORED_BODY_BYTES / MAX_MESSAGE_BODY
        );
        assert_eq!(state.messages.first().unwrap().timestamp, 52);
        assert_eq!(state.messages.last().unwrap().timestamp, 2_099);
        state.validate().unwrap();
    }

    #[test]
    fn retention_evicts_by_timestamp_then_created_at() {
        let secrets = test_secrets();
        let key = hex::encode([0x55u8; 33]);
        let mut state = ChatState::new(&secrets.profile_id, 1);
        state.updated_at = 1_000_000;
        for index in 0..(MAX_MESSAGES_PER_CONTACT + 25) {
            let mut stored = message(&key, index as u64, "x", 5);
            stored.created_at = index as u64;
            state.messages.push(stored);
        }
        state.enforce_retention();
        assert_eq!(state.messages.len(), MAX_MESSAGES_PER_CONTACT);
        assert_eq!(state.messages.first().unwrap().created_at, 25);
        assert_eq!(state.messages.last().unwrap().created_at, 1_024);
        state.validate().unwrap();
    }

    #[test]
    fn seen_ids_prune_after_one_hour_and_caps() {
        let secrets = test_secrets();
        let key = hex::encode([0x55u8; 33]);

        let mut state = ChatState::new(&secrets.profile_id, 1);
        state.updated_at = 10_000;
        state.seen.push(seen(&key, 1, 6_399));
        state.seen.push(seen(&key, 2, 6_400));
        state.seen.push(seen(&key, 3, 10_000));
        state.enforce_retention();
        assert_eq!(state.seen.len(), 2);
        assert!(state.seen.iter().all(|entry| entry.seen_at >= 6_400));
        assert!(state
            .seen
            .iter()
            .all(|entry| entry.message_id != message_id(1)));
        state.validate().unwrap();

        let mut state = ChatState::new(&secrets.profile_id, 1);
        state.updated_at = 999_000;
        for index in 0..(MAX_SEEN_PER_CONTACT + 50) {
            state
                .seen
                .push(seen(&key, index as u64, 997_000 + index as u64));
        }
        assert!(matches!(state.validate(), Err(ChatError::LimitReached)));
        state.enforce_retention();
        assert_eq!(state.seen.len(), MAX_SEEN_PER_CONTACT);
        assert_eq!(state.seen.first().unwrap().seen_at, 997_050);
        assert_eq!(state.seen.last().unwrap().seen_at, 998_049);
        state.validate().unwrap();

        let mut state = ChatState::new(&secrets.profile_id, 1);
        state.updated_at = 1_000_100;
        let mut index = 0u64;
        for contact_byte in 0..51u8 {
            let contact_key = hex::encode([0x10 + contact_byte; 33]);
            for _ in 0..MAX_SEEN_PER_CONTACT {
                state
                    .seen
                    .push(seen(&contact_key, index, 999_000 + contact_byte as u64));
                index += 1;
            }
        }
        assert_eq!(state.seen.len(), 51_000);
        assert!(matches!(state.validate(), Err(ChatError::LimitReached)));
        state.enforce_retention();
        assert_eq!(state.seen.len(), MAX_SEEN_TOTAL);
        let oldest_contact = hex::encode([0x10u8; 33]);
        assert!(state
            .seen
            .iter()
            .all(|entry| entry.contact_signing_key != oldest_contact));
        state.validate().unwrap();
    }

    #[test]
    fn validate_rejects_bad_message_bodies_and_seen_ids() {
        let secrets = test_secrets();
        let key = hex::encode([0x55u8; 33]);
        let mut state = ChatState::new(&secrets.profile_id, 1);

        state.messages.push(message(&key, 1, "", 1));
        assert!(state.validate().is_err());
        state.messages[0].body = "a".repeat(MAX_MESSAGE_BODY + 1);
        assert!(state.validate().is_err());
        state.messages[0].body = "a".repeat(MAX_MESSAGE_BODY);
        state.validate().unwrap();
        state.messages[0].message_id = "not-hex".into();
        assert!(state.validate().is_err());
        state.messages[0].message_id = message_id(1);
        state.messages[0].contact_signing_key = "bad".into();
        assert!(state.validate().is_err());

        let mut state = ChatState::new(&secrets.profile_id, 2);
        state.seen.push(SeenMessageId {
            message_id: "not-hex".into(),
            contact_signing_key: key.clone(),
            seen_at: 1,
        });
        assert!(state.validate().is_err());
        state.seen[0].message_id = message_id(1);
        state.seen[0].contact_signing_key = "bad".into();
        assert!(state.validate().is_err());
    }

    #[test]
    fn validate_rejects_duplicate_message_and_seen_ids() {
        let secrets = test_secrets();
        let key = hex::encode([0x55u8; 33]);
        let other_key = hex::encode([0x66u8; 33]);

        let mut state = ChatState::new(&secrets.profile_id, 1);
        state.messages.push(message(&key, 1, "one", 1));
        state.messages.push(message(&key, 1, "two", 2));
        assert!(matches!(state.validate(), Err(ChatError::Corrupt(_))));
        let mut allowed = ChatState::new(&secrets.profile_id, 1);
        allowed.messages.push(message(&key, 1, "one", 1));
        allowed.messages.push(message(&other_key, 1, "two", 2));
        allowed.validate().unwrap();

        let mut state = ChatState::new(&secrets.profile_id, 1);
        state.seen.push(seen(&key, 1, 1));
        state.seen.push(seen(&key, 1, 2));
        assert!(matches!(state.validate(), Err(ChatError::Corrupt(_))));
        let mut allowed = ChatState::new(&secrets.profile_id, 1);
        allowed.seen.push(seen(&key, 1, 1));
        allowed.seen.push(seen(&other_key, 1, 1));
        allowed.validate().unwrap();
    }

    #[test]
    fn seen_proofs_validate_dedupe_and_prune_expired() {
        let secrets = test_secrets();
        let key = hex::encode([0x55u8; 33]);
        let proof = |seen_at: u64, issued_at: u64, expires_at: u64| SeenProof {
            contact_signing_key: key.clone(),
            challenge: hex::encode([0x77u8; 16]),
            issued_at,
            expires_at,
            seen_at,
        };

        let mut state = ChatState::new(&secrets.profile_id, 1);
        state.seen_proofs.push(proof(1_000, 1_000, 2_000));
        state.seen_proofs.push(proof(1_100, 1_000, 2_000));
        assert!(matches!(state.validate(), Err(ChatError::Corrupt(_))));

        let mut state = ChatState::new(&secrets.profile_id, 1);
        state.updated_at = 2_000;
        state.seen_proofs.push(proof(1_000, 1_000, 2_000));
        state.seen_proofs.push(proof(1_100, 1_100, 2_500));
        state.enforce_retention();
        assert_eq!(state.seen_proofs.len(), 1);
        assert_eq!(state.seen_proofs[0].expires_at, 2_500);
        state.validate().unwrap();
    }

    #[test]
    fn debug_redacts_contact_tokens_and_message_bodies() {
        let secrets = test_secrets();
        let mut state = ChatState::new(&secrets.profile_id, 1);
        let key = hex::encode([0x55u8; 33]);
        let token = "ab".repeat(32);
        state.contacts.push(contact([0x55; 33]));
        state.contacts[0].invitation_token = Some(token.clone());
        let body = "secret message body";
        state.messages.push(message(&key, 1, body, 1));

        let contact_debug = format!("{:?}", state.contacts[0]);
        assert!(!contact_debug.contains(&token));
        assert!(contact_debug.contains("\"[REDACTED]\""));

        let state_debug = format!("{state:?}");
        assert!(!state_debug.contains(&token));
        assert!(!state_debug.contains(body));
        assert!(state_debug.contains("\"[REDACTED]\""));
    }

    #[test]
    fn stored_message_thread_and_magnet_round_trip() {
        let key = hex::encode([0x55u8; 33]);
        let hash = "ab".repeat(20);
        let body = "secret body text";
        let thread_name = "Secret Thread Name";
        let magnet_name = "Secret Magnet Name";
        let uri = format!("magnet:?xt=urn:btih:{hash}&dn=Secret%20URI");

        let mut stored = message(&key, 1, body, 1);
        stored.thread = Some(ThreadRef::Torrent {
            info_hash: hash.clone(),
            name: Some(thread_name.to_string()),
        });
        stored.magnet = Some(MagnetCard {
            info_hash: hash.clone(),
            name: magnet_name.to_string(),
            total_size: Some(1234),
            magnet: uri.clone(),
        });

        let encoded = serde_json::to_vec(&stored).unwrap();
        let decoded: StoredMessage = serde_json::from_slice(&encoded).unwrap();
        assert_eq!(decoded, stored);
        assert_eq!(decoded.thread, stored.thread);
        assert_eq!(decoded.magnet, stored.magnet);
        match decoded.thread.as_ref().expect("decoded thread") {
            ThreadRef::Torrent { info_hash, name } => {
                assert_eq!(info_hash, &hash);
                assert_eq!(name.as_deref(), Some(thread_name));
            }
            other => panic!("unexpected thread: {other:?}"),
        }
        let decoded_magnet = decoded.magnet.as_ref().expect("decoded magnet");
        assert_eq!(decoded_magnet.info_hash, hash);
        assert_eq!(decoded_magnet.name, magnet_name);
        assert_eq!(decoded_magnet.total_size, Some(1234));
        assert_eq!(decoded_magnet.magnet, uri);

        let mut trade_stored = stored.clone();
        trade_stored.thread = Some(ThreadRef::Trade {
            reference: "ref-1".to_string(),
            label: Some("Secret Trade Label".to_string()),
        });
        trade_stored.magnet = None;
        let trade_decoded: StoredMessage =
            serde_json::from_slice(&serde_json::to_vec(&trade_stored).unwrap()).unwrap();
        match trade_decoded.thread.as_ref().expect("trade thread") {
            ThreadRef::Trade { reference, label } => {
                assert_eq!(reference, "ref-1");
                assert_eq!(label.as_deref(), Some("Secret Trade Label"));
            }
            other => panic!("unexpected thread: {other:?}"),
        }

        let debug = format!("{stored:?}");
        assert!(!debug.contains(body));
        assert!(!debug.contains(thread_name));
        assert!(!debug.contains(magnet_name));
        assert!(!debug.contains(&uri));
        assert!(!debug.contains("magnet:?"));
        assert!(debug.contains("REDACTED"));
    }

    #[test]
    fn validate_messages_checks_structured_bounds() {
        let secrets = test_secrets();
        let key = hex::encode([0x55u8; 33]);
        let hash = "ab".repeat(20);

        let magnet = || MagnetCard {
            info_hash: hash.clone(),
            name: "x".to_string(),
            total_size: None,
            magnet: format!("magnet:?xt=urn:btih:{hash}&dn=x"),
        };

        // Magnet-only with an empty body validates.
        let mut state = ChatState::new(&secrets.profile_id, 1);
        let mut stored = message(&key, 1, "", 1);
        stored.magnet = Some(magnet());
        state.messages.push(stored);
        state.validate().unwrap();

        // Empty body with no magnet fails.
        let mut state = ChatState::new(&secrets.profile_id, 1);
        state.messages.push(message(&key, 1, "", 1));
        assert!(state.validate().is_err());

        // Empty body with only a thread fails.
        let mut state = ChatState::new(&secrets.profile_id, 1);
        let mut stored = message(&key, 1, "", 1);
        stored.thread = Some(ThreadRef::Torrent {
            info_hash: hash.clone(),
            name: None,
        });
        state.messages.push(stored);
        assert!(state.validate().is_err());

        // Mismatched torrent thread and magnet info hash fails.
        let mut state = ChatState::new(&secrets.profile_id, 1);
        let mut stored = message(&key, 1, "hi", 1);
        stored.thread = Some(ThreadRef::Torrent {
            info_hash: hash.clone(),
            name: None,
        });
        stored.magnet = Some(MagnetCard {
            info_hash: "cd".repeat(20),
            name: "x".to_string(),
            total_size: None,
            magnet: format!("magnet:?xt=urn:btih:{}&dn=x", "cd".repeat(20)),
        });
        state.messages.push(stored);
        assert!(state.validate().is_err());

        // Unsafe thread label fails.
        let mut state = ChatState::new(&secrets.profile_id, 1);
        let mut stored = message(&key, 1, "hi", 1);
        stored.thread = Some(ThreadRef::Trade {
            reference: "ref-1".to_string(),
            label: Some("spoof\u{202E}txt".to_string()),
        });
        state.messages.push(stored);
        assert!(state.validate().is_err());

        // Encoded structured payload larger than MAX_MESSAGE_BODY fails.
        let mut state = ChatState::new(&secrets.profile_id, 1);
        let mut stored = message(&key, 1, "hi", 1);
        stored.body = "x".repeat(MAX_MESSAGE_BODY);
        stored.magnet = Some(magnet());
        state.messages.push(stored);
        assert!(state.validate().is_err());
    }

    #[test]
    fn migrate_v2_only_bumps_version() {
        let secrets = test_secrets();
        let key = hex::encode([0x55u8; 33]);
        let block_key = hex::encode([0x66u8; 33]);
        let mut state = ChatState::new(&secrets.profile_id, 1);
        state.version = 2;
        state.enabled = true;
        state.contacts.push(contact([0x55; 33]));
        state.blocks.push(BlockedIdentity {
            signing_key: block_key,
            blocked_at: 2,
        });
        state.messages.push(message(&key, 1, "hello", 1));
        state.seen.push(seen(&key, 1, 1));
        state.seen_proofs.push(SeenProof {
            contact_signing_key: key.clone(),
            challenge: hex::encode([0x77u8; 16]),
            issued_at: 1,
            expires_at: 2,
            seen_at: 1,
        });
        state.invitation = Some(Invitation {
            token: "ab".repeat(32),
            issued_at: 1,
            expires_at: 2,
            redeemed_by: None,
            redeemed_at: None,
        });

        let before = state.clone();
        state.migrate_v2();

        assert_eq!(state.version, CHAT_STATE_VERSION);
        assert_eq!(state.version, 3);
        assert_eq!(state.enabled, before.enabled);
        assert_eq!(state.profile_id, before.profile_id);
        assert_eq!(state.contacts, before.contacts);
        assert_eq!(state.blocks, before.blocks);
        assert_eq!(state.messages, before.messages);
        assert_eq!(state.seen, before.seen);
        assert_eq!(state.seen_proofs, before.seen_proofs);
        assert_eq!(state.invitation, before.invitation);
        assert_eq!(state.created_at, before.created_at);
        assert_eq!(state.updated_at, before.updated_at);
        state.validate().unwrap();
    }
}
