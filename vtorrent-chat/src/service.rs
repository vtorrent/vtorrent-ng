use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use rand::rngs::OsRng;
use rand::RngCore;
use serde::{Deserialize, Serialize};

use crate::contact::{invitation_digest, parse_contact_qr, INVITATION_TTL_SECS};
use crate::error::{ChatError, Result};
use crate::identity::{ChatIdentity, ChatNetwork};
use crate::model::{
    validate_alias, BlockedIdentity, ChatContact, ChatState, DeliveryState, Direction, Invitation,
    SeenMessageId, SeenProof, StoredMessage, MAX_BLOCKS, MAX_CONTACTS, MAX_MESSAGES_PER_CONTACT,
};
use crate::store::ChatStore;
use crate::structured::{
    MagnetCard, StructuredMessage, ThreadFilter, ThreadKey, ThreadRef, ThreadSummary,
};
use crate::wire::{ChatIdentityAssertion, MAX_CLOCK_SKEW_SECS, MAX_MESSAGE_BODY};

/// Maximum pending incoming contact requests before new requests are rejected.
pub const MAX_PENDING_REQUESTS: usize = 50;
/// Maximum new messages per accepted contact in a 60-second window.
pub const MAX_MESSAGES_PER_MINUTE_PER_CONTACT: usize = 30;
const RATE_WINDOW_SECS: u64 = 60;

/// Public chat contact profile with sensitive invitation fields omitted.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChatContactView {
    pub signing_key: String,
    pub noise_key: String,
    pub overlay_node_id: Option<String>,
    pub endpoint: Option<String>,
    #[serde(default)]
    pub endpoint_confirmed: bool,
    pub alias: Option<String>,
    pub added_at: u64,
    pub outgoing_request: bool,
    pub incoming_request: bool,
    pub accepted_incoming: bool,
    pub accepted_outgoing: bool,
    pub request_id: Option<String>,
    pub muted: bool,
    pub presence_enabled: bool,
    pub last_seen_at: Option<u64>,
    pub verified_address: Option<String>,
    pub verified_at: Option<u64>,
}

impl From<&ChatContact> for ChatContactView {
    fn from(contact: &ChatContact) -> Self {
        Self {
            signing_key: contact.signing_key.clone(),
            noise_key: contact.noise_key.clone(),
            overlay_node_id: contact.overlay_node_id.clone(),
            endpoint: contact.endpoint.clone(),
            endpoint_confirmed: contact.endpoint_confirmed,
            alias: contact.alias.clone(),
            added_at: contact.added_at,
            outgoing_request: contact.outgoing_request,
            incoming_request: contact.incoming_request,
            accepted_incoming: contact.accepted_incoming,
            accepted_outgoing: contact.accepted_outgoing,
            request_id: contact.request_id.clone(),
            muted: contact.muted,
            presence_enabled: contact.presence_enabled,
            last_seen_at: contact.last_seen_at,
            verified_address: contact.verified_address.clone(),
            verified_at: contact.verified_at,
        }
    }
}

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
    pub overlay_node_id: Option<String>,
    pub endpoint: Option<String>,
    pub contacts: Vec<ChatContactView>,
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
            .field("overlay_node_id", &self.overlay_node_id)
            .field("endpoint", &self.endpoint)
            .field("contacts", &self.contacts)
            .field("blocks", &self.blocks)
            .finish()
    }
}

/// Active overlay route for a chat profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChatRoute {
    pub overlay_node_id: [u8; 32],
    pub endpoint: Option<SocketAddr>,
}

/// Internal engine view of a pinned contact, including its pending invitation token.
#[derive(Clone, PartialEq, Eq)]
pub struct ChatPeer {
    pub signing_key: String,
    pub noise_key: [u8; 32],
    pub overlay_node_id: [u8; 32],
    pub endpoint: Option<SocketAddr>,
    pub endpoint_confirmed: bool,
    pub invitation_token: Option<[u8; 32]>,
    pub alias: Option<String>,
    pub outgoing_request: bool,
    pub incoming_request: bool,
    pub accepted_incoming: bool,
    pub accepted_outgoing: bool,
    pub request_id: Option<[u8; 16]>,
    pub outgoing_request_id: Option<[u8; 16]>,
    pub muted: bool,
    pub presence_enabled: bool,
}

impl std::fmt::Debug for ChatPeer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChatPeer")
            .field("signing_key", &self.signing_key)
            .field("noise_key", &self.noise_key)
            .field("overlay_node_id", &self.overlay_node_id)
            .field("endpoint", &self.endpoint)
            .field("endpoint_confirmed", &self.endpoint_confirmed)
            .field(
                "invitation_token",
                &self.invitation_token.as_ref().map(|_| "[REDACTED]"),
            )
            .field("alias", &self.alias)
            .field("outgoing_request", &self.outgoing_request)
            .field("incoming_request", &self.incoming_request)
            .field("accepted_incoming", &self.accepted_incoming)
            .field("accepted_outgoing", &self.accepted_outgoing)
            .field("request_id", &self.request_id)
            .field("outgoing_request_id", &self.outgoing_request_id)
            .field("muted", &self.muted)
            .field("presence_enabled", &self.presence_enabled)
            .finish()
    }
}

/// Outcome of processing an incoming contact request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IncomingRequestOutcome {
    Created,
    Idempotent,
    AcceptedContact,
    Rejected,
}

/// Outcome of processing an incoming chat message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IncomingMessageOutcome {
    Stored,
    Duplicate,
    RateLimited,
}

/// Local chat contact operations over one profile store.
pub struct ChatService {
    identity: ChatIdentity,
    store: ChatStore,
    route: Option<ChatRoute>,
}

impl ChatService {
    /// Build a service for one identity and encrypted profile store.
    pub fn new(identity: ChatIdentity, store: ChatStore) -> Self {
        Self {
            identity,
            store,
            route: None,
        }
    }

    /// Build a service with an active overlay route for outgoing contact codes.
    pub fn with_route(identity: ChatIdentity, store: ChatStore, route: ChatRoute) -> Self {
        Self {
            identity,
            store,
            route: Some(route),
        }
    }

    /// Network this service belongs to.
    pub fn network(&self) -> ChatNetwork {
        self.store.network()
    }

    /// Whether the chat profile is currently enabled.
    pub fn is_enabled(&self) -> Result<bool> {
        let state = self.store.load(0)?;
        Ok(state.enabled)
    }

    pub(crate) fn identity(&self) -> &ChatIdentity {
        &self.identity
    }

    pub(crate) fn all_peers(&self) -> Result<Vec<ChatPeer>> {
        let state = self.store.load(0)?;
        let mut counts = std::collections::HashMap::new();
        for id in state
            .contacts
            .iter()
            .filter_map(|c| c.overlay_node_id.as_ref())
        {
            *counts.entry(id).or_insert(0) += 1;
        }
        let mut peers = Vec::new();
        for contact in &state.contacts {
            if contact
                .overlay_node_id
                .as_ref()
                .and_then(|id| counts.get(id))
                == Some(&1)
            {
                let Some(peer) = contact_to_peer(contact)? else {
                    continue;
                };
                peers.push(peer);
            }
        }
        Ok(peers)
    }

