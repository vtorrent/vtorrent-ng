use std::collections::{HashMap, VecDeque};

use rand::rngs::OsRng;
use rand::RngCore;

use crate::error::{ChatError, Result};
use crate::identity::ChatIdentity;
use crate::model::{DeliveryState, Direction, StoredMessage, MAX_MESSAGES_PER_CONTACT};
use crate::noise::Handshake;
use crate::proof::ChatProofPayload;
use crate::reassembly::{Reassembler, ReassemblyOutcome};
use crate::service::{
    ChatPeer, ChatProfile, ChatRoute, ChatService, IncomingMessageOutcome, IncomingRequestOutcome,
};
use crate::session::Session;
use crate::store::ChatStore;
use crate::structured::{MagnetCard, StructuredMessage, ThreadFilter, ThreadRef, ThreadSummary};
use crate::wire::{
    ChatIdentityAssertion, HandshakePayload, OuterFrame, TransportFrame, TransportKind,
    CHAT_WIRE_VERSION, FLAG_STRUCTURED, MAX_CLOCK_SKEW_SECS, MAX_FRAGMENT_BODY,
};

/// Maximum inbound handshake attempts per peer in a 60-second window.
pub const MAX_HANDSHAKES_PER_MINUTE_PER_PEER: usize = 10;
/// Maximum inbound handshake attempts globally in a 60-second window.
pub const MAX_HANDSHAKES_PER_MINUTE_GLOBAL: usize = 200;
/// Maximum inbound chat frames per peer in a 60-second window.
pub const MAX_FRAMES_PER_MINUTE_PER_PEER: usize = 240;
/// Maximum inbound chat frame bytes per peer in a 60-second window.
pub const MAX_BYTES_PER_MINUTE_PER_PEER: usize = 256 * 1024;
/// Maximum inbound chat frames globally in a 60-second window.
pub const MAX_FRAMES_PER_MINUTE_GLOBAL: usize = 2_000;
/// Maximum inbound chat frame bytes globally in a 60-second window.
pub const MAX_BYTES_PER_MINUTE_GLOBAL: usize = 4 * 1024 * 1024;
const RATE_WINDOW_SECS: u64 = 60;
const MAX_TRACKED_RATE_PEERS: usize = 2_048;

const ASSERTION_TTL_SECS: u64 = 3_600;
const HANDSHAKE_RETRY_DELAYS: [u64; 3] = [1, 2, 4];
const HANDSHAKE_TIMEOUT_SECS: u64 = 30;
const CACHED_RESPONSE_TTL_SECS: u64 = 30;
const SESSION_IDLE_SECS: u64 = 300;
const MESSAGE_RETRY_DELAYS: [u64; 4] = [1, 2, 4, 8];
const RENEW_ON_RETRY: usize = 2;
const CONTROL_RETRY_DELAYS: [u64; 3] = [1, 2, 4];
const CONTROL_MAX_AGE_SECS: u64 = 30;
const MAX_CACHED_RESPONSES_PER_PEER: usize = 32;
const MAX_CACHED_RESPONSES: usize = 512;
const MAX_PENDING_HANDSHAKES_PER_PEER: usize = 32;
const MAX_PENDING_HANDSHAKES: usize = 512;
const PRESENCE_HEARTBEAT_INTERVAL_SECS: u64 = 30;
const PENDING_PROOF_TTL_SECS: u64 = 60;
const MAX_PENDING_PROOFS: usize = 64;

/// Outbound chat payload addressed to one overlay node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatDatagram {
    pub to_node_id: String,
    pub payload: Vec<u8>,
}

/// Identity and permissions for a uniquely routed contact.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChatPeerEndpoint {
    pub signing_key: [u8; 33],
    pub noise_key: [u8; 32],
    pub endpoint: Option<std::net::SocketAddr>,
    pub confirmed: bool,
    pub can_exchange: bool,
}

/// Local dispatch information for a pending handshake. Never sent on the wire.
pub struct ChatRenewal<'a> {
    pub session_id: [u8; 16],
    pub signing_key: &'a str,
    pub request: &'a [u8],
    pub expires_at: u64,
    pub reconnect: bool,
    pub requires_exchange: bool,
}

struct RenewalWindow {
    expires_at: u64,
    active: Option<[u8; 16]>,
}

struct Establishment {
    signing_key: String,
    expires_at: u64,
    session_id: Option<[u8; 16]>,
}

/// Result of handling one inbound datagram or one timer tick.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ChatEngineOutput {
    pub datagrams: Vec<ChatDatagram>,
    pub events: Vec<ChatEvent>,
}

/// Local UI notification emitted by the chat engine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChatEvent {
    Unread {
        contact_signing_key: String,
    },
    AddressProof {
        contact_signing_key: String,
        address: String,
        verified_at: u64,
    },
}

/// Read-only engine state counts, useful for tests and diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct EngineStats {
    pub sessions: usize,
    pub pending_handshakes: usize,
    pub cached_handshake_responses: usize,
    pub pending_controls: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HandshakePurpose {
    Request,
    Session,
    ResponseOnly,
    Renewal,
}

struct PendingHandshake {
    handshake: Handshake,
    peer_overlay_id: [u8; 32],
    peer_signing_key: String,
    session_id: [u8; 16],
    purpose: HandshakePurpose,
    payload: Vec<u8>,
    expires_at: u64,
    retries: u32,
    next_retry_at: Option<u64>,
}

struct CachedResponse {
    peer_overlay_id: [u8; 32],
    payload: Vec<u8>,
    expires_at: u64,
    retries: u32,
    next_retry_at: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum ControlKind {
    Accept,
    Decline,
}

impl ControlKind {
    fn transport_kind(self) -> TransportKind {
        match self {
            Self::Accept => TransportKind::Accept,
            Self::Decline => TransportKind::Decline,
        }
    }
}

struct PendingControl {
    peer_overlay_id: [u8; 32],
    peer_signing_key: String,
    kind: ControlKind,
    message_id: [u8; 16],
    expires_at: u64,
    sent: bool,
    retries: u32,
    next_retry_at: Option<u64>,
}

struct PendingProof {
    peer_overlay_id: [u8; 32],
    peer_signing_key: String,
    message_id: [u8; 16],
    body: Vec<u8>,
    expires_at: u64,
}

struct PeerSession {
    session: Session,
    peer_overlay_id: [u8; 32],
    peer_signing_key: String,
    initiator: bool,
    last_activity: u64,
    next_send_nonce: u64,
}

#[derive(Default)]
struct RateWindow {
    events: VecDeque<(u64, usize)>,
    bytes: usize,
}

impl RateWindow {
    fn prune(&mut self, now: u64) {
        while let Some(&(at, _)) = self.events.front() {
            if now.saturating_sub(at) >= RATE_WINDOW_SECS {
                let (_, bytes) = self.events.pop_front().expect("front event exists");
                self.bytes = self.bytes.saturating_sub(bytes);
            } else {
                break;
            }
        }
    }

    fn can_add(&self, max_frames: usize, max_bytes: usize, bytes: usize) -> bool {
        self.events.len() < max_frames && self.bytes.saturating_add(bytes) <= max_bytes
    }

    fn record(&mut self, now: u64, bytes: usize) {
        self.events.push_back((now, bytes));
        self.bytes = self.bytes.saturating_add(bytes);
    }

    fn is_empty(&self) -> bool {
        self.events.is_empty()
    }
}

#[derive(Default)]
struct PeerRateState {
    frames: RateWindow,
    handshakes: VecDeque<u64>,
}

#[derive(Default)]
struct RateLimiter {
    peers: HashMap<[u8; 32], PeerRateState>,
    frames: RateWindow,
    handshakes: VecDeque<u64>,
}

impl RateLimiter {
    fn prune_timestamps(queue: &mut VecDeque<u64>, now: u64) {
        while let Some(&at) = queue.front() {
            if now.saturating_sub(at) >= RATE_WINDOW_SECS {
                queue.pop_front();
            } else {
                break;
            }
        }
    }

    fn allow_frame(&mut self, peer: [u8; 32], now: u64, bytes: usize) -> bool {
        self.frames.prune(now);
        if self.peers.len() >= MAX_TRACKED_RATE_PEERS {
            self.prune(now);
        }
        if let Some(state) = self.peers.get_mut(&peer) {
            state.frames.prune(now);
        }
        let peer_ok = self.peers.get(&peer).is_none_or(|state| {
            state.frames.can_add(
                MAX_FRAMES_PER_MINUTE_PER_PEER,
                MAX_BYTES_PER_MINUTE_PER_PEER,
                bytes,
            )
        });
        let global_ok = self.frames.can_add(
            MAX_FRAMES_PER_MINUTE_GLOBAL,
            MAX_BYTES_PER_MINUTE_GLOBAL,
            bytes,
        );
        if !peer_ok || !global_ok {
            return false;
        }
        self.frames.record(now, bytes);
        self.peers
            .entry(peer)
            .or_default()
            .frames
            .record(now, bytes);
        true
    }

    fn allow_handshake(&mut self, peer: [u8; 32], now: u64) -> bool {
        Self::prune_timestamps(&mut self.handshakes, now);
        if self.peers.len() >= MAX_TRACKED_RATE_PEERS {
            self.prune(now);
        }
        if let Some(state) = self.peers.get_mut(&peer) {
            Self::prune_timestamps(&mut state.handshakes, now);
        }
        let peer_ok = self
            .peers
            .get(&peer)
            .is_none_or(|state| state.handshakes.len() < MAX_HANDSHAKES_PER_MINUTE_PER_PEER);
        let global_ok = self.handshakes.len() < MAX_HANDSHAKES_PER_MINUTE_GLOBAL;
        if !peer_ok || !global_ok {
            return false;
        }
        self.handshakes.push_back(now);
        self.peers
            .entry(peer)
            .or_default()
            .handshakes
            .push_back(now);
        true
    }

    fn prune(&mut self, now: u64) {
        self.frames.prune(now);
        Self::prune_timestamps(&mut self.handshakes, now);
        self.peers.retain(|_, state| {
            state.frames.prune(now);
            Self::prune_timestamps(&mut state.handshakes, now);
            !state.frames.is_empty() || !state.handshakes.is_empty()
        });
    }
}

/// Protocol engine handling chat handshakes, sessions, messages, and retries.
pub struct ChatEngine {
    service: ChatService,
    route: ChatRoute,
    sessions: HashMap<[u8; 16], PeerSession>,
    session_index: HashMap<([u8; 32], bool), [u8; 16]>,
    pending_handshakes: HashMap<([u8; 32], [u8; 16]), PendingHandshake>,
    renewals: HashMap<[u8; 32], RenewalWindow>,
    establishments: HashMap<[u8; 32], Establishment>,
    cached_responses: HashMap<([u8; 32], [u8; 16]), CachedResponse>,
    pending_controls: HashMap<([u8; 32], ControlKind), PendingControl>,
    pending_proofs: VecDeque<PendingProof>,
    presence_heartbeats: HashMap<[u8; 32], u64>,
    reassembly: Reassembler,
    rate: RateLimiter,
    resumed: bool,
}

impl ChatEngine {
    /// Build an engine for one identity, encrypted store, and active overlay route.
    pub fn new(identity: ChatIdentity, store: ChatStore, route: ChatRoute) -> Self {
        Self::from_service(ChatService::with_route(identity, store, route), route)
    }

    /// Build an engine from a route-aware service for the active overlay route.
    pub fn from_service(service: ChatService, route: ChatRoute) -> Self {
        Self {
            service,
            route,
            sessions: HashMap::new(),
            session_index: HashMap::new(),
            pending_handshakes: HashMap::new(),
            renewals: HashMap::new(),
            establishments: HashMap::new(),
            cached_responses: HashMap::new(),
            pending_controls: HashMap::new(),
            pending_proofs: VecDeque::new(),
            presence_heartbeats: HashMap::new(),
            reassembly: Reassembler::new(0),
            rate: RateLimiter::default(),
            resumed: false,
        }
    }

    /// Return the pinned endpoint for a contact's overlay node ID, if known.
    pub fn peer_endpoint(&self, overlay_node_id: &str) -> Option<std::net::SocketAddr> {
        self.peer_endpoint_info(overlay_node_id)?.endpoint
    }

    /// Return the pinned endpoint and confirmation flag for a contact's overlay node ID.
    pub fn peer_endpoint_info(&self, overlay_node_id: &str) -> Option<ChatPeerEndpoint> {
        let overlay = parse_hex_fixed::<32>(overlay_node_id)?;
        self.peer_endpoints().ok()?.remove(&hex::encode(overlay))
    }

    /// Read the current unambiguous routes in one store snapshot.
    pub fn peer_endpoints(&self) -> Result<HashMap<String, ChatPeerEndpoint>> {
        let mut routes = HashMap::new();
        for peer in self.service.all_peers()? {
            let Some(signing_key) = parse_hex_fixed::<33>(&peer.signing_key) else {
                continue;
            };
            routes.insert(
                hex::encode(peer.overlay_node_id),
                ChatPeerEndpoint {
                    signing_key,
                    noise_key: peer.noise_key,
                    endpoint: peer.endpoint,
                    confirmed: peer.endpoint_confirmed,
                    can_exchange: (peer.outgoing_request || peer.incoming_request)
                        && (!peer.outgoing_request || peer.accepted_outgoing)
                        && (!peer.incoming_request || peer.accepted_incoming),
                },
            );
        }
        Ok(routes)
    }

    /// Only the first and last repeats may refresh an apparently connected overlay.
    pub fn active_renewal(&self, node_id: &str) -> Option<ChatRenewal<'_>> {
        if self.renewals.is_empty() {
            return None;
        }
        let peer = parse_hex_fixed::<32>(node_id)?;
        self.recovery_request(peer, self.renewals.get(&peer)?.active?)
    }