    pub(crate) fn routable_peer(&self, signing_key: &str) -> Result<Option<ChatPeer>> {
        let signing_key = validate_signing_key(signing_key)?;
        Ok(self
            .all_peers()?
            .into_iter()
            .find(|peer| peer.signing_key == signing_key))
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
            state.touch(now);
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

    /// Verify and save a contact code as a preview, storing the invitation token.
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
        let endpoint_addr = verified.record.endpoint;
        let endpoint = endpoint_addr.map(|endpoint| endpoint.to_string());
        let endpoint_confirmed = endpoint_addr.is_none_or(is_global_endpoint);
        let invitation_digest = hex::encode(verified.invitation_digest);
        let invitation_token = hex::encode(verified.invitation);

        if let Some(existing) = state
            .contacts
            .iter_mut()
            .find(|contact| contact.signing_key == signing_key)
        {
            let identity_changed = existing.noise_key != noise_key;
            if identity_changed && !replace {
                return Err(ChatError::IdentityChanged);
            }
            existing.noise_key = noise_key;
            existing.overlay_node_id = overlay_node_id;
            existing.endpoint = endpoint;
            existing.endpoint_confirmed = endpoint_confirmed;
            existing.invitation_digest = invitation_digest;
            if identity_changed {
                existing.outgoing_request = false;
                existing.incoming_request = false;
                existing.accepted_incoming = false;
                existing.accepted_outgoing = false;
                existing.request_id = None;
                existing.outgoing_request_id = None;
                existing.last_seen_at = None;
                existing.verified_address = None;
                existing.verified_at = None;
            }
            existing.invitation_token = if existing.accepted_incoming || existing.accepted_outgoing
            {
                None
            } else {
                Some(invitation_token)
            };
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
                endpoint_confirmed,
                alias,
                invitation_digest,
                added_at: now,
                invitation_token: Some(invitation_token),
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
            });
        }
        state.touch(now);
        self.store.save(&state)?;
        self.build_profile(&state, now)
    }

    /// Authorize an outgoing request from a saved preview.
    pub fn prepare_outgoing_request(
        &self,
        signing_key: &str,
        request_id: [u8; 16],
        now: u64,
    ) -> Result<ChatProfile> {
        let signing_key = validate_signing_key(signing_key)?;
        let mut state = self.store.load(now)?;
        let contact = state
            .contacts
            .iter_mut()
            .find(|contact| contact.signing_key == signing_key)
            .ok_or(ChatError::ContactNotFound)?;
        if contact.invitation_token.is_none() {
            return Err(ChatError::Ineligible(
                "contact has no pending invitation token".into(),
            ));
        }
        if contact.overlay_node_id.is_none() {
            return Err(ChatError::Ineligible("contact has no overlay route".into()));
        }
        contact.outgoing_request = true;
        contact.outgoing_request_id = Some(hex::encode(request_id));
        state.touch(now);
        self.store.save(&state)?;
        self.build_profile(&state, now)
    }

    /// Record an authenticated incoming contact request.
    pub fn record_incoming_request(
        &self,
        assertion: &ChatIdentityAssertion,
        token: Option<[u8; 32]>,
        request_id: [u8; 16],
        now: u64,
    ) -> Result<IncomingRequestOutcome> {
        if assertion
            .verify(
                now,
                self.store.network(),
                assertion.noise_key,
                assertion.overlay_node_id,
            )
            .is_err()
        {
            return Ok(IncomingRequestOutcome::Rejected);
        }
        let signing_key = hex::encode(assertion.signing_key);
        let noise_key = hex::encode(assertion.noise_key);
        let overlay_node_id = hex::encode(assertion.overlay_node_id);
        let request_id_hex = hex::encode(request_id);
        let mut state = self.store.load(now)?;
        if state
            .blocks
            .iter()
            .any(|block| block.signing_key == signing_key)
        {
            return Ok(IncomingRequestOutcome::Rejected);
        }

        if let Some(index) = state
            .contacts
            .iter()
            .position(|contact| contact.signing_key == signing_key)
        {
            let (keys_match, accepted_incoming, incoming, existing_request_id) = {
                let contact = &state.contacts[index];
                (
                    contact.noise_key == noise_key
                        && contact.overlay_node_id.as_deref() == Some(overlay_node_id.as_str()),
                    contact.incoming_request && contact.accepted_incoming,
                    contact.incoming_request,
                    contact.request_id.clone(),
                )
            };
            if !keys_match {
                return Ok(IncomingRequestOutcome::Rejected);
            }
            if accepted_incoming {
                return Ok(IncomingRequestOutcome::AcceptedContact);
            }
            if incoming {
                if !redeem_invitation(&mut state, &signing_key, token, now) {
                    return Ok(IncomingRequestOutcome::Rejected);
                }
                if existing_request_id.as_deref() != Some(request_id_hex.as_str()) {
                    return Ok(IncomingRequestOutcome::Rejected);
                }
                state.touch(now);
                self.store.save(&state)?;
                return Ok(IncomingRequestOutcome::Idempotent);
            }
            if pending_request_count(&state) >= MAX_PENDING_REQUESTS {
                return Ok(IncomingRequestOutcome::Rejected);
            }
            if !redeem_invitation(&mut state, &signing_key, token, now) {
                return Ok(IncomingRequestOutcome::Rejected);
            }
            {
                let contact = &mut state.contacts[index];
                contact.incoming_request = true;
                contact.request_id = Some(request_id_hex);
            }
            state.touch(now);
            self.store.save(&state)?;
            return Ok(IncomingRequestOutcome::Created);
        }

        let Some(token) = token else {
            return Ok(IncomingRequestOutcome::Rejected);
        };
        if pending_request_count(&state) >= MAX_PENDING_REQUESTS {
            return Ok(IncomingRequestOutcome::Rejected);
        }
        if !redeem_invitation(&mut state, &signing_key, Some(token), now) {
            return Ok(IncomingRequestOutcome::Rejected);
        }
        if state.contacts.len() >= MAX_CONTACTS {
            return Err(ChatError::LimitReached);
        }
        state.contacts.push(ChatContact {
            signing_key,
            noise_key,
            overlay_node_id: Some(overlay_node_id),
            endpoint: None,
            endpoint_confirmed: true,
            alias: None,
            invitation_digest: hex::encode(invitation_digest(&token)),
            added_at: now,
            invitation_token: None,
            outgoing_request: false,
            incoming_request: true,
            accepted_incoming: false,
            accepted_outgoing: false,
            request_id: Some(request_id_hex),
            outgoing_request_id: None,
            muted: false,
            presence_enabled: false,
            last_seen_at: None,
            verified_address: None,
            verified_at: None,
        });
        state.touch(now);
        self.store.save(&state)?;
        Ok(IncomingRequestOutcome::Created)
    }

    /// Accept a pending incoming contact request.
    pub fn accept_incoming(&self, signing_key: &str, now: u64) -> Result<()> {
        let signing_key = validate_signing_key(signing_key)?;
        let mut state = self.store.load(now)?;
        let contact = state
            .contacts
            .iter_mut()
            .find(|contact| contact.signing_key == signing_key)
            .ok_or(ChatError::ContactNotFound)?;
        if !contact.incoming_request {
            return Err(ChatError::Ineligible(
                "contact has no incoming request".into(),
            ));
        }
        contact.accepted_incoming = true;
        contact.invitation_token = None;
        state.touch(now);
        self.store.save(&state)
    }

    /// Decline a pending incoming contact request.
    pub fn decline_incoming(&self, signing_key: &str, now: u64) -> Result<()> {
        let signing_key = validate_signing_key(signing_key)?;
        let mut state = self.store.load(now)?;
        let contact = state
            .contacts
            .iter_mut()
            .find(|contact| contact.signing_key == signing_key)
            .ok_or(ChatError::ContactNotFound)?;
        if !contact.incoming_request {
            return Err(ChatError::Ineligible(
                "contact has no incoming request".into(),
            ));
        }
        contact.incoming_request = false;
        contact.accepted_incoming = false;
        contact.invitation_token = None;
        clear_unused_request_ids(contact);
        let consume_invitation = state
            .invitation
            .as_ref()
            .is_some_and(|invitation| invitation.redeemed_by.as_deref() == Some(&signing_key));
        if consume_invitation {
            state.invitation = None;
        }
        state.touch(now);
        self.store.save(&state)
    }

    /// Record the peer accepting our outgoing contact request.
    pub fn record_accept(&self, signing_key: &str, now: u64) -> Result<()> {
        let signing_key = validate_signing_key(signing_key)?;
        let mut state = self.store.load(now)?;
        let contact = state
            .contacts
            .iter_mut()
            .find(|contact| contact.signing_key == signing_key)
            .ok_or(ChatError::ContactNotFound)?;
        if !contact.outgoing_request {
            return Err(ChatError::Ineligible(
                "contact has no outgoing request".into(),
            ));
        }
        contact.accepted_outgoing = true;
        contact.invitation_token = None;
        state.touch(now);
        self.store.save(&state)
    }

    /// Record the peer declining our outgoing contact request.
    pub fn record_decline(&self, signing_key: &str, now: u64) -> Result<()> {
        let signing_key = validate_signing_key(signing_key)?;
        let mut state = self.store.load(now)?;
        let contact = state
            .contacts
            .iter_mut()
            .find(|contact| contact.signing_key == signing_key)
            .ok_or(ChatError::ContactNotFound)?;
        if !contact.outgoing_request {
            return Err(ChatError::Ineligible(
                "contact has no outgoing request".into(),
            ));
        }
        contact.outgoing_request = false;
        contact.accepted_outgoing = false;
        contact.invitation_token = None;
        clear_unused_request_ids(contact);
        state.touch(now);
        self.store.save(&state)
    }

    /// Whether this profile may send messages to a contact.
    pub fn can_send(&self, signing_key: &str) -> Result<bool> {
        self.can_exchange(signing_key)
    }

    /// Whether this profile may accept messages from a contact.
    pub fn can_receive(&self, signing_key: &str) -> Result<bool> {
        self.can_exchange(signing_key)
    }

    pub(crate) fn has_pending_delivery(
        &self,
        signing_key: &str,
        overlay: [u8; 32],
    ) -> Result<bool> {
        let state = self.store.load(0)?;
        let route = hex::encode(overlay);
        Ok(state.contacts.iter().any(|contact| {
            contact.signing_key == signing_key
                && contact.overlay_node_id.as_deref() == Some(&route)
                && contact_can_exchange(contact)
        }) && state.messages.iter().any(|message| {
            message.contact_signing_key == signing_key
                && message.direction == Direction::Outgoing
                && message.state == DeliveryState::Pending
        }))
    }

    fn can_exchange(&self, signing_key: &str) -> Result<bool> {
        let signing_key = validate_signing_key(signing_key)?;
        let state = self.store.load(0)?;
        Ok(state
            .contacts
            .iter()
            .find(|contact| contact.signing_key == signing_key)
            .is_some_and(contact_can_exchange))
    }

    /// Queue an outgoing message in the pending state.
    #[allow(clippy::too_many_arguments)]
    pub fn queue_outgoing_message(
        &self,
        signing_key: &str,
        message_id: [u8; 16],
        body: &str,
        thread: Option<ThreadRef>,
        magnet: Option<MagnetCard>,
        timestamp: u64,
        now: u64,
    ) -> Result<StoredMessage> {
        let signing_key = validate_signing_key(signing_key)?;
        validate_message_payload(body, thread.as_ref(), magnet.as_ref())?;
        validate_message_timestamp(timestamp, now)?;
        let mut state = self.store.load(now)?;
        if state
            .blocks
            .iter()
            .any(|block| block.signing_key == signing_key)
        {
            return Err(ChatError::Blocked);
        }
        let allowed = state
            .contacts
            .iter()
            .find(|contact| contact.signing_key == signing_key)
            .ok_or(ChatError::ContactNotFound)
            .map(contact_can_exchange)?;
        if !allowed {
            return Err(ChatError::Ineligible(
                "contact is not accepted for messaging".into(),
            ));
        }
        let message_id_hex = hex::encode(message_id);
        if state
            .messages
            .iter()
            .any(|message| message.message_id == message_id_hex)
        {
            return Err(ChatError::Serialization("duplicate chat message id".into()));
        }
        if recent_message_count(&state, &signing_key, now) >= MAX_MESSAGES_PER_MINUTE_PER_CONTACT {
            return Err(ChatError::RateLimited);
        }
        let message = StoredMessage {
            message_id: message_id_hex,
            contact_signing_key: signing_key,
            direction: Direction::Outgoing,
            body: body.to_string(),
            timestamp,
            state: DeliveryState::Pending,
            attempts: 0,
            next_retry_at: None,
            created_at: now,
            updated_at: now,
            thread,
            magnet,
        };
        state.messages.push(message.clone());
        state.touch(now);
        self.store.save(&state)?;
        Ok(message)
    }

    /// Validate and store an incoming message with deduplication.
    #[allow(clippy::too_many_arguments)]
    pub fn store_incoming_message(
        &self,
        signing_key: &str,
        message_id: [u8; 16],
        body: &str,
        thread: Option<ThreadRef>,
        magnet: Option<MagnetCard>,
        timestamp: u64,
        now: u64,
    ) -> Result<IncomingMessageOutcome> {
        let signing_key = validate_signing_key(signing_key)?;
        validate_message_payload(body, thread.as_ref(), magnet.as_ref())?;
        validate_message_timestamp(timestamp, now)?;
        let mut state = self.store.load(now)?;
        if state
            .blocks
            .iter()
            .any(|block| block.signing_key == signing_key)
        {
            return Err(ChatError::Blocked);
        }
        let allowed = state
            .contacts
            .iter()
            .find(|contact| contact.signing_key == signing_key)
            .ok_or(ChatError::ContactNotFound)
            .map(contact_can_exchange)?;
        if !allowed {
            return Err(ChatError::Ineligible(
                "contact is not accepted for messaging".into(),
            ));
        }
        let message_id_hex = hex::encode(message_id);
        if state.messages.iter().any(|message| {
            message.contact_signing_key == signing_key && message.message_id == message_id_hex
        }) || state.seen.iter().any(|entry| {
            entry.contact_signing_key == signing_key && entry.message_id == message_id_hex
        }) {
            return Ok(IncomingMessageOutcome::Duplicate);
        }
        if recent_message_count(&state, &signing_key, now) >= MAX_MESSAGES_PER_MINUTE_PER_CONTACT {
            return Ok(IncomingMessageOutcome::RateLimited);
        }
        state.messages.push(StoredMessage {
            message_id: message_id_hex.clone(),
            contact_signing_key: signing_key.clone(),
            direction: Direction::Incoming,
            body: body.to_string(),
            timestamp,
            state: DeliveryState::Delivered,
            attempts: 0,
            next_retry_at: None,
            created_at: now,
            updated_at: now,
            thread,
            magnet,
        });
        state.seen.push(SeenMessageId {
            message_id: message_id_hex,
            contact_signing_key: signing_key,
            seen_at: now,
        });
        state.touch(now);
        self.store.save(&state)?;
        Ok(IncomingMessageOutcome::Stored)
    }

    /// Mark an outgoing message as delivered.
    pub fn mark_delivered(&self, message_id: &str, now: u64) -> Result<()> {
        let message_id = normalize_message_id(message_id)?;
        let mut state = self.store.load(now)?;
        let message = state
            .messages
            .iter_mut()
            .find(|message| message.message_id == message_id)
            .ok_or_else(|| ChatError::Ineligible("chat message was not found".into()))?;
        message.state = DeliveryState::Delivered;
        message.next_retry_at = None;
        message.updated_at = now;
        state.touch(now);
        self.store.save(&state)
    }

    /// Record a failed delivery attempt and schedule the next retry.
    pub fn mark_retry(
        &self,
        message_id: &str,
        attempts: u32,
        next_retry_at: u64,
        now: u64,
    ) -> Result<()> {
        self.set_pending(message_id, attempts, Some(next_retry_at), now)
    }

    pub(crate) fn set_pending(
        &self,
        message_id: &str,
        attempts: u32,
        next_retry_at: Option<u64>,
        now: u64,
    ) -> Result<()> {
        let message_id = normalize_message_id(message_id)?;
        let mut state = self.store.load(now)?;
        let message = state
            .messages
            .iter_mut()
            .find(|message| message.message_id == message_id)
            .ok_or_else(|| ChatError::Ineligible("chat message was not found".into()))?;
        message.state = DeliveryState::Pending;
        message.attempts = attempts;
        message.next_retry_at = next_retry_at;
        message.updated_at = now;
        state.touch(now);
        self.store.save(&state)
    }

    /// Mark an outgoing message as unconfirmed after retries exhaust.
    pub fn mark_unconfirmed(&self, message_id: &str, now: u64) -> Result<()> {
        let message_id = normalize_message_id(message_id)?;
        let mut state = self.store.load(now)?;
        let message = state
            .messages
            .iter_mut()
            .find(|message| message.message_id == message_id)
            .ok_or_else(|| ChatError::Ineligible("chat message was not found".into()))?;
        message.state = DeliveryState::Unconfirmed;
        message.next_retry_at = None;
        message.updated_at = now;
        state.touch(now);
        self.store.save(&state)
    }

    pub(crate) fn expire_waiting_messages(&self, signing_key: &str, now: u64) -> Result<()> {
        let mut state = self.store.load(now)?;
        let mut changed = false;
        for message in &mut state.messages {
            if message.contact_signing_key == signing_key
                && message.direction == Direction::Outgoing
                && message.state == DeliveryState::Pending
                && message.next_retry_at.is_none_or(|at| at <= now)
            {
                message.state = DeliveryState::Unconfirmed;
                message.next_retry_at = None;
                message.updated_at = now;
                changed = true;
            }
        }
        if changed {
            state.touch(now);
            self.store.save(&state)?;
        }
        Ok(())
    }

    /// Return pending outgoing messages whose retry time has arrived.
    pub fn due_retries(&self, now: u64) -> Result<Vec<StoredMessage>> {
        let state = self.store.load(now)?;
        let mut due: Vec<StoredMessage> = state
            .messages
            .iter()
            .filter(|message| {
                message.direction == Direction::Outgoing
                    && message.state == DeliveryState::Pending
                    && message.next_retry_at.is_none_or(|at| at <= now)
            })
            .cloned()
            .collect();
        due.sort_by_key(|message| (message.timestamp, message.created_at));
        Ok(due)
    }

    /// List messages for a contact newest first, with timestamp pagination.
    pub fn list_messages(
        &self,
        signing_key: &str,
        limit: usize,
        before_timestamp: Option<u64>,
        filter: ThreadFilter,
    ) -> Result<Vec<StoredMessage>> {
        filter.validate()?;
        let signing_key = validate_signing_key(signing_key)?;
        let state = self.store.load(0)?;
        let mut messages: Vec<StoredMessage> = state
            .messages
            .iter()
            .filter(|message| {
                message.contact_signing_key == signing_key
                    && filter.matches(message.thread.as_ref())
                    && before_timestamp.is_none_or(|before| message.timestamp < before)
            })
            .cloned()
            .collect();
        messages.sort_by(|left, right| {
            (right.timestamp, right.created_at, &right.message_id).cmp(&(
                left.timestamp,
                left.created_at,
                &left.message_id,
            ))
        });
        let limit = limit.min(MAX_MESSAGES_PER_CONTACT);
        messages.truncate(limit);
        Ok(messages)
    }

    /// Summarize a contact's threads newest first, without any message bodies.
    pub fn list_threads(&self, signing_key: &str) -> Result<Vec<ThreadSummary>> {
        let signing_key = validate_signing_key(signing_key)?;
        let state = self.store.load(0)?;

        struct Group {
            key: ThreadKey,
            last_message_at: u64,
            label: Option<(u64, u64, String)>,
        }

        let mut groups: Vec<Group> = Vec::new();
        for message in state
            .messages
            .iter()
            .filter(|message| message.contact_signing_key == signing_key)
        {
            let Some(thread) = message.thread.as_ref() else {
                continue;
            };
            let key = thread.key();
            let label = thread.label().filter(|label| !label.is_empty());
            match groups.iter().position(|group| group.key == key) {
                Some(index) => {
                    let group = &mut groups[index];
                    group.last_message_at = group.last_message_at.max(message.timestamp);
                    if let Some(label) = label {
                        let candidate = (message.timestamp, message.created_at, label.to_string());
                        if group.label.as_ref().is_none_or(|(at, created_at, _)| {
                            candidate.0 > *at || (candidate.0 == *at && candidate.1 > *created_at)
                        }) {
                            group.label = Some(candidate);
                        }
                    }
                }
                None => {
                    groups.push(Group {
                        key,
                        last_message_at: message.timestamp,
                        label: label.map(|label| {
                            (message.timestamp, message.created_at, label.to_string())
                        }),
                    });
                }
            }
        }

        let mut summaries: Vec<ThreadSummary> = groups
            .into_iter()
            .map(|group| ThreadSummary {
                thread: thread_ref_from_key(&group.key, group.label.map(|(_, _, label)| label)),
                last_message_at: group.last_message_at,
            })
            .collect();

        summaries.sort_by(|left, right| {
            right
                .last_message_at
                .cmp(&left.last_message_at)
                .then_with(|| thread_kind_rank(&left.thread).cmp(&thread_kind_rank(&right.thread)))
                .then_with(|| left.thread.identifier().cmp(right.thread.identifier()))
        });

        Ok(summaries)
    }

    /// Mute or unmute notifications for a contact.
    pub fn set_muted(&self, signing_key: &str, muted: bool, now: u64) -> Result<()> {
        let signing_key = validate_signing_key(signing_key)?;
        let mut state = self.store.load(now)?;
        let contact = state
            .contacts
            .iter_mut()
            .find(|contact| contact.signing_key == signing_key)
            .ok_or(ChatError::ContactNotFound)?;
        contact.muted = muted;
        state.touch(now);
        self.store.save(&state)
    }

    /// Enable or disable presence heartbeats for a contact.
    pub fn set_presence_enabled(&self, signing_key: &str, enabled: bool, now: u64) -> Result<()> {
        let signing_key = validate_signing_key(signing_key)?;
        let mut state = self.store.load(now)?;
        let contact = state
            .contacts
            .iter_mut()
            .find(|contact| contact.signing_key == signing_key)
            .ok_or(ChatError::ContactNotFound)?;
        contact.presence_enabled = enabled;
        state.touch(now);
        self.store.save(&state)
    }

    /// Record an authenticated presence heartbeat from a contact.
    pub fn record_presence(&self, signing_key: &str, now: u64) -> Result<()> {
        let signing_key = validate_signing_key(signing_key)?;
        let mut state = self.store.load(now)?;
        let contact = state
            .contacts
            .iter_mut()
            .find(|contact| contact.signing_key == signing_key)
            .ok_or(ChatError::ContactNotFound)?;
        contact.last_seen_at = Some(now);
        state.touch(now);
        self.store.save(&state)
    }

    /// Store a newly seen verified address-control proof for a contact.
    ///
    /// Returns `Ok(false)` for an already-recorded proof, leaving the contact and
    /// proof history unchanged.
    pub fn record_address_proof(
        &self,
        signing_key: &str,
        address: &str,
        challenge: &[u8; 16],
        issued_at: u64,
        expires_at: u64,
        now: u64,
    ) -> Result<bool> {
        let signing_key = validate_signing_key(signing_key)?;
        if address.is_empty()
            || address.len() > 128
            || address.chars().any(char::is_control)
            || vtorrent_core::address::Address::parse(address).is_err()
        {
            return Err(ChatError::Serialization(
                "invalid verified chat address".into(),
            ));
        }
        let mut state = self.store.load(now)?;
        let contact_index = state
            .contacts
            .iter()
            .position(|contact| contact.signing_key == signing_key)
            .ok_or(ChatError::ContactNotFound)?;
        let challenge_hex = hex::encode(challenge);
        if state.seen_proofs.iter().any(|proof| {
            proof.contact_signing_key == signing_key
                && proof.challenge == challenge_hex
                && proof.issued_at == issued_at
        }) {
            return Ok(false);
        }
        let contact = &mut state.contacts[contact_index];
        contact.verified_address = Some(address.to_string());
        contact.verified_at = Some(now);
        state.seen_proofs.push(SeenProof {
            contact_signing_key: signing_key,
            challenge: challenge_hex,
            issued_at,
            expires_at,
            seen_at: now,
        });
        state.touch(now);
        self.store.save(&state)?;
        Ok(true)
    }

    /// Explicitly allow dialing a contact's local-network endpoint.
    pub fn confirm_endpoint(&self, signing_key: &str, now: u64) -> Result<ChatProfile> {
        let signing_key = validate_signing_key(signing_key)?;
        let mut state = self.store.load(now)?;
        let contact = state
            .contacts
            .iter_mut()
            .find(|contact| contact.signing_key == signing_key)
            .ok_or(ChatError::ContactNotFound)?;
        contact.endpoint_confirmed = true;
        state.touch(now);
        self.store.save(&state)?;
        self.build_profile(&state, now)
    }

    /// Look up the pinned route and pending invitation token for an engine.
    #[allow(clippy::type_complexity)]
    pub fn contact_route(
        &self,
        signing_key: &str,
    ) -> Result<Option<(String, [u8; 32], Option<SocketAddr>, Option<[u8; 32]>)>> {
        Ok(self.contact_peer(signing_key)?.map(|peer| {
            (
                peer.signing_key,
                peer.overlay_node_id,
                peer.endpoint,
                peer.invitation_token,
            )
        }))
    }

    /// Look up the pinned peer keys, route, pending token, and request state for an engine.
    pub fn contact_peer(&self, signing_key: &str) -> Result<Option<ChatPeer>> {
        let signing_key = validate_signing_key(signing_key)?;
        let state = self.store.load(0)?;
        let Some(contact) = state
            .contacts
            .iter()
            .find(|contact| contact.signing_key == signing_key)
        else {
            return Ok(None);
        };
        contact_to_peer(contact)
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
            overlay_node_id: self.route.map(|route| hex::encode(route.overlay_node_id)),
            endpoint: self
                .route
                .and_then(|route| route.endpoint)
                .map(|endpoint| endpoint.to_string()),
            contacts: state.contacts.iter().map(ChatContactView::from).collect(),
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
        let overlay_node_id = self.route.map(|route| route.overlay_node_id);
        let endpoint = self.route.and_then(|route| route.endpoint);
        Ok(Some(self.identity.contact_qr_with_token(
            self.store.network(),
            overlay_node_id,
            endpoint,
            token,
            invitation.issued_at,
            invitation.expires_at,
        )?))
    }
}

fn contact_can_exchange(contact: &ChatContact) -> bool {
    match (contact.outgoing_request, contact.incoming_request) {
        (true, true) => contact.accepted_incoming && contact.accepted_outgoing,
        (true, false) => contact.accepted_outgoing,
        (false, true) => contact.accepted_incoming,
        (false, false) => false,
    }
}

fn pending_request_count(state: &ChatState) -> usize {
    state
        .contacts
        .iter()
        .filter(|contact| contact.incoming_request && !contact.accepted_incoming)
        .count()
}

fn recent_message_count(state: &ChatState, signing_key: &str, now: u64) -> usize {
    let cutoff = now.saturating_sub(RATE_WINDOW_SECS);
    state
        .messages
        .iter()
        .filter(|message| message.contact_signing_key == signing_key && message.created_at > cutoff)
        .count()
}

fn contact_to_peer(contact: &ChatContact) -> Result<Option<ChatPeer>> {
    let Some(overlay_node_id) = contact.overlay_node_id.as_deref() else {
        return Ok(None);
    };
    let overlay_node_id = decode_hex_fixed::<32>(overlay_node_id, "overlay node id")?;
    let noise_key = decode_hex_fixed::<32>(&contact.noise_key, "noise key")?;
    let endpoint = match contact.endpoint.as_deref() {
        Some(endpoint) => Some(
            endpoint
                .parse::<SocketAddr>()
                .map_err(|_| ChatError::Corrupt("invalid contact endpoint".into()))?,
        ),
        None => None,
    };
    let invitation_token = match contact.invitation_token.as_deref() {
        Some(token) => Some(decode_hex_fixed::<32>(token, "invitation token")?),
        None => None,
    };
    let request_id = match contact.request_id.as_deref() {
        Some(request_id) => Some(decode_hex_fixed::<16>(request_id, "request id")?),
        None => None,
    };
    let outgoing_request_id = match contact.outgoing_request_id.as_deref() {
        Some(request_id) => Some(decode_hex_fixed::<16>(request_id, "outgoing request id")?),
        None => None,
    };
    Ok(Some(ChatPeer {
        signing_key: contact.signing_key.clone(),
        noise_key,
        overlay_node_id,
        endpoint,
        endpoint_confirmed: contact.endpoint_confirmed,
        invitation_token,
        alias: contact.alias.clone(),
        outgoing_request: contact.outgoing_request,
        incoming_request: contact.incoming_request,
        accepted_incoming: contact.accepted_incoming,
        accepted_outgoing: contact.accepted_outgoing,
        request_id,
        outgoing_request_id,
        muted: contact.muted,
        presence_enabled: contact.presence_enabled,
    }))
}

fn redeem_invitation(
    state: &mut ChatState,
    signing_key: &str,
    token: Option<[u8; 32]>,
    now: u64,
) -> bool {
    let Some(token) = token else {
        return false;
    };
    let Some(invitation) = state.invitation.as_mut() else {
        return false;
    };
    if invitation.expires_at <= now {
        return false;
    }
    let Ok(expected) = decode_hex_fixed::<32>(&invitation.token, "invitation token") else {
        return false;
    };
    if expected != token {
        return false;
    }
    match invitation.redeemed_by.as_deref() {
        None => {
            invitation.redeemed_by = Some(signing_key.to_string());
            invitation.redeemed_at = Some(now);
            true
        }
        Some(redeemer) => redeemer == signing_key,
    }
}

fn clear_unused_request_ids(contact: &mut ChatContact) {
    if !contact.incoming_request {
        contact.request_id = None;
    }
    if !contact.outgoing_request {
        contact.outgoing_request_id = None;
    }
}

/// Whether a contact endpoint is globally routable and safe to dial without confirmation.
pub fn is_global_endpoint(endpoint: SocketAddr) -> bool {
    match endpoint.ip() {
        IpAddr::V4(ip) => is_global_ipv4(ip),
        IpAddr::V6(ip) => is_global_ipv6(ip),
    }
}

fn is_global_ipv4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    if a == 0
        || a == 10
        || a == 127
        || a >= 224
        || (a == 100 && (64..=127).contains(&b))
        || (a == 169 && b == 254)
        || (a == 172 && (16..=31).contains(&b))
        || (a == 192 && b == 168)
        || (a == 192 && b == 0 && (c == 0 || c == 2))
        || (a == 192 && b == 88 && c == 99)
        || (a == 198 && (b == 18 || b == 19))
        || (a == 198 && b == 51 && c == 100)
        || (a == 203 && b == 0 && c == 113)
    {
        return false;
    }
    true
}

fn is_global_ipv6(ip: Ipv6Addr) -> bool {
    if let Some(mapped) = ip.to_ipv4_mapped() {
        return is_global_ipv4(mapped);
    }
    if ip.is_unspecified() || ip.is_loopback() {
        return false;
    }
    let segments = ip.segments();
    let first = segments[0];
    if (first & 0xff00) == 0xff00 {
        return false;
    }
    if (first & 0xfe00) == 0xfc00 {
        return false;
    }
    if (first & 0xffc0) == 0xfe80 || (first & 0xffc0) == 0xfec0 {
        return false;
    }
    if (first & 0xe000) != 0x2000 {
        return false;
    }
    if first == 0x2001 && segments[1] == 0x0db8 {
        return false;
    }
    if first == 0x2001 && segments[1] == 0x0002 && segments[2] == 0 {
        return false;
    }
    if first == 0x2002 {
        let v4 = Ipv4Addr::new(
            (segments[1] >> 8) as u8,
            segments[1] as u8,
            (segments[2] >> 8) as u8,
            segments[2] as u8,
        );
        return is_global_ipv4(v4);
    }
    true
}

fn validate_message_body(body: &str) -> Result<()> {
    if body.is_empty() {
        return Err(ChatError::Serialization(
            "chat message body is empty".into(),
        ));
    }
    if body.len() > MAX_MESSAGE_BODY {
        return Err(ChatError::Serialization(
            "chat message body exceeds maximum size".into(),
        ));
    }
    Ok(())
}

fn validate_message_payload(
    body: &str,
    thread: Option<&ThreadRef>,
    magnet: Option<&MagnetCard>,
) -> Result<()> {
    if thread.is_none() && magnet.is_none() {
        return validate_message_body(body);
    }
    let message = StructuredMessage::new(body, thread.cloned(), magnet.cloned());
    message.validate()?;
    message.encode()?;
    Ok(())
}

fn thread_ref_from_key(key: &ThreadKey, label: Option<String>) -> ThreadRef {
    match key {
        ThreadKey::Torrent(info_hash) => ThreadRef::Torrent {
            info_hash: info_hash.clone(),
            name: label,
        },
        ThreadKey::Trade(reference) => ThreadRef::Trade {
            reference: reference.clone(),
            label,
        },
    }
}

fn thread_kind_rank(thread: &ThreadRef) -> u8 {
    match thread {
        ThreadRef::Torrent { .. } => 0,
        ThreadRef::Trade { .. } => 1,
    }
}

fn validate_message_timestamp(timestamp: u64, now: u64) -> Result<()> {
    if timestamp.abs_diff(now) > MAX_CLOCK_SKEW_SECS {
        return Err(ChatError::Serialization(
            "chat message timestamp is outside the allowed window".into(),
        ));
    }
    Ok(())
}

fn normalize_message_id(value: &str) -> Result<String> {
    let bytes = hex::decode(value)
        .map_err(|_| ChatError::Serialization("invalid chat message id".into()))?;
    if bytes.len() != 16 {
        return Err(ChatError::Serialization("invalid chat message id".into()));
    }
    Ok(hex::encode(bytes))
}