    /// Return a pending request shared by messages waiting for a session.
    pub fn active_establishment(&self, node_id: &str) -> Option<ChatRenewal<'_>> {
        let peer = parse_hex_fixed::<32>(node_id)?;
        self.recovery_request(peer, self.establishments.get(&peer)?.session_id?)
    }

    /// Include a proof or control request even before a message starts waiting.
    pub fn active_session_request(&self, node_id: &str) -> Option<ChatRenewal<'_>> {
        if let Some(request) = self
            .active_establishment(node_id)
            .or_else(|| self.active_renewal(node_id))
        {
            return Some(request);
        }
        let peer = parse_hex_fixed::<32>(node_id)?;
        let pending = self.pending_handshakes.values().find(|pending| {
            pending.peer_overlay_id == peer && pending.purpose == HandshakePurpose::Session
        })?;
        let mut request = self.recovery_request(peer, pending.session_id)?;
        request.reconnect = false;
        request.requires_exchange = false;
        Some(request)
    }

    fn recovery_request(&self, peer: [u8; 32], session_id: [u8; 16]) -> Option<ChatRenewal<'_>> {
        let pending = self.pending_handshakes.get(&(peer, session_id))?;
        Some(ChatRenewal {
            session_id,
            signing_key: &pending.peer_signing_key,
            request: &pending.payload,
            expires_at: pending.expires_at,
            requires_exchange: true,
            reconnect: pending.retries == 1
                || pending.retries as usize == HANDSHAKE_RETRY_DELAYS.len(),
        })
    }

    /// Current engine transient state counts.
    pub fn stats(&self) -> EngineStats {
        EngineStats {
            sessions: self.sessions.len(),
            pending_handshakes: self.pending_handshakes.len(),
            cached_handshake_responses: self.cached_responses.len(),
            pending_controls: self.pending_controls.len(),
        }
    }

    /// Return the enabled profile, creating an invitation when needed.
    pub fn profile(&self, now: u64) -> Result<ChatProfile> {
        self.service.profile(now)
    }

    /// Enable chat and resume any pending outbound work.
    pub fn enable(&mut self, now: u64) -> Result<(ChatProfile, Vec<ChatDatagram>)> {
        let profile = self.service.enable(now)?;
        let output = self.tick(now)?;
        Ok((profile, output.datagrams))
    }

    /// Disable chat, dropping all transient sessions, handshakes, and retries.
    pub fn disable(&mut self, now: u64) -> Result<()> {
        self.clear_transient(now);
        self.service.disable(now)
    }

    /// Replace the active invitation with a fresh one.
    pub fn rotate_invitation(&self, now: u64) -> Result<ChatProfile> {
        self.service.rotate_invitation(now)
    }

    /// Verify and save a contact code as a preview.
    pub fn import_contact(
        &mut self,
        qr: &str,
        alias: Option<&str>,
        replace: bool,
        now: u64,
    ) -> Result<ChatProfile> {
        let previous = self.service.all_peers()?;
        let profile = self.service.import_contact(qr, alias, replace, now)?;
        for peer in previous {
            let id = hex::encode(peer.overlay_node_id);
            let mut owners = profile
                .contacts
                .iter()
                .filter(|c| c.overlay_node_id.as_ref() == Some(&id));
            if !owners.next().is_some_and(|c| {
                c.signing_key == peer.signing_key && c.noise_key == hex::encode(peer.noise_key)
            }) || owners.next().is_some()
            {
                self.drop_peer_state(&peer.signing_key, Some(peer.overlay_node_id));
            }
        }
        Ok(profile)
    }

    /// Explicitly allow dialing a contact's local-network endpoint.
    pub fn confirm_endpoint(&self, signing_key: &str, now: u64) -> Result<ChatProfile> {
        self.service.confirm_endpoint(signing_key, now)
    }

    /// Start a contact request handshake carrying the scanned invitation token.
    pub fn request_contact(&mut self, signing_key: &str, now: u64) -> Result<Vec<ChatDatagram>> {
        let peer = self.require_peer(signing_key)?;
        let Some(token) = peer.invitation_token else {
            return Err(ChatError::Ineligible(
                "contact has no pending invitation token".into(),
            ));
        };
        if peer.outgoing_request {
            if let Some(request_id) = peer.outgoing_request_id {
                if let Some(pending) = self.pending_handshakes.values().find(|pending| {
                    pending.peer_overlay_id == peer.overlay_node_id
                        && pending.purpose == HandshakePurpose::Request
                        && pending.session_id == request_id
                }) {
                    return Ok(vec![ChatDatagram {
                        to_node_id: hex::encode(peer.overlay_node_id),
                        payload: pending.payload.clone(),
                    }]);
                }
            }
        }
        let session_id = if peer.outgoing_request {
            peer.outgoing_request_id.unwrap_or_else(random_id)
        } else {
            random_id()
        };
        self.pending_handshakes.retain(|_, pending| {
            !(pending.peer_overlay_id == peer.overlay_node_id
                && pending.purpose == HandshakePurpose::Request)
        });
        let (payload, handshake) = {
            let identity = self.service.identity();
            let network = self.service.network();
            let assertion = ChatIdentityAssertion::sign(
                identity,
                network,
                self.route.overlay_node_id,
                now,
                now.saturating_add(ASSERTION_TTL_SECS),
            )?;
            let payload = HandshakePayload {
                assertion,
                invitation_token: Some(token),
            }
            .encode();
            let mut handshake = Handshake::initiator(
                identity,
                peer.noise_key,
                network,
                session_id,
                self.route.overlay_node_id,
                peer.overlay_node_id,
            )?;
            let message1 = handshake.write(&payload)?;
            let outer = OuterFrame::Handshake {
                session_id,
                message: message1,
            }
            .encode();
            (outer, handshake)
        };
        self.service
            .prepare_outgoing_request(&peer.signing_key, session_id, now)?;
        self.insert_pending_handshake(PendingHandshake {
            handshake,
            peer_overlay_id: peer.overlay_node_id,
            peer_signing_key: peer.signing_key,
            session_id,
            purpose: HandshakePurpose::Request,
            payload: payload.clone(),
            expires_at: now.saturating_add(HANDSHAKE_TIMEOUT_SECS),
            retries: 0,
            next_retry_at: Some(now.saturating_add(HANDSHAKE_RETRY_DELAYS[0])),
        })?;
        Ok(vec![ChatDatagram {
            to_node_id: hex::encode(peer.overlay_node_id),
            payload,
        }])
    }

    /// Accept an incoming contact request and send Accept on an established or new session.
    pub fn accept_contact(&mut self, signing_key: &str, now: u64) -> Result<Vec<ChatDatagram>> {
        let peer = self.require_peer(signing_key)?;
        self.service.accept_incoming(signing_key, now)?;
        let request_id = peer
            .request_id
            .ok_or_else(|| ChatError::Ineligible("contact request id is missing".into()))?;
        self.send_or_queue_control(peer, ControlKind::Accept, request_id, now)
    }

    /// Decline an incoming contact request and send Decline.
    pub fn decline_contact(&mut self, signing_key: &str, now: u64) -> Result<Vec<ChatDatagram>> {
        let peer_before = self.require_peer(signing_key)?;
        if !peer_before.incoming_request {
            return Err(ChatError::Ineligible(
                "contact has no incoming request".into(),
            ));
        }
        let request_id = peer_before
            .request_id
            .ok_or_else(|| ChatError::Ineligible("contact request id is missing".into()))?;
        self.service
            .decline_incoming(&peer_before.signing_key, now)?;
        let peer = self.require_peer(&peer_before.signing_key)?;
        self.send_or_queue_control(peer, ControlKind::Decline, request_id, now)
    }

    /// Block an identity and drop any peer session or pending handshake state.
    pub fn block(&mut self, signing_key: &str, now: u64) -> Result<ChatProfile> {
        let peer = self.service.contact_peer(signing_key).ok().flatten();
        let profile = self.service.block(signing_key, now)?;
        let normalized = normalize_signing_key_hex(signing_key);
        self.drop_peer_state(&normalized, peer.as_ref().map(|peer| peer.overlay_node_id));
        Ok(profile)
    }

    /// Remove an identity from the block list. Idempotent.
    pub fn unblock(&mut self, signing_key: &str, now: u64) -> Result<ChatProfile> {
        self.service.unblock(signing_key, now)
    }

    /// Remove a saved contact and its transient network state.
    pub fn remove_contact(&mut self, signing_key: &str, now: u64) -> Result<ChatProfile> {
        let peer = self.service.contact_peer(signing_key).ok().flatten();
        let profile = self.service.remove_contact(signing_key, now)?;
        let normalized = normalize_signing_key_hex(signing_key);
        self.drop_peer_state(&normalized, peer.as_ref().map(|peer| peer.overlay_node_id));
        Ok(profile)
    }

    /// Mute or unmute notifications for a contact.
    pub fn set_muted(&self, signing_key: &str, muted: bool, now: u64) -> Result<()> {
        self.service.set_muted(signing_key, muted, now)
    }

    /// Enable or disable presence heartbeats for a contact.
    pub fn set_presence_enabled(&self, signing_key: &str, enabled: bool, now: u64) -> Result<()> {
        self.service.set_presence_enabled(signing_key, enabled, now)
    }

    /// Queue an outgoing plain-text message and transmit it now or start a session handshake.
    pub fn queue_message(
        &mut self,
        signing_key: &str,
        body: &str,
        now: u64,
    ) -> Result<(StoredMessage, Vec<ChatDatagram>)> {
        self.queue_message_parts(signing_key, body, None, None, now)
    }

    /// Queue an outgoing structured message carrying a thread and/or magnet card.
    pub fn queue_structured_message(
        &mut self,
        signing_key: &str,
        text: &str,
        thread: Option<ThreadRef>,
        magnet: Option<MagnetCard>,
        now: u64,
    ) -> Result<(StoredMessage, Vec<ChatDatagram>)> {
        if thread.is_none() && magnet.is_none() {
            return Err(ChatError::Serialization(
                "structured chat message has no thread or magnet".into(),
            ));
        }
        self.queue_message_parts(signing_key, text, thread, magnet, now)
    }

    fn queue_message_parts(
        &mut self,
        signing_key: &str,
        body: &str,
        thread: Option<ThreadRef>,
        magnet: Option<MagnetCard>,
        now: u64,
    ) -> Result<(StoredMessage, Vec<ChatDatagram>)> {
        if !self.service.can_send(signing_key)? {
            return Err(ChatError::Ineligible(
                "contact is not accepted for messaging".into(),
            ));
        }
        let peer = self.require_peer(signing_key)?;
        self.expire_establishments(now)?;
        let message_id = random_id::<16>();
        let stored = self.service.queue_outgoing_message(
            &peer.signing_key,
            message_id,
            body,
            thread,
            magnet,
            now,
            now,
        )?;
        if let Some(session_id) = self.select_outbound_session_id(peer.overlay_node_id, now) {
            let datagrams = self.send_message_on_session(session_id, &stored, now)?;
            self.service.mark_retry(
                &stored.message_id,
                0,
                now.saturating_add(MESSAGE_RETRY_DELAYS[0]),
                now,
            )?;
            let updated = self
                .find_stored_message(&peer.signing_key, &stored.message_id)?
                .unwrap_or(stored);
            return Ok((updated, datagrams));
        }
        let request = self.establish_for_messages(&peer, now)?;
        Ok((stored, request.into_iter().collect()))
    }

    /// Seal and send an address proof body without storing a message or touching
    /// the message rate budget. Starts a session handshake when needed.
    pub fn send_proof(
        &mut self,
        signing_key: &str,
        payload: Vec<u8>,
        now: u64,
    ) -> Result<Vec<ChatDatagram>> {
        if payload.len() > MAX_FRAGMENT_BODY {
            return Err(ChatError::Serialization(format!(
                "chat proof exceeds {MAX_FRAGMENT_BODY} bytes"
            )));
        }
        if !self.service.is_enabled()? {
            return Err(ChatError::Disabled);
        }
        if !self.service.can_send(signing_key)? {
            return Err(ChatError::Ineligible(
                "contact is not accepted for messaging".into(),
            ));
        }
        let peer = self.require_peer(signing_key)?;
        if let Some(session_id) = self.select_outbound_session_id(peer.overlay_node_id, now) {
            let datagram = self.seal_transport_parts(
                session_id,
                TransportKind::Proof,
                random_id::<16>(),
                (0, 1),
                payload,
                0,
                now,
            )?;
            return Ok(datagram.into_iter().collect());
        }
        if self.pending_proofs.len() >= MAX_PENDING_PROOFS {
            return Err(ChatError::LimitReached);
        }
        let mut datagrams = Vec::new();
        if let Some(datagram) = self.ensure_session_handshake(&peer, now)? {
            datagrams.push(datagram);
        }
        self.pending_proofs.push_back(PendingProof {
            peer_overlay_id: peer.overlay_node_id,
            peer_signing_key: peer.signing_key,
            message_id: random_id::<16>(),
            body: payload,
            expires_at: now.saturating_add(PENDING_PROOF_TTL_SECS),
        });
        Ok(datagrams)
    }

    /// List stored messages for a contact newest first.
    pub fn list_messages(
        &self,
        signing_key: &str,
        limit: usize,
        before_timestamp: Option<u64>,
        filter: ThreadFilter,
    ) -> Result<Vec<StoredMessage>> {
        self.service
            .list_messages(signing_key, limit, before_timestamp, filter)
    }

    /// Summarize a contact's threads newest first, without any message bodies.
    pub fn list_threads(&self, signing_key: &str) -> Result<Vec<ThreadSummary>> {
        self.service.list_threads(signing_key)
    }

    /// Handle one inbound inner chat frame from an authenticated overlay source.
    pub fn handle_datagram(
        &mut self,
        from_node_id: &str,
        payload: &[u8],
        now: u64,
    ) -> Result<ChatEngineOutput> {
        let Some(from_overlay) = parse_hex_fixed::<32>(from_node_id) else {
            return Ok(ChatEngineOutput::default());
        };
        if from_overlay == self.route.overlay_node_id {
            return Ok(ChatEngineOutput::default());
        }
        if !self.rate.allow_frame(from_overlay, now, payload.len()) {
            return Ok(ChatEngineOutput::default());
        }
        let looks_like_handshake =
            payload.len() >= 2 && payload[0] == CHAT_WIRE_VERSION && payload[1] == 0;
        if looks_like_handshake && !self.rate.allow_handshake(from_overlay, now) {
            return Ok(ChatEngineOutput::default());
        }
        let Ok(outer) = OuterFrame::decode(payload) else {
            return Ok(ChatEngineOutput::default());
        };
        match outer {
            OuterFrame::Handshake {
                session_id,
                message,
            } => self.handle_handshake(from_overlay, session_id, &message, now),
            OuterFrame::Transport {
                session_id,
                nonce,
                ciphertext,
            } => self.handle_transport(from_overlay, session_id, nonce, &ciphertext, now),
        }
    }

    /// Advance timers: expire idle state, retry handshakes/controls/messages, and resume work.
    pub fn tick(&mut self, now: u64) -> Result<ChatEngineOutput> {
        self.reassembly.expire(now);
        self.rate.prune(now);
        self.purge_expired_sessions(now);
        self.expire_establishments(now)?;
        self.purge_expired_cached(now);
        self.purge_expired_controls(now);
        self.pending_proofs.retain(|proof| now < proof.expires_at);

        if !self.service.is_enabled()? {
            self.presence_heartbeats.clear();
            return Ok(ChatEngineOutput::default());
        }
        let mut datagrams = Vec::new();
        if !self.resumed {
            self.resumed = true;
            let peers = self.service.all_peers()?;
            for peer in peers {
                if !self.service.can_send(&peer.signing_key)? {
                    continue;
                }
                let peer_messages = self.service.list_messages(
                    &peer.signing_key,
                    MAX_MESSAGES_PER_CONTACT,
                    None,
                    ThreadFilter::All,
                )?;
                let mut has_undelivered = false;
                for message in peer_messages {
                    if message.direction != Direction::Outgoing {
                        continue;
                    }
                    match message.state {
                        DeliveryState::Pending => has_undelivered = true,
                        DeliveryState::Unconfirmed => {
                            has_undelivered = true;
                            let retry_at = (message.attempts != 0).then_some(now);
                            self.service
                                .set_pending(&message.message_id, 0, retry_at, now)?;
                        }
                        DeliveryState::Delivered => {}
                    }
                }
                if has_undelivered
                    && self
                        .select_outbound_session_id(peer.overlay_node_id, now)
                        .is_none()
                {
                    datagrams.extend(self.establish_for_messages(&peer, now)?);
                }
            }
        }

        datagrams.extend(self.tick_pending_handshakes(now)?);
        datagrams.extend(self.tick_cached_responses(now));
        datagrams.extend(self.tick_pending_controls(now)?);

        let due = self.service.due_retries(now)?;
        for message in due {
            let Some(peer) = self.service.routable_peer(&message.contact_signing_key)? else {
                continue;
            };
            if !self.service.can_send(&peer.signing_key)? {
                continue;
            }
            if let Some(session_id) = self.select_outbound_session_id(peer.overlay_node_id, now) {
                datagrams.extend(self.send_message_attempt(session_id, &message, now)?);
                datagrams.extend(self.renew_session_if_due(&peer, &message, now)?);
            } else {
                datagrams.extend(self.establish_for_messages(&peer, now)?);
            }
        }

        datagrams.extend(self.tick_presence(now)?);

        Ok(ChatEngineOutput {
            datagrams,
            events: Vec::new(),
        })
    }

    fn tick_presence(&mut self, now: u64) -> Result<Vec<ChatDatagram>> {
        let peers = self.service.all_peers()?;
        let mut datagrams = Vec::new();
        for peer in peers {
            if !peer.presence_enabled || !self.service.can_send(&peer.signing_key)? {
                self.presence_heartbeats.remove(&peer.overlay_node_id);
                continue;
            }
            let Some(session_id) = self.select_outbound_session_id(peer.overlay_node_id, now)
            else {
                continue;
            };
            let due = self
                .presence_heartbeats
                .get(&peer.overlay_node_id)
                .is_none_or(|last| now.saturating_sub(*last) >= PRESENCE_HEARTBEAT_INTERVAL_SECS);
            if !due {
                continue;
            }
            if let Some(datagram) = self.seal_transport_parts(
                session_id,
                TransportKind::Presence,
                random_id::<16>(),
                (0, 1),
                Vec::new(),
                0,
                now,
            )? {
                datagrams.push(datagram);
                self.presence_heartbeats.insert(peer.overlay_node_id, now);
            }
        }
        Ok(datagrams)
    }

    fn require_peer(&self, signing_key: &str) -> Result<ChatPeer> {
        self.service
            .routable_peer(signing_key)?
            .ok_or_else(|| ChatError::Ineligible("contact has no unique overlay route".into()))
    }

    fn clear_transient(&mut self, now: u64) {
        self.sessions.clear();
        self.session_index.clear();
        self.pending_handshakes.clear();
        self.renewals.clear();
        self.establishments.clear();
        self.cached_responses.clear();
        self.pending_controls.clear();
        self.pending_proofs.clear();
        self.presence_heartbeats.clear();
        self.reassembly = Reassembler::new(now);
        self.rate = RateLimiter::default();
    }

    fn drop_peer_state(&mut self, signing_key: &str, peer_overlay: Option<[u8; 32]>) {
        let session_ids: Vec<[u8; 16]> = self
            .sessions
            .iter()
            .filter(|(_, session)| {
                session.peer_signing_key == signing_key
                    || peer_overlay.is_some_and(|overlay| overlay == session.peer_overlay_id)
            })
            .map(|(session_id, _)| *session_id)
            .collect();
        for session_id in session_ids {
            self.remove_session_by_id(session_id);
        }
        self.pending_handshakes.retain(|_, pending| {
            pending.peer_signing_key != signing_key
                && peer_overlay.is_none_or(|overlay| overlay != pending.peer_overlay_id)
        });
        self.cached_responses.retain(|_, response| {
            peer_overlay.is_none_or(|overlay| overlay != response.peer_overlay_id)
        });
        self.pending_controls.retain(|_, control| {
            control.peer_signing_key != signing_key
                && peer_overlay.is_none_or(|overlay| overlay != control.peer_overlay_id)
        });
        self.pending_proofs.retain(|proof| {
            proof.peer_signing_key != signing_key
                && peer_overlay.is_none_or(|overlay| overlay != proof.peer_overlay_id)
        });
        if let Some(overlay) = peer_overlay {
            self.renewals.remove(&overlay);
            self.establishments.remove(&overlay);
            self.presence_heartbeats.remove(&overlay);
        }
    }

    fn insert_pending_handshake(&mut self, pending: PendingHandshake) -> Result<()> {
        let per_peer = self
            .pending_handshakes
            .values()
            .filter(|existing| existing.peer_overlay_id == pending.peer_overlay_id)
            .count();
        if self.pending_handshakes.len() >= MAX_PENDING_HANDSHAKES
            || per_peer >= MAX_PENDING_HANDSHAKES_PER_PEER
        {
            return Err(ChatError::LimitReached);
        }
        if pending.purpose == HandshakePurpose::Renewal {
            // Staggered messages share the window even after a fast handshake response.
            self.renewals.insert(
                pending.peer_overlay_id,
                RenewalWindow {
                    expires_at: pending.expires_at,
                    active: Some(pending.session_id),
                },
            );
        }
        self.pending_handshakes
            .insert((pending.peer_overlay_id, pending.session_id), pending);
        Ok(())
    }

    fn ensure_session_handshake(
        &mut self,
        peer: &ChatPeer,
        now: u64,
    ) -> Result<Option<ChatDatagram>> {
        if self
            .select_outbound_session_id(peer.overlay_node_id, now)
            .is_some()
        {
            return Ok(None);
        }
        self.start_session_handshake(
            peer,
            now,
            HandshakePurpose::Session,
            now.saturating_add(HANDSHAKE_TIMEOUT_SECS),
        )
    }

    fn establish_for_messages(
        &mut self,
        peer: &ChatPeer,
        now: u64,
    ) -> Result<Option<ChatDatagram>> {
        let id = peer.overlay_node_id;
        let wait = self.establishments.entry(id).or_insert_with(|| {
            let expires_at = now.saturating_add(HANDSHAKE_TIMEOUT_SECS);
            // Keep queued proofs and controls, but give the first message a full window.
            self.pending_handshakes.retain(|_, pending| {
                pending.peer_overlay_id != id
                    || pending.purpose != HandshakePurpose::Session
                    || pending.expires_at >= expires_at
            });
            Establishment {
                signing_key: peer.signing_key.clone(),
                expires_at,
                session_id: None,
            }
        });
        if wait.session_id.is_some() {
            return Ok(None);
        }
        let deadline = wait.expires_at;
        let request =
            match self.start_session_handshake(peer, now, HandshakePurpose::Session, deadline) {
                Err(ChatError::LimitReached) => return Ok(None),
                result => result?,
            };
        if let Some(pending) = self.pending_handshakes.values_mut().find(|p| {
            p.peer_overlay_id == id
                && p.purpose == HandshakePurpose::Session
                && p.peer_signing_key == peer.signing_key
        }) {
            let wait = self
                .establishments
                .get_mut(&id)
                .expect("window started above");
            wait.session_id = Some(pending.session_id);
            pending.expires_at = deadline;
        }
        Ok(request)
    }

    fn expire_establishments(&mut self, now: u64) -> Result<()> {
        for wait in self
            .establishments
            .values()
            .filter(|wait| now >= wait.expires_at)
        {
            self.service
                .expire_waiting_messages(&wait.signing_key, now)?;
        }
        self.establishments.retain(|_, wait| now < wait.expires_at);
        self.purge_expired_handshakes(now);
        Ok(())
    }

    fn renew_session_if_due(
        &mut self,
        peer: &ChatPeer,
        message: &StoredMessage,
        now: u64,
    ) -> Result<Option<ChatDatagram>> {
        if message.attempts as usize != RENEW_ON_RETRY - 1
            || self.renewals.contains_key(&peer.overlay_node_id)
        {
            return Ok(None);
        }
        let Some(due) = message.next_retry_at else {
            return Ok(None);
        };
        let deadline = due.saturating_add(MESSAGE_RETRY_DELAYS[RENEW_ON_RETRY..].iter().sum());
        if now >= deadline {
            return Ok(None);
        }
        match self.start_session_handshake(peer, now, HandshakePurpose::Renewal, deadline) {
            Err(ChatError::LimitReached) => Ok(None),
            other => other,
        }
    }

    fn stop_renewal_retries(&mut self, peer_overlay_id: [u8; 32]) {
        // Keep the handshake until expiry: the peer may already have switched sessions.
        if let Some(pending) = self
            .renewals
            .get_mut(&peer_overlay_id)
            .and_then(|window| window.active.take())
            .and_then(|id| self.pending_handshakes.get_mut(&(peer_overlay_id, id)))
        {
            pending.next_retry_at = None;
        }
    }

    fn start_session_handshake(
        &mut self,
        peer: &ChatPeer,
        now: u64,
        purpose: HandshakePurpose,
        expires_at: u64,
    ) -> Result<Option<ChatDatagram>> {
        if self.pending_handshakes.values().any(|pending| {
            pending.peer_overlay_id == peer.overlay_node_id
                && matches!(
                    pending.purpose,
                    HandshakePurpose::Session | HandshakePurpose::Renewal
                )
        }) {
            return Ok(None);
        }
        let session_id = random_id::<16>();
        let (payload, handshake) = {
            let identity = self.service.identity();
            let network = self.service.network();
            let assertion = ChatIdentityAssertion::sign(
                identity,
                network,
                self.route.overlay_node_id,
                now,
                now.saturating_add(ASSERTION_TTL_SECS),
            )?;
            let payload = HandshakePayload {
                assertion,
                invitation_token: None,
            }
            .encode();
            let mut handshake = Handshake::initiator(
                identity,
                peer.noise_key,
                network,
                session_id,
                self.route.overlay_node_id,
                peer.overlay_node_id,
            )?;
            let message1 = handshake.write(&payload)?;
            let outer = OuterFrame::Handshake {
                session_id,
                message: message1,
            }
            .encode();
            (outer, handshake)
        };
        self.insert_pending_handshake(PendingHandshake {
            handshake,
            peer_overlay_id: peer.overlay_node_id,
            peer_signing_key: peer.signing_key.clone(),
            session_id,
            purpose,
            payload: payload.clone(),
            expires_at,
            retries: 0,
            next_retry_at: Some(now.saturating_add(HANDSHAKE_RETRY_DELAYS[0])),
        })?;
        Ok(Some(ChatDatagram {
            to_node_id: hex::encode(peer.overlay_node_id),
            payload,
        }))
    }

    fn select_outbound_session_id(
        &mut self,
        peer_overlay_id: [u8; 32],
        now: u64,
    ) -> Option<[u8; 16]> {
        for initiator in [true, false] {
            let Some(session_id) = self
                .session_index
                .get(&(peer_overlay_id, initiator))
                .copied()
            else {
                continue;
            };
            let alive = self.sessions.get(&session_id).is_some_and(|session| {
                now.saturating_sub(session.last_activity) < SESSION_IDLE_SECS
            });
            if alive {
                return Some(session_id);
            }
            self.sessions.remove(&session_id);
            self.session_index.remove(&(peer_overlay_id, initiator));
        }
        None
    }

    fn install_session(
        &mut self,
        session: Session,
        peer_overlay_id: [u8; 32],
        peer_signing_key: String,
        initiator: bool,
        now: u64,
    ) {
        let session_id = session.session_id();
        self.establishments.remove(&peer_overlay_id);
        self.pending_handshakes.retain(|_, pending| {
            if pending.peer_overlay_id != peer_overlay_id {
                return true;
            }
            if pending.purpose == HandshakePurpose::Session {
                // A crossed response can still establish the outbound session.
                pending.purpose = HandshakePurpose::ResponseOnly;
                pending.next_retry_at = None;
            }
            !initiator || pending.purpose != HandshakePurpose::ResponseOnly
        });
        if let Some(previous) = self
            .session_index
            .insert((peer_overlay_id, initiator), session_id)
        {
            if previous != session_id {
                self.sessions.remove(&previous);
            }
        }
        self.sessions.insert(
            session_id,
            PeerSession {
                session,
                peer_overlay_id,
                peer_signing_key,
                initiator,
                last_activity: now,
                next_send_nonce: 0,
            },
        );
    }

    fn remove_session_by_id(&mut self, session_id: [u8; 16]) {
        if let Some(session) = self.sessions.remove(&session_id) {
            let key = (session.peer_overlay_id, session.initiator);
            if self.session_index.get(&key) == Some(&session_id) {
                self.session_index.remove(&key);
            }
        }
    }

    fn remove_peer_sessions(&mut self, peer_overlay_id: [u8; 32]) {
        let session_ids: Vec<[u8; 16]> = self
            .sessions
            .iter()
            .filter(|(_, session)| session.peer_overlay_id == peer_overlay_id)
            .map(|(session_id, _)| *session_id)
            .collect();
        for session_id in session_ids {
            self.remove_session_by_id(session_id);
        }
    }

    fn purge_expired_sessions(&mut self, now: u64) {
        let expired: Vec<[u8; 16]> = self
            .sessions
            .iter()
            .filter(|(_, session)| now.saturating_sub(session.last_activity) >= SESSION_IDLE_SECS)
            .map(|(session_id, _)| *session_id)
            .collect();
        for session_id in expired {
            self.remove_session_by_id(session_id);
        }
    }

    fn purge_expired_handshakes(&mut self, now: u64) {
        self.renewals.retain(|_, window| now < window.expires_at);
        self.pending_handshakes
            .retain(|_, pending| now < pending.expires_at);
    }

    fn purge_expired_cached(&mut self, now: u64) {
        self.cached_responses
            .retain(|_, response| now < response.expires_at);
    }

    fn purge_expired_controls(&mut self, now: u64) {
        self.pending_controls.retain(|_, control| {
            now < control.expires_at
                && !(control.sent
                    && control.retries >= CONTROL_RETRY_DELAYS.len() as u32
                    && control.next_retry_at.is_none())
        });
    }

    fn tick_pending_handshakes(&mut self, now: u64) -> Result<Vec<ChatDatagram>> {
        let mut sends = Vec::new();
        for pending in self.pending_handshakes.values_mut() {
            if pending.retries >= HANDSHAKE_RETRY_DELAYS.len() as u32 {
                pending.next_retry_at = None;
                continue;
            }
            if pending.next_retry_at.is_some_and(|at| at <= now) {
                if pending.purpose == HandshakePurpose::Renewal
                    && !self
                        .service
                        .has_pending_delivery(&pending.peer_signing_key, pending.peer_overlay_id)?
                {
                    if let Some(window) = self.renewals.get_mut(&pending.peer_overlay_id) {
                        window.active = None;
                    }
                    pending.next_retry_at = None;
                    continue;
                }
                sends.push(ChatDatagram {
                    to_node_id: hex::encode(pending.peer_overlay_id),
                    payload: pending.payload.clone(),
                });
                pending.retries = pending.retries.saturating_add(1);
                pending.next_retry_at = if (pending.retries as usize) < HANDSHAKE_RETRY_DELAYS.len()
                {
                    Some(now.saturating_add(HANDSHAKE_RETRY_DELAYS[pending.retries as usize]))
                } else {
                    None
                };
            }
        }
        Ok(sends)
    }

    fn tick_cached_responses(&mut self, now: u64) -> Vec<ChatDatagram> {
        let mut sends = Vec::new();
        for response in self.cached_responses.values_mut() {
            if response.retries >= HANDSHAKE_RETRY_DELAYS.len() as u32 {
                response.next_retry_at = None;
                continue;
            }
            if response.next_retry_at.is_some_and(|at| at <= now) {
                sends.push(ChatDatagram {
                    to_node_id: hex::encode(response.peer_overlay_id),
                    payload: response.payload.clone(),
                });
                response.retries = response.retries.saturating_add(1);
                response.next_retry_at =
                    if (response.retries as usize) < HANDSHAKE_RETRY_DELAYS.len() {
                        Some(now.saturating_add(HANDSHAKE_RETRY_DELAYS[response.retries as usize]))
                    } else {
                        None
                    };
            }
        }
        sends
    }

    fn tick_pending_controls(&mut self, now: u64) -> Result<Vec<ChatDatagram>> {
        let keys: Vec<([u8; 32], ControlKind)> = self.pending_controls.keys().copied().collect();
        let mut sends = Vec::new();
        let mut finished = Vec::new();
        for key in keys {
            let (peer_overlay_id, _) = key;
            let Some(session_id) = self.select_outbound_session_id(peer_overlay_id, now) else {
                continue;
            };
            let Some((kind, message_id, sent, retries, next_due)) =
                self.pending_controls.get(&key).map(|control| {
                    (
                        control.kind,
                        control.message_id,
                        control.sent,
                        control.retries,
                        control.next_retry_at.is_some_and(|at| at <= now),
                    )
                })
            else {
                continue;
            };
            let should_send = !sent || (retries < CONTROL_RETRY_DELAYS.len() as u32 && next_due);
            if !should_send {
                continue;
            }
            let Some(datagram) = self.seal_transport_parts(
                session_id,
                kind.transport_kind(),
                message_id,
                (0, 1),
                Vec::new(),
                0,
                now,
            )?
            else {
                continue;
            };
            sends.push(datagram);
            if let Some(control) = self.pending_controls.get_mut(&key) {
                if !control.sent {
                    control.sent = true;
                    control.retries = 0;
                    control.next_retry_at = Some(now.saturating_add(CONTROL_RETRY_DELAYS[0]));
                } else {
                    control.retries = control.retries.saturating_add(1);
                    control.next_retry_at =
                        if (control.retries as usize) < CONTROL_RETRY_DELAYS.len() {
                            Some(now.saturating_add(CONTROL_RETRY_DELAYS[control.retries as usize]))
                        } else {
                            None
                        };
                    if control.retries >= CONTROL_RETRY_DELAYS.len() as u32 {
                        finished.push(key);
                    }
                }
            }
        }
        for key in finished {
            self.pending_controls.remove(&key);
        }
        Ok(sends)
    }

    fn send_or_queue_control(
        &mut self,
        peer: ChatPeer,
        kind: ControlKind,
        message_id: [u8; 16],
        now: u64,
    ) -> Result<Vec<ChatDatagram>> {
        let mut datagrams = Vec::new();
        let expires_at = now.saturating_add(CONTROL_MAX_AGE_SECS);
        let control = if let Some(session_id) =
            self.select_outbound_session_id(peer.overlay_node_id, now)
        {
            if let Some(datagram) = self.seal_transport_parts(
                session_id,
                kind.transport_kind(),
                message_id,
                (0, 1),
                Vec::new(),
                0,
                now,
            )? {
                datagrams.push(datagram);
                PendingControl {
                    peer_overlay_id: peer.overlay_node_id,
                    peer_signing_key: peer.signing_key.clone(),
                    kind,
                    message_id,
                    expires_at,
                    sent: true,
                    retries: 0,
                    next_retry_at: Some(now.saturating_add(CONTROL_RETRY_DELAYS[0])),
                }
            } else {
                self.queue_unsent_control(&peer, kind, message_id, expires_at, now, &mut datagrams)?
            }
        } else {
            self.queue_unsent_control(&peer, kind, message_id, expires_at, now, &mut datagrams)?
        };
        self.pending_controls
            .insert((peer.overlay_node_id, kind), control);
        Ok(datagrams)
    }

    fn queue_unsent_control(
        &mut self,
        peer: &ChatPeer,
        kind: ControlKind,
        message_id: [u8; 16],
        expires_at: u64,
        now: u64,
        datagrams: &mut Vec<ChatDatagram>,
    ) -> Result<PendingControl> {
        if let Some(datagram) = self.ensure_session_handshake(peer, now)? {
            datagrams.push(datagram);
        }
        Ok(PendingControl {
            peer_overlay_id: peer.overlay_node_id,
            peer_signing_key: peer.signing_key.clone(),
            kind,
            message_id,
            expires_at,
            sent: false,
            retries: 0,
            next_retry_at: None,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn seal_transport_parts(
        &mut self,
        session_id: [u8; 16],
        kind: TransportKind,
        message_id: [u8; 16],
        fragment: (u8, u8),
        body: Vec<u8>,
        flags: u8,
        now: u64,
    ) -> Result<Option<ChatDatagram>> {
        let own_overlay = self.route.overlay_node_id;
        let Some(session) = self.sessions.get_mut(&session_id) else {
            return Ok(None);
        };
        let nonce = session.next_send_nonce;
        let frame = TransportFrame {
            version: CHAT_WIRE_VERSION,
            kind,
            flags,
            fragment_index: fragment.0,
            fragment_count: fragment.1,
            session_id,
            message_id,
            timestamp: now,
            from_overlay_id: own_overlay,
            to_overlay_id: session.peer_overlay_id,
            body,
        };
        let plaintext = frame.encode();
        let ad = transport_ad(&session_id, nonce);
        let (sealed_nonce, ciphertext) = session.session.seal(&ad, &plaintext)?;
        if sealed_nonce != nonce {
            return Err(ChatError::Noise("chat session nonce mismatch".into()));
        }
        session.next_send_nonce = nonce.checked_add(1).ok_or(ChatError::SessionExhausted)?;
        session.last_activity = now;
        let to_node_id = hex::encode(session.peer_overlay_id);
        let payload = OuterFrame::Transport {
            session_id,
            nonce: sealed_nonce,
            ciphertext,
        }
        .encode();
        Ok(Some(ChatDatagram {
            to_node_id,
            payload,
        }))
    }

    fn send_message_on_session(
        &mut self,
        session_id: [u8; 16],
        message: &StoredMessage,
        now: u64,
    ) -> Result<Vec<ChatDatagram>> {
        if self
            .sessions
            .get(&session_id)
            .is_none_or(|session| session.peer_signing_key != message.contact_signing_key)
        {
            return Err(ChatError::Ineligible(
                "chat session belongs to another contact".into(),
            ));
        }
        let message_id: [u8; 16] = hex::decode(&message.message_id)
            .ok()
            .and_then(|bytes| bytes.try_into().ok())
            .ok_or_else(|| ChatError::Corrupt("invalid stored message id".into()))?;
        let (flags, bytes) = if message.thread.is_none() && message.magnet.is_none() {
            (0u8, message.body.as_bytes().to_vec())
        } else {
            let structured = StructuredMessage::new(
                message.body.clone(),
                message.thread.clone(),
                message.magnet.clone(),
            );
            (FLAG_STRUCTURED, structured.encode()?)
        };
        let fragment_count = bytes.len().div_ceil(MAX_FRAGMENT_BODY).max(1);
        let fragment_count = u8::try_from(fragment_count)
            .map_err(|_| ChatError::Corrupt("stored message is too large".into()))?;
        let mut datagrams = Vec::with_capacity(fragment_count as usize);
        for index in 0..fragment_count {
            let start = index as usize * MAX_FRAGMENT_BODY;
            let end = (start + MAX_FRAGMENT_BODY).min(bytes.len());
            let chunk = bytes[start..end].to_vec();
            match self.seal_transport_parts(
                session_id,
                TransportKind::Message,
                message_id,
                (index, fragment_count),
                chunk,
                flags,
                now,
            )? {
                Some(datagram) => datagrams.push(datagram),
                None => return Ok(Vec::new()),
            }
        }
        Ok(datagrams)
    }

    fn send_message_attempt(
        &mut self,
        session_id: [u8; 16],
        message: &StoredMessage,
        now: u64,
    ) -> Result<Vec<ChatDatagram>> {
        let datagrams = self.send_message_on_session(session_id, message, now)?;
        if datagrams.is_empty() {
            return Ok(datagrams);
        }
        if message.next_retry_at.is_none() && message.attempts == 0 {
            self.service.mark_retry(
                &message.message_id,
                0,
                now.saturating_add(MESSAGE_RETRY_DELAYS[0]),
                now,
            )?;
        } else {
            let next_attempts = message.attempts.saturating_add(1);
            if next_attempts >= MESSAGE_RETRY_DELAYS.len() as u32 {
                self.service
                    .mark_retry(&message.message_id, next_attempts, now, now)?;
                self.service.mark_unconfirmed(&message.message_id, now)?;
            } else {
                let delay = MESSAGE_RETRY_DELAYS[next_attempts as usize];
                self.service.mark_retry(
                    &message.message_id,
                    next_attempts,
                    now.saturating_add(delay),
                    now,
                )?;
            }
        }
        Ok(datagrams)
    }

    fn flush_control_frames(
        &mut self,
        signing_key: &str,
        peer_overlay_id: [u8; 32],
        now: u64,
    ) -> Result<Vec<ChatDatagram>> {
        self.purge_expired_controls(now);
        let keys: Vec<([u8; 32], ControlKind)> = self
            .pending_controls
            .iter()
            .filter(|((overlay, _), control)| {
                *overlay == peer_overlay_id
                    && !control.sent
                    && control.peer_signing_key == signing_key
            })
            .map(|(key, _)| *key)
            .collect();
        let mut datagrams = Vec::new();
        for key in keys {
            let Some(session_id) = self.select_outbound_session_id(peer_overlay_id, now) else {
                break;
            };
            let Some((kind, message_id)) = self
                .pending_controls
                .get(&key)
                .map(|control| (control.kind, control.message_id))
            else {
                continue;
            };
            if let Some(datagram) = self.seal_transport_parts(
                session_id,
                kind.transport_kind(),
                message_id,
                (0, 1),
                Vec::new(),
                0,
                now,
            )? {
                datagrams.push(datagram);
                if let Some(control) = self.pending_controls.get_mut(&key) {
                    control.sent = true;
                    control.retries = 0;
                    control.next_retry_at = Some(now.saturating_add(CONTROL_RETRY_DELAYS[0]));
                }
            }
        }
        Ok(datagrams)
    }

    fn flush_due_messages(
        &mut self,
        signing_key: &str,
        peer_overlay_id: [u8; 32],
        now: u64,
    ) -> Result<Vec<ChatDatagram>> {
        if !self.service.can_send(signing_key)? {
            return Ok(Vec::new());
        }
        let due = self.service.due_retries(now)?;
        let mut datagrams = Vec::new();
        for message in due {
            if message.contact_signing_key != signing_key {
                continue;
            }
            let Some(session_id) = self.select_outbound_session_id(peer_overlay_id, now) else {
                break;
            };
            datagrams.extend(self.send_message_attempt(session_id, &message, now)?);
        }
        Ok(datagrams)
    }

    fn find_stored_message(
        &self,
        signing_key: &str,
        message_id: &str,
    ) -> Result<Option<StoredMessage>> {
        let messages = self.service.list_messages(
            signing_key,
            MAX_MESSAGES_PER_CONTACT,
            None,
            ThreadFilter::All,
        )?;
        Ok(messages
            .into_iter()
            .find(|message| message.message_id == message_id))
    }

    fn handle_handshake(
        &mut self,
        from_overlay: [u8; 32],
        session_id: [u8; 16],
        message: &[u8],
        now: u64,
    ) -> Result<ChatEngineOutput> {
        self.expire_establishments(now)?;
        let key = (from_overlay, session_id);
        if self.pending_handshakes.contains_key(&key) {
            return self.handle_handshake_response(from_overlay, session_id, message, now);
        }
        self.purge_expired_cached(now);
        if let Some(response) = self.cached_responses.get(&key) {
            return Ok(ChatEngineOutput {
                datagrams: vec![ChatDatagram {
                    to_node_id: hex::encode(response.peer_overlay_id),
                    payload: response.payload.clone(),
                }],
                events: Vec::new(),
            });
        }
        self.handle_handshake_init(from_overlay, session_id, message, now)
    }

    fn handle_handshake_response(
        &mut self,
        from_overlay: [u8; 32],
        session_id: [u8; 16],
        message: &[u8],
        now: u64,
    ) -> Result<ChatEngineOutput> {
        let Some(pending) = self.pending_handshakes.remove(&(from_overlay, session_id)) else {
            return Ok(ChatEngineOutput::default());
        };
        let PendingHandshake {
            mut handshake,
            peer_overlay_id,
            peer_signing_key,
            purpose,
            ..
        } = pending;
        let Ok(payload2) = handshake.read(message) else {
            return Ok(ChatEngineOutput::default());
        };
        let Ok(assertion) = decode_responder_assertion(&payload2) else {
            return Ok(ChatEngineOutput::default());
        };
        let Some(remote_static) = handshake.remote_static() else {
            return Ok(ChatEngineOutput::default());
        };
        if assertion
            .verify(now, self.service.network(), remote_static, from_overlay)
            .is_err()
        {
            return Ok(ChatEngineOutput::default());
        }
        if peer_overlay_id != from_overlay || hex::encode(assertion.signing_key) != peer_signing_key
        {
            return Ok(ChatEngineOutput::default());
        }
        let Some(peer) = self.service.routable_peer(&peer_signing_key)? else {
            return Ok(ChatEngineOutput::default());
        };
        if peer.overlay_node_id != from_overlay
            || peer.noise_key != assertion.noise_key
            || (purpose == HandshakePurpose::Renewal
                && !self.service.can_send(&peer_signing_key)?)
        {
            return Ok(ChatEngineOutput::default());
        }
        let Ok(session) = handshake.into_session() else {
            return Ok(ChatEngineOutput::default());
        };
        self.install_session(
            session,
            peer_overlay_id,
            peer_signing_key.clone(),
            true,
            now,
        );
        let mut datagrams = self.flush_control_frames(&peer_signing_key, peer_overlay_id, now)?;
        datagrams.extend(self.flush_pending_proofs(&peer_signing_key, peer_overlay_id, now)?);
        if purpose == HandshakePurpose::Session {
            datagrams.extend(self.flush_due_messages(&peer_signing_key, peer_overlay_id, now)?);
        }
        Ok(ChatEngineOutput {
            datagrams,
            events: Vec::new(),
        })
    }

    fn handle_handshake_init(
        &mut self,
        from_overlay: [u8; 32],
        session_id: [u8; 16],
        message: &[u8],
        now: u64,
    ) -> Result<ChatEngineOutput> {
        let per_peer_cached = self
            .cached_responses
            .values()
            .filter(|response| response.peer_overlay_id == from_overlay)
            .count();
        if self.cached_responses.len() >= MAX_CACHED_RESPONSES
            || per_peer_cached >= MAX_CACHED_RESPONSES_PER_PEER
        {
            return Ok(ChatEngineOutput::default());
        }
        let mut handshake = match Handshake::responder(
            self.service.identity(),
            self.service.network(),
            session_id,
            from_overlay,
            self.route.overlay_node_id,
        ) {
            Ok(handshake) => handshake,
            Err(_) => return Ok(ChatEngineOutput::default()),
        };
        let payload1 = match handshake.read(message) {
            Ok(payload) => payload,
            Err(_) => return Ok(ChatEngineOutput::default()),
        };
        let Some(remote_static) = handshake.remote_static() else {
            return Ok(ChatEngineOutput::default());
        };
        let Ok(parsed) = HandshakePayload::decode(&payload1) else {
            return Ok(ChatEngineOutput::default());
        };
        let assertion = parsed.assertion;
        if assertion
            .verify(now, self.service.network(), remote_static, from_overlay)
            .is_err()
        {
            return Ok(ChatEngineOutput::default());
        }
        let signing_key = hex::encode(assertion.signing_key);
        let existing = self.service.contact_peer(&signing_key)?;
        let authorized = match &existing {
            Some(peer) => {
                if peer.noise_key != assertion.noise_key
                    || peer.overlay_node_id != assertion.overlay_node_id
                {
                    false
                } else {
                    match self.service.record_incoming_request(
                        &assertion,
                        parsed.invitation_token,
                        session_id,
                        now,
                    ) {
                        Ok(
                            IncomingRequestOutcome::Created
                            | IncomingRequestOutcome::Idempotent
                            | IncomingRequestOutcome::AcceptedContact,
                        ) => true,
                        Ok(IncomingRequestOutcome::Rejected) => {
                            parsed.invitation_token.is_none() && peer_has_relation(peer)
                        }
                        Err(ChatError::LimitReached) => false,
                        Err(error) => return Err(error),
                    }
                }
            }
            None => match self.service.record_incoming_request(
                &assertion,
                parsed.invitation_token,
                session_id,
                now,
            ) {
                Ok(IncomingRequestOutcome::Created | IncomingRequestOutcome::Idempotent) => true,
                Ok(_) => false,
                Err(ChatError::LimitReached) => false,
                Err(error) => return Err(error),
            },
        };
        if !authorized {
            return Ok(ChatEngineOutput::default());
        }
        if self.service.routable_peer(&signing_key)?.is_none() {
            self.drop_peer_state(&signing_key, Some(from_overlay));
            return Ok(ChatEngineOutput::default());
        }
        let (outer, session) = {
            let identity = self.service.identity();
            let network = self.service.network();
            let responder_assertion = ChatIdentityAssertion::sign(
                identity,
                network,
                self.route.overlay_node_id,
                now,
                now.saturating_add(ASSERTION_TTL_SECS),
            )?;
            let payload2 = encode_responder_assertion(&responder_assertion);
            let message2 = handshake.write(&payload2)?;
            let outer = OuterFrame::Handshake {
                session_id,
                message: message2,
            }
            .encode();
            let session = handshake.into_session()?;
            (outer, session)
        };
        if parsed.invitation_token.is_none() {
            self.stop_renewal_retries(from_overlay);
            self.remove_peer_sessions(from_overlay);
        }
        self.install_session(session, from_overlay, signing_key.clone(), false, now);
        self.cached_responses.insert(
            (from_overlay, session_id),
            CachedResponse {
                peer_overlay_id: from_overlay,
                payload: outer.clone(),
                expires_at: now.saturating_add(CACHED_RESPONSE_TTL_SECS),
                retries: 0,
                next_retry_at: Some(now.saturating_add(HANDSHAKE_RETRY_DELAYS[0])),
            },
        );
        let mut datagrams = vec![ChatDatagram {
            to_node_id: hex::encode(from_overlay),
            payload: outer,
        }];
        datagrams.extend(self.flush_control_frames(&signing_key, from_overlay, now)?);
        datagrams.extend(self.flush_pending_proofs(&signing_key, from_overlay, now)?);
        datagrams.extend(self.flush_due_messages(&signing_key, from_overlay, now)?);
        Ok(ChatEngineOutput {
            datagrams,
            events: Vec::new(),
        })
    }

    fn handle_transport(
        &mut self,
        from_overlay: [u8; 32],
        session_id: [u8; 16],
        nonce: u64,
        ciphertext: &[u8],
        now: u64,
    ) -> Result<ChatEngineOutput> {
        let meta = self.sessions.get(&session_id).and_then(|session| {
            if session.peer_overlay_id != from_overlay {
                None
            } else if now.saturating_sub(session.last_activity) >= SESSION_IDLE_SECS {
                Some(None)
            } else {
                Some(Some((
                    session.peer_overlay_id,
                    session.peer_signing_key.clone(),
                )))
            }
        });
        let (peer_overlay_id, peer_signing_key) = match meta {
            None => return Ok(ChatEngineOutput::default()),
            Some(None) => {
                self.remove_session_by_id(session_id);
                return Ok(ChatEngineOutput::default());
            }
            Some(Some(meta)) => meta,
        };
        let ad = transport_ad(&session_id, nonce);
        let plaintext = {
            let Some(session) = self.sessions.get_mut(&session_id) else {
                return Ok(ChatEngineOutput::default());
            };
            match session.session.open(nonce, &ad, ciphertext) {
                Ok(plaintext) => plaintext,
                Err(_) => return Ok(ChatEngineOutput::default()),
            }
        };
        let Ok(frame) = TransportFrame::decode(&plaintext) else {
            return Ok(ChatEngineOutput::default());
        };
        if frame.session_id != session_id
            || frame.from_overlay_id != from_overlay
            || frame.to_overlay_id != self.route.overlay_node_id
            || frame.timestamp.abs_diff(now) > MAX_CLOCK_SKEW_SECS
            || !frame_shape_valid(&frame)
        {
            return Ok(ChatEngineOutput::default());
        }
        if let Some(session) = self.sessions.get_mut(&session_id) {
            session.last_activity = now;
        }
        match frame.kind {
            TransportKind::Message => {
                if !self.service.can_receive(&peer_signing_key)? {
                    return Ok(ChatEngineOutput::default());
                }
                let outcome = match self.reassembly.push(&frame, now) {
                    Ok(outcome) => outcome,
                    Err(_) => return Ok(ChatEngineOutput::default()),
                };
                match outcome {
                    ReassemblyOutcome::Partial => Ok(ChatEngineOutput::default()),
                    ReassemblyOutcome::Duplicate => {
                        let datagrams = self
                            .send_ack(session_id, frame.message_id, now)?
                            .into_iter()
                            .collect();
                        Ok(ChatEngineOutput {
                            datagrams,
                            events: Vec::new(),
                        })
                    }
                    ReassemblyOutcome::Conflict => Ok(ChatEngineOutput::default()),
                    ReassemblyOutcome::Complete {
                        message_id,
                        body,
                        flags,
                    } => {
                        if flags == FLAG_STRUCTURED {
                            let Ok(structured) = StructuredMessage::decode(&body) else {
                                return Ok(ChatEngineOutput::default());
                            };
                            self.store_completed_message(
                                session_id,
                                &peer_signing_key,
                                message_id,
                                &structured.text,
                                structured.thread,
                                structured.magnet,
                                frame.timestamp,
                                now,
                            )
                        } else {
                            let Ok(text) = String::from_utf8(body) else {
                                return Ok(ChatEngineOutput::default());
                            };
                            if text.is_empty() {
                                return Ok(ChatEngineOutput::default());
                            }
                            self.store_completed_message(
                                session_id,
                                &peer_signing_key,
                                message_id,
                                &text,
                                None,
                                None,
                                frame.timestamp,
                                now,
                            )
                        }
                    }
                }
            }
            TransportKind::Ack => {
                let message_id_hex = hex::encode(frame.message_id);
                let messages = self.service.list_messages(
                    &peer_signing_key,
                    MAX_MESSAGES_PER_CONTACT,
                    None,
                    ThreadFilter::All,
                )?;
                let owned = messages.iter().any(|message| {
                    message.message_id == message_id_hex && message.direction == Direction::Outgoing
                });
                if !owned {
                    return Ok(ChatEngineOutput::default());
                }
                match self.service.mark_delivered(&message_id_hex, now) {
                    Ok(()) => {}
                    Err(ChatError::Ineligible(_) | ChatError::ContactNotFound) => {
                        return Ok(ChatEngineOutput::default());
                    }
                    Err(error) => return Err(error),
                }
                if self.renewals.contains_key(&peer_overlay_id)
                    && !messages.iter().any(|other| {
                        other.direction == Direction::Outgoing
                            && other.state == DeliveryState::Pending
                            && other.message_id != message_id_hex
                    })
                {
                    self.stop_renewal_retries(peer_overlay_id);
                }
                Ok(ChatEngineOutput::default())
            }
            TransportKind::Accept => {
                let Some(peer) = self.service.contact_peer(&peer_signing_key)? else {
                    return Ok(ChatEngineOutput::default());
                };
                if !peer.outgoing_request || peer.outgoing_request_id != Some(frame.message_id) {
                    return Ok(ChatEngineOutput::default());
                }
                match self.service.record_accept(&peer_signing_key, now) {
                    Ok(()) => {
                        let datagrams =
                            self.flush_due_messages(&peer_signing_key, peer_overlay_id, now)?;
                        Ok(ChatEngineOutput {
                            datagrams,
                            events: Vec::new(),
                        })
                    }
                    Err(
                        ChatError::Ineligible(_) | ChatError::Blocked | ChatError::ContactNotFound,
                    ) => Ok(ChatEngineOutput::default()),
                    Err(error) => Err(error),
                }
            }
            TransportKind::Decline => {
                let Some(peer) = self.service.contact_peer(&peer_signing_key)? else {
                    return Ok(ChatEngineOutput::default());
                };
                if !peer.outgoing_request || peer.outgoing_request_id != Some(frame.message_id) {
                    return Ok(ChatEngineOutput::default());
                }
                match self.service.record_decline(&peer_signing_key, now) {
                    Ok(()) => {
                        self.pending_handshakes.retain(|_, pending| {
                            !(pending.peer_overlay_id == peer_overlay_id
                                && pending.purpose == HandshakePurpose::Request)
                        });
                        Ok(ChatEngineOutput::default())
                    }
                    Err(
                        ChatError::Ineligible(_) | ChatError::Blocked | ChatError::ContactNotFound,
                    ) => Ok(ChatEngineOutput::default()),
                    Err(error) => Err(error),
                }
            }
            TransportKind::Presence => {
                if !self.service.can_receive(&peer_signing_key)? {
                    return Ok(ChatEngineOutput::default());
                }
                match self.service.record_presence(&peer_signing_key, now) {
                    Ok(()) => Ok(ChatEngineOutput::default()),
                    Err(ChatError::Blocked | ChatError::ContactNotFound) => {
                        Ok(ChatEngineOutput::default())
                    }
                    Err(error) => Err(error),
                }
            }
            TransportKind::Proof => {
                if !self.service.can_receive(&peer_signing_key)? {
                    return Ok(ChatEngineOutput::default());
                }
                let Ok(payload) = ChatProofPayload::decode(&frame.body) else {
                    return Ok(ChatEngineOutput::default());
                };
                let Some(expected_from) = parse_hex_fixed::<33>(&peer_signing_key) else {
                    return Ok(ChatEngineOutput::default());
                };
                let expected_to = self.service.identity().signing_public();
                let Ok(verified) =
                    payload.verify(now, self.service.network(), expected_from, expected_to)
                else {
                    return Ok(ChatEngineOutput::default());
                };
                match self.service.record_address_proof(
                    &peer_signing_key,
                    &verified.address,
                    &verified.challenge,
                    verified.issued_at,
                    verified.expires_at,
                    now,
                ) {
                    Ok(true) => Ok(ChatEngineOutput {
                        datagrams: Vec::new(),
                        events: vec![ChatEvent::AddressProof {
                            contact_signing_key: peer_signing_key,
                            address: verified.address,
                            verified_at: now,
                        }],
                    }),
                    Ok(false) => Ok(ChatEngineOutput::default()),
                    Err(
                        ChatError::Blocked
                        | ChatError::ContactNotFound
                        | ChatError::Ineligible(_)
                        | ChatError::Serialization(_),
                    ) => Ok(ChatEngineOutput::default()),
                    Err(error) => Err(error),
                }
            }
        }
    }

    fn flush_pending_proofs(
        &mut self,
        signing_key: &str,
        peer_overlay_id: [u8; 32],
        now: u64,
    ) -> Result<Vec<ChatDatagram>> {
        if !self.service.can_send(signing_key)? {
            self.pending_proofs
                .retain(|proof| proof.peer_signing_key != signing_key);
            return Ok(Vec::new());
        }
        let Some(session_id) = self.select_outbound_session_id(peer_overlay_id, now) else {
            return Ok(Vec::new());
        };
        let pending: Vec<PendingProof> = self.pending_proofs.drain(..).collect();
        let mut datagrams = Vec::new();
        for proof in pending {
            if proof.peer_overlay_id != peer_overlay_id || proof.peer_signing_key != signing_key {
                self.pending_proofs.push_back(proof);
                continue;
            }
            if now >= proof.expires_at {
                continue;
            }
            match self.seal_transport_parts(
                session_id,
                TransportKind::Proof,
                proof.message_id,
                (0, 1),
                proof.body.clone(),
                0,
                now,
            )? {
                Some(datagram) => datagrams.push(datagram),
                None => self.pending_proofs.push_back(proof),
            }
        }
        Ok(datagrams)
    }

    fn send_ack(
        &mut self,
        session_id: [u8; 16],
        message_id: [u8; 16],
        now: u64,
    ) -> Result<Option<ChatDatagram>> {
        self.seal_transport_parts(
            session_id,
            TransportKind::Ack,
            message_id,
            (0, 1),
            Vec::new(),
            0,
            now,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn store_completed_message(
        &mut self,
        session_id: [u8; 16],
        peer_signing_key: &str,
        message_id: [u8; 16],
        text: &str,
        thread: Option<ThreadRef>,
        magnet: Option<MagnetCard>,
        timestamp: u64,
        now: u64,
    ) -> Result<ChatEngineOutput> {
        match self.service.store_incoming_message(
            peer_signing_key,
            message_id,
            text,
            thread,
            magnet,
            timestamp,
            now,
        ) {
            Ok(IncomingMessageOutcome::Stored) => {
                let muted = self
                    .service
                    .contact_peer(peer_signing_key)?
                    .is_some_and(|peer| peer.muted);
                let mut events = Vec::new();
                if !muted {
                    events.push(ChatEvent::Unread {
                        contact_signing_key: peer_signing_key.to_string(),
                    });
                }
                let datagrams = self
                    .send_ack(session_id, message_id, now)?
                    .into_iter()
                    .collect();
                Ok(ChatEngineOutput { datagrams, events })
            }
            Ok(IncomingMessageOutcome::Duplicate) => {
                let datagrams = self
                    .send_ack(session_id, message_id, now)?
                    .into_iter()
                    .collect();
                Ok(ChatEngineOutput {
                    datagrams,
                    events: Vec::new(),
                })
            }
            Ok(IncomingMessageOutcome::RateLimited) => Ok(ChatEngineOutput::default()),
            Err(
                ChatError::Ineligible(_)
                | ChatError::Blocked
                | ChatError::ContactNotFound
                | ChatError::Serialization(_),
            ) => Ok(ChatEngineOutput::default()),
            Err(error) => Err(error),
        }
    }
}

fn peer_has_relation(peer: &ChatPeer) -> bool {
    peer.outgoing_request
        || peer.incoming_request
        || peer.accepted_incoming
        || peer.accepted_outgoing
}

fn frame_shape_valid(frame: &TransportFrame) -> bool {
    match frame.kind {
        TransportKind::Message => true,
        TransportKind::Ack
        | TransportKind::Accept
        | TransportKind::Decline
        | TransportKind::Presence => {
            frame.fragment_count == 1 && frame.fragment_index == 0 && frame.body.is_empty()
        }
        TransportKind::Proof => frame.fragment_count == 1 && frame.fragment_index == 0,
    }
}

fn transport_ad(session_id: &[u8; 16], nonce: u64) -> [u8; 26] {
    let mut ad = [0u8; 26];
    ad[0] = CHAT_WIRE_VERSION;
    ad[1] = 1;
    ad[2..18].copy_from_slice(session_id);
    ad[18..26].copy_from_slice(&nonce.to_le_bytes());
    ad
}

fn encode_responder_assertion(assertion: &ChatIdentityAssertion) -> Vec<u8> {
    let encoded = assertion.encode();
    let mut payload = Vec::with_capacity(2 + encoded.len());
    payload.extend_from_slice(&(encoded.len() as u16).to_le_bytes());
    payload.extend_from_slice(&encoded);
    payload
}

fn decode_responder_assertion(payload: &[u8]) -> Result<ChatIdentityAssertion> {
    if payload.len() < 2 {
        return Err(ChatError::Serialization(
            "truncated chat handshake response".into(),
        ));
    }
    let len = u16::from_le_bytes([payload[0], payload[1]]) as usize;
    if len != 179 || payload.len() != 2 + len {
        return Err(ChatError::Serialization(
            "invalid chat handshake response length".into(),
        ));
    }
    ChatIdentityAssertion::decode(&payload[2..])
}

fn random_id<const N: usize>() -> [u8; N] {
    let mut bytes = [0u8; N];
    OsRng.fill_bytes(&mut bytes);
    bytes
}

fn parse_hex_fixed<const N: usize>(value: &str) -> Option<[u8; N]> {
    let bytes = hex::decode(value).ok()?;
    bytes.try_into().ok()
}

fn normalize_signing_key_hex(value: &str) -> String {
    hex::decode(value)
        .map(hex::encode)
        .unwrap_or_else(|_| value.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contact::parse_contact_qr;
    use crate::identity::{ChatIdentity, ChatNetwork, ChatSecrets};
    use crate::model::{DeliveryState, StoredMessage};
    use crate::noise::Handshake;
    use crate::service::{MAX_MESSAGES_PER_MINUTE_PER_CONTACT, MAX_PENDING_REQUESTS};
    use crate::store::ChatStore;
    use crate::wire::{
        ChatIdentityAssertion, HandshakePayload, OuterFrame, TransportFrame, TransportKind,
        CHAT_WIRE_VERSION, MAX_CHAT_FRAME, MAX_CLOCK_SKEW_SECS, MAX_FRAGMENT_BODY,
        MAX_MESSAGE_BODY,
    };

    const NOW: u64 = 1_700_000_000;

    struct Node {
        engine: ChatEngine,
        dir: tempfile::TempDir,
        secrets: ChatSecrets,
        overlay: [u8; 32],
        overlay_hex: String,
        key: String,
        noise_key: [u8; 32],
        token: [u8; 32],
        qr: String,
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

    impl Node {
        fn new(byte: u8, overlay: [u8; 32], now: u64) -> Self {
            let secrets = other_secrets(byte);
            let identity = ChatIdentity::from_secrets(&secrets).unwrap();
            let key = hex::encode(identity.signing_public());
            let noise_key = identity.noise_public();
            let dir = tempfile::tempdir().unwrap();
            let store = ChatStore::new(dir.path(), ChatNetwork::Testnet, &secrets).unwrap();
            let route = ChatRoute {
                overlay_node_id: overlay,
                endpoint: None,
            };
            let mut engine = ChatEngine::new(identity, store, route);
            let (profile, _) = engine.enable(now).unwrap();
            let qr = profile.qr.unwrap();
            let token = parse_contact_qr(&qr, now, ChatNetwork::Testnet)
                .unwrap()
                .invitation;
            Self {
                engine,
                dir,
                secrets,
                overlay,
                overlay_hex: hex::encode(overlay),
                key,
                noise_key,
                token,
                qr,
            }
        }

        fn restart(&mut self) {
            let identity = ChatIdentity::from_secrets(&self.secrets).unwrap();
            let store =
                ChatStore::new(self.dir.path(), ChatNetwork::Testnet, &self.secrets).unwrap();
            let route = ChatRoute {
                overlay_node_id: self.overlay,
                endpoint: None,
            };
            self.engine = ChatEngine::new(identity, store, route);
        }

        fn recv(
            &mut self,
            from_overlay_hex: &str,
            datagrams: Vec<ChatDatagram>,
            now: u64,
        ) -> (Vec<ChatDatagram>, Vec<ChatEvent>) {
            let mut replies = Vec::new();
            let mut events = Vec::new();
            for datagram in datagrams {
                assert_eq!(datagram.to_node_id, self.overlay_hex);
                let output = self
                    .engine
                    .handle_datagram(from_overlay_hex, &datagram.payload, now)
                    .unwrap();
                replies.extend(output.datagrams);
                events.extend(output.events);
            }
            (replies, events)
        }

        fn recv_raw(
            &mut self,
            from_overlay_hex: &str,
            payload: &[u8],
            now: u64,
        ) -> ChatEngineOutput {
            self.engine
                .handle_datagram(from_overlay_hex, payload, now)
                .unwrap()
        }
    }

    fn messages(node: &Node, contact_key: &str) -> Vec<StoredMessage> {
        node.engine
            .list_messages(contact_key, 100, None, ThreadFilter::All)
            .unwrap()
    }

    fn establish_pair(now: u64) -> (Node, Node) {
        let mut a = Node::new(0x11, [0xa1; 32], now);
        let mut b = Node::new(0x55, [0xb2; 32], now);
        a.engine
            .import_contact(&b.qr, Some("Bob"), false, now + 1)
            .unwrap();
        let request = a.engine.request_contact(&b.key, now + 2).unwrap();
        let (reply, _) = b.recv(&a.overlay_hex, request, now + 2);
        let (_, _) = a.recv(&b.overlay_hex, reply, now + 2);
        let accept = b.engine.accept_contact(&a.key, now + 3).unwrap();
        let (_, _) = a.recv(&b.overlay_hex, accept, now + 3);
        (a, b)
    }

    fn raw_handshake_message(
        sender_secrets: &ChatSecrets,
        sender_overlay: [u8; 32],
        receiver_noise_key: [u8; 32],
        receiver_overlay: [u8; 32],
        session_id: [u8; 16],
        token: Option<[u8; 32]>,
        now: u64,
    ) -> Vec<u8> {
        let identity = ChatIdentity::from_secrets(sender_secrets).unwrap();
        let assertion = ChatIdentityAssertion::sign(
            &identity,
            ChatNetwork::Testnet,
            sender_overlay,
            now,
            now + 3_600,
        )
        .unwrap();
        let payload = HandshakePayload {
            assertion,
            invitation_token: token,
        }
        .encode();
        let mut handshake = Handshake::initiator(
            &identity,
            receiver_noise_key,
            ChatNetwork::Testnet,
            session_id,
            sender_overlay,
            receiver_overlay,
        )
        .unwrap();
        let message = handshake.write(&payload).unwrap();
        OuterFrame::Handshake {
            session_id,
            message,
        }
        .encode()
    }

    fn session_id_for(sender: &mut Node, peer_overlay: [u8; 32], now: u64) -> [u8; 16] {
        sender
            .engine
            .select_outbound_session_id(peer_overlay, now)
            .expect("active session")
    }

    #[allow(clippy::too_many_arguments)]
    fn seal_raw(
        sender: &mut Node,
        session_id: [u8; 16],
        kind: TransportKind,
        message_id: [u8; 16],
        timestamp: u64,
        from: [u8; 32],
        to: [u8; 32],
        session_field: [u8; 16],
        body: Vec<u8>,
        fragment_index: u8,
        fragment_count: u8,
    ) -> Vec<u8> {
        seal_raw_flags(
            sender,
            session_id,
            kind,
            message_id,
            timestamp,
            from,
            to,
            session_field,
            body,
            fragment_index,
            fragment_count,
            0,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn seal_raw_flags(
        sender: &mut Node,
        session_id: [u8; 16],
        kind: TransportKind,
        message_id: [u8; 16],
        timestamp: u64,
        from: [u8; 32],
        to: [u8; 32],
        session_field: [u8; 16],
        body: Vec<u8>,
        fragment_index: u8,
        fragment_count: u8,
        flags: u8,
    ) -> Vec<u8> {
        let frame = TransportFrame {
            version: CHAT_WIRE_VERSION,
            kind,
            flags,
            fragment_index,
            fragment_count,
            session_id: session_field,
            message_id,
            timestamp,
            from_overlay_id: from,
            to_overlay_id: to,
            body,
        };
        let session = sender.engine.sessions.get_mut(&session_id).unwrap();
        let nonce = session.next_send_nonce;
        let ad = transport_ad(&session_id, nonce);
        let (sealed_nonce, ciphertext) = session.session.seal(&ad, &frame.encode()).unwrap();
        assert_eq!(sealed_nonce, nonce);
        session.next_send_nonce = nonce + 1;
        OuterFrame::Transport {
            session_id,
            nonce,
            ciphertext,
        }
        .encode()
    }

    fn outer_nonce(payload: &[u8]) -> u64 {
        match OuterFrame::decode(payload).unwrap() {
            OuterFrame::Transport { nonce, .. } => nonce,
            other => panic!("expected transport frame, got {other:?}"),
        }
    }

    fn unique_actor(index: u32) -> (ChatSecrets, [u8; 32]) {
        let mut signing_seed = [0x42u8; 32];
        signing_seed[..4].copy_from_slice(&index.to_le_bytes());
        let mut noise_seed = [0x33u8; 32];
        noise_seed[..4].copy_from_slice(&index.to_le_bytes());
        let secrets = ChatSecrets::from_parts([0x11; 16], signing_seed, noise_seed, [0x44; 32], 1);
        let mut overlay = [0xE0u8; 32];
        overlay[..4].copy_from_slice(&index.to_be_bytes());
        (secrets, overlay)
    }

    fn dummy_peer_hex(index: u32) -> String {
        let mut overlay = [0xE1u8; 32];
        overlay[..4].copy_from_slice(&index.to_be_bytes());
        hex::encode(overlay)
    }

    fn junk_flood(node: &mut Node, from_hex: &str, payload: &[u8], count: usize, now: u64) {
        for _ in 0..count {
            let out = node.engine.handle_datagram(from_hex, payload, now).unwrap();
            assert!(out.datagrams.is_empty());
            assert!(out.events.is_empty());
        }
    }

    #[test]
    fn request_accept_and_message_round_trip() {
        let mut a = Node::new(0x11, [0xa1; 32], NOW);
        let mut b = Node::new(0x55, [0xb2; 32], NOW);
        a.engine
            .import_contact(&b.qr, Some("Bob"), false, NOW + 1)
            .unwrap();
        let request = a.engine.request_contact(&b.key, NOW + 2).unwrap();
        assert_eq!(request.len(), 1);
        assert_eq!(request[0].to_node_id, b.overlay_hex);
        let (reply, events) = b.recv(&a.overlay_hex, request, NOW + 2);
        assert!(events.is_empty());
        assert_eq!(reply.len(), 1);
        let b_profile = b.engine.profile(NOW + 2).unwrap();
        assert_eq!(b_profile.contacts.len(), 1);
        assert!(b_profile.contacts[0].incoming_request);
        assert!(!b_profile.contacts[0].accepted_incoming);

        let (out, events) = a.recv(&b.overlay_hex, reply, NOW + 2);
        assert!(out.is_empty());
        assert!(events.is_empty());

        let accept = b.engine.accept_contact(&a.key, NOW + 3).unwrap();
        assert_eq!(accept.len(), 1);
        let (_, _) = a.recv(&b.overlay_hex, accept, NOW + 3);
        let a_profile = a.engine.profile(NOW + 3).unwrap();
        assert!(a_profile.contacts[0].accepted_outgoing);

        let (stored, hello) = a.engine.queue_message(&b.key, "hello", NOW + 4).unwrap();
        assert_eq!(stored.state, DeliveryState::Pending);
        assert_eq!(stored.body, "hello");
        let (acks, events) = b.recv(&a.overlay_hex, hello, NOW + 4);
        assert_eq!(
            events,
            vec![ChatEvent::Unread {
                contact_signing_key: a.key.clone()
            }]
        );
        assert_eq!(acks.len(), 1);
        let delivered = messages(&b, &a.key);
        assert_eq!(delivered.len(), 1);
        assert_eq!(delivered[0].body, "hello");

        let (_, events) = a.recv(&b.overlay_hex, acks, NOW + 4);
        assert!(events.is_empty());
        let a_messages = messages(&a, &b.key);
        assert_eq!(a_messages.len(), 1);
        assert_eq!(a_messages[0].state, DeliveryState::Delivered);

        let (_stored, reply_d) = b.engine.queue_message(&a.key, "hi back", NOW + 5).unwrap();
        let (acks, events) = a.recv(&b.overlay_hex, reply_d, NOW + 5);
        assert_eq!(
            events,
            vec![ChatEvent::Unread {
                contact_signing_key: b.key.clone()
            }]
        );
        let replies = messages(&a, &b.key);
        assert_eq!(replies.len(), 2);
        assert!(replies.iter().any(|message| message.body == "hi back"));
        b.recv(&a.overlay_hex, acks, NOW + 5);
        let b_messages = messages(&b, &a.key);
        assert!(b_messages
            .iter()
            .any(|message| message.state == DeliveryState::Delivered && message.body == "hi back"));

        let duplicate_accept = b.engine.accept_contact(&a.key, NOW + 6).unwrap();
        let (_, _) = a.recv(&b.overlay_hex, duplicate_accept, NOW + 6);
        assert!(a.engine.profile(NOW + 6).unwrap().contacts[0].accepted_outgoing);
    }

    #[test]
    fn unknown_initiator_without_token_gets_no_reply() {
        let mut b = Node::new(0x55, [0xb2; 32], NOW);
        let carol_secrets = other_secrets(0x33);
        let carol_identity = ChatIdentity::from_secrets(&carol_secrets).unwrap();
        let carol_overlay = [0xc3; 32];
        let carol_overlay_hex = hex::encode(carol_overlay);

        let no_token = raw_handshake_message(
            &carol_secrets,
            carol_overlay,
            b.noise_key,
            b.overlay,
            [0x01; 16],
            None,
            NOW,
        );
        let out = b.recv_raw(&carol_overlay_hex, &no_token, NOW);
        assert!(out.datagrams.is_empty());
        assert!(out.events.is_empty());
        assert!(b.engine.profile(NOW).unwrap().contacts.is_empty());

        let wrong_token = raw_handshake_message(
            &carol_secrets,
            carol_overlay,
            b.noise_key,
            b.overlay,
            [0x02; 16],
            Some([0x99; 32]),
            NOW,
        );
        let out = b.recv_raw(&carol_overlay_hex, &wrong_token, NOW);
        assert!(out.datagrams.is_empty());
        assert!(out.events.is_empty());
        assert!(b.engine.profile(NOW).unwrap().contacts.is_empty());

        let valid = raw_handshake_message(
            &carol_secrets,
            carol_overlay,
            b.noise_key,
            b.overlay,
            [0x03; 16],
            Some(b.token),
            NOW,
        );
        let out = b.recv_raw(&carol_overlay_hex, &valid, NOW);
        assert_eq!(out.datagrams.len(), 1);
        let state = b.engine.profile(NOW).unwrap();
        assert_eq!(state.contacts.len(), 1);
        assert!(state.contacts[0].incoming_request);
        assert_eq!(
            state.contacts[0].signing_key,
            hex::encode(carol_identity.signing_public())
        );

        let dave_secrets = other_secrets(0x44);
        let dave_identity = ChatIdentity::from_secrets(&dave_secrets).unwrap();
        let dave_overlay = [0xd4; 32];
        let redeemed = raw_handshake_message(
            &dave_secrets,
            dave_overlay,
            b.noise_key,
            b.overlay,
            [0x04; 16],
            Some(b.token),
            NOW,
        );
        let out = b.recv_raw(&hex::encode(dave_overlay), &redeemed, NOW);
        assert!(out.datagrams.is_empty());
        assert!(out.events.is_empty());
        let state = b.engine.profile(NOW).unwrap();
        assert_eq!(state.contacts.len(), 1);
        assert_eq!(
            state.contacts[0].signing_key,
            hex::encode(carol_identity.signing_public())
        );
        assert_ne!(
            state.contacts[0].signing_key,
            hex::encode(dave_identity.signing_public())
        );
    }

    #[test]
    fn accept_and_decline_must_match_the_outgoing_request_id() {
        let mut a = Node::new(0x11, [0xa1; 32], NOW);
        let mut b = Node::new(0x55, [0xb2; 32], NOW);
        a.engine
            .import_contact(&b.qr, Some("Bob"), false, NOW + 1)
            .unwrap();
        let request = a.engine.request_contact(&b.key, NOW + 2).unwrap();
        let (reply, _) = b.recv(&a.overlay_hex, request, NOW + 2);
        let (_, _) = a.recv(&b.overlay_hex, reply, NOW + 2);

        let a_overlay = a.overlay;
        let b_overlay = b.overlay;
        let sid = session_id_for(&mut b, a_overlay, NOW + 3);
        let wrong_accept = seal_raw(
            &mut b,
            sid,
            TransportKind::Accept,
            [0x99; 16],
            NOW + 3,
            b_overlay,
            a_overlay,
            sid,
            Vec::new(),
            0,
            1,
        );
        let out = a.recv_raw(&b.overlay_hex, &wrong_accept, NOW + 3);
        assert!(out.datagrams.is_empty());
        assert!(out.events.is_empty());
        let view = a.engine.profile(NOW + 3).unwrap().contacts.remove(0);
        assert!(view.outgoing_request);
        assert!(!view.accepted_outgoing);

        let wrong_decline = seal_raw(
            &mut b,
            sid,
            TransportKind::Decline,
            [0x98; 16],
            NOW + 3,
            b_overlay,
            a_overlay,
            sid,
            Vec::new(),
            0,
            1,
        );
        let out = a.recv_raw(&b.overlay_hex, &wrong_decline, NOW + 3);
        assert!(out.datagrams.is_empty());
        assert!(out.events.is_empty());
        let view = a.engine.profile(NOW + 3).unwrap().contacts.remove(0);
        assert!(view.outgoing_request);
        assert!(!view.accepted_outgoing);

        let accept = b.engine.accept_contact(&a.key, NOW + 4).unwrap();
        let (_, _) = a.recv(&b.overlay_hex, accept, NOW + 4);
        let view = a.engine.profile(NOW + 4).unwrap().contacts.remove(0);
        assert!(view.outgoing_request);
        assert!(view.accepted_outgoing);
        assert!(a.engine.queue_message(&b.key, "ok", NOW + 5).is_ok());
    }

    #[test]
    fn crossed_accept_before_delayed_request_is_not_lost() {
        let mut a = Node::new(0x11, [0xa1; 32], NOW);
        let mut b = Node::new(0x55, [0xb2; 32], NOW);
        a.engine
            .import_contact(&b.qr, Some("Bob"), false, NOW + 1)
            .unwrap();
        b.engine
            .import_contact(&a.qr, Some("Alice"), false, NOW + 1)
            .unwrap();
        let a_request = a.engine.request_contact(&b.key, NOW + 2).unwrap();
        let b_request = b.engine.request_contact(&a.key, NOW + 2).unwrap();

        let (b_reply, _) = b.recv(&a.overlay_hex, a_request, NOW + 2);
        let b_accept = b.engine.accept_contact(&a.key, NOW + 3).unwrap();
        let (_, _) = a.recv(&b.overlay_hex, b_reply, NOW + 3);
        let (_, _) = a.recv(&b.overlay_hex, b_accept, NOW + 3);
        let a_view = a.engine.profile(NOW + 3).unwrap().contacts.remove(0);
        assert!(a_view.outgoing_request);
        assert!(a_view.accepted_outgoing);
        assert!(!a_view.incoming_request);

        let (a_reply, _) = a.recv(&b.overlay_hex, b_request, NOW + 4);
        assert_eq!(a_reply.len(), 1);
        let a_view = a.engine.profile(NOW + 4).unwrap().contacts.remove(0);
        assert!(a_view.incoming_request);
        assert!(!a_view.accepted_incoming);
        let (_, _) = b.recv(&a.overlay_hex, a_reply, NOW + 4);

        let a_accept = a.engine.accept_contact(&b.key, NOW + 5).unwrap();
        let (_, _) = b.recv(&a.overlay_hex, a_accept, NOW + 5);
        for view in [
            a.engine.profile(NOW + 5).unwrap().contacts.remove(0),
            b.engine.profile(NOW + 5).unwrap().contacts.remove(0),
        ] {
            assert!(view.outgoing_request && view.incoming_request);
            assert!(view.accepted_incoming && view.accepted_outgoing);
        }

        let (_stored, sent) = a.engine.queue_message(&b.key, "from a", NOW + 6).unwrap();
        let (acks, events) = b.recv(&a.overlay_hex, sent, NOW + 6);
        assert_eq!(events.len(), 1);
        assert_eq!(acks.len(), 1);
        assert_eq!(messages(&b, &a.key)[0].body, "from a");
        let (_, _) = a.recv(&b.overlay_hex, acks, NOW + 6);

        let (_stored, sent) = b.engine.queue_message(&a.key, "from b", NOW + 7).unwrap();
        let (acks, events) = a.recv(&b.overlay_hex, sent, NOW + 7);
        assert_eq!(events.len(), 1);
        assert_eq!(acks.len(), 1);
        assert_eq!(messages(&a, &b.key)[0].body, "from b");
        let (_, _) = b.recv(&a.overlay_hex, acks, NOW + 7);
    }

    #[test]
    fn crossed_requests_require_both_accepts() {
        let mut a = Node::new(0x11, [0xa1; 32], NOW);
        let mut b = Node::new(0x55, [0xb2; 32], NOW);
        a.engine
            .import_contact(&b.qr, Some("Bob"), false, NOW + 1)
            .unwrap();
        b.engine
            .import_contact(&a.qr, Some("Alice"), false, NOW + 1)
            .unwrap();
        let a_request = a.engine.request_contact(&b.key, NOW + 2).unwrap();
        let b_request = b.engine.request_contact(&a.key, NOW + 2).unwrap();

        let (b_reply, _) = b.recv(&a.overlay_hex, a_request, NOW + 2);
        let (a_reply, _) = a.recv(&b.overlay_hex, b_request, NOW + 2);
        let (_, _) = a.recv(&b.overlay_hex, b_reply, NOW + 2);
        let (_, _) = b.recv(&a.overlay_hex, a_reply, NOW + 2);

        assert!(a
            .engine
            .queue_message(&b.key, "blocked a", NOW + 4)
            .is_err());
        assert!(b
            .engine
            .queue_message(&a.key, "blocked b", NOW + 4)
            .is_err());
        assert!(messages(&a, &b.key).is_empty());
        assert!(messages(&b, &a.key).is_empty());

        let a_overlay = a.overlay;
        let b_overlay = b.overlay;
        let sid = session_id_for(&mut a, b_overlay, NOW + 4);
        let injected = seal_raw(
            &mut a,
            sid,
            TransportKind::Message,
            [0x77; 16],
            NOW + 4,
            a_overlay,
            b_overlay,
            sid,
            b"blocked".to_vec(),
            0,
            1,
        );
        let out = b.recv_raw(&a.overlay_hex, &injected, NOW + 4);
        assert!(out.datagrams.is_empty());
        assert!(out.events.is_empty());
        assert!(messages(&b, &a.key).is_empty());

        let a_accept = a.engine.accept_contact(&b.key, NOW + 5).unwrap();
        let (_, _) = b.recv(&a.overlay_hex, a_accept, NOW + 5);
        assert!(a
            .engine
            .queue_message(&b.key, "still blocked", NOW + 5)
            .is_err());
        assert!(b
            .engine
            .queue_message(&a.key, "still blocked", NOW + 5)
            .is_err());

        let b_accept = b.engine.accept_contact(&a.key, NOW + 6).unwrap();
        let (_, _) = a.recv(&b.overlay_hex, b_accept, NOW + 6);

        let (_stored, sent) = a
            .engine
            .queue_message(&b.key, "now allowed", NOW + 7)
            .unwrap();
        let (acks, events) = b.recv(&a.overlay_hex, sent, NOW + 7);
        assert_eq!(events.len(), 1);
        assert_eq!(acks.len(), 1);
        assert_eq!(messages(&b, &a.key).len(), 1);
        assert_eq!(messages(&b, &a.key)[0].body, "now allowed");
    }

    #[test]
    fn message_loss_and_duplicate_ack() {
        let (mut a, mut b) = establish_pair(NOW);
        let (stored, hello) = a.engine.queue_message(&b.key, "hello", NOW + 10).unwrap();
        assert_eq!(stored.attempts, 0);
        assert_eq!(stored.next_retry_at, Some(NOW + 11));
        let first_nonce = outer_nonce(&hello[0].payload);
        let (acks, events) = b.recv(&a.overlay_hex, hello, NOW + 10);
        assert_eq!(events.len(), 1);
        assert_eq!(acks.len(), 1);

        let retried = a.engine.tick(NOW + 11).unwrap();
        assert_eq!(retried.datagrams.len(), 1);
        assert_eq!(retried.datagrams[0].to_node_id, b.overlay_hex);
        assert_ne!(outer_nonce(&retried.datagrams[0].payload), first_nonce);
        assert!(a.engine.tick(NOW + 11).unwrap().datagrams.is_empty());

        let (reacks, events) = b.recv(&a.overlay_hex, retried.datagrams, NOW + 11);
        assert!(events.is_empty());
        assert_eq!(reacks.len(), 1);
        assert_eq!(messages(&b, &a.key).len(), 1);

        let (_, events) = a.recv(&b.overlay_hex, acks, NOW + 11);
        assert!(events.is_empty());
        let delivered = messages(&a, &b.key);
        assert_eq!(delivered[0].state, DeliveryState::Delivered);
        assert!(a.engine.tick(NOW + 50).unwrap().datagrams.is_empty());

        let lost_start = NOW + 20;
        let (_lost, lost) = a.engine.queue_message(&b.key, "lost", lost_start).unwrap();
        assert_eq!(lost.len(), 1);
        assert!(a.engine.tick(lost_start).unwrap().datagrams.is_empty());
        let mut retries = Vec::new();
        for (offset, expected_attempts) in [(1u64, 1u32), (3, 2), (7, 3)] {
            let (_, mut transport) =
                split_packets(a.engine.tick(lost_start + offset).unwrap().datagrams);
            assert_eq!(transport.len(), 1);
            retries.push(transport.pop().unwrap().payload);
            let stored = messages(&a, &b.key)
                .into_iter()
                .find(|message| message.body == "lost")
                .unwrap();
            assert_eq!(stored.state, DeliveryState::Pending);
            assert_eq!(stored.attempts, expected_attempts);
        }
        let last = a.engine.tick(lost_start + 15).unwrap();
        assert_eq!(last.datagrams.len(), 1);
        retries.push(last.datagrams[0].payload.clone());
        let final_message = messages(&a, &b.key)
            .into_iter()
            .find(|message| message.body == "lost")
            .unwrap();
        assert_eq!(final_message.state, DeliveryState::Unconfirmed);
        assert_eq!(final_message.attempts, 4);
        assert_eq!(final_message.next_retry_at, None);
        assert!(a
            .engine
            .tick(lost_start + 100)
            .unwrap()
            .datagrams
            .is_empty());
        let nonces: Vec<u64> = retries.iter().map(|payload| outer_nonce(payload)).collect();
        for (index, nonce) in nonces.iter().enumerate() {
            assert!(nonces[index + 1..].iter().all(|other| other != nonce));
        }
    }

    #[test]
    fn udp_reordering_fragmentation_and_replay() {
        let (mut a, mut b) = establish_pair(NOW);
        let body = format!("{}{}", "a".repeat(1_000), "é".repeat(500));
        let (_stored, sent) = a.engine.queue_message(&b.key, &body, NOW + 10).unwrap();
        assert!(sent.len() >= 3);
        let original = sent.clone();

        let mut reversed = sent.clone();
        reversed.reverse();
        let mut replies = Vec::new();
        let mut events = Vec::new();
        for datagram in reversed {
            let out = b.recv_raw(&a.overlay_hex, &datagram.payload, NOW + 10);
            replies.extend(out.datagrams);
            events.extend(out.events);
        }
        assert_eq!(
            events,
            vec![ChatEvent::Unread {
                contact_signing_key: a.key.clone()
            }]
        );
        assert_eq!(replies.len(), 1);
        let stored = messages(&b, &a.key);
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].body, body);

        let retry = a.engine.tick(NOW + 11).unwrap();
        assert_eq!(retry.datagrams.len(), original.len());
        let mut reack = Vec::new();
        let mut retry_events = Vec::new();
        for datagram in retry.datagrams {
            let out = b.recv_raw(&a.overlay_hex, &datagram.payload, NOW + 11);
            reack.extend(out.datagrams);
            retry_events.extend(out.events);
        }
        assert!(retry_events.is_empty());
        assert_eq!(reack.len(), 1);
        assert_eq!(messages(&b, &a.key).len(), 1);
        let (_, _) = a.recv(&b.overlay_hex, replies, NOW + 11);
        let (_, _) = a.recv(&b.overlay_hex, reack, NOW + 11);
        assert_eq!(messages(&a, &b.key)[0].state, DeliveryState::Delivered);

        let replay = b.recv_raw(&a.overlay_hex, &original[0].payload, NOW + 12);
        assert!(replay.datagrams.is_empty());
        assert!(replay.events.is_empty());
        assert_eq!(messages(&b, &a.key).len(), 1);

        let conflict_body = "z".repeat(1_500);
        let (conflict_message, conflict_sent) = a
            .engine
            .queue_message(&b.key, &conflict_body, NOW + 13)
            .unwrap();
        assert!(conflict_sent.len() >= 2);
        let out = b.recv_raw(&a.overlay_hex, &conflict_sent[0].payload, NOW + 13);
        assert!(out.datagrams.is_empty());
        assert!(out.events.is_empty());
        let message_id: [u8; 16] = hex::decode(&conflict_message.message_id)
            .unwrap()
            .try_into()
            .unwrap();
        let a_overlay = a.overlay;
        let b_overlay = b.overlay;
        let sid = session_id_for(&mut a, b_overlay, NOW + 13);
        let conflicting = seal_raw(
            &mut a,
            sid,
            TransportKind::Message,
            message_id,
            NOW + 13,
            a_overlay,
            b_overlay,
            sid,
            b"conflict".to_vec(),
            0,
            conflict_sent.len() as u8,
        );
        let out = b.recv_raw(&a.overlay_hex, &conflicting, NOW + 13);
        assert!(out.datagrams.is_empty());
        assert!(out.events.is_empty());
        for datagram in conflict_sent.iter().skip(1) {
            let out = b.recv_raw(&a.overlay_hex, &datagram.payload, NOW + 13);
            assert!(out.datagrams.is_empty());
            assert!(out.events.is_empty());
        }
        assert!(messages(&b, &a.key)
            .iter()
            .all(|message| message.message_id != conflict_message.message_id));
    }

    #[test]
    fn stale_timestamp_oversize_and_bad_recipient_are_rejected() {
        let (mut a, mut b) = establish_pair(NOW);
        let now = NOW + 10;
        let a_overlay = a.overlay;
        let b_overlay = b.overlay;
        let sid = session_id_for(&mut a, b_overlay, now);

        let stale = seal_raw(
            &mut a,
            sid,
            TransportKind::Message,
            [0x01; 16],
            now - MAX_CLOCK_SKEW_SECS - 1,
            a_overlay,
            b_overlay,
            sid,
            b"stale".to_vec(),
            0,
            1,
        );
        assert!(b.recv_raw(&a.overlay_hex, &stale, now).datagrams.is_empty());

        let future = seal_raw(
            &mut a,
            sid,
            TransportKind::Message,
            [0x02; 16],
            now + MAX_CLOCK_SKEW_SECS + 1,
            a_overlay,
            b_overlay,
            sid,
            b"future".to_vec(),
            0,
            1,
        );
        assert!(b
            .recv_raw(&a.overlay_hex, &future, now)
            .datagrams
            .is_empty());

        let bad_recipient = seal_raw(
            &mut a,
            sid,
            TransportKind::Message,
            [0x03; 16],
            now,
            a_overlay,
            [0xff; 32],
            sid,
            b"wrong to".to_vec(),
            0,
            1,
        );
        let out = b.recv_raw(&a.overlay_hex, &bad_recipient, now);
        assert!(out.datagrams.is_empty());
        assert!(out.events.is_empty());

        let bad_from = seal_raw(
            &mut a,
            sid,
            TransportKind::Message,
            [0x04; 16],
            now,
            [0xdd; 32],
            b_overlay,
            sid,
            b"wrong from".to_vec(),
            0,
            1,
        );
        assert!(b
            .recv_raw(&a.overlay_hex, &bad_from, now)
            .datagrams
            .is_empty());

        let bad_session = seal_raw(
            &mut a,
            sid,
            TransportKind::Message,
            [0x05; 16],
            now,
            a_overlay,
            b_overlay,
            [0xcc; 16],
            b"wrong session".to_vec(),
            0,
            1,
        );
        assert!(b
            .recv_raw(&a.overlay_hex, &bad_session, now)
            .datagrams
            .is_empty());

        let mut huge = vec![0u8; MAX_CHAT_FRAME + 1];
        huge[0] = CHAT_WIRE_VERSION;
        let out = b.recv_raw(&a.overlay_hex, &huge, now);
        assert!(out.datagrams.is_empty());
        assert!(out.events.is_empty());

        let oversize_fragment = seal_raw(
            &mut a,
            sid,
            TransportKind::Message,
            [0x06; 16],
            now,
            a_overlay,
            b_overlay,
            sid,
            vec![b'x'; MAX_FRAGMENT_BODY + 1],
            0,
            1,
        );
        let out = b.recv_raw(&a.overlay_hex, &oversize_fragment, now);
        assert!(out.datagrams.is_empty());
        assert!(out.events.is_empty());

        assert!(a
            .engine
            .queue_message(&b.key, &"x".repeat(MAX_MESSAGE_BODY + 1), now)
            .is_err());
        assert!(messages(&b, &a.key).is_empty());

        let (_stored, good) = a
            .engine
            .queue_message(&b.key, "still works", now + 1)
            .unwrap();
        let (acks, events) = b.recv(&a.overlay_hex, good, now + 1);
        assert_eq!(events.len(), 1);
        assert_eq!(acks.len(), 1);
        assert_eq!(messages(&b, &a.key).len(), 1);
    }

    #[test]
    fn receiver_restart_delivers_pending_message_once_without_sender_restart() {
        let (mut a, mut b) = establish_pair(NOW);
        let start = NOW + 40;
        let (sent, initial) = a.engine.queue_message(&b.key, "queued", start).unwrap();
        assert!(!initial.is_empty());
        // The initial send is lost while the receiver is locked.
        b.restart();

        let mut unread = 0;
        for now in start + 1..=start + 30 {
            let mut outbound = a.engine.tick(now).unwrap().datagrams;
            let mut replies = b.engine.tick(now).unwrap().datagrams;
            for _ in 0..8 {
                if outbound.is_empty() && replies.is_empty() {
                    break;
                }
                let (response, events) = b.recv(&a.overlay_hex, outbound, now);
                unread += events
                    .iter()
                    .filter(|event| matches!(event, ChatEvent::Unread { .. }))
                    .count();
                replies.extend(response);
                (outbound, _) = a.recv(&b.overlay_hex, std::mem::take(&mut replies), now);
            }
            assert!(outbound.is_empty() && replies.is_empty());
        }

        let outgoing = messages(&a, &b.key);
        let incoming = messages(&b, &a.key);
        assert_eq!(outgoing.len(), 1);
        assert_eq!(outgoing[0].message_id, sent.message_id);
        assert_eq!(outgoing[0].state, DeliveryState::Delivered);
        assert_eq!(incoming.len(), 1);
        assert_eq!(incoming[0].message_id, sent.message_id);
        assert_eq!(incoming[0].body, "queued");
        assert_eq!(unread, 1);
    }

    fn split_packets(packets: Vec<ChatDatagram>) -> (Vec<ChatDatagram>, Vec<ChatDatagram>) {
        packets.into_iter().partition(|packet| {
            matches!(
                OuterFrame::decode(&packet.payload).unwrap(),
                OuterFrame::Handshake { .. }
            )
        })
    }

    #[test]
    fn offline_messages_share_one_renewal_and_keep_their_retry_deadlines() {
        let (mut a, b) = establish_pair(NOW);
        let start = NOW + 40;
        let mut handshakes = Vec::new();
        let mut sends = Vec::new();
        let mut first = None;
        for offset in (0..=20).chain([40, 75, 400]) {
            let now = start + offset;
            if offset == 0 || offset == 2 {
                let (_, initial) = a.engine.queue_message(&b.key, "offline", now).unwrap();
                assert_eq!(initial.len(), 1);
            }
            let (requests, messages_out) = split_packets(a.engine.tick(now).unwrap().datagrams);
            for request in requests {
                assert!(first.get_or_insert_with(|| request.clone()) == &request);
                handshakes.push(offset);
            }
            sends.extend(messages_out.iter().map(|_| offset));
            for message in messages(&a, &b.key) {
                if now >= message.created_at + 15 {
                    assert_eq!(message.state, DeliveryState::Unconfirmed);
                    assert_eq!(message.attempts, 4);
                    assert_eq!(message.next_retry_at, None);
                } else {
                    assert_eq!(message.state, DeliveryState::Pending);
                }
            }
        }
        assert_eq!(handshakes, [3, 4, 6, 10]);
        assert_eq!(sends, [1, 3, 3, 5, 7, 9, 15, 17]);
    }

    #[test]
    fn receiver_only_unlock_timing_preserves_id_and_never_rearms_history() {
        for (unlock, expected) in [(2, Some(7)), (5, Some(7)), (9, Some(15)), (16, None)] {
            let (mut a, mut b) = establish_pair(NOW);
            let start = NOW + 40;
            let (sent, _) = a.engine.queue_message(&b.key, "waiting", start).unwrap();
            let mut delivered = None;
            for offset in [1, 2, 3, 4, 5, 6, 7, 9, 10, 15, 16, 30, 60] {
                let now = start + offset;
                if offset == unlock {
                    b.restart();
                    assert!(b.engine.tick(now).unwrap().datagrams.is_empty());
                }
                let frames = a.engine.tick(now).unwrap().datagrams;
                if offset < unlock {
                    continue;
                }
                if offset > 15 {
                    assert!(frames.is_empty());
                }
                let (reply, _) = b.recv(&a.overlay_hex, frames, now);
                assert!(a.recv(&b.overlay_hex, reply, now).0.is_empty());
                if messages(&a, &b.key)[0].state == DeliveryState::Delivered {
                    delivered.get_or_insert(offset);
                }
            }
            assert_eq!(delivered, expected);
            let incoming = messages(&b, &a.key);
            if expected.is_some() {
                assert_eq!(incoming.len(), 1);
                assert_eq!(incoming[0].message_id, sent.message_id);
            } else {
                assert!(incoming.is_empty());
                assert_eq!(messages(&a, &b.key)[0].state, DeliveryState::Unconfirmed);
            }
        }
    }

    #[test]
    fn renewed_final_retry_ignores_incomplete_original() {
        let (mut a, mut b) = establish_pair(NOW);
        let start = NOW + 40;
        let body = "é".repeat(4096);
        let (sent, mut first) = a.engine.queue_message(&b.key, &body, start).unwrap();
        assert_eq!(first.len(), 9);
        assert!(b
            .recv(&a.overlay_hex, vec![first.remove(0)], start)
            .0
            .is_empty());
        for offset in [1, 3, 4, 6, 7] {
            a.engine.tick(start + offset).unwrap();
        }
        let request = a.engine.tick(start + 10).unwrap().datagrams;
        assert_eq!(request.len(), 1);
        let (response, _) = b.recv(&a.overlay_hex, request, start + 10);
        assert_eq!(response.len(), 1);
        assert!(a.recv(&b.overlay_hex, response, start + 10).0.is_empty());
        let mut last = a.engine.tick(start + 15).unwrap().datagrams;
        assert_eq!(last.len(), 9);
        last.reverse();
        last.insert(2, first.remove(0));
        last.push(last[0].clone());
        let (acks, events) = b.recv(&a.overlay_hex, last, start + 15);
        a.recv(&b.overlay_hex, acks, start + 15);
        let saved = messages(&b, &a.key);
        let outgoing = messages(&a, &b.key);
        assert_eq!(
            (saved.len(), outgoing[0].state),
            (1, DeliveryState::Delivered)
        );
        assert_eq!(events.len(), 1);
        assert_eq!(saved[0].message_id, sent.message_id);
        assert_eq!(saved[0].body, body);
        assert_eq!(outgoing[0].attempts, 4);
        assert!(a.engine.tick(start + 31).unwrap().datagrams.is_empty());
    }

    #[test]
    fn ambiguous_overlay_preserves_history_but_never_selects_a_contact() {
        let (mut a, mut b) = establish_pair(NOW);
        let (sent, _) = a.engine.queue_message(&b.key, "first", NOW + 10).unwrap();
        let c = Node::new(0x66, b.overlay, NOW);
        a.engine
            .import_contact(&c.qr, None, false, NOW + 10)
            .unwrap();
        assert!(a.engine.peer_endpoint_info(&b.overlay_hex).is_none());
        assert!(a
            .engine
            .queue_message(&b.key, "ambiguous", NOW + 11)
            .is_err());
        assert!(a.engine.request_contact(&c.key, NOW + 11).is_err());
        assert!(a.engine.tick(NOW + 11).unwrap().datagrams.is_empty());
        assert_eq!(messages(&a, &b.key).len(), 1);
        a.engine.remove_contact(&c.key, NOW + 12).unwrap();
        let (init, early) = split_packets(a.engine.tick(NOW + 12).unwrap().datagrams);
        assert!(early.is_empty());
        assert_eq!(init.len(), 1);
        let (response, _) = b.recv(&a.overlay_hex, init, NOW + 12);
        let (retry, _) = a.recv(&b.overlay_hex, response, NOW + 12);
        let (ack, _) = b.recv(&a.overlay_hex, retry, NOW + 12);
        a.recv(&b.overlay_hex, ack, NOW + 12);
        assert_eq!(messages(&a, &b.key)[0].state, DeliveryState::Delivered);
        assert_eq!(messages(&b, &a.key)[0].message_id, sent.message_id);
    }

    #[test]
    fn incoming_request_makes_the_existing_route_ambiguous() {
        let (mut a, mut b) = establish_pair(NOW);
        let mut c = Node::new(0x66, b.overlay, NOW);
        let now = NOW + 40;
        let (_, prior) = b.engine.queue_message(&a.key, "in flight", now).unwrap();
        c.engine.import_contact(&a.qr, None, false, now).unwrap();
        let request = c.engine.request_contact(&a.key, now).unwrap();
        assert!(a.recv(&c.overlay_hex, request, now).0.is_empty());
        assert_eq!(a.engine.profile(now).unwrap().contacts.len(), 2);
        assert!(a.engine.peer_endpoint_info(&b.overlay_hex).is_none());
        let (acks, _) = a.recv(&b.overlay_hex, prior, now + 1);
        assert!(acks.is_empty(), "ambiguous contact received an Ack");
        let moved = Node::new(0x66, [0x91; 32], now);
        a.engine
            .import_contact(&moved.qr, None, false, now + 2)
            .unwrap();
        let (_, fresh) = a.engine.queue_message(&b.key, "fresh", now + 2).unwrap();
        let (requests, messages) = split_packets(fresh);
        assert_eq!((requests.len(), messages.len()), (1, 0));
    }

    #[test]
    fn an_earlier_proof_does_not_shorten_the_first_message_wait() {
        let (mut a, mut b) = establish_pair(NOW);
        let start = NOW + 400;
        let (wallet, address) = proof_wallet(0x33);
        let body = proof_payload(
            &a.key,
            &b.key,
            &address,
            [0x45; 16],
            start,
            start + 3600,
            &wallet,
        );
        assert_eq!(a.engine.send_proof(&b.key, body, start).unwrap().len(), 1);
        for offset in [1, 3, 7] {
            assert_eq!(a.engine.tick(start + offset).unwrap().datagrams.len(), 1);
        }
        let now = start + 29;
        let (queued, mut requests) = a.engine.queue_message(&b.key, "first", now).unwrap();
        requests.extend(a.engine.tick(now + 1).unwrap().datagrams);
        assert_eq!(messages(&a, &b.key)[0].state, DeliveryState::Pending);
        let (response, _) = b.recv(&a.overlay_hex, vec![requests.pop().unwrap()], now + 2);
        let (data, _) = a.recv(&b.overlay_hex, response, now + 2);
        let (acks, events) = b.recv(&a.overlay_hex, data, now + 2);
        assert_eq!(events.len(), 2);
        a.recv(&b.overlay_hex, acks, now + 2);
        assert_eq!(messages(&b, &a.key)[0].message_id, queued.message_id);
        assert_eq!(messages(&a, &b.key)[0].state, DeliveryState::Delivered);
    }

    #[test]
    fn a_wait_after_sender_restart_preserves_attempts_on_timeout() {
        let (mut a, b) = establish_pair(NOW);
        let start = NOW + 40;
        let (original, _) = a.engine.queue_message(&b.key, "existing", start).unwrap();
        for offset in [1, 3] {
            a.engine.tick(start + offset).unwrap();
        }
        a.restart();
        assert_eq!(a.engine.tick(start + 4).unwrap().datagrams.len(), 1);
        assert!(a.engine.tick(start + 34).unwrap().datagrams.is_empty());
        let saved = messages(&a, &b.key);
        assert_eq!(saved[0].message_id, original.message_id);
        assert_eq!(
            (saved[0].state, saved[0].attempts),
            (DeliveryState::Unconfirmed, 2)
        );
    }

    #[test]
    fn moving_a_contact_never_reuses_its_session_for_another_identity() {
        let (mut a, b) = establish_pair(NOW);
        let moved = Node::new(0x55, [0x92; 32], NOW);
        a.engine
            .import_contact(&moved.qr, None, false, NOW + 10)
            .unwrap();
        let c = Node::new(0x66, b.overlay, NOW);
        a.engine
            .import_contact(&c.qr, None, false, NOW + 11)
            .unwrap();
        a.engine.request_contact(&c.key, NOW + 11).unwrap();
        a.engine.service.record_accept(&c.key, NOW + 12).unwrap();
        let (_, frames) = a.engine.queue_message(&c.key, "new", NOW + 13).unwrap();
        let (requests, messages) = split_packets(frames);
        assert_eq!((requests.len(), messages.len()), (1, 0));
    }

    #[test]
    fn expired_session_has_one_shared_establishment_window() {
        let (mut a, b) = establish_pair(NOW);
        let start = NOW + 400;
        let (_, initial) = a.engine.queue_message(&b.key, "first", start).unwrap();
        assert_eq!(initial.len(), 1);
        let mut requests = vec![0];
        for offset in [1, 3, 7, 29, 30, 31, 33, 37, 60] {
            if offset == 29 {
                let (_, more) = a
                    .engine
                    .queue_message(&b.key, "second", start + offset)
                    .unwrap();
                assert!(more.is_empty());
            }
            let output = a.engine.tick(start + offset).unwrap();
            for _ in output.datagrams {
                requests.push(offset);
            }
            if offset == 29 {
                assert!(messages(&a, &b.key)
                    .iter()
                    .all(|m| m.state == DeliveryState::Pending));
            }
        }
        assert_eq!(requests, [0, 1, 3, 7]);
        let stored = messages(&a, &b.key);
        assert_eq!(stored.len(), 2);
        for m in stored {
            assert_eq!(
                (m.state, m.attempts, m.next_retry_at),
                (DeliveryState::Unconfirmed, 0, None)
            );
        }
        let (_, fresh) = a.engine.queue_message(&b.key, "new", start + 61).unwrap();
        assert_eq!(fresh.len(), 1);
        assert_ne!(fresh, initial);
    }

    #[test]
    fn peer_establishment_stops_our_wait_and_starts_message_retries_at_first_send() {
        let (mut a, mut b) = establish_pair(NOW);
        let start = NOW + 400;
        let (first, _) = a.engine.queue_message(&b.key, "first", start).unwrap();
        a.engine.tick(start + 1).unwrap();
        let (second, init) = a.engine.queue_message(&b.key, "second", start + 2).unwrap();
        assert!(init.is_empty());
        let (_, request) = b.engine.queue_message(&a.key, "other", start + 2).unwrap();
        let (out, _) = a.recv(&b.overlay_hex, request, start + 2);
        let (responses, sends) = split_packets(out);
        assert_eq!((responses.len(), sends.len()), (1, 2));
        for m in messages(&a, &b.key) {
            assert_eq!((m.attempts, m.next_retry_at), (0, Some(start + 3)));
        }
        let (requests, retries) = split_packets(a.engine.tick(start + 3).unwrap().datagrams);
        assert!(requests.iter().all(|packet| responses.contains(packet)));
        assert_eq!(retries.len(), 2);
        b.recv(&a.overlay_hex, responses, start + 3);
        let (acks, _) = b.recv(&a.overlay_hex, retries, start + 3);
        a.recv(&b.overlay_hex, acks, start + 3);
        a.engine.tick(start + 30).unwrap();
        let saved = messages(&a, &b.key);
        for id in [first.message_id, second.message_id] {
            assert!(saved
                .iter()
                .any(|m| m.message_id == id && m.state == DeliveryState::Delivered));
        }
    }

    #[test]
    fn crossed_establishment_still_renews_if_the_original_response_never_arrives() {
        let (mut a, mut b) = establish_pair(NOW);
        let start = NOW + 400;
        let (_, original) = a.engine.queue_message(&b.key, "waiting", start).unwrap();
        let (_, request) = b.engine.queue_message(&a.key, "peer", start + 1).unwrap();
        let (out, _) = a.recv(&b.overlay_hex, request, start + 1);
        let (responses, first) = split_packets(out);
        assert_eq!((responses.len(), first.len()), (1, 1));
        let mut sends = Vec::new();
        let mut renewals = Vec::new();
        for offset in 1..=16 {
            let (requests, data) =
                split_packets(a.engine.tick(start + 1 + offset).unwrap().datagrams);
            sends.extend(data.iter().map(|_| offset));
            for request in requests {
                assert!(!original.contains(&request));
                if !responses.contains(&request) {
                    renewals.push(offset);
                }
            }
        }
        assert_eq!(sends, [1, 3, 7, 15]);
        assert_eq!(renewals, [3, 4, 6, 10]);
    }

    #[test]
    fn delayed_crossed_response_is_usable_until_a_newer_response_wins() {
        for renew_first in [false, true] {
            let (mut a, mut b) = establish_pair(NOW);
            let start = NOW + 400;
            let (sent, original) = a.engine.queue_message(&b.key, "crossing", start).unwrap();
            let (_, crossed) = b.engine.queue_message(&a.key, "other", start).unwrap();
            a.recv(&b.overlay_hex, crossed, start);
            let (reply, _) = b.recv(&a.overlay_hex, original, start);
            let (delayed, _) = split_packets(reply);
            assert_eq!(delayed.len(), 1);
            a.engine.tick(start + 1).unwrap();
            let (requests, _) = split_packets(a.engine.tick(start + 3).unwrap().datagrams);
            let renewal = requests
                .into_iter()
                .find(|packet| {
                    a.engine
                        .active_renewal(&b.overlay_hex)
                        .is_some_and(|r| r.request == packet.payload)
                })
                .unwrap();
            if renew_first {
                let (reply, _) = b.recv(&a.overlay_hex, vec![renewal], start + 4);
                a.recv(&b.overlay_hex, reply, start + 4);
            }
            a.recv(&b.overlay_hex, delayed, start + 5);
            let (_, retry) = split_packets(a.engine.tick(start + 7).unwrap().datagrams);
            let (ack, _) = b.recv(&a.overlay_hex, retry, start + 7);
            a.recv(&b.overlay_hex, ack, start + 7);
            let saved = messages(&a, &b.key);
            let original = saved
                .iter()
                .find(|m| m.message_id == sent.message_id)
                .unwrap();
            assert_eq!(
                original.state,
                DeliveryState::Delivered,
                "renew_first={renew_first}"
            );
        }
    }

    #[test]
    fn unsent_timeout_restarts_with_an_initial_send_and_four_retries() {
        let (mut a, mut b) = establish_pair(NOW);
        let start = NOW + 400;
        let (original, _) = a.engine.queue_message(&b.key, "unsent", start).unwrap();
        a.engine.tick(start + 30).unwrap();
        let before = &messages(&a, &b.key)[0];
        assert_eq!(
            (before.state, before.attempts),
            (DeliveryState::Unconfirmed, 0)
        );
        a.restart();
        let resumed = start + 45;
        let request = a.engine.tick(resumed).unwrap().datagrams;
        let (response, _) = b.recv(&a.overlay_hex, request, resumed);
        let (first, _) = a.recv(&b.overlay_hex, response, resumed);
        assert_eq!(first.len(), 1);
        let mut sends = vec![0];
        let mut renewals = Vec::new();
        for offset in 1..=16 {
            let (requests, data) =
                split_packets(a.engine.tick(resumed + offset).unwrap().datagrams);
            sends.extend(data.iter().map(|_| offset));
            renewals.extend(requests.iter().map(|_| offset));
        }
        assert_eq!(sends, [0, 1, 3, 7, 15]);
        assert_eq!(renewals, [3, 4, 6, 10]);
        let after = &messages(&a, &b.key)[0];
        assert_eq!(after.message_id, original.message_id);
        assert_eq!(
            (after.state, after.attempts),
            (DeliveryState::Unconfirmed, 4)
        );
    }

    #[test]
    fn full_handshake_table_does_not_leave_idle_messages_pending() {
        let (mut a, b) = establish_pair(NOW);
        let start = NOW + 400;
        let mut peer = a.engine.require_peer(&b.key).unwrap();
        for i in 0..MAX_PENDING_HANDSHAKES {
            peer.overlay_node_id[..8].copy_from_slice(&(i as u64).to_le_bytes());
            a.engine
                .ensure_session_handshake(&peer, start)
                .unwrap()
                .unwrap();
        }
        let (_, frames) = a.engine.queue_message(&b.key, "waiting", start).unwrap();
        assert!(frames.is_empty());
        assert!(a.engine.tick(start + 30).unwrap().datagrams.is_empty());
        let saved = messages(&a, &b.key);
        assert_eq!(
            (saved[0].state, saved[0].attempts),
            (DeliveryState::Unconfirmed, 0)
        );
    }

    #[test]
    fn expired_establishment_does_not_capture_a_new_message_before_tick() {
        let (mut a, mut b) = establish_pair(NOW);
        let start = NOW + 400;
        a.engine.queue_message(&b.key, "old", start).unwrap();
        let (fresh, init) = a.engine.queue_message(&b.key, "new", start + 30).unwrap();
        assert_eq!(init.len(), 1);
        let (reply, _) = b.recv(&a.overlay_hex, init, start + 30);
        let (sent, _) = a.recv(&b.overlay_hex, reply, start + 31);
        assert_eq!(sent.len(), 1);
        let (acks, _) = b.recv(&a.overlay_hex, sent, start + 31);
        a.recv(&b.overlay_hex, acks, start + 31);
        let saved = messages(&a, &b.key);
        assert_eq!(saved[0].message_id, fresh.message_id);
        assert_eq!(saved[0].state, DeliveryState::Delivered);
        assert_eq!(saved[1].state, DeliveryState::Unconfirmed);
    }

    #[test]
    fn late_establishment_response_before_tick_cannot_flush_waiters() {
        let (mut a, mut b) = establish_pair(NOW);
        let start = NOW + 400;
        let (_, init) = a.engine.queue_message(&b.key, "wait", start).unwrap();
        let (reply, _) = b.recv(&a.overlay_hex, init, start);
        assert_eq!(reply.len(), 1);
        assert!(a.recv(&b.overlay_hex, reply, start + 30).0.is_empty());
        assert!(a.engine.tick(start + 30).unwrap().datagrams.is_empty());
        assert_eq!(messages(&a, &b.key)[0].state, DeliveryState::Unconfirmed);
    }

    #[test]
    fn renewed_session_reacknowledges_a_saved_fragmented_message_without_duplicates() {
        let (mut a, mut b) = establish_pair(NOW);
        let start = NOW + 40;
        let body = "x".repeat(MAX_MESSAGE_BODY);
        let (sent, first) = a.engine.queue_message(&b.key, &body, start).unwrap();
        let (lost_ack, events) = b.recv(&a.overlay_hex, first, start);
        assert_eq!(lost_ack.len(), 1);
        assert_eq!(events.len(), 1);
        b.restart();
        for offset in [1, 3, 4] {
            a.engine.tick(start + offset).unwrap();
        }
        let request = a.engine.tick(start + 6).unwrap().datagrams;
        assert_eq!(request.len(), 1);
        let (response, _) = b.recv(&a.overlay_hex, request, start + 6);
        let (early, _) = a.recv(&b.overlay_hex, response, start + 6);
        assert!(early.is_empty());
        assert_eq!(messages(&a, &b.key)[0].state, DeliveryState::Pending);
        let retry = a.engine.tick(start + 7).unwrap().datagrams;
        let (acks, events) = b.recv(&a.overlay_hex, retry, start + 7);
        assert_eq!(acks.len(), 1);
        assert!(events.is_empty());
        a.recv(&b.overlay_hex, acks, start + 7);
        assert_eq!(messages(&a, &b.key)[0].state, DeliveryState::Delivered);
        let incoming = messages(&b, &a.key);
        assert_eq!(incoming.len(), 1);
        assert_eq!(incoming[0].message_id, sent.message_id);
        assert_eq!(incoming[0].body, body);
        assert!(a.engine.tick(start + 10).unwrap().datagrams.is_empty());
    }

    #[test]
    fn late_ack_on_original_session_stops_renewal_and_message_retries() {
        let (mut a, mut b) = establish_pair(NOW);
        let start = NOW + 40;
        let (_, first) = a.engine.queue_message(&b.key, "slow", start).unwrap();
        let (ack, _) = b.recv(&a.overlay_hex, first, start);
        a.engine.tick(start + 1).unwrap();
        let (requests, _) = split_packets(a.engine.tick(start + 3).unwrap().datagrams);
        assert_eq!(requests.len(), 1);
        let (response, _) = b.recv(&a.overlay_hex, requests, start + 3);
        a.recv(&b.overlay_hex, ack, start + 3);
        assert_eq!(messages(&a, &b.key)[0].state, DeliveryState::Delivered);
        assert!(a.engine.tick(start + 4).unwrap().datagrams.is_empty());
        let (early, _) = a.recv(&b.overlay_hex, response, start + 5);
        assert!(early.is_empty());
        for offset in [6, 7, 10, 15, 40] {
            assert!(a.engine.tick(start + offset).unwrap().datagrams.is_empty());
        }
        let (_, next) = a.engine.queue_message(&b.key, "next", start + 41).unwrap();
        let (ack, events) = b.recv(&a.overlay_hex, next, start + 41);
        assert_eq!(events.len(), 1);
        assert_eq!(ack.len(), 1);
    }

    #[test]
    fn new_message_after_ack_does_not_resume_the_previous_renewal() {
        let (mut a, mut b) = establish_pair(NOW);
        let start = NOW + 40;
        let (_, first) = a.engine.queue_message(&b.key, "first", start).unwrap();
        let (ack, _) = b.recv(&a.overlay_hex, first, start);
        a.engine.tick(start + 1).unwrap();
        let (request, _) = split_packets(a.engine.tick(start + 3).unwrap().datagrams);
        assert_eq!(request.len(), 1);
        a.recv(&b.overlay_hex, ack, start + 3);
        a.engine.queue_message(&b.key, "next", start + 3).unwrap();
        let (requests, retries) = split_packets(a.engine.tick(start + 4).unwrap().datagrams);
        assert!(requests.is_empty());
        assert_eq!(retries.len(), 1);
    }

    #[test]
    fn session_opened_by_returning_peer_stops_renewal_requests() {
        let (mut a, mut b) = establish_pair(NOW);
        let start = NOW + 40;
        a.engine.queue_message(&b.key, "pending", start).unwrap();
        a.engine.tick(start + 1).unwrap();
        let (request, _) = split_packets(a.engine.tick(start + 3).unwrap().datagrams);
        assert_eq!(request.len(), 1);
        b.restart();
        let (_, init) = b.engine.queue_message(&a.key, "back", start + 3).unwrap();
        let (response, _) = a.recv(&b.overlay_hex, init, start + 3);
        let (send, _) = b.recv(&a.overlay_hex, response.clone(), start + 3);
        let (ack, _) = a.recv(&b.overlay_hex, send, start + 3);
        b.recv(&a.overlay_hex, ack, start + 3);
        for offset in [4, 6, 7] {
            let now = start + offset;
            let (requests, retries) = split_packets(a.engine.tick(now).unwrap().datagrams);
            assert!(requests.iter().all(|packet| response.contains(packet)));
            let (ack, _) = b.recv(&a.overlay_hex, retries, now);
            a.recv(&b.overlay_hex, ack, now);
        }
        assert_eq!(messages(&a, &b.key)[1].state, DeliveryState::Delivered);
    }

    #[test]
    fn renewal_response_must_match_the_current_route_and_retry_window() {
        for change_route in [false, true] {
            let (mut a, mut b) = establish_pair(NOW);
            let start = NOW + 40;
            let original = session_id_for(&mut a, b.overlay, start);
            a.engine.queue_message(&b.key, "pending", start).unwrap();
            a.engine.tick(start + 1).unwrap();
            let (request, _) = split_packets(a.engine.tick(start + 3).unwrap().datagrams);
            let (response, _) = b.recv(&a.overlay_hex, request, start + 3);
            assert_eq!(response.len(), 1);
            let now = if change_route {
                let moved = Node::new(0x55, [0xc3; 32], start + 3);
                assert!(moved.key == b.key);
                a.engine
                    .import_contact(&moved.qr, None, false, start + 3)
                    .unwrap();
                assert!(a.engine.tick(start + 4).unwrap().datagrams.is_empty());
                start + 4
            } else {
                start + 15
            };
            let (early, _) = a.recv(&b.overlay_hex, response, now);
            assert!(early.is_empty());
            if change_route {
                assert!(a
                    .engine
                    .select_outbound_session_id(b.overlay, now)
                    .is_none());
            } else {
                assert!(session_id_for(&mut a, b.overlay, now) == original);
            }
        }
    }

    #[test]
    fn staggered_messages_use_the_same_renewed_session() {
        let (mut a, mut b) = establish_pair(NOW);
        let start = NOW + 40;
        b.restart();
        a.engine.queue_message(&b.key, "one", start).unwrap();
        a.engine.tick(start + 1).unwrap();
        a.engine.queue_message(&b.key, "two", start + 2).unwrap();
        let (request, retries) = split_packets(a.engine.tick(start + 3).unwrap().datagrams);
        assert_eq!(request.len(), 1);
        assert_eq!(retries.len(), 2);
        let (response, _) = b.recv(&a.overlay_hex, request, start + 3);
        let (early, _) = a.recv(&b.overlay_hex, response, start + 3);
        assert!(early.is_empty());
        for offset in [5, 7] {
            let now = start + offset;
            let retry = a.engine.tick(now).unwrap().datagrams;
            assert_eq!(retry.len(), 1);
            let (ack, events) = b.recv(&a.overlay_hex, retry, now);
            assert_eq!(events.len(), 1);
            a.recv(&b.overlay_hex, ack, now);
        }
        assert_eq!(messages(&b, &a.key).len(), 2);
        assert!(messages(&a, &b.key)
            .iter()
            .all(|m| m.state == DeliveryState::Delivered));
    }

    #[test]
    fn last_renewal_request_can_recover_delivery_on_the_final_retry() {
        let (mut a, mut b) = establish_pair(NOW);
        let start = NOW + 40;
        let (sent, _) = a
            .engine
            .queue_message(&b.key, "late return", start)
            .unwrap();
        for offset in [1, 3, 4, 6, 7] {
            a.engine.tick(start + offset).unwrap();
        }
        b.restart();
        let request = a.engine.tick(start + 10).unwrap().datagrams;
        assert_eq!(request.len(), 1);
        let (response, _) = b.recv(&a.overlay_hex, request, start + 10);
        let (early, _) = a.recv(&b.overlay_hex, response, start + 10);
        assert!(early.is_empty());
        let last = a.engine.tick(start + 15).unwrap().datagrams;
        assert_eq!(messages(&a, &b.key)[0].state, DeliveryState::Unconfirmed);
        let (ack, events) = b.recv(&a.overlay_hex, last, start + 15);
        assert_eq!(events.len(), 1);
        a.recv(&b.overlay_hex, ack, start + 16);
        assert_eq!(messages(&a, &b.key)[0].state, DeliveryState::Delivered);
        assert_eq!(messages(&b, &a.key)[0].message_id, sent.message_id);
    }

    #[test]
    fn full_handshake_table_never_interrupts_message_retries() {
        let (mut a, b) = establish_pair(NOW);
        let start = NOW + 40;
        a.engine.queue_message(&b.key, "queued", start).unwrap();
        let mut peer = a.engine.require_peer(&b.key).unwrap();
        for i in 0..MAX_PENDING_HANDSHAKES {
            peer.overlay_node_id[..8].copy_from_slice(&(i as u64).to_le_bytes());
            a.engine
                .ensure_session_handshake(&peer, start)
                .unwrap()
                .unwrap();
        }
        assert_eq!(a.engine.stats().pending_handshakes, MAX_PENDING_HANDSHAKES);
        for offset in [1, 3, 7, 15] {
            let (requests, retries) =
                split_packets(a.engine.tick(start + offset).unwrap().datagrams);
            assert!(requests
                .iter()
                .all(|request| request.to_node_id != b.overlay_hex));
            assert_eq!(retries.len(), 1);
        }
        assert_eq!(messages(&a, &b.key)[0].state, DeliveryState::Unconfirmed);
    }

    #[test]
    fn a_new_renewal_does_not_revive_unconfirmed_history() {
        let (mut a, mut b) = establish_pair(NOW);
        let start = NOW + 40;
        a.engine.queue_message(&b.key, "old", start).unwrap();
        for offset in [1, 3, 7, 15] {
            a.engine.tick(start + offset).unwrap();
        }
        b.restart();
        let now = start + 20;
        let (sent, _) = a.engine.queue_message(&b.key, "new", now).unwrap();
        a.engine.tick(now + 1).unwrap();
        let (request, _) = split_packets(a.engine.tick(now + 3).unwrap().datagrams);
        assert_eq!(request.len(), 1);
        let (response, _) = b.recv(&a.overlay_hex, request, now + 3);
        let (early, _) = a.recv(&b.overlay_hex, response, now + 3);
        assert!(early.is_empty());
        let retry = a.engine.tick(now + 7).unwrap().datagrams;
        let (ack, _) = b.recv(&a.overlay_hex, retry, now + 7);
        a.recv(&b.overlay_hex, ack, now + 7);
        let incoming = messages(&b, &a.key);
        assert_eq!(incoming.len(), 1);
        assert_eq!(incoming[0].message_id, sent.message_id);
        let outgoing = messages(&a, &b.key);
        assert_eq!(outgoing[0].state, DeliveryState::Delivered);
        assert_eq!(outgoing[1].state, DeliveryState::Unconfirmed);
    }

    #[test]
    fn contact_teardown_stops_an_active_renewal() {
        for action in ["block", "remove", "disable"] {
            let (mut a, b) = establish_pair(NOW);
            let start = NOW + 40;
            a.engine.queue_message(&b.key, "queued", start).unwrap();
            a.engine.tick(start + 1).unwrap();
            let (requests, _) = split_packets(a.engine.tick(start + 3).unwrap().datagrams);
            assert_eq!(requests.len(), 1);
            match action {
                "block" => {
                    a.engine.block(&b.key, start + 3).unwrap();
                }
                "remove" => {
                    a.engine.remove_contact(&b.key, start + 3).unwrap();
                }
                _ => a.engine.disable(start + 3).unwrap(),
            }
            for offset in [4, 7, 15, 40] {
                assert!(
                    a.engine.tick(start + offset).unwrap().datagrams.is_empty(),
                    "{action}"
                );
            }
        }
    }

    #[test]
    fn restart_resumes_pending_without_duplicate_history() {
        let (mut a, mut b) = establish_pair(NOW);
        let start = NOW + 10;
        let (_, sent) = a.engine.queue_message(&b.key, "hello", start).unwrap();
        let (acks, events) = b.recv(&a.overlay_hex, sent, start);
        assert_eq!(events.len(), 1);
        assert_eq!(acks.len(), 1);
        drop(acks);
        for offset in [1u64, 3, 7, 15] {
            let _ = a.engine.tick(start + offset).unwrap();
        }
        assert_eq!(messages(&a, &b.key)[0].state, DeliveryState::Unconfirmed);
        assert_eq!(messages(&b, &a.key).len(), 1);

        a.restart();
        let resumed_at = NOW + 30;
        let resumed = a.engine.tick(resumed_at).unwrap();
        assert!(!resumed.datagrams.is_empty());
        let (handshake_reply, _) = b.recv(&a.overlay_hex, resumed.datagrams, resumed_at);
        assert!(!handshake_reply.is_empty());
        let (message_out, _) = a.recv(&b.overlay_hex, handshake_reply, resumed_at);
        assert!(!message_out.is_empty());

        let (reack, duplicate_events) = b.recv(&a.overlay_hex, message_out, resumed_at);
        assert!(duplicate_events.is_empty());
        assert_eq!(reack.len(), 1);
        assert_eq!(messages(&b, &a.key).len(), 1);
        assert_eq!(messages(&b, &a.key)[0].body, "hello");

        let (_, _) = a.recv(&b.overlay_hex, reack, resumed_at);
        let a_messages = messages(&a, &b.key);
        assert_eq!(a_messages.len(), 1);
        assert_eq!(a_messages[0].state, DeliveryState::Delivered);
    }

    #[test]
    fn delayed_retry_after_restart_and_seen_expiry_does_not_duplicate_history() {
        let (mut a, mut b) = establish_pair(NOW);
        let start = NOW + 10;
        let (_, sent) = a.engine.queue_message(&b.key, "hello", start).unwrap();
        let (acks, events) = b.recv(&a.overlay_hex, sent, start);
        assert_eq!(events.len(), 1);
        assert_eq!(acks.len(), 1);
        drop(acks);
        for offset in [1u64, 3, 7, 15] {
            let _ = a.engine.tick(start + offset).unwrap();
        }
        assert_eq!(messages(&a, &b.key)[0].state, DeliveryState::Unconfirmed);
        assert_eq!(messages(&b, &a.key).len(), 1);

        let future = start + crate::model::SEEN_RETENTION_SECS + 1_000;
        b.engine.set_muted(&a.key, false, future).unwrap();
        let b_store = ChatStore::new(b.dir.path(), ChatNetwork::Testnet, &b.secrets).unwrap();
        let b_state = b_store.load(future).unwrap();
        assert!(b_state.seen.is_empty());
        assert_eq!(b_state.messages.len(), 1);

        a.restart();
        let resumed = a.engine.tick(future).unwrap();
        assert!(!resumed.datagrams.is_empty());
        let (handshake_reply, _) = b.recv(&a.overlay_hex, resumed.datagrams, future);
        assert!(!handshake_reply.is_empty());
        let (message_out, _) = a.recv(&b.overlay_hex, handshake_reply, future);
        assert!(!message_out.is_empty());

        let (reack, duplicate_events) = b.recv(&a.overlay_hex, message_out, future);
        assert!(duplicate_events.is_empty());
        assert_eq!(reack.len(), 1);
        assert_eq!(messages(&b, &a.key).len(), 1);
        assert_eq!(messages(&b, &a.key)[0].body, "hello");

        let (_, _) = a.recv(&b.overlay_hex, reack, future);
        assert_eq!(messages(&a, &b.key)[0].state, DeliveryState::Delivered);
    }

    #[test]
    fn handshake_retries_and_accept_retries_are_bounded() {
        let mut a = Node::new(0x11, [0xa1; 32], NOW);
        let b = Node::new(0x55, [0xb2; 32], NOW);
        a.engine
            .import_contact(&b.qr, Some("Bob"), false, NOW + 1)
            .unwrap();
        let start = NOW + 2;
        let initial = a.engine.request_contact(&b.key, start).unwrap();
        assert_eq!(initial.len(), 1);
        let payload = initial[0].payload.clone();
        assert_eq!(a.engine.stats().pending_handshakes, 1);
        assert!(a.engine.tick(start).unwrap().datagrams.is_empty());
        for (offset, _) in [(1u64, 1), (3, 2), (7, 3)] {
            let out = a.engine.tick(start + offset).unwrap();
            assert_eq!(out.datagrams.len(), 1);
            assert_eq!(out.datagrams[0].payload, payload);
        }
        assert!(a.engine.tick(start + 8).unwrap().datagrams.is_empty());
        assert!(a.engine.tick(start + 29).unwrap().datagrams.is_empty());
        assert_eq!(a.engine.stats().pending_handshakes, 1);
        assert!(a.engine.tick(start + 30).unwrap().datagrams.is_empty());
        assert_eq!(a.engine.stats().pending_handshakes, 0);

        let mut c = Node::new(0x33, [0xc3; 32], NOW);
        let mut d = Node::new(0x66, [0xd4; 32], NOW);
        c.engine
            .import_contact(&d.qr, Some("Dave"), false, NOW + 1)
            .unwrap();
        let request = c.engine.request_contact(&d.key, NOW + 2).unwrap();
        let request_payload = request.clone();
        let (dropped_reply, _) = d.recv(&c.overlay_hex, request, NOW + 2);
        assert_eq!(dropped_reply.len(), 1);
        let response_payload = dropped_reply[0].payload.clone();
        let (duplicate_reply, _) = d.recv(&c.overlay_hex, request_payload, NOW + 2);
        assert_eq!(duplicate_reply.len(), 1);
        assert_eq!(duplicate_reply[0].payload, response_payload);
        assert_eq!(d.engine.stats().cached_handshake_responses, 1);
        for at in [NOW + 3, NOW + 5, NOW + 9] {
            let out = d.engine.tick(at).unwrap();
            assert_eq!(out.datagrams.len(), 1);
            assert_eq!(out.datagrams[0].payload, response_payload);
        }
        assert!(d.engine.tick(NOW + 10).unwrap().datagrams.is_empty());
        assert!(d.engine.tick(NOW + 32).unwrap().datagrams.is_empty());
        assert_eq!(d.engine.stats().cached_handshake_responses, 0);

        let accept_start = NOW + 33;
        let accept = d.engine.accept_contact(&c.key, accept_start).unwrap();
        assert_eq!(accept.len(), 1);
        let initial_nonce = outer_nonce(&accept[0].payload);
        let mut accept_nonces = vec![initial_nonce];
        assert!(d.engine.tick(accept_start).unwrap().datagrams.is_empty());
        for (offset, _) in [(1u64, 1), (3, 2), (7, 3)] {
            let out = d.engine.tick(accept_start + offset).unwrap();
            assert_eq!(out.datagrams.len(), 1);
            assert_eq!(out.datagrams[0].to_node_id, c.overlay_hex);
            accept_nonces.push(outer_nonce(&out.datagrams[0].payload));
        }
        assert!(d
            .engine
            .tick(accept_start + 8)
            .unwrap()
            .datagrams
            .is_empty());
        assert!(d
            .engine
            .tick(accept_start + 30)
            .unwrap()
            .datagrams
            .is_empty());
        assert_eq!(d.engine.stats().pending_controls, 0);
        let unique: std::collections::HashSet<u64> = accept_nonces.iter().copied().collect();
        assert_eq!(unique.len(), accept_nonces.len());
    }

    #[test]
    fn a_replacement_handshake_cannot_flush_an_expired_accept_before_tick() {
        for elapsed in [29, 30] {
            let mut a = Node::new(0x11, [0xa1; 32], NOW);
            let mut b = Node::new(0x55, [0xb2; 32], NOW);
            a.engine.import_contact(&b.qr, None, false, NOW).unwrap();
            let request = a.engine.request_contact(&b.key, NOW).unwrap();
            let (response, _) = b.recv(&a.overlay_hex, request, NOW);
            a.recv(&b.overlay_hex, response, NOW);
            b.restart();
            let start = NOW + 3;
            let old = b.engine.accept_contact(&a.key, start).unwrap();
            let (_, new) = b
                .engine
                .queue_message(&a.key, "after accept", start + 20)
                .unwrap();
            assert_ne!(old, new);
            let (reply, _) = a.recv(&b.overlay_hex, new, start + elapsed);
            let (frames, _) = b.recv(&a.overlay_hex, reply, start + elapsed);
            assert!(!frames.is_empty());
            a.recv(&b.overlay_hex, frames, start + elapsed);
            assert_eq!(
                a.engine.profile(start + elapsed).unwrap().contacts[0].accepted_outgoing,
                elapsed < 30
            );
        }
    }

    #[test]
    fn accept_without_session_starts_handshake_and_flushes_accept() {
        let mut a = Node::new(0x11, [0xa1; 32], NOW);
        let mut b = Node::new(0x55, [0xb2; 32], NOW);
        a.engine
            .import_contact(&b.qr, Some("Bob"), false, NOW + 1)
            .unwrap();
        let request = a.engine.request_contact(&b.key, NOW + 2).unwrap();
        let (reply, _) = b.recv(&a.overlay_hex, request, NOW + 2);
        let (_, _) = a.recv(&b.overlay_hex, reply, NOW + 2);

        b.restart();
        assert_eq!(b.engine.stats().sessions, 0);
        let accept_handshake = b.engine.accept_contact(&a.key, NOW + 3).unwrap();
        assert_eq!(accept_handshake.len(), 1);
        assert_eq!(b.engine.stats().pending_controls, 1);

        let (reply, _) = a.recv(&b.overlay_hex, accept_handshake, NOW + 3);
        assert_eq!(reply.len(), 1);
        let (accept, _) = b.recv(&a.overlay_hex, reply, NOW + 3);
        assert_eq!(accept.len(), 1);
        assert_eq!(b.engine.stats().pending_controls, 1);
        let (_, _) = a.recv(&b.overlay_hex, accept, NOW + 3);
        let profile = a.engine.profile(NOW + 3).unwrap();
        assert!(profile.contacts[0].accepted_outgoing);
        assert!(a.engine.stats().sessions > 0);
        assert!(b.engine.stats().sessions > 0);

        let (_stored, sent) = a
            .engine
            .queue_message(&b.key, "after restart accept", NOW + 4)
            .unwrap();
        let (acks, events) = b.recv(&a.overlay_hex, sent, NOW + 4);
        assert_eq!(events.len(), 1);
        assert_eq!(acks.len(), 1);
        assert_eq!(messages(&b, &a.key).len(), 1);
        let _ = a.recv(&b.overlay_hex, acks, NOW + 4);
        assert_eq!(messages(&a, &b.key)[0].state, DeliveryState::Delivered);
    }

    #[test]
    fn decline_clears_request_and_retries_are_bounded() {
        let mut a = Node::new(0x11, [0xa1; 32], NOW);
        let mut b = Node::new(0x55, [0xb2; 32], NOW);
        a.engine
            .import_contact(&b.qr, Some("Bob"), false, NOW + 1)
            .unwrap();
        let request = a.engine.request_contact(&b.key, NOW + 2).unwrap();
        let (reply, _) = b.recv(&a.overlay_hex, request, NOW + 2);
        let (_, _) = a.recv(&b.overlay_hex, reply, NOW + 2);
        let cleared = b.engine.tick(NOW + 33).unwrap();
        assert!(cleared.datagrams.is_empty());
        assert_eq!(b.engine.stats().cached_handshake_responses, 0);

        let decline_start = NOW + 33;
        let decline = b.engine.decline_contact(&a.key, decline_start).unwrap();
        assert_eq!(decline.len(), 1);
        assert_eq!(decline[0].to_node_id, a.overlay_hex);
        let initial_nonce = outer_nonce(&decline[0].payload);

        let retry1 = b.engine.tick(decline_start + 1).unwrap().datagrams;
        assert_eq!(retry1.len(), 1);
        let retry2 = b.engine.tick(decline_start + 3).unwrap().datagrams;
        assert_eq!(retry2.len(), 1);
        let retry3 = b.engine.tick(decline_start + 7).unwrap().datagrams;
        assert_eq!(retry3.len(), 1);
        assert!(b
            .engine
            .tick(decline_start + 8)
            .unwrap()
            .datagrams
            .is_empty());
        assert_eq!(b.engine.stats().pending_controls, 0);
        let nonces: std::collections::HashSet<u64> = [
            initial_nonce,
            outer_nonce(&retry1[0].payload),
            outer_nonce(&retry2[0].payload),
            outer_nonce(&retry3[0].payload),
        ]
        .into_iter()
        .collect();
        assert_eq!(nonces.len(), 4);

        let (out, events) = a.recv(&b.overlay_hex, decline, decline_start);
        assert!(out.is_empty());
        assert!(events.is_empty());
        let profile = a.engine.profile(decline_start).unwrap();
        assert!(!profile.contacts[0].outgoing_request);
        assert!(!profile.contacts[0].accepted_outgoing);
        assert!(a.engine.queue_message(&b.key, "no", decline_start).is_err());

        let (out, events) = a.recv(&b.overlay_hex, retry1, decline_start);
        assert!(out.is_empty());
        assert!(events.is_empty());
    }

    #[test]
    fn idle_sessions_expire_after_five_minutes() {
        let (mut a, b) = establish_pair(NOW);
        let active_at = NOW + 3;
        assert!(a.engine.stats().sessions > 0);
        assert!(b.engine.stats().sessions > 0);
        let out = a.engine.tick(active_at + 299).unwrap();
        assert!(out.datagrams.is_empty());
        assert!(a.engine.stats().sessions > 0);
        let out = a.engine.tick(active_at + 300).unwrap();
        assert!(out.datagrams.is_empty());
        assert_eq!(a.engine.stats().sessions, 0);
        let (_stored, sent) = a
            .engine
            .queue_message(&b.key, "after idle", active_at + 301)
            .unwrap();
        assert_eq!(sent.len(), 1);
        assert_eq!(a.engine.stats().pending_handshakes, 1);
    }

    #[test]
    fn responder_assertion_encoding_is_length_prefixed() {
        let identity = ChatIdentity::from_secrets(&other_secrets(0x77)).unwrap();
        let assertion = ChatIdentityAssertion::sign(
            &identity,
            ChatNetwork::Testnet,
            [0x55; 32],
            NOW,
            NOW + 3_600,
        )
        .unwrap();
        let encoded = encode_responder_assertion(&assertion);
        assert_eq!(encoded.len(), 181);
        assert_eq!(u16::from_le_bytes([encoded[0], encoded[1]]), 179);
        assert_eq!(decode_responder_assertion(&encoded).unwrap(), assertion);
        let mut trailing = encoded.clone();
        trailing.push(0);
        assert!(decode_responder_assertion(&trailing).is_err());
        assert!(decode_responder_assertion(&encoded[..180]).is_err());
    }

    #[test]
    fn contact_peer_exposes_token_but_redacts_debug() {
        let mut a = Node::new(0x11, [0xa1; 32], NOW);
        let b = Node::new(0x55, [0xb2; 32], NOW);
        a.engine
            .import_contact(&b.qr, Some("Bob"), false, NOW + 1)
            .unwrap();
        let peer = a.engine.service.contact_peer(&b.key).unwrap().unwrap();
        assert_eq!(peer.noise_key, b.noise_key);
        assert_eq!(peer.overlay_node_id, b.overlay);
        assert_eq!(peer.invitation_token, Some(b.token));
        assert_eq!(peer.alias.as_deref(), Some("Bob"));
        assert!(!peer.outgoing_request);
        assert!(!peer.incoming_request);
        let debug = format!("{peer:?}");
        assert!(!debug.contains(&hex::encode(b.token)));
        assert!(debug.contains("REDACTED"));
        a.engine.request_contact(&b.key, NOW + 2).unwrap();
        let peer = a.engine.service.contact_peer(&b.key).unwrap().unwrap();
        assert!(peer.outgoing_request);
        assert_eq!(peer.request_id, None);
        assert!(peer.outgoing_request_id.is_some());
    }

    #[test]
    fn presence_heartbeat_requires_opt_in_and_active_session() {
        let (mut a, mut b) = establish_pair(NOW);
        let start = NOW + 10;
        assert!(a.engine.tick(start).unwrap().datagrams.is_empty());

        a.engine
            .set_presence_enabled(&b.key, true, start + 1)
            .unwrap();
        let sent = a.engine.tick(start + 2).unwrap();
        assert_eq!(sent.datagrams.len(), 1);
        assert_eq!(sent.datagrams[0].to_node_id, b.overlay_hex);
        let (replies, events) = b.recv(&a.overlay_hex, sent.datagrams, start + 2);
        assert!(replies.is_empty());
        assert!(events.is_empty());
        let b_view = b.engine.profile(start + 2).unwrap();
        let a_contact = b_view
            .contacts
            .iter()
            .find(|contact| contact.signing_key == a.key)
            .unwrap();
        assert_eq!(a_contact.last_seen_at, Some(start + 2));

        assert!(a.engine.tick(start + 31).unwrap().datagrams.is_empty());
        let next = a.engine.tick(start + 32).unwrap();
        assert_eq!(next.datagrams.len(), 1);
        let (replies, events) = b.recv(&a.overlay_hex, next.datagrams, start + 32);
        assert!(replies.is_empty());
        assert!(events.is_empty());
        let b_view = b.engine.profile(start + 32).unwrap();
        let a_contact = b_view
            .contacts
            .iter()
            .find(|contact| contact.signing_key == a.key)
            .unwrap();
        assert_eq!(a_contact.last_seen_at, Some(start + 32));

        a.engine
            .set_presence_enabled(&b.key, false, start + 33)
            .unwrap();
        assert!(a.engine.tick(start + 70).unwrap().datagrams.is_empty());
    }

    #[test]
    fn presence_never_probes_without_an_accepted_session() {
        let mut a = Node::new(0x11, [0xa1; 32], NOW);
        let b = Node::new(0x55, [0xb2; 32], NOW);
        a.engine
            .import_contact(&b.qr, Some("Bob"), false, NOW + 1)
            .unwrap();
        a.engine
            .set_presence_enabled(&b.key, true, NOW + 2)
            .unwrap();
        let out = a.engine.tick(NOW + 3).unwrap();
        assert!(out.datagrams.is_empty());
        assert_eq!(a.engine.stats().pending_handshakes, 0);

        let (mut a, b) = establish_pair(NOW);
        a.engine
            .set_presence_enabled(&b.key, true, NOW + 4)
            .unwrap();
        a.engine.disable(NOW + 5).unwrap();
        assert!(a.engine.tick(NOW + 6).unwrap().datagrams.is_empty());
        assert_eq!(a.engine.stats().sessions, 0);
    }

    #[test]
    fn incoming_presence_from_unaccepted_contact_is_ignored() {
        let mut a = Node::new(0x11, [0xa1; 32], NOW);
        let mut b = Node::new(0x55, [0xb2; 32], NOW);
        a.engine
            .import_contact(&b.qr, Some("Bob"), false, NOW + 1)
            .unwrap();
        let request = a.engine.request_contact(&b.key, NOW + 2).unwrap();
        let (reply, _) = b.recv(&a.overlay_hex, request, NOW + 2);
        let (_, _) = a.recv(&b.overlay_hex, reply, NOW + 2);

        let a_overlay = a.overlay;
        let b_overlay = b.overlay;
        let sid = session_id_for(&mut a, b_overlay, NOW + 3);
        let presence = seal_raw(
            &mut a,
            sid,
            TransportKind::Presence,
            [0x55; 16],
            NOW + 3,
            a_overlay,
            b_overlay,
            sid,
            Vec::new(),
            0,
            1,
        );
        let out = b.recv_raw(&a.overlay_hex, &presence, NOW + 3);
        assert!(out.datagrams.is_empty());
        assert!(out.events.is_empty());
        let profile = b.engine.profile(NOW + 3).unwrap();
        assert_eq!(profile.contacts[0].last_seen_at, None);
    }

    fn proof_payload(
        from_key: &str,
        to_key: &str,
        address: &str,
        challenge: [u8; 16],
        issued_at: u64,
        expires_at: u64,
        signer: &vtorrent_core::keys::PrivateKey,
    ) -> Vec<u8> {
        let from: [u8; 33] = hex::decode(from_key).unwrap().try_into().unwrap();
        let to: [u8; 33] = hex::decode(to_key).unwrap().try_into().unwrap();
        let mut payload = crate::proof::ChatProofPayload {
            version: crate::proof::CHAT_PROOF_VERSION,
            network: ChatNetwork::Testnet,
            from_signing_key: from,
            to_signing_key: to,
            address: address.to_string(),
            challenge,
            issued_at,
            expires_at,
            signature_b64: String::new(),
        };
        let message = payload.domain_message();
        payload.signature_b64 = vtorrent_core::message::sign_message(signer, &message)
            .unwrap()
            .signature;
        payload.encode().unwrap()
    }

    fn proof_wallet(byte: u8) -> (vtorrent_core::keys::PrivateKey, String) {
        let key = vtorrent_core::keys::PrivateKey::from_bytes([byte; 32], true).unwrap();
        let address = vtorrent_core::message::sign_message(&key, "address")
            .unwrap()
            .address;
        (key, address)
    }

    #[test]
    fn address_proof_round_trip_records_contact_without_message() {
        let (mut a, mut b) = establish_pair(NOW);
        let (wallet, address) = proof_wallet(0x31);
        let now = NOW + 10;
        let body = proof_payload(
            &a.key,
            &b.key,
            &address,
            [0x44; 16],
            now,
            now + 3_600,
            &wallet,
        );
        let sent = a.engine.send_proof(&b.key, body, now).unwrap();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].to_node_id, b.overlay_hex);
        let (replies, events) = b.recv(&a.overlay_hex, sent, now);
        assert!(replies.is_empty());
        assert_eq!(
            events,
            vec![ChatEvent::AddressProof {
                contact_signing_key: a.key.clone(),
                address: address.clone(),
                verified_at: now,
            }]
        );
        assert!(messages(&a, &b.key).is_empty());
        assert!(messages(&b, &a.key).is_empty());
        let view = b
            .engine
            .profile(now)
            .unwrap()
            .contacts
            .into_iter()
            .find(|contact| contact.signing_key == a.key)
            .unwrap();
        assert_eq!(view.verified_address.as_deref(), Some(address.as_str()));
        assert_eq!(view.verified_at, Some(now));
    }

    #[test]
    fn replayed_address_proof_is_ignored_without_event_or_state_change() {
        let (mut a, mut b) = establish_pair(NOW);
        let (wallet, address) = proof_wallet(0x35);
        let now = NOW + 10;
        let body = proof_payload(
            &a.key,
            &b.key,
            &address,
            [0x48; 16],
            now,
            now + 3_600,
            &wallet,
        );
        let sent = a.engine.send_proof(&b.key, body.clone(), now).unwrap();
        let (replies, events) = b.recv(&a.overlay_hex, sent, now);
        assert!(replies.is_empty());
        assert_eq!(events.len(), 1);

        a.restart();
        let replay_at = now + 5;
        let handshake = a.engine.send_proof(&b.key, body, replay_at).unwrap();
        let (reply, _) = b.recv(&a.overlay_hex, handshake, replay_at);
        let (flushed, _) = a.recv(&b.overlay_hex, reply, replay_at);
        let (_, replay_events) = b.recv(&a.overlay_hex, flushed, replay_at);
        assert!(replay_events.is_empty());

        let view = b
            .engine
            .profile(replay_at)
            .unwrap()
            .contacts
            .into_iter()
            .find(|contact| contact.signing_key == a.key)
            .unwrap();
        assert_eq!(view.verified_address.as_deref(), Some(address.as_str()));
        assert_eq!(view.verified_at, Some(now));
        let store = ChatStore::new(b.dir.path(), ChatNetwork::Testnet, &b.secrets).unwrap();
        let state = store.load(replay_at).unwrap();
        assert_eq!(state.seen_proofs.len(), 1);
    }

    #[test]
    fn invalid_and_unaccepted_address_proofs_are_dropped_silently() {
        let (mut a, mut b) = establish_pair(NOW);
        let (wallet, address) = proof_wallet(0x32);
        let now = NOW + 10;
        let body = proof_payload(
            &a.key,
            &b.key,
            &address,
            [0x55; 16],
            now,
            now + 3_600,
            &wallet,
        );

        let mut tampered_json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        let signature = tampered_json["signature_b64"].as_str().unwrap();
        let mut chars: Vec<char> = signature.chars().collect();
        chars[0] = if chars[0] == 'A' { 'B' } else { 'A' };
        tampered_json["signature_b64"] = serde_json::Value::String(chars.into_iter().collect());
        let tampered = serde_json::to_vec(&tampered_json).unwrap();
        let sent = a.engine.send_proof(&b.key, tampered, now).unwrap();
        let (_, events) = b.recv(&a.overlay_hex, sent, now);
        assert!(events.is_empty());

        let expired = proof_payload(&a.key, &b.key, &address, [0x56; 16], now, now + 20, &wallet);
        let sent = a.engine.send_proof(&b.key, expired, now + 30).unwrap();
        let (_, events) = b.recv(&a.overlay_hex, sent, now + 30);
        assert!(events.is_empty());

        let wrong_recipient = proof_payload(
            &a.key,
            &Node::new(0x77, [0x77; 32], NOW).key,
            &address,
            [0x57; 16],
            now,
            now + 3_600,
            &wallet,
        );
        let sent = a.engine.send_proof(&b.key, wrong_recipient, now).unwrap();
        let (_, events) = b.recv(&a.overlay_hex, sent, now);
        assert!(events.is_empty());

        let view = b
            .engine
            .profile(now)
            .unwrap()
            .contacts
            .into_iter()
            .find(|contact| contact.signing_key == a.key)
            .unwrap();
        assert_eq!(view.verified_address, None);
        assert_eq!(view.verified_at, None);

        let mut x = Node::new(0x11, [0xa1; 32], NOW + 40);
        let mut y = Node::new(0x55, [0xb2; 32], NOW + 40);
        x.engine
            .import_contact(&y.qr, Some("Bob"), false, NOW + 41)
            .unwrap();
        let request = x.engine.request_contact(&y.key, NOW + 42).unwrap();
        let (reply, _) = y.recv(&x.overlay_hex, request, NOW + 42);
        let (_, _) = x.recv(&y.overlay_hex, reply, NOW + 42);
        let unaccepted = proof_payload(
            &x.key,
            &y.key,
            &address,
            [0x58; 16],
            NOW + 43,
            NOW + 3_643,
            &wallet,
        );
        assert!(x
            .engine
            .send_proof(&y.key, unaccepted.clone(), NOW + 43)
            .is_err());
        let x_overlay = x.overlay;
        let y_overlay = y.overlay;
        let sid = session_id_for(&mut x, y_overlay, NOW + 43);
        let raw = seal_raw(
            &mut x,
            sid,
            TransportKind::Proof,
            [0x66; 16],
            NOW + 43,
            x_overlay,
            y_overlay,
            sid,
            unaccepted,
            0,
            1,
        );
        let out = y.recv_raw(&x.overlay_hex, &raw, NOW + 43);
        assert!(out.datagrams.is_empty());
        assert!(out.events.is_empty());
        let view = y
            .engine
            .profile(NOW + 43)
            .unwrap()
            .contacts
            .into_iter()
            .find(|contact| contact.signing_key == x.key)
            .unwrap();
        assert_eq!(view.verified_address, None);
    }

    #[test]
    fn send_proof_without_session_starts_handshake_and_flushes() {
        let (mut a, mut b) = establish_pair(NOW);
        let (wallet, address) = proof_wallet(0x33);
        let start = NOW + 10;
        let body = proof_payload(
            &a.key,
            &b.key,
            &address,
            [0x45; 16],
            start,
            start + 3_600,
            &wallet,
        );
        a.restart();
        let handshake = a.engine.send_proof(&b.key, body, start).unwrap();
        assert_eq!(handshake.len(), 1);
        assert_eq!(a.engine.stats().pending_handshakes, 1);
        assert!(messages(&a, &b.key).is_empty());
        let (reply, _) = b.recv(&a.overlay_hex, handshake, start);
        assert_eq!(reply.len(), 1);
        let (flushed, events) = a.recv(&b.overlay_hex, reply, start);
        assert!(events.is_empty());
        assert_eq!(flushed.len(), 1);
        assert_eq!(flushed[0].to_node_id, b.overlay_hex);
        let (b_replies, b_events) = b.recv(&a.overlay_hex, flushed, start);
        assert!(b_replies.is_empty());
        assert_eq!(
            b_events,
            vec![ChatEvent::AddressProof {
                contact_signing_key: a.key.clone(),
                address: address.clone(),
                verified_at: start,
            }]
        );
    }

    #[test]
    fn send_proof_does_not_consume_message_rate_budget() {
        let (mut a, mut b) = establish_pair(NOW);
        let start = NOW + 10;
        for index in 0..MAX_MESSAGES_PER_MINUTE_PER_CONTACT {
            let (_stored, sent) = a
                .engine
                .queue_message(&b.key, &format!("m{index}"), start)
                .unwrap();
            assert_eq!(sent.len(), 1);
        }
        assert!(matches!(
            a.engine.queue_message(&b.key, "over budget", start),
            Err(ChatError::RateLimited)
        ));
        let (wallet, address) = proof_wallet(0x34);
        let body = proof_payload(
            &a.key,
            &b.key,
            &address,
            [0x46; 16],
            start,
            start + 3_600,
            &wallet,
        );
        let sent = a.engine.send_proof(&b.key, body, start).unwrap();
        assert_eq!(sent.len(), 1);
        let (_, events) = b.recv(&a.overlay_hex, sent, start);
        assert_eq!(
            events,
            vec![ChatEvent::AddressProof {
                contact_signing_key: a.key.clone(),
                address,
                verified_at: start,
            }]
        );
    }

    #[test]
    fn muted_contact_suppresses_unread_but_still_stores() {
        let (mut a, mut b) = establish_pair(NOW);
        b.engine.set_muted(&a.key, true, NOW + 5).unwrap();
        let (_stored, sent) = a.engine.queue_message(&b.key, "quiet", NOW + 10).unwrap();
        let (acks, events) = b.recv(&a.overlay_hex, sent, NOW + 10);
        assert!(events.is_empty());
        assert_eq!(acks.len(), 1);
        assert_eq!(messages(&b, &a.key).len(), 1);
        let _ = a.recv(&b.overlay_hex, acks, NOW + 10);
        assert_eq!(messages(&a, &b.key)[0].state, DeliveryState::Delivered);
    }

    #[test]
    fn disable_clears_sessions_and_pending_work() {
        let (mut a, mut b) = establish_pair(NOW);
        assert!(a.engine.stats().sessions > 0);
        assert!(b.engine.stats().sessions > 0);
        a.engine.disable(NOW + 10).unwrap();
        assert_eq!(a.engine.stats().sessions, 0);
        assert_eq!(a.engine.stats().pending_handshakes, 0);
        assert_eq!(a.engine.stats().pending_controls, 0);
        assert!(a.engine.profile(NOW + 10).is_err());
        assert!(b
            .recv_raw(&a.overlay_hex, &[0u8; 16], NOW + 10)
            .datagrams
            .is_empty());
    }

    #[test]
    fn rate_budgets_drop_floods_and_reject_excess_requests() {
        // Per-peer handshake attempts: 10 allowed, the 11th is dropped even as a cached retry.
        let mut handshake_node = Node::new(0x55, [0xb2; 32], NOW);
        let (carol_secrets, carol_overlay) = unique_actor(100);
        let carol_hex = hex::encode(carol_overlay);
        let handshake = raw_handshake_message(
            &carol_secrets,
            carol_overlay,
            handshake_node.noise_key,
            handshake_node.overlay,
            [0x01; 16],
            Some(handshake_node.token),
            NOW + 1,
        );
        for attempt in 0..MAX_HANDSHAKES_PER_MINUTE_PER_PEER {
            let out = handshake_node.recv_raw(&carol_hex, &handshake, NOW + 1);
            assert_eq!(out.datagrams.len(), 1, "attempt {attempt}");
        }
        let out = handshake_node.recv_raw(&carol_hex, &handshake, NOW + 1);
        assert!(out.datagrams.is_empty());
        assert!(out.events.is_empty());

        // Per-peer frame budget: 240 accepted frames exhaust the window; the next valid frame drops.
        let (mut a, mut b) = establish_pair(NOW);
        let a_overlay = a.overlay;
        let b_overlay = b.overlay;
        let flood_at = NOW + 70;
        let junk = vec![0u8; 64];
        junk_flood(
            &mut b,
            &a.overlay_hex,
            &junk,
            MAX_FRAMES_PER_MINUTE_PER_PEER,
            flood_at,
        );
        let sid = session_id_for(&mut a, b_overlay, flood_at);
        let blocked = seal_raw(
            &mut a,
            sid,
            TransportKind::Message,
            [0x11; 16],
            flood_at,
            a_overlay,
            b_overlay,
            sid,
            b"frame blocked".to_vec(),
            0,
            1,
        );
        let out = b.recv_raw(&a.overlay_hex, &blocked, flood_at);
        assert!(out.datagrams.is_empty());
        assert!(out.events.is_empty());
        assert!(messages(&b, &a.key).is_empty());
        let reset_frame = seal_raw(
            &mut a,
            sid,
            TransportKind::Message,
            [0x12; 16],
            flood_at + 60,
            a_overlay,
            b_overlay,
            sid,
            b"after frame reset".to_vec(),
            0,
            1,
        );
        let out = b.recv_raw(&a.overlay_hex, &reset_frame, flood_at + 60);
        assert_eq!(out.datagrams.len(), 1);
        assert_eq!(out.events.len(), 1);
        assert_eq!(messages(&b, &a.key).len(), 1);

        // Per-peer byte budget: 231*1131 + 800 bytes exhausts 256 KiB below the frame cap.
        let (mut a, mut b) = establish_pair(NOW);
        let a_overlay = a.overlay;
        let b_overlay = b.overlay;
        let flood_at = NOW + 70;
        let sid = session_id_for(&mut a, b_overlay, flood_at);
        let large = vec![0u8; 1131];
        junk_flood(&mut b, &a.overlay_hex, &large, 231, flood_at);
        let padding = vec![0u8; 800];
        junk_flood(&mut b, &a.overlay_hex, &padding, 1, flood_at);
        let blocked = seal_raw(
            &mut a,
            sid,
            TransportKind::Message,
            [0x21; 16],
            flood_at,
            a_overlay,
            b_overlay,
            sid,
            b"byte blocked".to_vec(),
            0,
            1,
        );
        let out = b.recv_raw(&a.overlay_hex, &blocked, flood_at);
        assert!(out.datagrams.is_empty());
        assert!(out.events.is_empty());
        assert!(messages(&b, &a.key).is_empty());
        let reset_frame = seal_raw(
            &mut a,
            sid,
            TransportKind::Message,
            [0x22; 16],
            flood_at + 60,
            a_overlay,
            b_overlay,
            sid,
            b"after byte reset".to_vec(),
            0,
            1,
        );
        let out = b.recv_raw(&a.overlay_hex, &reset_frame, flood_at + 60);
        assert_eq!(out.events.len(), 1);
        assert_eq!(messages(&b, &a.key).len(), 1);

        // Global frame budget: 2000 accepted frames across peers; the next valid frame drops.
        let (mut a, mut b) = establish_pair(NOW);
        let a_overlay = a.overlay;
        let b_overlay = b.overlay;
        let flood_at = NOW + 70;
        let small = vec![0u8; 16];
        for peer in 0..8u32 {
            junk_flood(
                &mut b,
                &dummy_peer_hex(peer),
                &small,
                MAX_FRAMES_PER_MINUTE_PER_PEER,
                flood_at,
            );
        }
        junk_flood(&mut b, &dummy_peer_hex(8), &small, 80, flood_at);
        let sid = session_id_for(&mut a, b_overlay, flood_at);
        let blocked = seal_raw(
            &mut a,
            sid,
            TransportKind::Message,
            [0x31; 16],
            flood_at,
            a_overlay,
            b_overlay,
            sid,
            b"global frame blocked".to_vec(),
            0,
            1,
        );
        let out = b.recv_raw(&a.overlay_hex, &blocked, flood_at);
        assert!(out.datagrams.is_empty());
        assert!(out.events.is_empty());
        assert!(messages(&b, &a.key).is_empty());
        let reset_frame = seal_raw(
            &mut a,
            sid,
            TransportKind::Message,
            [0x32; 16],
            flood_at + 60,
            a_overlay,
            b_overlay,
            sid,
            b"after global frame reset".to_vec(),
            0,
            1,
        );
        let out = b.recv_raw(&a.overlay_hex, &reset_frame, flood_at + 60);
        assert_eq!(out.events.len(), 1);
        assert_eq!(messages(&b, &a.key).len(), 1);

        // Global byte budget: 16 peers * 2 * 128 KiB fills 4 MiB exactly.
        let (mut a, mut b) = establish_pair(NOW);
        let a_overlay = a.overlay;
        let b_overlay = b.overlay;
        let flood_at = NOW + 70;
        let big = vec![0u8; 131_072];
        for peer in 0..16u32 {
            junk_flood(&mut b, &dummy_peer_hex(peer + 100), &big, 2, flood_at);
        }
        let sid = session_id_for(&mut a, b_overlay, flood_at);
        let blocked = seal_raw(
            &mut a,
            sid,
            TransportKind::Message,
            [0x41; 16],
            flood_at,
            a_overlay,
            b_overlay,
            sid,
            b"global byte blocked".to_vec(),
            0,
            1,
        );
        let out = b.recv_raw(&a.overlay_hex, &blocked, flood_at);
        assert!(out.datagrams.is_empty());
        assert!(out.events.is_empty());
        assert!(messages(&b, &a.key).is_empty());
        let reset_frame = seal_raw(
            &mut a,
            sid,
            TransportKind::Message,
            [0x42; 16],
            flood_at + 60,
            a_overlay,
            b_overlay,
            sid,
            b"after global byte reset".to_vec(),
            0,
            1,
        );
        let out = b.recv_raw(&a.overlay_hex, &reset_frame, flood_at + 60);
        assert_eq!(out.events.len(), 1);
        assert_eq!(messages(&b, &a.key).len(), 1);

        // 51st pending request at engine level: invite rotates per requester, 51st gets no reply.
        let mut pending = Node::new(0x55, [0xb2; 32], NOW);
        let request_now = NOW + 1;
        for index in 0..MAX_PENDING_REQUESTS as u32 {
            let token = if index == 0 {
                pending.token
            } else {
                let profile = pending.engine.rotate_invitation(request_now).unwrap();
                parse_contact_qr(
                    profile.qr.as_deref().unwrap(),
                    request_now,
                    ChatNetwork::Testnet,
                )
                .unwrap()
                .invitation
            };
            let (secrets, overlay) = unique_actor(index + 200);
            let mut session_id = [0xF1u8; 16];
            session_id[..4].copy_from_slice(&index.to_be_bytes());
            let message = raw_handshake_message(
                &secrets,
                overlay,
                pending.noise_key,
                pending.overlay,
                session_id,
                Some(token),
                request_now,
            );
            let out = pending.recv_raw(&hex::encode(overlay), &message, request_now);
            assert_eq!(out.datagrams.len(), 1, "request {index}");
        }
        assert_eq!(
            pending.engine.profile(request_now).unwrap().contacts.len(),
            MAX_PENDING_REQUESTS
        );
        let rotated = pending.engine.rotate_invitation(request_now).unwrap();
        let rejected_token = parse_contact_qr(
            rotated.qr.as_deref().unwrap(),
            request_now,
            ChatNetwork::Testnet,
        )
        .unwrap()
        .invitation;
        let (extra_secrets, extra_overlay) = unique_actor(999);
        let rejected = raw_handshake_message(
            &extra_secrets,
            extra_overlay,
            pending.noise_key,
            pending.overlay,
            [0x99; 16],
            Some(rejected_token),
            request_now,
        );
        let out = pending.recv_raw(&hex::encode(extra_overlay), &rejected, request_now);
        assert!(out.datagrams.is_empty());
        assert_eq!(
            pending.engine.profile(request_now).unwrap().contacts.len(),
            MAX_PENDING_REQUESTS
        );

        // 31st new message in a minute: outgoing rejected, incoming dropped without Ack/store.
        let (mut a, mut b) = establish_pair(NOW);
        let start = NOW + 10;
        for index in 0..MAX_MESSAGES_PER_MINUTE_PER_CONTACT {
            let (_stored, sent) = a
                .engine
                .queue_message(&b.key, &format!("m{index}"), start)
                .unwrap();
            let (acks, events) = b.recv(&a.overlay_hex, sent, start);
            assert_eq!(acks.len(), 1);
            assert_eq!(events.len(), 1);
        }
        assert_eq!(
            messages(&b, &a.key).len(),
            MAX_MESSAGES_PER_MINUTE_PER_CONTACT
        );
        assert!(matches!(
            a.engine.queue_message(&b.key, "m30", start),
            Err(ChatError::RateLimited)
        ));
        let a_overlay = a.overlay;
        let b_overlay = b.overlay;
        let sid = session_id_for(&mut a, b_overlay, start);
        let raw_message = seal_raw(
            &mut a,
            sid,
            TransportKind::Message,
            [0xEE; 16],
            start,
            a_overlay,
            b_overlay,
            sid,
            b"raw31".to_vec(),
            0,
            1,
        );
        let out = b.recv_raw(&a.overlay_hex, &raw_message, start);
        assert!(out.datagrams.is_empty());
        assert!(out.events.is_empty());
        assert_eq!(
            messages(&b, &a.key).len(),
            MAX_MESSAGES_PER_MINUTE_PER_CONTACT
        );
        let (_stored, sent) = a
            .engine
            .queue_message(&b.key, "after minute", start + 60)
            .unwrap();
        let (acks, events) = b.recv(&a.overlay_hex, sent, start + 60);
        assert_eq!(acks.len(), 1);
        assert_eq!(events.len(), 1);
    }

    fn torrent_thread() -> ThreadRef {
        ThreadRef::Torrent {
            info_hash: "ab".repeat(20),
            name: Some("Linux ISO".into()),
        }
    }

    fn torrent_magnet() -> MagnetCard {
        let info_hash = "ab".repeat(20);
        MagnetCard {
            info_hash: info_hash.clone(),
            name: "Linux ISO".into(),
            total_size: Some(1234),
            magnet: format!("magnet:?xt=urn:btih:{info_hash}&dn=Linux%20ISO"),
        }
    }

    #[test]
    fn structured_magnet_card_round_trips_with_ack_and_event() {
        let (mut a, mut b) = establish_pair(NOW);
        let thread = torrent_thread();
        let card = torrent_magnet();
        let (stored, sent) = a
            .engine
            .queue_structured_message(
                &b.key,
                "magnet for you",
                Some(thread.clone()),
                Some(card.clone()),
                NOW + 10,
            )
            .unwrap();
        assert_eq!(stored.body, "magnet for you");
        assert_eq!(stored.thread, Some(thread.clone()));
        assert_eq!(stored.magnet, Some(card.clone()));

        let (acks, events) = b.recv(&a.overlay_hex, sent, NOW + 10);
        assert_eq!(
            events,
            vec![ChatEvent::Unread {
                contact_signing_key: a.key.clone()
            }]
        );
        assert_eq!(acks.len(), 1);
        let received = messages(&b, &a.key);
        assert_eq!(received.len(), 1);
        assert_eq!(received[0].body, "magnet for you");
        assert_eq!(received[0].thread, Some(thread));
        assert_eq!(received[0].magnet, Some(card));

        let (_, events) = a.recv(&b.overlay_hex, acks, NOW + 10);
        assert!(events.is_empty());
        let sent = messages(&a, &b.key);
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].state, DeliveryState::Delivered);
    }

    #[test]
    fn structured_message_retries_and_restarts_from_stored_fields() {
        let (mut a, mut b) = establish_pair(NOW);
        let thread = torrent_thread();
        let card = torrent_magnet();
        let start = NOW + 10;
        let (_, sent) = a
            .engine
            .queue_structured_message(
                &b.key,
                "magnet for you",
                Some(thread.clone()),
                Some(card.clone()),
                start,
            )
            .unwrap();
        let (acks, events) = b.recv(&a.overlay_hex, sent, start);
        assert_eq!(events.len(), 1);
        assert_eq!(acks.len(), 1);
        drop(acks);
        for offset in [1u64, 3, 7, 15] {
            let _ = a.engine.tick(start + offset).unwrap();
        }
        assert_eq!(messages(&a, &b.key)[0].state, DeliveryState::Unconfirmed);
        assert_eq!(messages(&b, &a.key).len(), 1);

        a.restart();
        let resumed_at = NOW + 30;
        let resumed = a.engine.tick(resumed_at).unwrap();
        assert!(!resumed.datagrams.is_empty());
        let (handshake_reply, _) = b.recv(&a.overlay_hex, resumed.datagrams, resumed_at);
        assert!(!handshake_reply.is_empty());
        let (message_out, _) = a.recv(&b.overlay_hex, handshake_reply, resumed_at);
        assert!(!message_out.is_empty());

        let (reack, duplicate_events) = b.recv(&a.overlay_hex, message_out, resumed_at);
        assert!(duplicate_events.is_empty());
        assert_eq!(reack.len(), 1);
        let received = messages(&b, &a.key);
        assert_eq!(received.len(), 1);
        assert_eq!(received[0].body, "magnet for you");
        assert_eq!(received[0].thread, Some(thread));
        assert_eq!(received[0].magnet, Some(card));

        let (_, _) = a.recv(&b.overlay_hex, reack, resumed_at);
        let sent = messages(&a, &b.key);
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].state, DeliveryState::Delivered);
    }

    #[test]
    fn structured_message_fragments_round_trip_with_same_flags() {
        let (mut a, mut b) = establish_pair(NOW);
        let info_hash = "ab".repeat(20);
        let card = MagnetCard {
            info_hash: info_hash.clone(),
            name: "Long".into(),
            total_size: None,
            magnet: format!("magnet:?xt=urn:btih:{info_hash}&dn={}", "x".repeat(1500)),
        };
        let thread = ThreadRef::Torrent {
            info_hash,
            name: None,
        };
        let text = "a".repeat(2_000);
        let (_stored, sent) = a
            .engine
            .queue_structured_message(
                &b.key,
                &text,
                Some(thread.clone()),
                Some(card.clone()),
                NOW + 10,
            )
            .unwrap();
        assert!(sent.len() >= 3);

        let mut reversed = sent.clone();
        reversed.reverse();
        let mut replies = Vec::new();
        let mut events = Vec::new();
        for datagram in reversed {
            let out = b.recv_raw(&a.overlay_hex, &datagram.payload, NOW + 10);
            replies.extend(out.datagrams);
            events.extend(out.events);
        }
        assert_eq!(events.len(), 1);
        assert_eq!(replies.len(), 1);
        let stored = messages(&b, &a.key);
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].body, text);
        assert_eq!(stored[0].thread, Some(thread));
        assert_eq!(stored[0].magnet, Some(card));
    }

    #[test]
    fn invalid_structured_message_drops_without_ack_or_storage() {
        let (mut a, mut b) = establish_pair(NOW);
        let now = NOW + 10;
        let a_overlay = a.overlay;
        let b_overlay = b.overlay;
        let sid = session_id_for(&mut a, b_overlay, now);
        let info_hash = "ab".repeat(20);

        let bad_json = seal_raw_flags(
            &mut a,
            sid,
            TransportKind::Message,
            [0x01; 16],
            now,
            a_overlay,
            b_overlay,
            sid,
            b"{not json".to_vec(),
            0,
            1,
            FLAG_STRUCTURED,
        );
        let out = b.recv_raw(&a.overlay_hex, &bad_json, now);
        assert!(out.datagrams.is_empty());
        assert!(out.events.is_empty());
        assert!(messages(&b, &a.key).is_empty());

        let unknown_field = serde_json::to_vec(&serde_json::json!({
            "version": 1, "text": "hi",
            "thread": {"kind": "torrent", "info_hash": info_hash},
            "bogus": true,
        }))
        .unwrap();
        let unknown_field = seal_raw_flags(
            &mut a,
            sid,
            TransportKind::Message,
            [0x02; 16],
            now,
            a_overlay,
            b_overlay,
            sid,
            unknown_field,
            0,
            1,
            FLAG_STRUCTURED,
        );
        let out = b.recv_raw(&a.overlay_hex, &unknown_field, now);
        assert!(out.datagrams.is_empty());
        assert!(out.events.is_empty());
        assert!(messages(&b, &a.key).is_empty());

        let other_hash = "cd".repeat(20);
        let mismatch = serde_json::to_vec(&serde_json::json!({
            "version": 1, "text": "hi",
            "thread": {"kind": "torrent", "info_hash": info_hash},
            "magnet": {"info_hash": other_hash, "name": "x", "magnet": format!("magnet:?xt=urn:btih:{other_hash}&dn=x")},
        }))
        .unwrap();
        let mismatch = seal_raw_flags(
            &mut a,
            sid,
            TransportKind::Message,
            [0x03; 16],
            now,
            a_overlay,
            b_overlay,
            sid,
            mismatch,
            0,
            1,
            FLAG_STRUCTURED,
        );
        let out = b.recv_raw(&a.overlay_hex, &mismatch, now);
        assert!(out.datagrams.is_empty());
        assert!(out.events.is_empty());
        assert!(messages(&b, &a.key).is_empty());

        let plain_bytes = seal_raw_flags(
            &mut a,
            sid,
            TransportKind::Message,
            [0x04; 16],
            now,
            a_overlay,
            b_overlay,
            sid,
            b"hello plain".to_vec(),
            0,
            1,
            FLAG_STRUCTURED,
        );
        let out = b.recv_raw(&a.overlay_hex, &plain_bytes, now);
        assert!(out.datagrams.is_empty());
        assert!(out.events.is_empty());
        assert!(messages(&b, &a.key).is_empty());
    }

    #[test]
    fn thread_filter_and_summaries_pass_through_engine() {
        let (mut a, mut b) = establish_pair(NOW);
        let now = NOW + 10;
        let info_hash = "ab".repeat(20);
        let torrent_thread = ThreadRef::Torrent {
            info_hash: info_hash.clone(),
            name: Some("Linux ISO".into()),
        };
        let trade_thread = ThreadRef::Trade {
            reference: "ref-1".into(),
            label: Some("my trade".into()),
        };

        let (_stored, sent) = a.engine.queue_message(&b.key, "main message", now).unwrap();
        let (acks, _) = b.recv(&a.overlay_hex, sent, now);
        a.recv(&b.overlay_hex, acks, now);

        let (_stored, sent) = a
            .engine
            .queue_structured_message(
                &b.key,
                "torrent msg",
                Some(torrent_thread.clone()),
                None,
                now + 1,
            )
            .unwrap();
        let (acks, _) = b.recv(&a.overlay_hex, sent, now + 1);
        a.recv(&b.overlay_hex, acks, now + 1);

        let (_stored, sent) = a
            .engine
            .queue_structured_message(
                &b.key,
                "trade msg",
                Some(trade_thread.clone()),
                None,
                now + 2,
            )
            .unwrap();
        let (acks, _) = b.recv(&a.overlay_hex, sent, now + 2);
        a.recv(&b.overlay_hex, acks, now + 2);

        let all = b
            .engine
            .list_messages(&a.key, 100, None, ThreadFilter::All)
            .unwrap();
        assert_eq!(all.len(), 3);

        let main = b
            .engine
            .list_messages(&a.key, 100, None, ThreadFilter::Main)
            .unwrap();
        assert_eq!(main.len(), 1);
        assert_eq!(main[0].body, "main message");

        let torrent = b
            .engine
            .list_messages(
                &a.key,
                100,
                None,
                ThreadFilter::Thread {
                    thread: ThreadRef::Torrent {
                        info_hash: info_hash.clone(),
                        name: Some("different label".into()),
                    },
                },
            )
            .unwrap();
        assert_eq!(torrent.len(), 1);
        assert_eq!(torrent[0].body, "torrent msg");

        let trade = b
            .engine
            .list_messages(
                &a.key,
                100,
                None,
                ThreadFilter::Thread {
                    thread: trade_thread.clone(),
                },
            )
            .unwrap();
        assert_eq!(trade.len(), 1);
        assert_eq!(trade[0].body, "trade msg");

        let summaries = b.engine.list_threads(&a.key).unwrap();
        assert_eq!(summaries.len(), 2);
        assert_eq!(summaries[0].thread.label(), Some("my trade"));
        assert_eq!(summaries[1].thread.label(), Some("Linux ISO"));
    }

    #[test]
    fn queue_structured_message_rejects_missing_thread_and_magnet() {
        let (mut a, b) = establish_pair(NOW);
        let err = a
            .engine
            .queue_structured_message(&b.key, "plain", None, None, NOW + 10)
            .unwrap_err();
        assert!(matches!(err, ChatError::Serialization(_)));
        assert!(messages(&a, &b.key).is_empty());
    }

    #[test]
    fn rate_limiter_global_handshake_budget_resets() {
        let mut limiter = RateLimiter::default();
        for index in 0..MAX_HANDSHAKES_PER_MINUTE_GLOBAL {
            let mut peer = [0xAAu8; 32];
            peer[..4].copy_from_slice(&(index as u32).to_be_bytes());
            assert!(limiter.allow_handshake(peer, NOW));
        }
        assert!(!limiter.allow_handshake([0xFF; 32], NOW));
        assert!(limiter.allow_handshake([0xFF; 32], NOW + 60));
    }
}