fn decode_hex_fixed<const N: usize>(value: &str, label: &str) -> Result<[u8; N]> {
    let bytes = hex::decode(value).map_err(|_| ChatError::Corrupt(format!("invalid {label}")))?;
    bytes
        .try_into()
        .map_err(|_| ChatError::Corrupt(format!("invalid {label}")))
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
    use std::net::SocketAddr;

    use super::*;
    use crate::identity::tests::test_secrets;
    use crate::identity::MAX_ALIAS_BYTES;
    use crate::identity::{ChatIdentity, ChatNetwork, ChatSecrets};
    use crate::model::{
        ChatContact, DeliveryState, Direction, MAX_CONTACTS, MAX_MESSAGES_PER_CONTACT,
    };
    use crate::store::ChatStore;
    use crate::structured::{MagnetCard, ThreadFilter, ThreadRef, MAX_THREAD_LABEL_BYTES};
    use crate::wire::{ChatIdentityAssertion, MAX_MESSAGE_BODY};
    use vtorrent_core::address::Address;

    const NOW: u64 = 1_700_000_000;

    struct Peer {
        service: ChatService,
        identity: ChatIdentity,
        _dir: tempfile::TempDir,
        overlay: [u8; 32],
        key: String,
        token: [u8; 32],
        qr: String,
    }

    fn routed_service(
        secrets: &ChatSecrets,
        overlay: [u8; 32],
        endpoint: Option<SocketAddr>,
    ) -> (ChatService, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let identity = ChatIdentity::from_secrets(secrets).unwrap();
        let store = ChatStore::new(dir.path(), ChatNetwork::Testnet, secrets).unwrap();
        let service = ChatService::with_route(
            identity,
            store,
            ChatRoute {
                overlay_node_id: overlay,
                endpoint,
            },
        );
        (service, dir)
    }

    fn assertion_for(
        identity: &ChatIdentity,
        overlay: [u8; 32],
        now: u64,
    ) -> ChatIdentityAssertion {
        ChatIdentityAssertion::sign(identity, ChatNetwork::Testnet, overlay, now, now + 3_600)
            .unwrap()
    }

    fn peer_from(secrets: &ChatSecrets, overlay: [u8; 32], endpoint: Option<SocketAddr>) -> Peer {
        let identity = ChatIdentity::from_secrets(secrets).unwrap();
        let key = hex::encode(identity.signing_public());
        let (service, dir) = routed_service(secrets, overlay, endpoint);
        let profile = service.enable(NOW).unwrap();
        let qr = profile.qr.unwrap();
        let token = parse_contact_qr(&qr, NOW, ChatNetwork::Testnet)
            .unwrap()
            .invitation;
        Peer {
            service,
            identity,
            _dir: dir,
            overlay,
            key,
            token,
            qr,
        }
    }

    fn peer(byte: u8, overlay: [u8; 32], endpoint: Option<SocketAddr>) -> Peer {
        peer_from(&other_secrets(byte), overlay, endpoint)
    }

    fn accepted_pair(now: u64) -> (Peer, Peer) {
        let alice = peer(0x11, [0xa1; 32], None);
        let bob = peer(0x55, [0xb2; 32], None);
        alice
            .service
            .import_contact(&bob.qr, Some("Bob"), false, now + 1)
            .unwrap();
        alice
            .service
            .prepare_outgoing_request(&bob.key, [0x01; 16], now + 2)
            .unwrap();
        let request = assertion_for(&alice.identity, alice.overlay, now);
        assert_eq!(
            bob.service
                .record_incoming_request(&request, Some(bob.token), [0x01; 16], now + 3)
                .unwrap(),
            IncomingRequestOutcome::Created
        );
        bob.service.accept_incoming(&alice.key, now + 4).unwrap();
        alice.service.record_accept(&bob.key, now + 4).unwrap();
        (alice, bob)
    }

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
    fn local_endpoints_require_confirmation_but_global_endpoints_do_not() {
        let global: SocketAddr = "8.8.8.8:22526".parse().unwrap();
        let local: SocketAddr = "192.168.1.5:22526".parse().unwrap();
        for address in [
            "127.0.0.1:22526",
            "10.0.0.1:22526",
            "172.16.0.1:22526",
            "169.254.1.1:22526",
            "100.64.0.1:22526",
            "0.0.0.0:22526",
            "224.0.0.1:22526",
            "255.255.255.255:22526",
            "192.0.2.1:22526",
            "[::1]:22526",
            "[fe80::1]:22526",
            "[fc00::1]:22526",
            "[fd00::1]:22526",
            "[ff02::1]:22526",
            "[::]:22526",
            "[::ffff:127.0.0.1]:22526",
        ] {
            let endpoint: SocketAddr = address.parse().unwrap();
            assert!(!is_global_endpoint(endpoint), "{address}");
        }
        for address in [
            "8.8.8.8:22526",
            "1.1.1.1:22526",
            "93.184.216.34:22526",
            "[2001:4860:4860::8888]:22526",
            "[::ffff:8.8.8.8]:22526",
        ] {
            let endpoint: SocketAddr = address.parse().unwrap();
            assert!(is_global_endpoint(endpoint), "{address}");
        }

        let alice_secrets = other_secrets(0x11);
        let (alice, _dir) = routed_service(&alice_secrets, [0xaa; 32], None);
        let bob_local = peer(0x55, [0xbb; 32], Some(local));
        let profile = alice
            .import_contact(&bob_local.qr, Some("Bob"), false, NOW + 1)
            .unwrap();
        assert_eq!(profile.contacts[0].endpoint, Some(local.to_string()));
        assert!(!profile.contacts[0].endpoint_confirmed);
        assert!(
            !alice
                .contact_peer(&bob_local.key)
                .unwrap()
                .unwrap()
                .endpoint_confirmed
        );
        let profile = alice.confirm_endpoint(&bob_local.key, NOW + 2).unwrap();
        assert!(profile.contacts[0].endpoint_confirmed);
        assert!(
            alice
                .contact_peer(&bob_local.key)
                .unwrap()
                .unwrap()
                .endpoint_confirmed
        );

        let bob_global = peer(0x66, [0xcc; 32], Some(global));
        let profile = alice
            .import_contact(&bob_global.qr, Some("Carol"), false, NOW + 3)
            .unwrap();
        let contact = profile
            .contacts
            .iter()
            .find(|contact| contact.signing_key == bob_global.key)
            .unwrap();
        assert_eq!(contact.endpoint, Some(global.to_string()));
        assert!(contact.endpoint_confirmed);

        let bob_none = peer(0x77, [0xdd; 32], None);
        let profile = alice
            .import_contact(&bob_none.qr, Some("Dave"), false, NOW + 4)
            .unwrap();
        let contact = profile
            .contacts
            .iter()
            .find(|contact| contact.signing_key == bob_none.key)
            .unwrap();
        assert_eq!(contact.endpoint, None);
        assert!(contact.endpoint_confirmed);
    }

    #[test]
    fn duplicate_incoming_message_after_seen_retention_is_still_deduplicated() {
        let (alice, bob) = accepted_pair(NOW);
        let message_id = [0x52; 16];
        let start = NOW + 5;
        assert_eq!(
            bob.service
                .store_incoming_message(&alice.key, message_id, "hello", None, None, start, start)
                .unwrap(),
            IncomingMessageOutcome::Stored
        );
        let future = start + crate::model::SEEN_RETENTION_SECS + 100;
        bob.service.set_muted(&alice.key, false, future).unwrap();
        let state = bob.service.store.load(future).unwrap();
        assert!(state.seen.is_empty());
        assert_eq!(state.messages.len(), 1);
        assert_eq!(
            bob.service
                .store_incoming_message(&alice.key, message_id, "hello", None, None, future, future)
                .unwrap(),
            IncomingMessageOutcome::Duplicate
        );
        let state = bob.service.store.load(future).unwrap();
        assert_eq!(state.messages.len(), 1);
        assert!(state.seen.is_empty());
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

    #[test]
    fn preview_contact_stores_token_without_sending() {
        let endpoint: SocketAddr = "192.0.2.10:22526".parse().unwrap();
        let bob = peer(0x55, [0xbb; 32], Some(endpoint));
        assert_eq!(
            bob.service.profile(NOW).unwrap().overlay_node_id,
            Some(hex::encode([0xbb; 32]))
        );
        assert_eq!(
            bob.service.profile(NOW).unwrap().endpoint,
            Some(endpoint.to_string())
        );
        let alice_secrets = other_secrets(0x11);
        let (alice, _dir) = routed_service(&alice_secrets, [0xaa; 32], None);
        let profile = alice
            .import_contact(&bob.qr, Some("Bob"), false, NOW + 1)
            .unwrap();
        let contact = &profile.contacts[0];
        assert!(!contact.outgoing_request);
        assert!(!contact.incoming_request);
        assert!(!contact.accepted_incoming);
        assert!(!contact.accepted_outgoing);

        let token_hex = hex::encode(bob.token);
        let state = alice.store.load(NOW + 2).unwrap();
        assert_eq!(
            state.contacts[0].invitation_token.as_deref(),
            Some(token_hex.as_str())
        );

        let json = serde_json::to_string(&profile).unwrap();
        assert!(!json.contains(&token_hex));
        assert!(!json.contains("invitation_token"));
        assert!(!json.contains("invitation_digest"));
        let debug = format!("{profile:?}");
        assert!(!debug.contains(&token_hex));
        assert!(!debug.contains("invitation_token"));

        let verified = parse_contact_qr(&bob.qr, NOW + 1, ChatNetwork::Testnet).unwrap();
        assert_eq!(verified.invitation, bob.token);
        let verified_debug = format!("{verified:?}");
        assert!(!verified_debug.contains(&token_hex));
        assert!(verified_debug.contains("REDACTED"));
    }

    #[test]
    fn incoming_request_redeems_invitation_once() {
        let bob_secrets = other_secrets(0x55);
        let bob_identity = ChatIdentity::from_secrets(&bob_secrets).unwrap();
        let bob_key = hex::encode(bob_identity.signing_public());
        let charlie_secrets = other_secrets(0x77);
        let charlie_identity = ChatIdentity::from_secrets(&charlie_secrets).unwrap();

        let (alice, _dir) = test_service();
        let profile = alice.enable(NOW).unwrap();
        let invitation =
            parse_contact_qr(profile.qr.as_deref().unwrap(), NOW, ChatNetwork::Testnet)
                .unwrap()
                .invitation;
        let bob_assertion = assertion_for(&bob_identity, [0x55; 32], NOW);
        let charlie_assertion = assertion_for(&charlie_identity, [0x66; 32], NOW);
        let request_id = [0x12; 16];

        assert_eq!(
            alice
                .record_incoming_request(&bob_assertion, Some([0x99; 32]), request_id, NOW + 1)
                .unwrap(),
            IncomingRequestOutcome::Rejected
        );
        assert_eq!(
            alice
                .record_incoming_request(&bob_assertion, None, request_id, NOW + 1)
                .unwrap(),
            IncomingRequestOutcome::Rejected
        );
        assert_eq!(
            alice
                .store
                .load(NOW + 1)
                .unwrap()
                .invitation
                .unwrap()
                .redeemed_by,
            None
        );

        assert_eq!(
            alice
                .record_incoming_request(&bob_assertion, Some(invitation), request_id, NOW + 2)
                .unwrap(),
            IncomingRequestOutcome::Created
        );
        let state = alice.store.load(NOW + 2).unwrap();
        let stored_invitation = state.invitation.as_ref().unwrap();
        assert_eq!(
            stored_invitation.redeemed_by.as_deref(),
            Some(bob_key.as_str())
        );
        assert_eq!(stored_invitation.redeemed_at, Some(NOW + 2));
        let contact = state
            .contacts
            .iter()
            .find(|contact| contact.signing_key == bob_key)
            .unwrap();
        assert!(contact.incoming_request);
        assert!(!contact.outgoing_request);
        assert!(!contact.accepted_incoming);
        assert_eq!(
            contact.request_id.as_deref(),
            Some(hex::encode(request_id).as_str())
        );
        assert_eq!(contact.invitation_token, None);

        assert_eq!(
            alice
                .record_incoming_request(&bob_assertion, Some(invitation), request_id, NOW + 3)
                .unwrap(),
            IncomingRequestOutcome::Idempotent
        );
        assert_eq!(alice.store.load(NOW + 3).unwrap().contacts.len(), 1);
        assert_eq!(
            alice
                .store
                .load(NOW + 3)
                .unwrap()
                .invitation
                .unwrap()
                .redeemed_at,
            Some(NOW + 2)
        );

        assert_eq!(
            alice
                .record_incoming_request(&charlie_assertion, Some(invitation), request_id, NOW + 4)
                .unwrap(),
            IncomingRequestOutcome::Rejected
        );
        assert_eq!(alice.store.load(NOW + 4).unwrap().contacts.len(), 1);

        let (expired, _dir2) = test_service();
        let expired_profile = expired.enable(NOW).unwrap();
        let expired_verified = parse_contact_qr(
            expired_profile.qr.as_deref().unwrap(),
            NOW,
            ChatNetwork::Testnet,
        )
        .unwrap();
        let expired_at = expired_verified.record.expires_at;
        let later_assertion = assertion_for(&bob_identity, [0x55; 32], expired_at);
        assert_eq!(
            expired
                .record_incoming_request(
                    &later_assertion,
                    Some(expired_verified.invitation),
                    request_id,
                    expired_at
                )
                .unwrap(),
            IncomingRequestOutcome::Rejected
        );
        assert!(expired.store.load(expired_at).unwrap().contacts.is_empty());
    }

    #[test]
    fn invalid_assertions_are_rejected_without_redeeming() {
        let bob_identity = ChatIdentity::from_secrets(&other_secrets(0x55)).unwrap();
        let (alice, _dir) = test_service();
        let profile = alice.enable(NOW).unwrap();
        let invitation =
            parse_contact_qr(profile.qr.as_deref().unwrap(), NOW, ChatNetwork::Testnet)
                .unwrap()
                .invitation;
        let request_id = [0x12; 16];

        let wrong_network = ChatIdentityAssertion::sign(
            &bob_identity,
            ChatNetwork::Mainnet,
            [0x55; 32],
            NOW,
            NOW + 3_600,
        )
        .unwrap();
        assert_eq!(
            alice
                .record_incoming_request(&wrong_network, Some(invitation), request_id, NOW + 1)
                .unwrap(),
            IncomingRequestOutcome::Rejected
        );

        let mut tampered = assertion_for(&bob_identity, [0x55; 32], NOW);
        tampered.signature[0] ^= 0x01;
        assert_eq!(
            alice
                .record_incoming_request(&tampered, Some(invitation), request_id, NOW + 1)
                .unwrap(),
            IncomingRequestOutcome::Rejected
        );

        let expired_assertion = assertion_for(&bob_identity, [0x55; 32], NOW);
        assert_eq!(
            alice
                .record_incoming_request(
                    &expired_assertion,
                    Some(invitation),
                    request_id,
                    NOW + 3_601
                )
                .unwrap(),
            IncomingRequestOutcome::Rejected
        );

        let future_assertion = assertion_for(&bob_identity, [0x55; 32], NOW + 1_000);
        assert_eq!(
            alice
                .record_incoming_request(&future_assertion, Some(invitation), request_id, NOW + 1)
                .unwrap(),
            IncomingRequestOutcome::Rejected
        );

        let state = alice.store.load(NOW + 1).unwrap();
        assert!(state.contacts.is_empty());
        assert_eq!(state.invitation.unwrap().redeemed_by, None);
    }

    #[test]
    fn pinned_contact_request_requires_matching_assertion() {
        let alice_secrets = other_secrets(0x11);
        let (alice, _dir) = routed_service(&alice_secrets, [0xaa; 32], None);
        let alice_profile = alice.enable(NOW).unwrap();
        let alice_token = parse_contact_qr(
            alice_profile.qr.as_deref().unwrap(),
            NOW,
            ChatNetwork::Testnet,
        )
        .unwrap()
        .invitation;

        let bob_secrets = other_secrets(0x55);
        let bob_identity = ChatIdentity::from_secrets(&bob_secrets).unwrap();
        let bob_key = hex::encode(bob_identity.signing_public());
        let bob_overlay = [0xbb; 32];
        let bob_qr = bob_identity
            .contact_qr(ChatNetwork::Testnet, Some(bob_overlay), None, NOW)
            .unwrap();
        alice
            .import_contact(&bob_qr, Some("Bob"), false, NOW + 1)
            .unwrap();

        let changed_overlay = assertion_for(&bob_identity, [0xbc; 32], NOW);
        assert_eq!(
            alice
                .record_incoming_request(&changed_overlay, Some(alice_token), [0x01; 16], NOW + 2)
                .unwrap(),
            IncomingRequestOutcome::Rejected
        );

        let changed_noise_secrets =
            ChatSecrets::from_parts([0x99; 16], [0x56; 32], [0x77; 32], [0x78; 32], 1);
        let changed_noise_identity = ChatIdentity::from_secrets(&changed_noise_secrets).unwrap();
        assert_eq!(
            hex::encode(changed_noise_identity.signing_public()),
            bob_key
        );
        let changed_noise = assertion_for(&changed_noise_identity, bob_overlay, NOW);
        assert_eq!(
            alice
                .record_incoming_request(&changed_noise, Some(alice_token), [0x01; 16], NOW + 2)
                .unwrap(),
            IncomingRequestOutcome::Rejected
        );
        let state = alice.store.load(NOW + 2).unwrap();
        assert!(!state.contacts[0].incoming_request);
        assert_eq!(state.invitation.unwrap().redeemed_by, None);

        let matching = assertion_for(&bob_identity, bob_overlay, NOW);
        assert_eq!(
            alice
                .record_incoming_request(&matching, Some(alice_token), [0x01; 16], NOW + 3)
                .unwrap(),
            IncomingRequestOutcome::Created
        );
        alice.accept_incoming(&bob_key, NOW + 4).unwrap();
        assert_eq!(
            alice
                .record_incoming_request(&matching, None, [0x02; 16], NOW + 5)
                .unwrap(),
            IncomingRequestOutcome::AcceptedContact
        );
        assert_eq!(
            alice
                .record_incoming_request(&changed_overlay, None, [0x03; 16], NOW + 6)
                .unwrap(),
            IncomingRequestOutcome::Rejected
        );
        let state = alice.store.load(NOW + 6).unwrap();
        assert!(state.contacts[0].accepted_incoming);
        assert!(state.contacts[0].incoming_request);
    }

    #[test]
    fn incoming_request_preserves_pending_outgoing_token() {
        let alice = peer(0x11, [0xa1; 32], None);
        let bob = peer(0x55, [0xb2; 32], None);
        alice
            .service
            .import_contact(&bob.qr, Some("Bob"), false, NOW + 1)
            .unwrap();
        let bob_assertion = assertion_for(&bob.identity, bob.overlay, NOW);
        assert_eq!(
            alice
                .service
                .record_incoming_request(&bob_assertion, Some(alice.token), [0x71; 16], NOW + 2)
                .unwrap(),
            IncomingRequestOutcome::Created
        );
        let state = alice.service.store.load(NOW + 2).unwrap();
        let contact = &state.contacts[0];
        assert!(contact.incoming_request);
        assert!(!contact.outgoing_request);
        assert_eq!(
            contact.invitation_token.as_deref(),
            Some(hex::encode(bob.token).as_str())
        );
        let profile = alice
            .service
            .prepare_outgoing_request(&bob.key, [0x72; 16], NOW + 3)
            .unwrap();
        assert!(profile.contacts[0].outgoing_request);
        assert_eq!(
            alice.service.contact_route(&bob.key).unwrap().unwrap().3,
            Some(bob.token)
        );
        alice.service.accept_incoming(&bob.key, NOW + 4).unwrap();
        let state = alice.service.store.load(NOW + 4).unwrap();
        let contact = &state.contacts[0];
        assert!(contact.accepted_incoming);
        assert_eq!(contact.invitation_token, None);
        assert!(contact.outgoing_request);

        let carol = peer(0x21, [0xc1; 32], None);
        let dave = peer(0x65, [0xd2; 32], None);
        carol
            .service
            .import_contact(&dave.qr, Some("Dave"), false, NOW + 1)
            .unwrap();
        let dave_assertion = assertion_for(&dave.identity, dave.overlay, NOW);
        assert_eq!(
            carol
                .service
                .record_incoming_request(&dave_assertion, Some(carol.token), [0x73; 16], NOW + 2)
                .unwrap(),
            IncomingRequestOutcome::Created
        );
        carol
            .service
            .prepare_outgoing_request(&dave.key, [0x74; 16], NOW + 3)
            .unwrap();
        assert_eq!(
            carol.service.contact_route(&dave.key).unwrap().unwrap().3,
            Some(dave.token)
        );
        carol.service.decline_incoming(&dave.key, NOW + 4).unwrap();
        let state = carol.service.store.load(NOW + 4).unwrap();
        let contact = &state.contacts[0];
        assert!(!contact.incoming_request);
        assert_eq!(contact.invitation_token, None);
        assert!(contact.outgoing_request);
    }

    #[test]
    fn crossed_requests_need_both_accepts() {
        let alice = peer(0x11, [0xa1; 32], None);
        let bob = peer(0x55, [0xb2; 32], None);
        assert_eq!(
            alice.service.profile(NOW).unwrap().overlay_node_id,
            Some(hex::encode([0xa1; 32]))
        );
        alice
            .service
            .import_contact(&bob.qr, Some("Bob"), false, NOW + 1)
            .unwrap();
        bob.service
            .import_contact(&alice.qr, Some("Alice"), false, NOW + 1)
            .unwrap();
        let alice_request = [0x11; 16];
        let bob_request = [0x22; 16];
        let profile = alice
            .service
            .prepare_outgoing_request(&bob.key, alice_request, NOW + 2)
            .unwrap();
        assert!(profile.contacts[0].outgoing_request);
        assert_eq!(profile.contacts[0].request_id, None);
        let stored = alice.service.store.load(NOW + 2).unwrap();
        assert_eq!(
            stored.contacts[0].outgoing_request_id.as_deref(),
            Some(hex::encode(alice_request).as_str())
        );
        bob.service
            .prepare_outgoing_request(&alice.key, bob_request, NOW + 2)
            .unwrap();

        let alice_assertion = assertion_for(&alice.identity, alice.overlay, NOW);
        let bob_assertion = assertion_for(&bob.identity, bob.overlay, NOW);
        assert_eq!(
            bob.service
                .record_incoming_request(&alice_assertion, Some(bob.token), alice_request, NOW + 3)
                .unwrap(),
            IncomingRequestOutcome::Created
        );
        assert_eq!(
            alice
                .service
                .record_incoming_request(&bob_assertion, Some(alice.token), bob_request, NOW + 3)
                .unwrap(),
            IncomingRequestOutcome::Created
        );
        let bob_state = bob.service.store.load(NOW + 3).unwrap();
        let bob_contact = bob_state
            .contacts
            .iter()
            .find(|contact| contact.signing_key == alice.key)
            .unwrap();
        assert!(bob_contact.outgoing_request && bob_contact.incoming_request);
        assert!(!alice.service.can_send(&bob.key).unwrap());
        assert!(!alice.service.can_receive(&bob.key).unwrap());
        assert!(!bob.service.can_send(&alice.key).unwrap());
        assert!(!bob.service.can_receive(&alice.key).unwrap());

        bob.service.accept_incoming(&alice.key, NOW + 4).unwrap();
        assert!(!bob.service.can_send(&alice.key).unwrap());
        alice.service.record_accept(&bob.key, NOW + 4).unwrap();
        assert!(!alice.service.can_send(&bob.key).unwrap());
        bob.service.record_accept(&alice.key, NOW + 5).unwrap();
        assert!(bob.service.can_send(&alice.key).unwrap());
        assert!(bob.service.can_receive(&alice.key).unwrap());
        assert!(!alice.service.can_send(&bob.key).unwrap());
        alice.service.accept_incoming(&bob.key, NOW + 5).unwrap();
        assert!(alice.service.can_send(&bob.key).unwrap());
        assert!(alice.service.can_receive(&bob.key).unwrap());

        let carol = peer(0x31, [0xc3; 32], None);
        let dave = peer(0x75, [0xd4; 32], None);
        carol
            .service
            .import_contact(&dave.qr, Some("Dave"), false, NOW + 1)
            .unwrap();
        carol
            .service
            .prepare_outgoing_request(&dave.key, [0x33; 16], NOW + 2)
            .unwrap();
        assert!(!carol.service.can_send(&dave.key).unwrap());
        let carol_assertion = assertion_for(&carol.identity, carol.overlay, NOW);
        assert_eq!(
            dave.service
                .record_incoming_request(&carol_assertion, Some(dave.token), [0x33; 16], NOW + 3)
                .unwrap(),
            IncomingRequestOutcome::Created
        );
        assert!(!dave.service.can_receive(&carol.key).unwrap());
        dave.service.accept_incoming(&carol.key, NOW + 4).unwrap();
        assert!(dave.service.can_send(&carol.key).unwrap());
        assert!(dave.service.can_receive(&carol.key).unwrap());
        assert!(!carol.service.can_send(&dave.key).unwrap());
        carol.service.record_accept(&dave.key, NOW + 4).unwrap();
        assert!(carol.service.can_send(&dave.key).unwrap());
        assert!(carol.service.can_receive(&dave.key).unwrap());
    }

    #[test]
    fn accept_before_crossed_request_handshake_keeps_incoming_request() {
        let alice = peer(0x11, [0xa1; 32], None);
        let bob = peer(0x55, [0xb2; 32], None);
        alice
            .service
            .import_contact(&bob.qr, Some("Bob"), false, NOW + 1)
            .unwrap();
        bob.service
            .import_contact(&alice.qr, Some("Alice"), false, NOW + 1)
            .unwrap();
        let alice_request = [0x11; 16];
        let bob_request = [0x22; 16];
        alice
            .service
            .prepare_outgoing_request(&bob.key, alice_request, NOW + 2)
            .unwrap();
        bob.service
            .prepare_outgoing_request(&alice.key, bob_request, NOW + 2)
            .unwrap();

        let alice_assertion = assertion_for(&alice.identity, alice.overlay, NOW);
        let bob_assertion = assertion_for(&bob.identity, bob.overlay, NOW);
        assert_eq!(
            bob.service
                .record_incoming_request(&alice_assertion, Some(bob.token), alice_request, NOW + 2)
                .unwrap(),
            IncomingRequestOutcome::Created
        );
        bob.service.accept_incoming(&alice.key, NOW + 3).unwrap();
        alice.service.record_accept(&bob.key, NOW + 3).unwrap();
        let alice_before = alice.service.store.load(NOW + 3).unwrap();
        let contact = &alice_before.contacts[0];
        assert!(contact.outgoing_request && contact.accepted_outgoing);
        assert!(!contact.incoming_request);
        assert_eq!(
            contact.outgoing_request_id.as_deref(),
            Some(hex::encode(alice_request).as_str())
        );

        assert_eq!(
            alice
                .service
                .record_incoming_request(&bob_assertion, Some(alice.token), bob_request, NOW + 4)
                .unwrap(),
            IncomingRequestOutcome::Created
        );
        let alice_after = alice.service.store.load(NOW + 4).unwrap();
        let contact = &alice_after.contacts[0];
        assert!(contact.outgoing_request && contact.incoming_request);
        assert!(contact.accepted_outgoing);
        assert!(!contact.accepted_incoming);
        assert_eq!(
            contact.request_id.as_deref(),
            Some(hex::encode(bob_request).as_str())
        );
        assert_eq!(
            contact.outgoing_request_id.as_deref(),
            Some(hex::encode(alice_request).as_str())
        );
        assert!(!alice.service.can_send(&bob.key).unwrap());

        alice.service.accept_incoming(&bob.key, NOW + 5).unwrap();
        assert!(alice.service.can_send(&bob.key).unwrap());
        assert!(alice.service.can_receive(&bob.key).unwrap());
        assert!(!bob.service.can_send(&alice.key).unwrap());
        bob.service.record_accept(&alice.key, NOW + 5).unwrap();
        assert!(bob.service.can_send(&alice.key).unwrap());
        assert!(bob.service.can_receive(&alice.key).unwrap());
    }

    #[test]
    fn decline_and_block_clear_requests() {
        let alice = peer(0x11, [0xa1; 32], None);
        let bob = peer(0x55, [0xb2; 32], None);
        alice
            .service
            .import_contact(&bob.qr, Some("Bob"), false, NOW + 1)
            .unwrap();
        alice
            .service
            .prepare_outgoing_request(&bob.key, [0x01; 16], NOW + 2)
            .unwrap();
        let alice_assertion = assertion_for(&alice.identity, alice.overlay, NOW);
        assert_eq!(
            bob.service
                .record_incoming_request(&alice_assertion, Some(bob.token), [0x01; 16], NOW + 3)
                .unwrap(),
            IncomingRequestOutcome::Created
        );
        bob.service.decline_incoming(&alice.key, NOW + 4).unwrap();
        let bob_state = bob.service.store.load(NOW + 4).unwrap();
        let bob_contact = bob_state
            .contacts
            .iter()
            .find(|contact| contact.signing_key == alice.key)
            .unwrap();
        assert!(!bob_contact.incoming_request);
        assert!(!bob_contact.accepted_incoming);
        assert_eq!(bob_contact.invitation_token, None);
        assert_eq!(bob_contact.request_id, None);
        assert!(bob_state.invitation.is_none());
        assert_eq!(
            bob.service
                .record_incoming_request(&alice_assertion, Some(bob.token), [0x01; 16], NOW + 5)
                .unwrap(),
            IncomingRequestOutcome::Rejected
        );

        alice.service.record_decline(&bob.key, NOW + 5).unwrap();
        let alice_state = alice.service.store.load(NOW + 5).unwrap();
        let alice_contact = &alice_state.contacts[0];
        assert!(!alice_contact.outgoing_request);
        assert!(!alice_contact.accepted_outgoing);
        assert_eq!(alice_contact.invitation_token, None);
        assert_eq!(alice_contact.request_id, None);
        assert!(!alice.service.can_send(&bob.key).unwrap());

        let carol = peer(0x31, [0xc3; 32], None);
        let dave = peer(0x75, [0xd4; 32], None);
        carol
            .service
            .import_contact(&dave.qr, Some("Dave"), false, NOW + 1)
            .unwrap();
        dave.service
            .import_contact(&carol.qr, Some("Carol"), false, NOW + 1)
            .unwrap();
        carol
            .service
            .prepare_outgoing_request(&dave.key, [0x31; 16], NOW + 2)
            .unwrap();
        dave.service
            .prepare_outgoing_request(&carol.key, [0x32; 16], NOW + 2)
            .unwrap();
        let carol_assertion = assertion_for(&carol.identity, carol.overlay, NOW);
        dave.service
            .record_incoming_request(&carol_assertion, Some(dave.token), [0x31; 16], NOW + 3)
            .unwrap();
        dave.service.record_accept(&carol.key, NOW + 4).unwrap();
        dave.service.decline_incoming(&carol.key, NOW + 5).unwrap();
        let dave_state = dave.service.store.load(NOW + 5).unwrap();
        let dave_contact = dave_state
            .contacts
            .iter()
            .find(|contact| contact.signing_key == carol.key)
            .unwrap();
        assert!(!dave_contact.incoming_request);
        assert!(!dave_contact.accepted_incoming);
        assert!(dave_contact.outgoing_request);
        assert!(dave_contact.accepted_outgoing);
        assert_eq!(dave_contact.request_id, None);
        assert!(dave_contact.outgoing_request_id.is_some());

        let bob_key = bob.key.clone();
        let profile = alice.service.block(&bob_key, NOW + 6).unwrap();
        assert!(profile.contacts.is_empty());
        assert_eq!(profile.blocks.len(), 1);
        assert!(alice
            .service
            .import_contact(&bob.qr, None, false, NOW + 7)
            .is_err());
        let profile = alice.service.unblock(&bob_key, NOW + 8).unwrap();
        assert!(profile.contacts.is_empty());
        assert!(profile.blocks.is_empty());
        let profile = alice
            .service
            .import_contact(&bob.qr, None, false, NOW + 9)
            .unwrap();
        assert_eq!(profile.contacts.len(), 1);
        assert!(!profile.contacts[0].outgoing_request);
        assert!(!profile.contacts[0].incoming_request);
        assert!(!profile.contacts[0].accepted_outgoing);
    }

    #[test]
    fn incoming_message_dedupes_and_persists() {
        let (alice, bob) = accepted_pair(NOW);
        let message_id = [0x42; 16];
        assert_eq!(
            bob.service
                .store_incoming_message(
                    &alice.key,
                    message_id,
                    "hello",
                    None,
                    None,
                    NOW + 5,
                    NOW + 5
                )
                .unwrap(),
            IncomingMessageOutcome::Stored
        );
        assert_eq!(
            bob.service
                .store_incoming_message(
                    &alice.key,
                    message_id,
                    "hello",
                    None,
                    None,
                    NOW + 5,
                    NOW + 5
                )
                .unwrap(),
            IncomingMessageOutcome::Duplicate
        );
        let state = bob.service.store.load(NOW + 5).unwrap();
        assert_eq!(state.messages.len(), 1);
        assert_eq!(state.seen.len(), 1);
        let message = &state.messages[0];
        assert_eq!(message.message_id, hex::encode(message_id));
        assert_eq!(message.contact_signing_key, alice.key);
        assert_eq!(message.direction, Direction::Incoming);
        assert_eq!(message.state, DeliveryState::Delivered);
        assert_eq!(message.body, "hello");
        assert_eq!(message.timestamp, NOW + 5);
        assert_eq!(message.created_at, NOW + 5);
        assert_eq!(state.seen[0].message_id, hex::encode(message_id));
        assert_eq!(state.seen[0].contact_signing_key, alice.key);
        assert_eq!(state.seen[0].seen_at, NOW + 5);

        assert!(bob
            .service
            .store_incoming_message(&alice.key, [0x43; 16], "", None, None, NOW + 5, NOW + 5)
            .is_err());
        let oversize = "x".repeat(MAX_MESSAGE_BODY + 1);
        assert!(bob
            .service
            .store_incoming_message(
                &alice.key,
                [0x43; 16],
                &oversize,
                None,
                None,
                NOW + 5,
                NOW + 5
            )
            .is_err());
        assert_eq!(bob.service.store.load(NOW + 5).unwrap().messages.len(), 1);
        let max_body = "y".repeat(MAX_MESSAGE_BODY);
        assert_eq!(
            bob.service
                .store_incoming_message(
                    &alice.key,
                    [0x44; 16],
                    &max_body,
                    None,
                    None,
                    NOW + 5,
                    NOW + 5
                )
                .unwrap(),
            IncomingMessageOutcome::Stored
        );
        assert!(bob
            .service
            .store_incoming_message(
                &alice.key,
                [0x45; 16],
                "stale",
                None,
                None,
                NOW + 5,
                NOW + 5 + 301
            )
            .is_err());
        assert!(bob
            .service
            .store_incoming_message(
                &alice.key,
                [0x46; 16],
                "future",
                None,
                None,
                NOW + 5 + 301,
                NOW + 5
            )
            .is_err());
        assert_eq!(
            bob.service
                .store_incoming_message(
                    &alice.key,
                    [0x47; 16],
                    "boundary",
                    None,
                    None,
                    NOW + 5 + 300,
                    NOW + 5
                )
                .unwrap(),
            IncomingMessageOutcome::Stored
        );
        let invalid_utf8 = vec![0xffu8, 0xfe];
        assert!(std::str::from_utf8(&invalid_utf8).is_err());

        let charlie = peer(0x91, [0xcc; 32], None);
        bob.service
            .import_contact(&charlie.qr, None, false, NOW + 5)
            .unwrap();
        let before = bob.service.store.load(NOW + 5).unwrap().messages.len();
        assert!(bob
            .service
            .store_incoming_message(
                &charlie.key,
                [0x48; 16],
                "nope",
                None,
                None,
                NOW + 5,
                NOW + 5
            )
            .is_err());
        assert_eq!(
            bob.service.store.load(NOW + 5).unwrap().messages.len(),
            before
        );
    }

    #[test]
    fn outgoing_message_retry_states() {
        let (alice, bob) = accepted_pair(NOW);
        let message_id = [0x51; 16];
        let queued = alice
            .service
            .queue_outgoing_message(&bob.key, message_id, "first", None, None, NOW + 5, NOW + 5)
            .unwrap();
        assert_eq!(queued.message_id, hex::encode(message_id));
        assert_eq!(queued.contact_signing_key, bob.key);
        assert_eq!(queued.direction, Direction::Outgoing);
        assert_eq!(queued.state, DeliveryState::Pending);
        assert_eq!(queued.attempts, 0);
        assert_eq!(queued.next_retry_at, None);
        assert_eq!(queued.body, "first");
        assert_eq!(queued.timestamp, NOW + 5);
        assert_eq!(queued.created_at, NOW + 5);
        let due = alice.service.due_retries(NOW + 5).unwrap();
        assert!(due
            .iter()
            .any(|message| message.message_id == queued.message_id));

        alice
            .service
            .mark_retry(&queued.message_id, 1, NOW + 10, NOW + 6)
            .unwrap();
        let state = alice.service.store.load(NOW + 6).unwrap();
        let retried = state
            .messages
            .iter()
            .find(|message| message.message_id == queued.message_id)
            .unwrap();
        assert_eq!(retried.state, DeliveryState::Pending);
        assert_eq!(retried.attempts, 1);
        assert_eq!(retried.next_retry_at, Some(NOW + 10));
        assert_eq!(retried.updated_at, NOW + 6);
        assert!(alice
            .service
            .due_retries(NOW + 9)
            .unwrap()
            .iter()
            .all(|message| message.message_id != queued.message_id));
        assert!(alice
            .service
            .due_retries(NOW + 10)
            .unwrap()
            .iter()
            .any(|message| message.message_id == queued.message_id));

        alice
            .service
            .mark_delivered(&queued.message_id, NOW + 7)
            .unwrap();
        let state = alice.service.store.load(NOW + 7).unwrap();
        let delivered = state
            .messages
            .iter()
            .find(|message| message.message_id == queued.message_id)
            .unwrap();
        assert_eq!(delivered.state, DeliveryState::Delivered);
        assert_eq!(delivered.next_retry_at, None);
        assert_eq!(delivered.updated_at, NOW + 7);
        assert!(alice
            .service
            .due_retries(NOW + 100)
            .unwrap()
            .iter()
            .all(|message| message.message_id != queued.message_id));

        let second = alice
            .service
            .queue_outgoing_message(&bob.key, [0x52; 16], "second", None, None, NOW + 7, NOW + 7)
            .unwrap();
        alice
            .service
            .mark_retry(&second.message_id, 2, NOW + 12, NOW + 8)
            .unwrap();
        alice
            .service
            .mark_unconfirmed(&second.message_id, NOW + 9)
            .unwrap();
        let state = alice.service.store.load(NOW + 9).unwrap();
        let unconfirmed = state
            .messages
            .iter()
            .find(|message| message.message_id == second.message_id)
            .unwrap();
        assert_eq!(unconfirmed.state, DeliveryState::Unconfirmed);
        assert_eq!(unconfirmed.next_retry_at, None);
        assert_eq!(unconfirmed.updated_at, NOW + 9);
        assert!(alice.service.due_retries(NOW + 1_000).unwrap().is_empty());

        assert!(alice
            .service
            .queue_outgoing_message(&bob.key, [0x53; 16], "", None, None, NOW + 5, NOW + 5)
            .is_err());
        let oversize = "x".repeat(MAX_MESSAGE_BODY + 1);
        assert!(alice
            .service
            .queue_outgoing_message(
                &bob.key,
                [0x53; 16],
                &oversize,
                None,
                None,
                NOW + 5,
                NOW + 5
            )
            .is_err());
        assert!(alice
            .service
            .queue_outgoing_message(
                &bob.key,
                [0x53; 16],
                "stale",
                None,
                None,
                NOW + 5,
                NOW + 5 + 301
            )
            .is_err());
        assert!(alice
            .service
            .queue_outgoing_message(
                &bob.key,
                [0x53; 16],
                "future",
                None,
                None,
                NOW + 5 + 301,
                NOW + 5
            )
            .is_err());

        let charlie = peer(0x91, [0xcc; 32], None);
        alice
            .service
            .import_contact(&charlie.qr, None, false, NOW + 7)
            .unwrap();
        assert!(alice
            .service
            .queue_outgoing_message(&charlie.key, [0x54; 16], "hi", None, None, NOW + 7, NOW + 7)
            .is_err());
    }

    #[test]
    fn mutators_touch_state_and_delivery_timestamp() {
        let (alice, bob) = accepted_pair(NOW);
        let queued = alice
            .service
            .queue_outgoing_message(&bob.key, [0x81; 16], "hello", None, None, NOW + 5, NOW + 5)
            .unwrap();
        alice
            .service
            .mark_delivered(&queued.message_id, NOW + 42)
            .unwrap();
        let state = alice.service.store.load(NOW + 42).unwrap();
        let message = state
            .messages
            .iter()
            .find(|message| message.message_id == queued.message_id)
            .unwrap();
        assert_eq!(message.state, DeliveryState::Delivered);
        assert_eq!(message.updated_at, NOW + 42);
        assert_eq!(state.updated_at, NOW + 42);

        alice.service.set_muted(&bob.key, true, NOW + 43).unwrap();
        let state = alice.service.store.load(NOW + 43).unwrap();
        assert!(state.contacts[0].muted);
        assert_eq!(state.updated_at, NOW + 43);

        alice
            .service
            .set_presence_enabled(&bob.key, true, NOW + 44)
            .unwrap();
        let state = alice.service.store.load(NOW + 44).unwrap();
        assert!(state.contacts[0].presence_enabled);
        assert_eq!(state.updated_at, NOW + 44);
    }

    #[test]
    fn messages_list_is_paginated_newest_first() {
        let (alice, bob) = accepted_pair(NOW);
        for (index, id) in [0x61u8, 0x62, 0x63, 0x64].into_iter().enumerate() {
            let timestamp = NOW + 10 + (index as u64) * 10;
            alice
                .service
                .queue_outgoing_message(
                    &bob.key,
                    [id; 16],
                    &format!("m{index}"),
                    None,
                    None,
                    timestamp,
                    NOW + 50,
                )
                .unwrap();
        }
        let all = alice
            .service
            .list_messages(&bob.key, 10, None, ThreadFilter::All)
            .unwrap();
        assert_eq!(
            all.iter()
                .map(|message| message.timestamp)
                .collect::<Vec<_>>(),
            vec![NOW + 40, NOW + 30, NOW + 20, NOW + 10]
        );
        let page = alice
            .service
            .list_messages(&bob.key, 2, None, ThreadFilter::All)
            .unwrap();
        assert_eq!(
            page.iter()
                .map(|message| message.timestamp)
                .collect::<Vec<_>>(),
            vec![NOW + 40, NOW + 30]
        );
        let next = alice
            .service
            .list_messages(&bob.key, 2, Some(NOW + 30), ThreadFilter::All)
            .unwrap();
        assert_eq!(
            next.iter()
                .map(|message| message.timestamp)
                .collect::<Vec<_>>(),
            vec![NOW + 20, NOW + 10]
        );
        let last = alice
            .service
            .list_messages(&bob.key, 2, Some(NOW + 10), ThreadFilter::All)
            .unwrap();
        assert!(last.is_empty());
        assert!(alice
            .service
            .list_messages(&bob.key, 0, None, ThreadFilter::All)
            .unwrap()
            .is_empty());
        assert!(
            alice
                .service
                .list_messages(&bob.key, usize::MAX, None, ThreadFilter::All)
                .unwrap()
                .len()
                <= MAX_MESSAGES_PER_CONTACT
        );
        assert!(alice
            .service
            .list_messages("not-hex", 10, None, ThreadFilter::All)
            .is_err());
    }

    #[test]
    fn route_is_embedded_in_qr_and_profile() {
        let secrets = other_secrets(0x21);
        let overlay = [0x77; 32];
        let endpoint: SocketAddr = "203.0.113.5:22526".parse().unwrap();
        let (service, _dir) = routed_service(&secrets, overlay, Some(endpoint));
        let profile = service.enable(NOW).unwrap();
        assert_eq!(profile.overlay_node_id, Some(hex::encode(overlay)));
        assert_eq!(profile.endpoint, Some(endpoint.to_string()));
        let record = parse_contact_qr(profile.qr.as_deref().unwrap(), NOW, ChatNetwork::Testnet)
            .unwrap()
            .record;
        assert_eq!(record.overlay_node_id, Some(overlay));
        assert_eq!(record.endpoint, Some(endpoint));
        let rotated = service.rotate_invitation(NOW + 1).unwrap();
        let record = parse_contact_qr(
            rotated.qr.as_deref().unwrap(),
            NOW + 1,
            ChatNetwork::Testnet,
        )
        .unwrap()
        .record;
        assert_eq!(record.overlay_node_id, Some(overlay));
        assert_eq!(record.endpoint, Some(endpoint));

        let (plain, _dir2) = test_service_with(&other_secrets(0x31));
        let plain_profile = plain.enable(NOW).unwrap();
        assert_eq!(plain_profile.overlay_node_id, None);
        assert_eq!(plain_profile.endpoint, None);
        let record = parse_contact_qr(
            plain_profile.qr.as_deref().unwrap(),
            NOW,
            ChatNetwork::Testnet,
        )
        .unwrap()
        .record;
        assert_eq!(record.overlay_node_id, None);
        assert_eq!(record.endpoint, None);
    }

    #[test]
    fn contact_route_exposes_route_and_pending_token() {
        let endpoint: SocketAddr = "192.0.2.20:22526".parse().unwrap();
        let bob = peer(0x55, [0xbb; 32], Some(endpoint));
        let alice_secrets = other_secrets(0x11);
        let (alice, _dir) = routed_service(&alice_secrets, [0xaa; 32], None);
        alice.enable(NOW).unwrap();
        assert_eq!(alice.contact_route(&bob.key).unwrap(), None);
        alice.import_contact(&bob.qr, None, false, NOW + 1).unwrap();
        let route = alice.contact_route(&bob.key).unwrap().unwrap();
        assert_eq!(route.0, bob.key);
        assert_eq!(route.1, [0xbb; 32]);
        assert_eq!(route.2, Some(endpoint));
        assert_eq!(route.3, Some(bob.token));
        alice
            .prepare_outgoing_request(&bob.key, [0x01; 16], NOW + 2)
            .unwrap();
        assert_eq!(
            alice.contact_route(&bob.key).unwrap().unwrap().3,
            Some(bob.token)
        );
    }

    #[test]
    fn import_update_preserves_acceptance_and_updates_route_token() {
        let (alice, bob) = accepted_pair(NOW);
        let before = alice.service.store.load(NOW + 5).unwrap().contacts[0].clone();
        assert!(before.outgoing_request && before.accepted_outgoing);
        alice.service.set_muted(&bob.key, true, NOW + 6).unwrap();
        let new_overlay = [0xcc; 32];
        let new_endpoint: SocketAddr = "198.51.100.7:22526".parse().unwrap();
        let new_qr = bob
            .identity
            .contact_qr(
                ChatNetwork::Testnet,
                Some(new_overlay),
                Some(new_endpoint),
                NOW + 10,
            )
            .unwrap();
        let new_token = parse_contact_qr(&new_qr, NOW + 10, ChatNetwork::Testnet)
            .unwrap()
            .invitation;
        let profile = alice
            .service
            .import_contact(&new_qr, Some("Bobby"), false, NOW + 11)
            .unwrap();
        let view = &profile.contacts[0];
        assert_eq!(view.overlay_node_id, Some(hex::encode(new_overlay)));
        assert_eq!(view.endpoint, Some(new_endpoint.to_string()));
        assert_eq!(view.alias.as_deref(), Some("Bobby"));
        assert!(view.outgoing_request);
        assert!(view.accepted_outgoing);
        assert!(!view.incoming_request);
        assert!(view.muted);
        let state = alice.service.store.load(NOW + 11).unwrap();
        let stored = &state.contacts[0];
        assert_eq!(stored.invitation_token, None);
        assert_eq!(
            stored.invitation_digest,
            hex::encode(crate::contact::invitation_digest(&new_token))
        );
        assert_eq!(stored.request_id, before.request_id);
    }

    #[test]
    fn mute_presence_and_address_proof_operations() {
        let (alice, bob) = accepted_pair(NOW);
        let now = NOW + 10;
        alice.service.set_muted(&bob.key, true, now).unwrap();
        alice
            .service
            .set_presence_enabled(&bob.key, true, now)
            .unwrap();
        alice.service.record_presence(&bob.key, now).unwrap();
        let address = Address::from_hash160(&[0x11; 20], 70).unwrap().to_string();
        let challenge = [0x77; 16];
        assert!(alice
            .service
            .record_address_proof(&bob.key, &address, &challenge, now, now + 3_600, now + 1)
            .unwrap());
        let profile = alice.service.profile(now + 1).unwrap();
        let view = &profile.contacts[0];
        assert!(view.muted);
        assert!(view.presence_enabled);
        assert_eq!(view.last_seen_at, Some(now));
        assert_eq!(view.verified_address.as_deref(), Some(address.as_str()));
        assert_eq!(view.verified_at, Some(now + 1));
        assert!(!alice
            .service
            .record_address_proof(&bob.key, &address, &challenge, now, now + 3_600, now + 2)
            .unwrap());
        assert_eq!(
            alice.service.profile(now + 2).unwrap().contacts[0].verified_at,
            Some(now + 1)
        );
        assert!(alice
            .service
            .record_address_proof(
                &bob.key,
                "not-an-address",
                &challenge,
                now,
                now + 3_600,
                now + 2
            )
            .is_err());
        assert_eq!(
            alice.service.profile(now + 2).unwrap().contacts[0]
                .verified_address
                .as_deref(),
            Some(address.as_str())
        );
        assert!(alice.service.set_muted("bad", true, now).is_err());
    }

    #[test]
    fn pending_request_inbox_is_capped_at_fifty() {
        let (alice, _dir) = test_service();
        let profile = alice.enable(NOW).unwrap();
        let first_token =
            parse_contact_qr(profile.qr.as_deref().unwrap(), NOW, ChatNetwork::Testnet)
                .unwrap()
                .invitation;
        let mut state = alice.store.load(NOW).unwrap();
        for index in 0..MAX_PENDING_REQUESTS {
            let mut signing_seed = [0x42u8; 32];
            signing_seed[..4].copy_from_slice(&(index as u32 + 1).to_le_bytes());
            let secrets =
                ChatSecrets::from_parts([0x11; 16], signing_seed, [0x33; 32], [0x44; 32], 1);
            let identity = ChatIdentity::from_secrets(&secrets).unwrap();
            let mut overlay = [0xE0u8; 32];
            overlay[..4].copy_from_slice(&(index as u32).to_be_bytes());
            let mut request_id = [0u8; 16];
            request_id[..4].copy_from_slice(&(index as u32).to_be_bytes());
            let accepted = index == 0;
            state.contacts.push(ChatContact {
                signing_key: hex::encode(identity.signing_public()),
                noise_key: hex::encode(identity.noise_public()),
                overlay_node_id: Some(hex::encode(overlay)),
                endpoint: None,
                endpoint_confirmed: true,
                alias: None,
                invitation_digest: hex::encode([0x55; 32]),
                added_at: NOW,
                invitation_token: None,
                outgoing_request: false,
                incoming_request: true,
                accepted_incoming: accepted,
                accepted_outgoing: false,
                request_id: Some(hex::encode(request_id)),
                outgoing_request_id: None,
                muted: false,
                presence_enabled: false,
                last_seen_at: None,
                verified_address: None,
                verified_at: None,
            });
        }
        state.touch(NOW);
        alice.store.save(&state).unwrap();
        assert_eq!(pending_request_count(&state), MAX_PENDING_REQUESTS - 1);

        let bob_identity = ChatIdentity::from_secrets(&other_secrets(0x55)).unwrap();
        let bob_overlay = [0xbb; 32];
        let bob_assertion = assertion_for(&bob_identity, bob_overlay, NOW + 1);
        let bob_request = [0xb1; 16];
        assert_eq!(
            alice
                .record_incoming_request(&bob_assertion, Some(first_token), bob_request, NOW + 1)
                .unwrap(),
            IncomingRequestOutcome::Created
        );
        let state = alice.store.load(NOW + 1).unwrap();
        assert_eq!(state.contacts.len(), MAX_PENDING_REQUESTS + 1);
        assert_eq!(pending_request_count(&state), MAX_PENDING_REQUESTS);

        assert_eq!(
            alice
                .record_incoming_request(&bob_assertion, Some(first_token), bob_request, NOW + 2)
                .unwrap(),
            IncomingRequestOutcome::Idempotent
        );
        assert_eq!(
            pending_request_count(&alice.store.load(NOW + 2).unwrap()),
            MAX_PENDING_REQUESTS
        );

        let rotated = alice.rotate_invitation(NOW + 3).unwrap();
        let second_token = parse_contact_qr(
            rotated.qr.as_deref().unwrap(),
            NOW + 3,
            ChatNetwork::Testnet,
        )
        .unwrap()
        .invitation;
        let charlie_identity = ChatIdentity::from_secrets(&other_secrets(0x66)).unwrap();
        let charlie_assertion = assertion_for(&charlie_identity, [0xcc; 32], NOW + 4);
        assert_eq!(
            alice
                .record_incoming_request(
                    &charlie_assertion,
                    Some(second_token),
                    [0xc1; 16],
                    NOW + 4
                )
                .unwrap(),
            IncomingRequestOutcome::Rejected
        );
        let state = alice.store.load(NOW + 4).unwrap();
        assert_eq!(state.contacts.len(), MAX_PENDING_REQUESTS + 1);
        assert_eq!(pending_request_count(&state), MAX_PENDING_REQUESTS);
        assert_eq!(state.invitation.unwrap().redeemed_by, None);
    }

    #[test]
    fn message_rate_limit_is_per_contact_and_resets_after_a_minute() {
        let (alice, bob) = accepted_pair(NOW);
        let start = NOW + 10;
        for index in 0..MAX_MESSAGES_PER_MINUTE_PER_CONTACT {
            let mut message_id = [0u8; 16];
            message_id[..8].copy_from_slice(&(index as u64).to_be_bytes());
            let message = alice
                .service
                .queue_outgoing_message(
                    &bob.key,
                    message_id,
                    &format!("m{index}"),
                    None,
                    None,
                    start,
                    start,
                )
                .unwrap();
            assert_eq!(message.state, DeliveryState::Pending);
        }
        assert!(matches!(
            alice
                .service
                .queue_outgoing_message(&bob.key, [0xAA; 16], "too many", None, None, start, start),
            Err(ChatError::RateLimited)
        ));
        assert!(matches!(
            alice.service.store_incoming_message(
                &bob.key,
                [0xAB; 16],
                "incoming also limited",
                None,
                None,
                start,
                start
            ),
            Ok(IncomingMessageOutcome::RateLimited)
        ));
        alice
            .service
            .queue_outgoing_message(
                &bob.key,
                [0xAA; 16],
                "after reset",
                None,
                None,
                start + 60,
                start + 60,
            )
            .unwrap();
        assert_eq!(
            alice
                .service
                .store_incoming_message(
                    &bob.key,
                    [0xAB; 16],
                    "incoming after reset",
                    None,
                    None,
                    start + 60,
                    start + 60
                )
                .unwrap(),
            IncomingMessageOutcome::Stored
        );

        let incoming_start = NOW + 10;
        for _ in 0..35 {
            let outcome = bob
                .service
                .store_incoming_message(
                    &alice.key,
                    [0x33; 16],
                    "repeat",
                    None,
                    None,
                    incoming_start,
                    incoming_start,
                )
                .unwrap();
            assert!(matches!(
                outcome,
                IncomingMessageOutcome::Stored | IncomingMessageOutcome::Duplicate
            ));
        }
        assert_eq!(
            bob.service
                .store
                .load(incoming_start)
                .unwrap()
                .messages
                .len(),
            1
        );
        for index in 1..MAX_MESSAGES_PER_MINUTE_PER_CONTACT {
            let mut message_id = [0x40u8; 16];
            message_id[..8].copy_from_slice(&(index as u64).to_be_bytes());
            assert_eq!(
                bob.service
                    .store_incoming_message(
                        &alice.key,
                        message_id,
                        &format!("in{index}"),
                        None,
                        None,
                        incoming_start,
                        incoming_start
                    )
                    .unwrap(),
                IncomingMessageOutcome::Stored
            );
        }
        assert_eq!(
            bob.service
                .store
                .load(incoming_start)
                .unwrap()
                .messages
                .len(),
            MAX_MESSAGES_PER_MINUTE_PER_CONTACT
        );
        assert_eq!(
            bob.service
                .store_incoming_message(
                    &alice.key,
                    [0x99; 16],
                    "over limit",
                    None,
                    None,
                    incoming_start,
                    incoming_start
                )
                .unwrap(),
            IncomingMessageOutcome::RateLimited
        );
        assert_eq!(
            bob.service
                .store_incoming_message(
                    &alice.key,
                    [0x33; 16],
                    "repeat",
                    None,
                    None,
                    incoming_start,
                    incoming_start
                )
                .unwrap(),
            IncomingMessageOutcome::Duplicate
        );
        assert_eq!(
            bob.service
                .store_incoming_message(
                    &alice.key,
                    [0x9A; 16],
                    "reset",
                    None,
                    None,
                    incoming_start + 60,
                    incoming_start + 60
                )
                .unwrap(),
            IncomingMessageOutcome::Stored
        );
    }

    fn torrent_thread(hash: &str, label: Option<&str>) -> ThreadRef {
        ThreadRef::Torrent {
            info_hash: hash.to_string(),
            name: label.map(str::to_string),
        }
    }

    fn magnet_card(info_hash: &str, name: &str) -> MagnetCard {
        MagnetCard {
            info_hash: info_hash.to_string(),
            name: name.to_string(),
            total_size: Some(1234),
            magnet: format!("magnet:?xt=urn:btih:{info_hash}&dn=Linux%20ISO"),
        }
    }

    #[test]
    fn queue_and_store_structured_message_round_trip() {
        let (alice, bob) = accepted_pair(NOW);
        let hash = "ab".repeat(20);
        let thread = torrent_thread(&hash, Some("Linux ISOs"));
        let magnet = magnet_card(&hash, "Linux ISO");

        let queued = alice
            .service
            .queue_outgoing_message(
                &bob.key,
                [0xA1; 16],
                "check this out",
                Some(thread.clone()),
                Some(magnet.clone()),
                NOW + 5,
                NOW + 5,
            )
            .unwrap();
        assert_eq!(queued.body, "check this out");
        assert_eq!(queued.thread.as_ref(), Some(&thread));
        assert_eq!(queued.magnet.as_ref(), Some(&magnet));
        assert_eq!(queued.state, DeliveryState::Pending);

        assert_eq!(
            bob.service
                .store_incoming_message(
                    &alice.key,
                    [0xA1; 16],
                    "check this out",
                    Some(thread.clone()),
                    Some(magnet.clone()),
                    NOW + 5,
                    NOW + 5,
                )
                .unwrap(),
            IncomingMessageOutcome::Stored
        );
        let state = bob.service.store.load(NOW + 5).unwrap();
        assert_eq!(state.messages.len(), 1);
        let stored = &state.messages[0];
        assert_eq!(stored.body, "check this out");
        assert_eq!(stored.thread.as_ref(), Some(&thread));
        assert_eq!(stored.magnet.as_ref(), Some(&magnet));

        assert_eq!(
            bob.service
                .store_incoming_message(
                    &alice.key,
                    [0xA1; 16],
                    "check this out",
                    Some(thread.clone()),
                    Some(magnet.clone()),
                    NOW + 5,
                    NOW + 5,
                )
                .unwrap(),
            IncomingMessageOutcome::Duplicate
        );

        assert_eq!(
            bob.service
                .store_incoming_message(
                    &alice.key,
                    [0xA2; 16],
                    "",
                    None,
                    Some(magnet),
                    NOW + 6,
                    NOW + 6
                )
                .unwrap(),
            IncomingMessageOutcome::Stored
        );
    }

    #[test]
    fn structured_payload_is_validated_and_rate_limited_as_one() {
        let (alice, bob) = accepted_pair(NOW);
        let hash = "ab".repeat(20);
        let other_hash = "cd".repeat(20);

        let mismatch_thread = torrent_thread(&hash, None);
        let mismatch_magnet = magnet_card(&other_hash, "x");
        assert!(alice
            .service
            .queue_outgoing_message(
                &bob.key,
                [0xB1; 16],
                "mismatch",
                Some(mismatch_thread),
                Some(mismatch_magnet),
                NOW + 5,
                NOW + 5,
            )
            .is_err());

        let bad_thread = torrent_thread("not-hex", None);
        assert!(alice
            .service
            .queue_outgoing_message(
                &bob.key,
                [0xB2; 16],
                "bad thread",
                Some(bad_thread),
                None,
                NOW + 5,
                NOW + 5,
            )
            .is_err());

        let bad_magnet = MagnetCard {
            info_hash: hash.clone(),
            name: String::new(),
            total_size: None,
            magnet: format!("magnet:?xt=urn:btih:{hash}&dn=x"),
        };
        assert!(alice
            .service
            .queue_outgoing_message(
                &bob.key,
                [0xB3; 16],
                "bad magnet",
                None,
                Some(bad_magnet),
                NOW + 5,
                NOW + 5,
            )
            .is_err());

        let oversize_thread = ThreadRef::Trade {
            reference: "ref".to_string(),
            label: Some("l".repeat(MAX_THREAD_LABEL_BYTES)),
        };
        let big_body = "x".repeat(MAX_MESSAGE_BODY);
        assert!(alice
            .service
            .queue_outgoing_message(
                &bob.key,
                [0xB4; 16],
                &big_body,
                Some(oversize_thread),
                None,
                NOW + 5,
                NOW + 5,
            )
            .is_err());

        assert!(alice
            .service
            .store
            .load(NOW + 5)
            .unwrap()
            .messages
            .is_empty());

        let start = NOW + 10;
        let thread = torrent_thread(&hash, None);
        for index in 0..MAX_MESSAGES_PER_MINUTE_PER_CONTACT {
            let mut message_id = [0u8; 16];
            message_id[..8].copy_from_slice(&(index as u64).to_be_bytes());
            alice
                .service
                .queue_outgoing_message(
                    &bob.key,
                    message_id,
                    "m",
                    Some(thread.clone()),
                    None,
                    start,
                    start,
                )
                .unwrap();
        }
        assert!(matches!(
            alice.service.queue_outgoing_message(
                &bob.key,
                [0xBB; 16],
                "overflow",
                Some(thread),
                None,
                start,
                start,
            ),
            Err(ChatError::RateLimited)
        ));
    }

    #[test]
    fn list_messages_filters_all_main_and_thread_ignoring_labels() {
        let (alice, bob) = accepted_pair(NOW);
        let hash = "ab".repeat(20);

        alice
            .service
            .queue_outgoing_message(&bob.key, [0xC1; 16], "main", None, None, NOW + 10, NOW + 50)
            .unwrap();
        alice
            .service
            .queue_outgoing_message(
                &bob.key,
                [0xC2; 16],
                "t1",
                Some(torrent_thread(&hash, Some("A"))),
                None,
                NOW + 20,
                NOW + 50,
            )
            .unwrap();
        alice
            .service
            .queue_outgoing_message(
                &bob.key,
                [0xC3; 16],
                "t2",
                Some(torrent_thread(&hash, Some("B"))),
                None,
                NOW + 30,
                NOW + 50,
            )
            .unwrap();
        alice
            .service
            .queue_outgoing_message(
                &bob.key,
                [0xC4; 16],
                "trade",
                Some(ThreadRef::Trade {
                    reference: "trade-1".to_string(),
                    label: Some("Deal".to_string()),
                }),
                None,
                NOW + 40,
                NOW + 50,
            )
            .unwrap();

        let all = alice
            .service
            .list_messages(&bob.key, 100, None, ThreadFilter::All)
            .unwrap();
        assert_eq!(all.len(), 4);

        let main = alice
            .service
            .list_messages(&bob.key, 100, None, ThreadFilter::Main)
            .unwrap();
        assert_eq!(main.len(), 1);
        assert_eq!(main[0].body, "main");

        let torrent = alice
            .service
            .list_messages(
                &bob.key,
                100,
                None,
                ThreadFilter::Thread {
                    thread: torrent_thread(&hash, Some("C")),
                },
            )
            .unwrap();
        assert_eq!(torrent.len(), 2);

        let other = alice
            .service
            .list_messages(
                &bob.key,
                100,
                None,
                ThreadFilter::Thread {
                    thread: torrent_thread(&"cd".repeat(20), None),
                },
            )
            .unwrap();
        assert!(other.is_empty());
    }

    #[test]
    fn list_threads_returns_newest_label_and_newest_first() {
        let (alice, bob) = accepted_pair(NOW);
        let hash = "ab".repeat(20);

        let charlie = peer(0x91, [0xcc; 32], None);
        alice
            .service
            .import_contact(&charlie.qr, Some("Charlie"), false, NOW + 1)
            .unwrap();
        alice
            .service
            .prepare_outgoing_request(&charlie.key, [0x02; 16], NOW + 2)
            .unwrap();
        let alice_assertion = assertion_for(&alice.identity, alice.overlay, NOW);
        assert_eq!(
            charlie
                .service
                .record_incoming_request(&alice_assertion, Some(charlie.token), [0x02; 16], NOW + 3)
                .unwrap(),
            IncomingRequestOutcome::Created
        );
        charlie
            .service
            .accept_incoming(&alice.key, NOW + 4)
            .unwrap();
        alice.service.record_accept(&charlie.key, NOW + 4).unwrap();

        // Torrent thread: label "First" then a newer label-less message.
        alice
            .service
            .queue_outgoing_message(
                &bob.key,
                [0xD1; 16],
                "torrent body one",
                Some(torrent_thread(&hash, Some("First"))),
                None,
                NOW + 10,
                NOW + 50,
            )
            .unwrap();
        alice
            .service
            .queue_outgoing_message(
                &bob.key,
                [0xD2; 16],
                "torrent body two",
                Some(torrent_thread(&hash, None)),
                None,
                NOW + 30,
                NOW + 50,
            )
            .unwrap();

        // Trade thread with a newer label.
        alice
            .service
            .queue_outgoing_message(
                &bob.key,
                [0xD3; 16],
                "trade body one",
                Some(ThreadRef::Trade {
                    reference: "trade-1".to_string(),
                    label: Some("Deal".to_string()),
                }),
                None,
                NOW + 20,
                NOW + 50,
            )
            .unwrap();
        alice
            .service
            .queue_outgoing_message(
                &bob.key,
                [0xD4; 16],
                "trade body two",
                Some(ThreadRef::Trade {
                    reference: "trade-1".to_string(),
                    label: Some("Final".to_string()),
                }),
                None,
                NOW + 40,
                NOW + 50,
            )
            .unwrap();

        // A third contact's thread must not leak into bob's list.
        alice
            .service
            .queue_outgoing_message(
                &charlie.key,
                [0xD5; 16],
                "charlie body",
                Some(ThreadRef::Trade {
                    reference: "charlie-trade".to_string(),
                    label: Some("Charlie Deal".to_string()),
                }),
                None,
                NOW + 45,
                NOW + 50,
            )
            .unwrap();

        let summaries = alice.service.list_threads(&bob.key).unwrap();
        assert_eq!(summaries.len(), 2);

        // Newest first: trade (NOW+40), then torrent (NOW+30).
        let trade = &summaries[0];
        assert_eq!(trade.last_message_at, NOW + 40);
        match &trade.thread {
            ThreadRef::Trade { reference, label } => {
                assert_eq!(reference, "trade-1");
                assert_eq!(label.as_deref(), Some("Final"));
            }
            _ => panic!("expected trade thread"),
        }

        let torrent = &summaries[1];
        assert_eq!(torrent.last_message_at, NOW + 30);
        match &torrent.thread {
            ThreadRef::Torrent { info_hash, name } => {
                assert_eq!(info_hash, &hash);
                assert_eq!(name.as_deref(), Some("First"));
            }
            _ => panic!("expected torrent thread"),
        }

        let charlie_summaries = alice.service.list_threads(&charlie.key).unwrap();
        assert_eq!(charlie_summaries.len(), 1);
        assert_eq!(charlie_summaries[0].last_message_at, NOW + 45);

        let serialized = serde_json::to_string(&summaries).unwrap();
        assert!(!serialized.contains("torrent body"));
        assert!(!serialized.contains("trade body"));
        assert!(!serialized.contains("charlie body"));
    }
}
