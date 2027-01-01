/// UDP hole punching for NAT traversal with an authenticated handshake.
///
/// Protocol V2 (hybrid X25519 + ephemeral ML-KEM-768):
///
/// 1. Both nodes discover their external address via STUN (see stun.rs)
/// 2. Both nodes exchange their external endpoints via the rendezvous layer
/// 3. Handshake (4 datagrams on the fast path; 5 when a cookie challenge is
///    required):
///    - COOKIE_V2 (responder → initiator, only under ACK pressure):
///      `[tag | cookie(16)]`. The cookie is a stateless HMAC over the source IP
///      and a rotating epoch, proving return routability before the responder
///      emits its 1281-byte ACK.
///    - PUNCH_V2 (initiator → responder): `[static_i(32) | eph_i(32)]`
///      or `PUNCH_COOKIE_V2`: `[static_i(32) | eph_i(32) | cookie(16)]`
///    - PUNCH_ACK_V2 (responder → initiator):
///      `[eph_r(32) | mlkem_ek_r(1184) | mac1(32)]`
///      where mac1 proves the responder owns `static_r` and binds its
///      ephemeral ML-KEM key:
///      `k1 = DH(static_r_secret, eph_i)`,
///      `mac1 = H("vt-overlay-mac1-v2" || k1 || static_i || eph_i || eph_r || mlkem_ek_r)`
///    - PUNCH_CONFIRM_V2 (initiator → responder):
///      `[static_i | eph_i | mlkem_ct(1088) | mac2(32)]`
///      where mac2 proves the initiator owns `static_i` and binds the KEM
///      ciphertext:
///      `k2 = DH(static_i_secret, eph_r)`,
///      `mac2 = H("vt-overlay-mac2-v2" || k2 || static_i || eph_i || eph_r || mlkem_ct)`
///    - CONFIRM_ACK (responder → initiator): one byte, after the responder
///      promotes the session.
/// 4. Session key = H("sess-v3" || DH(ee) || DH(es) || DH(se) || mlkem_ss).
///
/// Packet tags (1 byte):
///   0x03  DATA             — encrypted application data
///   0x05  PUNCH_V2         — handshake message 1
///   0x06  PUNCH_ACK_V2     — handshake message 2
///   0x07  PUNCH_CONFIRM_V2 — handshake message 3
///   0x08  CONFIRM_ACK      — handshake message 4
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use hmac::{Hmac, Mac};
use rand::rngs::OsRng;
use rand::RngCore;
use sha2::Sha256;
use tokio::net::UdpSocket;
use tokio::sync::{broadcast, Notify, RwLock};
use tokio::time::{sleep, timeout};
use zeroize::Zeroizing;

use crate::crypto::{
    derive_session_key_v2, hash_transcript, initiator_handshake_dhs, mlkem_encapsulate,
    reject_degenerate_dh, responder_handshake_dhs, EphemeralKeypair, MlKemEphemeral, NodeKeypair,
    SharedKey,
};
use crate::endpoint::Endpoint;
use crate::error::{OverlayError, Result};

pub const TAG_DATA: u8 = 0x03;

/// Hybrid X25519 + ML-KEM handshake tags.
pub const TAG_PUNCH_V2: u8 = 0x05;
pub(crate) const TAG_PUNCH_ACK_V2: u8 = 0x06;
pub const TAG_PUNCH_CONFIRM_V2: u8 = 0x07;
pub(crate) const TAG_CONFIRM_ACK: u8 = 0x08;
/// Stateless return-routability challenge.
pub(crate) const TAG_COOKIE_V2: u8 = 0x09;
/// PUNCH_V2 carrying the echoed cookie.
pub(crate) const TAG_PUNCH_COOKIE_V2: u8 = 0x0A;

/// Cookie length (128-bit truncated HMAC).
const COOKIE_LEN: usize = 16;
/// Cookie epoch; current and previous epoch are accepted.
const COOKIE_EPOCH_SECS: u64 = 60;

/// Maximum number of PUNCH retries before giving up.
const MAX_PUNCH_RETRIES: u32 = 10;
/// Delay between PUNCH retries.
const PUNCH_RETRY_INTERVAL: Duration = Duration::from_millis(200);
/// Total timeout for the hole punch handshake.
const PUNCH_TIMEOUT: Duration = Duration::from_secs(5);
/// Maximum number of concurrent hole-punch sessions to prevent memory exhaustion.
const MAX_SESSIONS: usize = 256;
/// Bound concurrent sessions from one address so a single host cannot fill
/// the global session table and eclipse the node.
const MAX_SESSIONS_PER_IP: usize = 8;
/// Session TTL — idle sessions older than this are evicted.
const SESSION_TTL: Duration = Duration::from_secs(3600);
/// Pending (half-open) handshakes awaiting CONFIRM.
const MAX_PENDING_HANDSHAKES: usize = 1024;
/// Pending handshakes expire if CONFIRM does not arrive in time.
const PENDING_TTL: Duration = Duration::from_secs(30);
/// Bound pending handshakes from one source IP.
const MAX_PENDING_PER_IP: usize = 16;
/// Delay between CONFIRM retransmissions.
const CONFIRM_RETRY_INTERVAL: Duration = Duration::from_millis(100);
/// How long the initiator waits for the responder to confirm promotion.
const CONFIRM_ACK_TIMEOUT: Duration = Duration::from_secs(1);
/// When an ACK proves a different static key than the one advertised, keep
/// listening this long for the real peer before declaring a mismatch. This
/// surfaces a poisoned known endpoint in ~1 s instead of the full punch
/// timeout without letting one spoofed datagram evict a candidate.
const MISMATCH_GRACE: Duration = Duration::from_secs(1);

/// PUNCH_ACK_V2 is ~20x the size of the PUNCH_V2 that triggers it, so an
/// unsolicited PUNCH flood turns the responder into a reflector. Legitimate
/// initiators retry at most ten times over two seconds; allow that burst and
/// then require the source to slow down.
const ACK_BURST_PER_IP: f64 = 8.0;
const ACK_REFILL_PER_IP: f64 = 2.0;
/// Fleet-wide ceiling so spoofing many source addresses still cannot make the
/// node emit ACKs without bound.
const ACK_BURST_GLOBAL: f64 = 256.0;
const ACK_REFILL_GLOBAL: f64 = 128.0;
const ACK_BUCKET_IDLE: Duration = Duration::from_secs(300);
const ACK_CLEANUP_INTERVAL: Duration = Duration::from_secs(60);

struct TokenBucket {
    tokens: f64,
    last: tokio::time::Instant,
}

impl TokenBucket {
    fn new(capacity: f64, now: tokio::time::Instant) -> Self {
        Self {
            tokens: capacity,
            last: now,
        }
    }

    fn try_take(&mut self, capacity: f64, refill_per_sec: f64, now: tokio::time::Instant) -> bool {
        let elapsed = now.saturating_duration_since(self.last).as_secs_f64();
        self.tokens = (self.tokens + elapsed * refill_per_sec).min(capacity);
        self.last = now;
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            false
        }
    }
}

/// Token-bucket ACK budget, split per source IP and globally.
struct AckThrottle {
    global: TokenBucket,
    per_ip: HashMap<IpAddr, TokenBucket>,
    last_cleanup: tokio::time::Instant,
}

impl AckThrottle {
    fn new(now: tokio::time::Instant) -> Self {
        Self {
            global: TokenBucket::new(ACK_BURST_GLOBAL, now),
            per_ip: HashMap::new(),
            last_cleanup: now,
        }
    }

    fn allow(&mut self, ip: IpAddr, now: tokio::time::Instant) -> bool {
        if now.saturating_duration_since(self.last_cleanup) >= ACK_CLEANUP_INTERVAL {
            self.per_ip
                .retain(|_, bucket| now.saturating_duration_since(bucket.last) < ACK_BUCKET_IDLE);
            self.last_cleanup = now;
        }
        let per_ip = self
            .per_ip
            .entry(ip)
            .or_insert_with(|| TokenBucket::new(ACK_BURST_PER_IP, now))
            .try_take(ACK_BURST_PER_IP, ACK_REFILL_PER_IP, now);
        per_ip
            && self
                .global
                .try_take(ACK_BURST_GLOBAL, ACK_REFILL_GLOBAL, now)
    }
}

/// Identifies one local connection. Never sent on the wire.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConnectionId(u64);

impl ConnectionId {
    pub fn fresh() -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self(NEXT.fetch_add(1, Ordering::Relaxed))
    }
    #[cfg(feature = "test-util")]
    pub fn raw(self) -> u64 {
        self.0
    }
    #[cfg(feature = "test-util")]
    pub fn from_raw(value: u64) -> Self {
        Self(value)
    }
}

/// A successfully established peer session.
pub struct PeerSession {
    id: ConnectionId,
    pub remote_endpoint: Endpoint,
    pub remote_addr: SocketAddr,
    pub shared_key: SharedKey,
    pub remote_pubkey: [u8; 32],
    pub local_pubkey: [u8; 32],
    pub send_counter: u32,
    /// Highest counter received from the peer (for replay protection).
    pub recv_counter: u32,
    /// When this session was created (for TTL eviction).
    pub created_at: tokio::time::Instant,
}

pub(crate) const MAX_EARLY_PACKETS: usize = 4;
/// IPv4 UDP payload minus the data tag, node ID, counter and authentication tag.
pub const MAX_DATA_PAYLOAD: usize = 65_507 - 1 - 32 - 4 - 16;

struct ConfirmingSession {
    session: PeerSession,
    early: Vec<Vec<u8>>,
    superseded: bool,
    replaces: Option<ConnectionId>,
}

#[derive(Default)]
struct Sessions {
    active: HashMap<String, PeerSession>,
    confirming: HashMap<String, ConfirmingSession>,
    retired: Vec<(String, ConnectionId)>,
}

impl Sessions {
    fn expire(&mut self) {
        self.active.retain(|id, s| {
            if s.created_at.elapsed() < SESSION_TTL {
                return true;
            }
            self.retired.push((id.clone(), s.id));
            false
        });
    }

    fn admit(&mut self, node_id: &str, addr: SocketAddr) -> Result<()> {
        self.expire();
        if self
            .active
            .iter()
            .filter(|(id, s)| id.as_str() != node_id && s.remote_addr.ip() == addr.ip())
            .count()
            >= MAX_SESSIONS_PER_IP
        {
            return Err(OverlayError::HolePunch(
                "too many hole-punch sessions from this address".into(),
            ));
        }
        if !self.active.contains_key(node_id) && self.active.len() >= MAX_SESSIONS {
            if let Some((oldest, id)) = self
                .active
                .iter()
                .min_by_key(|(_, s)| s.created_at)
                .map(|(k, s)| (k.clone(), s.id))
            {
                self.active.remove(&oldest);
                self.retired.push((oldest, id));
            }
        }
        Ok(())
    }
}

/// Owns the provisional session across confirmation, including cancellation by the caller.
pub(crate) struct Dial<'a> {
    puncher: &'a HolePuncher,
    node_id: Option<String>,
}

impl Dial<'_> {
    pub(crate) async fn activate(
        mut self,
        publish: impl FnOnce(ConnectionId, Vec<Vec<u8>>),
    ) -> Result<()> {
        let mut inbound = self.puncher.pending.write().await;
        let mut sessions = self.puncher.sessions.lock().unwrap();
        let id = self.node_id.as_ref().unwrap();
        let candidate = &sessions.confirming[id];
        if candidate.superseded {
            return Err(OverlayError::HolePunch("dial superseded".into()));
        }
        let addr = candidate.session.remote_addr;
        sessions.admit(id, addr)?;
        let id = self.node_id.take().unwrap();
        let pending = sessions.confirming.remove(&id).unwrap();
        // Crossed confirmations were arbitrated before promotion. Neither
        // endpoint may promote a leftover request over the agreed session.
        inbound.retain(|(remote, _), _| *remote != pending.session.remote_pubkey);
        let connection = pending.session.id;
        sessions.active.insert(id, pending.session);
        // A later packet cannot overtake registration and staged packets.
        publish(connection, pending.early);
        Ok(())
    }
}

impl Drop for Dial<'_> {
    fn drop(&mut self) {
        if let Some(id) = &self.node_id {
            let mut sessions = self.puncher.sessions.lock().unwrap();
            if let Some(dial) = sessions.confirming.remove(id) {
                if !dial.superseded
                    && dial
                        .replaces
                        .is_some_and(|old| sessions.active.get(id).is_some_and(|s| s.id == old))
                {
                    let previous = sessions.active.remove(id).unwrap();
                    sessions.retired.push((id.clone(), previous.id));
                    self.puncher.retired.notify_one();
                }
            }
        }
    }
}

/// A half-open handshake on the responder side: ACK sent, waiting for the
/// initiator's CONFIRM before promoting to a full session.
struct PendingHandshake {
    peer_eph: [u8; 32],
    responder_eph: [u8; 32],
    dh_ee: Zeroizing<[u8; 32]>,
    dh_es: Zeroizing<[u8; 32]>,
    dh_se: Zeroizing<[u8; 32]>,
    mlkem_seed: Zeroizing<[u8; 64]>,
    ack: Vec<u8>,
    peer_addr: SocketAddr,
    created_at: tokio::time::Instant,
}

type PendingKey = ([u8; 32], [u8; 32]);
/// `(responder_static, responder_eph, mlkem_ek, dh_ee, dh_es, dh_se)`.
type AckKeys = ([u8; 32], [u8; 32], Vec<u8>, [u8; 32], [u8; 32], [u8; 32]);

/// The hole punch engine.
pub struct HolePuncher {
    socket: Arc<UdpSocket>,
    local_keypair: NodeKeypair,
    // Cancellation must invalidate the exact previous session synchronously in Drop.
    sessions: Mutex<Sessions>,
    pub(crate) retired: Notify,
    /// Half-open handshakes keyed by (initiator static, initiator ephemeral).
    pending: Arc<RwLock<HashMap<PendingKey, PendingHandshake>>>,
    /// Every datagram the receive loop sees is fanned out here so punch
    /// attempts can await replies without racing the central loop on the
    /// socket (tokio delivers each datagram to exactly one recv()).
    inbound_tx: broadcast::Sender<(Vec<u8>, SocketAddr)>,
    /// Reflected-ACK budget for PUNCH floods.
    ack_throttle: std::sync::Mutex<AckThrottle>,
    /// Per-process secret for stateless return-routability cookies.
    cookie_secret: Zeroizing<[u8; 32]>,
}

impl HolePuncher {
    pub fn new(socket: Arc<UdpSocket>, local_keypair: NodeKeypair) -> Self {
        let (inbound_tx, _) = broadcast::channel(256);
        let mut cookie_secret = [0u8; 32];
        OsRng.fill_bytes(&mut cookie_secret);
        Self {
            socket,
            local_keypair,
            sessions: Mutex::default(),
            retired: Notify::new(),
            pending: Arc::new(RwLock::new(HashMap::new())),
            inbound_tx,
            ack_throttle: std::sync::Mutex::new(AckThrottle::new(tokio::time::Instant::now())),
            cookie_secret: Zeroizing::new(cookie_secret),
        }
    }

    fn allow_ack(&self, ip: IpAddr) -> bool {
        self.ack_throttle
            .lock()
            .map(|mut throttle| throttle.allow(ip, tokio::time::Instant::now()))
            .unwrap_or(false)
    }

    fn cookie_for(&self, ip: IpAddr, epoch: u64) -> [u8; COOKIE_LEN] {
        let mut mac = Hmac::<Sha256>::new_from_slice(&self.cookie_secret[..])
            .expect("HMAC accepts any key length");
        mac.update(b"vt-overlay-cookie-v1");
        match ip {
            IpAddr::V4(v4) => {
                mac.update(&[4]);
                mac.update(&v4.octets());
            }
            IpAddr::V6(v6) => {
                mac.update(&[6]);
                mac.update(&v6.octets());
            }
        }
        mac.update(&epoch.to_le_bytes());
        let tag = mac.finalize().into_bytes();
        let mut cookie = [0u8; COOKIE_LEN];
        cookie.copy_from_slice(&tag[..COOKIE_LEN]);
        cookie
    }

    fn verify_cookie(&self, ip: IpAddr, cookie: &[u8; COOKIE_LEN]) -> bool {
        let epoch = now_epoch();
        [epoch, epoch.saturating_sub(1)]
            .into_iter()
            .any(|candidate| constant_time_eq(cookie, &self.cookie_for(ip, candidate)))
    }

    async fn send_cookie(&self, from: SocketAddr) -> Result<()> {
        let cookie = self.cookie_for(from.ip(), now_epoch());
        let mut pkt = Vec::with_capacity(1 + COOKIE_LEN);
        pkt.push(TAG_COOKIE_V2);
        pkt.extend_from_slice(&cookie);
        self.socket
            .send_to(&pkt, from)
            .await
            .map_err(OverlayError::Io)?;
        Ok(())
    }

    /// Feed a received datagram into the fan-out channel. Called by the
    /// overlay receive loop for EVERY packet so concurrent punches observe
    /// their replies without calling recv_from on the shared socket.
    pub fn ingest(&self, data: &[u8], from: SocketAddr) {
        let _ = self.inbound_tx.send((data.to_vec(), from));
    }

    fn subscribe(&self) -> broadcast::Receiver<(Vec<u8>, SocketAddr)> {
        self.inbound_tx.subscribe()
    }

    /// Initiate a hole punch to a remote endpoint.
    ///
    /// Sends PUNCH packets repeatedly until an authenticated PUNCH_ACK is
    /// received, then sends PUNCH_CONFIRM. Returns once the session is fully
    /// established and mutually authenticated.
    pub async fn punch(&self, remote: &Endpoint) -> Result<()> {
        self.dial(remote).await?.activate(|_, _| {}).await
    }

    pub(crate) async fn dial(&self, remote: &Endpoint) -> Result<Dial<'_>> {
        let attempt = ConnectionId::fresh();
        let candidates = remote.candidates();

        // Try each candidate address (LAN first, then external)
        let mut mismatch = false;
        for addr in &candidates {
            match self.punch_addr(remote, *addr, attempt).await {
                Ok(dial) => {
                    tracing::info!(
                        "Hole punch succeeded to {} via {}",
                        &remote.node_id[..remote.node_id.len().min(8)],
                        addr
                    );
                    return Ok(dial);
                }
                Err(OverlayError::StaticKeyMismatch) => {
                    mismatch = true;
                    tracing::debug!("Hole punch to {} failed: static key mismatch", addr);
                }
                Err(e) => {
                    tracing::debug!("Hole punch to {} failed: {}", addr, e);
                }
            }
        }

        if mismatch {
            return Err(OverlayError::StaticKeyMismatch);
        }
        Err(OverlayError::HolePunch(format!(
            "all candidates failed for {}",
            &remote.node_id[..remote.node_id.len().min(8)]
        )))
    }

    fn mac1_v2(
        dh_es: &[u8; 32],
        initiator_static: &[u8; 32],
        initiator_eph: &[u8; 32],
        responder_eph: &[u8; 32],
        responder_static: &[u8; 32],
        mlkem_ek: &[u8],
    ) -> [u8; 32] {
        hash_transcript(
            &[b"vt-overlay-mac1-v2"],
            &[
                dh_es,
                initiator_static,
                initiator_eph,
                responder_eph,
                responder_static,
                mlkem_ek,
            ],
        )
    }

    fn mac2_v2(
        dh_se: &[u8; 32],
        initiator_static: &[u8; 32],
        initiator_eph: &[u8; 32],
        responder_eph: &[u8; 32],
        mlkem_ct: &[u8],
    ) -> [u8; 32] {
        hash_transcript(
            &[b"vt-overlay-mac2-v2"],
            &[
                dh_se,
                initiator_static,
                initiator_eph,
                responder_eph,
                mlkem_ct,
            ],
        )
    }

    /// Punch a known endpoint, verifying its advertised static key.
    async fn punch_addr(
        &self,
        remote: &Endpoint,
        addr: SocketAddr,
        attempt: ConnectionId,
    ) -> Result<Dial<'_>> {
        let remote_pubkey_bytes =
            hex::decode(&remote.node_id).map_err(|e| OverlayError::Crypto(e.to_string()))?;
        if remote_pubkey_bytes.len() != 32 {
            return Err(OverlayError::Crypto("invalid remote node ID length".into()));
        }
        let remote_static: [u8; 32] = remote_pubkey_bytes.try_into().unwrap();
        self.punch_inner(Some(&remote_static), Some(remote), addr, attempt)
            .await
            .map(|(_, dial)| dial)
    }

    /// Punch an address with no known node ID (for a DHT candidate). The ACK's
    /// static key is verified by mac1 and becomes the node ID.
    pub async fn punch_candidate(&self, addr: SocketAddr) -> Result<Endpoint> {
        let (endpoint, dial) = self.dial_candidate(addr).await?;
        dial.activate(|_, _| {}).await?;
        Ok(endpoint)
    }

    pub(crate) async fn dial_candidate(&self, addr: SocketAddr) -> Result<(Endpoint, Dial<'_>)> {
        self.punch_inner(None, None, addr, ConnectionId::fresh())
            .await
    }

    async fn punch_inner(
        &self,
        expected_static: Option<&[u8; 32]>,
        expected_endpoint: Option<&Endpoint>,
        addr: SocketAddr,
        attempt: ConnectionId,
    ) -> Result<(Endpoint, Dial<'_>)> {
        let eph = EphemeralKeypair::generate();
        let eph_pub = eph.public_bytes();
        let local_pub = *self.local_keypair.public.as_bytes();

        // PUNCH_V2: [tag | static_i(32) | eph_i(32)]
        let mut punch_pkt = Vec::with_capacity(65);
        punch_pkt.push(TAG_PUNCH_V2);
        punch_pkt.extend_from_slice(&local_pub);
        punch_pkt.extend_from_slice(&eph_pub);

        // Send the first PUNCH immediately, then retry on an interval. A
        // responder under ACK pressure replies with a small cookie challenge;
        // the next packet echoes it to prove return routability before the
        // 1281-byte ACK is emitted.
        let mut rx = self.subscribe();
        let _ = self.socket.send_to(&punch_pkt, addr).await;
        let mut send_tick = tokio::time::interval_at(
            tokio::time::Instant::now() + PUNCH_RETRY_INTERVAL,
            PUNCH_RETRY_INTERVAL,
        );
        send_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut sends = 1u32;
        let mut cookie: Option<[u8; COOKIE_LEN]> = None;

        // Wait for an authenticated ACK via the fan-out channel (never read
        // the shared socket directly — that races the central receive loop).
        let mut saw_wrong_static = false;
        let overall_deadline = tokio::time::Instant::now() + PUNCH_TIMEOUT;
        let mut mismatch_deadline: Option<tokio::time::Instant> = None;
        let ack_result: Result<AckKeys> = loop {
            let now = tokio::time::Instant::now();
            let wait_until = mismatch_deadline
                .unwrap_or(overall_deadline)
                .min(overall_deadline);
            if now >= wait_until {
                break Err(if saw_wrong_static {
                    OverlayError::StaticKeyMismatch
                } else {
                    OverlayError::Timeout
                });
            }
            tokio::select! {
                _ = send_tick.tick() => {
                    if sends >= MAX_PUNCH_RETRIES {
                        continue;
                    }
                    let pkt = match cookie {
                        Some(c) => {
                            let mut pkt = Vec::with_capacity(65 + COOKIE_LEN);
                            pkt.push(TAG_PUNCH_COOKIE_V2);
                            pkt.extend_from_slice(&local_pub);
                            pkt.extend_from_slice(&eph_pub);
                            pkt.extend_from_slice(&c);
                            pkt
                        }
                        None => punch_pkt.clone(),
                    };
                    let _ = self.socket.send_to(&pkt, addr).await;
                    sends += 1;
                }
                result = timeout(wait_until - now, rx.recv()) => {
                    match result {
                        Err(_) => {
                            break Err(if saw_wrong_static {
                                OverlayError::StaticKeyMismatch
                            } else {
                                OverlayError::Timeout
                            });
                        }
                        Ok(Err(broadcast::error::RecvError::Lagged(_))) => continue,
                        Ok(Err(broadcast::error::RecvError::Closed)) => {
                            break Err(OverlayError::HolePunch("packet channel closed".into()));
                        }
                        Ok(Ok((data, from))) => {
                            if from != addr {
                                continue;
                            }
                            if data.len() == 1 + COOKIE_LEN && data[0] == TAG_COOKIE_V2 {
                                let mut challenged = [0u8; COOKIE_LEN];
                                challenged.copy_from_slice(&data[1..]);
                                if cookie.as_ref() != Some(&challenged) {
                                    cookie = Some(challenged);
                                    let mut pkt = Vec::with_capacity(65 + COOKIE_LEN);
                                    pkt.push(TAG_PUNCH_COOKIE_V2);
                                    pkt.extend_from_slice(&local_pub);
                                    pkt.extend_from_slice(&eph_pub);
                                    pkt.extend_from_slice(&challenged);
                                    let _ = self.socket.send_to(&pkt, addr).await;
                                }
                                continue;
                            }
                            if data.len() != 1281 || data[0] != TAG_PUNCH_ACK_V2 {
                                continue;
                            }
                            let responder_static: [u8; 32] = data[1..33].try_into().unwrap();
                            let eph_r: [u8; 32] = data[33..65].try_into().unwrap();
                            let mlkem_ek = data[65..1249].to_vec();
                            let mac1: [u8; 32] = data[1249..1281].try_into().unwrap();
                            if responder_static == local_pub {
                                tracing::warn!(
                                    %addr,
                                    "PUNCH_ACK_V2 carries our own static key; another node may share overlay.key"
                                );
                                continue;
                            }
                            if let Some(expected) = expected_static {
                                if &responder_static != expected {
                                    saw_wrong_static = true;
                                    mismatch_deadline
                                        .get_or_insert(tokio::time::Instant::now() + MISMATCH_GRACE);
                                    continue;
                                }
                            }
                            let (dh_ee, dh_es, dh_se) = initiator_handshake_dhs(
                                &eph,
                                &self.local_keypair,
                                &eph_r,
                                &responder_static,
                            );
                            if reject_degenerate_dh(&dh_ee, &dh_es, &dh_se).is_err() {
                                continue;
                            }
                            let expected_mac1 = Self::mac1_v2(
                                &dh_es,
                                &local_pub,
                                &eph_pub,
                                &eph_r,
                                &responder_static,
                                &mlkem_ek,
                            );
                            if !constant_time_eq(&mac1, &expected_mac1) {
                                continue;
                            }
                            break Ok((responder_static, eph_r, mlkem_ek, dh_ee, dh_es, dh_se));
                        }
                    }
                }
            }
        };

        let (responder_static, eph_r, mlkem_ek, dh_ee, dh_es, dh_se) = ack_result?;
        reject_degenerate_dh(&dh_ee, &dh_es, &dh_se)?;

        let (mlkem_ct, mlkem_ss) = mlkem_encapsulate(&mlkem_ek)?;
        let session_key = SharedKey::from_raw(derive_session_key_v2(dh_ee, dh_es, dh_se, mlkem_ss));
        let node_id = hex::encode(responder_static);
        let endpoint = expected_endpoint
            .cloned()
            .unwrap_or_else(|| Endpoint::new(node_id.clone(), addr));

        let session = PeerSession {
            id: attempt,
            remote_endpoint: endpoint.clone(),
            remote_addr: addr,
            shared_key: session_key,
            remote_pubkey: responder_static,
            local_pubkey: local_pub,
            send_counter: 0,
            recv_counter: 0,
            created_at: tokio::time::Instant::now(),
        };
        {
            let mut sessions = self.sessions.lock().unwrap();
            if sessions
                .active
                .get(&node_id)
                .is_some_and(|s| s.id.0 > attempt.0)
            {
                return Err(OverlayError::HolePunch("dial superseded".into()));
            }
            if sessions.confirming.len() >= MAX_SESSIONS
                || sessions.confirming.contains_key(&node_id)
            {
                return Err(OverlayError::HolePunch("confirmation busy".into()));
            }
            sessions.confirming.insert(
                node_id.clone(),
                ConfirmingSession {
                    session,
                    early: Vec::new(),
                    superseded: false,
                    replaces: None,
                },
            );
        }
        let dial = Dial {
            puncher: self,
            node_id: Some(node_id.clone()),
        };

        // PUNCH_CONFIRM_V2: [tag | static_i(32) | eph_i(32) | ct(1088) | mac2(32)]
        let mac2 = Self::mac2_v2(&dh_se, &local_pub, &eph_pub, &eph_r, &mlkem_ct);
        let mut confirm = Vec::with_capacity(1185);
        confirm.push(TAG_PUNCH_CONFIRM_V2);
        confirm.extend_from_slice(&local_pub);
        confirm.extend_from_slice(&eph_pub);
        confirm.extend_from_slice(&mlkem_ct);
        confirm.extend_from_slice(&mac2);
        for attempt in 0..3 {
            if self.sessions.lock().unwrap().confirming[&node_id].superseded {
                return Err(OverlayError::HolePunch("dial superseded".into()));
            }
            self.socket
                .send_to(&confirm, addr)
                .await
                .map_err(OverlayError::Io)?;
            if attempt == 0 {
                let mut sessions = self.sessions.lock().unwrap();
                let previous = sessions
                    .active
                    .get(&node_id)
                    .filter(|s| s.remote_addr == addr)
                    .map(|s| s.id);
                sessions.confirming.get_mut(&node_id).unwrap().replaces = previous;
            }
            if attempt < 2 {
                sleep(CONFIRM_RETRY_INTERVAL).await;
            }
        }

        let acknowledged = timeout(CONFIRM_ACK_TIMEOUT, async {
            loop {
                match rx.recv().await {
                    Ok((data, from))
                        if from == addr && data.len() == 1 && data[0] == TAG_CONFIRM_ACK =>
                    {
                        break true;
                    }
                    Ok(_) => continue,
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => break false,
                }
            }
        })
        .await
        .unwrap_or(false);
        if !acknowledged {
            return Err(OverlayError::Timeout);
        }

        Ok((endpoint, dial))
    }

    /// Handle an incoming PUNCH packet (handshake message 1, responder side).
    ///
    /// Replies with an authenticated ACK and records a pending handshake; the
    /// session is only established when [`Self::handle_punch_confirm`] verifies
    /// the initiator's proof-of-possession of its claimed static key.
    pub async fn handle_punch(&self, from: SocketAddr, data: &[u8]) -> Result<()> {
        let (peer_static, peer_eph, cookie) = match data.first().copied() {
            Some(TAG_PUNCH_V2) if data.len() == 65 => (
                data[1..33].try_into().unwrap(),
                data[33..65].try_into().unwrap(),
                None,
            ),
            Some(TAG_PUNCH_COOKIE_V2) if data.len() == 65 + COOKIE_LEN => {
                let mut cookie = [0u8; COOKIE_LEN];
                cookie.copy_from_slice(&data[65..]);
                (
                    data[1..33].try_into().unwrap(),
                    data[33..65].try_into().unwrap(),
                    Some(cookie),
                )
            }
            _ => return Err(OverlayError::HolePunch("invalid PUNCH packet".into())),
        };

        if peer_static == *self.local_keypair.public.as_bytes() {
            tracing::warn!(
                %from,
                "PUNCH carries our own static key; another node may share overlay.key"
            );
            return Err(OverlayError::HolePunch(
                "refusing to punch ourselves".into(),
            ));
        }

        // A cookie proves the source can receive at this address. It is
        // verified statelessly, so an unsolicited PUNCH never earns a 1281-byte
        // ACK unless the sender echoes a challenge minted for its IP.
        let cookie_ok = match cookie {
            Some(cookie) => {
                if self.verify_cookie(from.ip(), &cookie) {
                    true
                } else {
                    self.send_cookie(from).await?;
                    return Ok(());
                }
            }
            None => false,
        };
        let key = (peer_static, peer_eph);

        // Evict stale pending entries and enforce caps before doing keygen.
        // An existing pending entry keeps its cached ACK so a lost ACK can be
        // retried without a second ML-KEM encapsulation.
        let cached_ack = {
            let mut pending = self.pending.write().await;
            pending.retain(|_, p| p.created_at.elapsed() < PENDING_TTL);
            if let Some(existing) = pending.get(&key) {
                if existing.peer_addr != from {
                    return Ok(());
                }
                Some(existing.ack.clone())
            } else {
                if pending
                    .values()
                    .filter(|pending| pending.peer_addr.ip() == from.ip())
                    .count()
                    >= MAX_PENDING_PER_IP
                {
                    return Err(OverlayError::HolePunch(
                        "too many pending handshakes from this address".into(),
                    ));
                }
                if pending.len() >= MAX_PENDING_HANDSHAKES {
                    if let Some(oldest) = pending
                        .iter()
                        .min_by_key(|(_, p)| p.created_at)
                        .map(|(k, _)| *k)
                    {
                        pending.remove(&oldest);
                    }
                }
                None
            }
        };

        // A valid cookie already proves return routability, so it bypasses the
        // reflection budget. Pending-entry caps still bound keygen work.
        if !cookie_ok && !self.allow_ack(from.ip()) {
            tracing::debug!(%from, "ACK budget exhausted; issuing cookie challenge");
            self.send_cookie(from).await?;
            return Ok(());
        }

        if let Some(ack) = cached_ack {
            self.socket
                .send_to(&ack, from)
                .await
                .map_err(OverlayError::Io)?;
            return Ok(());
        }

        // Generate our ephemeral X25519 and ML-KEM keys, compute the
        // responder-side DHs, and prove ownership of OUR static key with mac1.
        let our_eph = EphemeralKeypair::generate();
        let our_eph_pub = our_eph.public_bytes();
        let mlkem = MlKemEphemeral::generate();
        let mlkem_ek = mlkem.public_bytes();
        let (dh_ee, dh_es, dh_se) =
            responder_handshake_dhs(&our_eph, &self.local_keypair, &peer_eph, &peer_static);
        reject_degenerate_dh(&dh_ee, &dh_es, &dh_se)?;

        let local_pub = *self.local_keypair.public.as_bytes();
        let mac1 = Self::mac1_v2(
            &dh_es,
            &peer_static,
            &peer_eph,
            &our_eph_pub,
            &local_pub,
            &mlkem_ek,
        );

        // PUNCH_ACK_V2: [tag | static_r(32) | eph_r(32) | mlkem_ek(1184) | mac1(32)]
        let mut ack = Vec::with_capacity(1281);
        ack.push(TAG_PUNCH_ACK_V2);
        ack.extend_from_slice(&local_pub);
        ack.extend_from_slice(&our_eph_pub);
        ack.extend_from_slice(&mlkem_ek);
        ack.extend_from_slice(&mac1);
        self.pending.write().await.insert(
            key,
            PendingHandshake {
                peer_eph,
                responder_eph: our_eph_pub,
                dh_ee: Zeroizing::new(dh_ee),
                dh_es: Zeroizing::new(dh_es),
                dh_se: Zeroizing::new(dh_se),
                mlkem_seed: mlkem.seed_bytes(),
                ack: ack.clone(),
                peer_addr: from,
                created_at: tokio::time::Instant::now(),
            },
        );

        self.socket.send_to(&ack, from).await?;
        tracing::debug!(%from, "Sent authenticated PUNCH_ACK_V2, awaiting confirm");
        Ok(())
    }

    /// Handle an incoming PUNCH_CONFIRM packet (handshake message 3).
    ///
    /// Verifies the initiator owns its claimed static key, decapsulates the
    /// ML-KEM secret, then promotes the pending handshake to a full session.
    /// Returns the peer's node ID on success so the caller can emit
    /// PeerConnected.
    pub async fn handle_punch_confirm(
        &self,
        from: SocketAddr,
        data: &[u8],
    ) -> Result<(String, ConnectionId)> {
        if data.len() != 1185 || data[0] != TAG_PUNCH_CONFIRM_V2 {
            return Err(OverlayError::HolePunch(
                "invalid PUNCH_CONFIRM_V2 packet".into(),
            ));
        }
        let peer_static: [u8; 32] = data[1..33].try_into().unwrap();
        let peer_eph: [u8; 32] = data[33..65].try_into().unwrap();
        let mlkem_ct = data[65..1153].to_vec();
        let mac2: [u8; 32] = data[1153..1185].try_into().unwrap();
        let node_id = hex::encode(peer_static);
        let key = (peer_static, peer_eph);

        let mut pending_map = self.pending.write().await;
        pending_map.retain(|_, p| p.created_at.elapsed() < PENDING_TTL);
        let pending = {
            let Some(pending) = pending_map.get(&key) else {
                return Err(OverlayError::HolePunch(format!(
                    "no pending handshake for {}",
                    &node_id[..node_id.len().min(16)]
                )));
            };
            if pending.peer_eph != peer_eph || pending.peer_addr != from {
                return Err(OverlayError::HolePunch(
                    "handshake transcript mismatch".into(),
                ));
            }
            let expected_mac2 = Self::mac2_v2(
                &pending.dh_se,
                &peer_static,
                &peer_eph,
                &pending.responder_eph,
                &mlkem_ct,
            );
            if !constant_time_eq(&mac2, &expected_mac2) {
                return Err(OverlayError::Crypto(
                    "PUNCH_CONFIRM failed authentication (mac2 mismatch)".into(),
                ));
            }
            pending_map
                .remove(&key)
                .expect("the pending entry was just checked")
        };

        let mlkem = MlKemEphemeral::from_seed(*pending.mlkem_seed);
        let mlkem_ss = mlkem.decapsulate(&mlkem_ct)?;
        let session_key = SharedKey::from_raw(derive_session_key_v2(
            *pending.dh_ee,
            *pending.dh_es,
            *pending.dh_se,
            mlkem_ss,
        ));

        let local_pub = *self.local_keypair.public.as_bytes();
        let connection = ConnectionId::fresh();
        {
            let mut sessions = self.sessions.lock().unwrap();
            // On crossed confirmations both peers prefer the same initiator.
            if local_pub < peer_static && sessions.confirming.contains_key(&node_id) {
                return Err(OverlayError::HolePunch("simultaneous outgoing dial".into()));
            }
            sessions.admit(&node_id, from)?;
            if let Some(outbound) = sessions.confirming.get_mut(&node_id) {
                outbound.superseded = true;
            }
            pending_map.retain(|(remote, _), _| *remote != peer_static);
            let session = PeerSession {
                id: connection,
                remote_endpoint: Endpoint::new(node_id.clone(), from),
                remote_addr: from,
                shared_key: session_key,
                remote_pubkey: peer_static,
                local_pubkey: local_pub,
                send_counter: 0,
                recv_counter: 0,
                created_at: tokio::time::Instant::now(),
            };
            sessions.active.insert(node_id.clone(), session);
        }
        drop(pending_map);

        // One-byte promotion acknowledgement: the initiator does not report
        // PeerConnected until it sees this.
        let _ = self.socket.send_to(&[TAG_CONFIRM_ACK], from).await;

        tracing::info!(%from, "Authenticated hole punch established");
        Ok((node_id, connection))
    }

    /// Send encrypted data to a connected peer.
    pub async fn send_data(&self, node_id: &str, payload: &[u8]) -> Result<()> {
        self.send_on(node_id, None, payload).await
    }

    pub(crate) async fn send_on(
        &self,
        node_id: &str,
        connection: Option<ConnectionId>,
        payload: &[u8],
    ) -> Result<()> {
        loop {
            self.socket.writable().await?;
            let mut sessions = self.sessions.lock().unwrap();
            let session = sessions
                .active
                .get_mut(node_id)
                .filter(|s| connection.is_none_or(|id| s.id == id))
                .ok_or_else(|| OverlayError::PeerNotFound(node_id.to_string()))?;

            // `+= 1` would panic under overflow-checks after 2^64 messages; use a
            // checked increment so a long-lived session cannot crash the task.
            session.send_counter = session.send_counter.checked_add(1).ok_or_else(|| {
                OverlayError::HolePunch("session send counter exhausted; rekey required".into())
            })?;
            let ct =
                session
                    .shared_key
                    .encrypt(session.send_counter, &session.local_pubkey, payload)?;

            // Include our static node ID so the receiver can select the correct
            // established session before authenticating and decrypting the packet.
            let mut pkt = Vec::with_capacity(1 + 32 + ct.len());
            pkt.push(TAG_DATA);
            pkt.extend_from_slice(self.local_keypair.public.as_bytes());
            pkt.extend_from_slice(&ct);

            match self.socket.try_send_to(&pkt, session.remote_addr) {
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => continue,
                result => return result.map(|_| ()).map_err(OverlayError::Io),
            }
        }
    }

    #[cfg(feature = "test-util")]
    pub(crate) fn observed(&self, node_id: &str, connection: ConnectionId) -> Option<SocketAddr> {
        self.sessions
            .lock()
            .unwrap()
            .active
            .get(node_id)
            .filter(|s| s.id == connection)
            .map(|s| s.remote_addr)
    }

    pub(crate) fn current(&self, node_id: &str) -> Option<ConnectionId> {
        self.sessions
            .lock()
            .unwrap()
            .active
            .get(node_id)
            .map(|s| s.id)
    }

    pub(crate) fn disconnect_if_current(&self, node_id: &str, connection: ConnectionId) -> bool {
        let mut sessions = self.sessions.lock().unwrap();
        if sessions
            .active
            .get(node_id)
            .is_some_and(|s| s.id == connection)
        {
            sessions.active.remove(node_id);
            sessions.retired.push((node_id.to_owned(), connection));
            self.retired.notify_one();
            return true;
        }
        false
    }

    /// Decrypt application data received from a connected peer.
    ///
    /// The packet must be the encrypted payload after the outer `TAG_DATA` byte.
    /// Rejects replayed packets by tracking the highest received counter.
    pub async fn decrypt_data(&self, node_id: &str, packet: &[u8]) -> Result<Vec<u8>> {
        let mut sessions = self.sessions.lock().unwrap();
        let session = sessions
            .active
            .get_mut(node_id)
            .ok_or_else(|| OverlayError::PeerNotFound(node_id.to_string()))?;
        Self::decrypt(session, packet)
    }

    pub(crate) async fn receive_data(
        &self,
        node_id: &str,
        packet: &[u8],
    ) -> Result<Option<(ConnectionId, Vec<u8>)>> {
        let mut sessions = self.sessions.lock().unwrap();
        let result = sessions
            .active
            .get_mut(node_id)
            .ok_or_else(|| OverlayError::PeerNotFound(node_id.to_string()))
            .and_then(|session| Self::decrypt(session, packet).map(|data| (session.id, data)));
        if result.is_ok() {
            return result.map(Some);
        }
        let Some(pending) = sessions
            .confirming
            .get_mut(node_id)
            .filter(|p| !p.superseded)
        else {
            return result.map(Some);
        };
        let payload = Self::decrypt(&mut pending.session, packet)?;
        if pending.early.len() < MAX_EARLY_PACKETS {
            pending.early.push(payload);
        }
        Ok(None)
    }

    fn decrypt(session: &mut PeerSession, packet: &[u8]) -> Result<Vec<u8>> {
        // Replay protection: the packet's counter must be strictly greater than
        // the last one we accepted.
        if packet.len() < 4 {
            return Err(OverlayError::Crypto("packet too short".into()));
        }
        let counter = u32::from_le_bytes([packet[0], packet[1], packet[2], packet[3]]);
        if counter <= session.recv_counter {
            return Err(OverlayError::Crypto("replayed packet".into()));
        }

        let plaintext = session.shared_key.decrypt(&session.remote_pubkey, packet)?;
        session.recv_counter = counter;
        Ok(plaintext)
    }

    #[cfg(test)]
    pub(crate) async fn session_key_bytes(&self, node_id: &str) -> Option<[u8; 32]> {
        self.sessions
            .lock()
            .unwrap()
            .active
            .get(node_id)
            .map(|session| session.shared_key.as_bytes())
    }

    /// Returns true if a session exists to the given socket address.
    pub async fn is_connected_addr(&self, addr: SocketAddr) -> bool {
        self.sessions
            .lock()
            .unwrap()
            .active
            .values()
            .any(|session| session.remote_addr == addr)
    }

    /// Returns true if a session exists for the given node ID.
    pub async fn is_connected(&self, node_id: &str) -> bool {
        self.current(node_id).is_some()
    }

    pub(crate) fn drain_retired(&self) -> Vec<(String, ConnectionId)> {
        let mut sessions = self.sessions.lock().unwrap();
        sessions.expire();
        std::mem::take(&mut sessions.retired)
    }

    pub(crate) fn socket(&self) -> Arc<UdpSocket> {
        self.socket.clone()
    }

    /// Snapshot active sessions as node ID -> remote socket address.
    pub(crate) async fn session_snapshot(&self) -> HashMap<String, SocketAddr> {
        self.sessions
            .lock()
            .unwrap()
            .active
            .iter()
            .map(|(node_id, session)| (node_id.clone(), session.remote_addr))
            .collect()
    }

    /// Returns the number of active sessions.
    pub async fn session_count(&self) -> usize {
        self.sessions.lock().unwrap().active.len()
    }
}

fn now_epoch() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
        / COOKIE_EPOCH_SECS
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

// ─── Tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::NodeKeypair;

    type TestPeer = (Endpoint, Arc<HolePuncher>);

    async fn ordered_pair() -> (TestPeer, TestPeer) {
        async fn peer() -> TestPeer {
            let socket = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
            let keys = NodeKeypair::generate();
            let endpoint = Endpoint::new(keys.node_id(), socket.local_addr().unwrap());
            (endpoint, Arc::new(HolePuncher::new(socket, keys)))
        }
        let (a, b) = (peer().await, peer().await);
        if a.0.node_id < b.0.node_id {
            (a, b)
        } else {
            (b, a)
        }
    }

    async fn until(hp: &HolePuncher, tag: u8) -> Vec<u8> {
        let mut buf = [0; 4096];
        loop {
            let (n, addr) = hp.socket.recv_from(&mut buf).await.unwrap();
            hp.ingest(&buf[..n], addr);
            if buf[0] == tag {
                return buf[..n].to_vec();
            }
            if buf[0] == TAG_PUNCH_V2 {
                hp.handle_punch(addr, &buf[..n]).await.unwrap();
            }
        }
    }

    async fn exchange(a: &TestPeer, b: &TestPeer) {
        for ((src, sender), (dst, receiver)) in [(a, b), (b, a)] {
            sender.send_data(&dst.node_id, b"ok").await.unwrap();
            let data = until(receiver, TAG_DATA).await;
            assert_eq!(
                receiver
                    .decrypt_data(&src.node_id, &data[33..])
                    .await
                    .unwrap(),
                b"ok"
            );
        }
    }

    async fn connect(a: &TestPeer, b: &TestPeer) {
        let (result, (), ()) = tokio::join!(
            a.1.punch(&b.0),
            async {
                let confirm = until(&b.1, TAG_PUNCH_CONFIRM_V2).await;
                b.1.handle_punch_confirm(a.0.addr, &confirm).await.unwrap();
            },
            async {
                until(&a.1, TAG_CONFIRM_ACK).await;
            }
        );
        result.unwrap();
        exchange(a, b).await;
    }

    #[tokio::test]
    async fn cancelled_confirmation_cannot_displace_a_later_reverse_dial() {
        for reverse in [false, true] {
            timeout(Duration::from_secs(5), async {
                let (low, high) = ordered_pair().await;
                let (a, b) = if reverse { (high, low) } else { (low, high) };
                let delayed = tokio::select! {
                    _ = a.1.punch(&b.0) => panic!("unexpected completion"),
                    _ = until(&a.1, TAG_CONFIRM_ACK) => panic!("unexpected confirmation ack"),
                    confirm = until(&b.1, TAG_PUNCH_CONFIRM_V2) => confirm,
                };
                connect(&b, &a).await;
                assert!(b.1.handle_punch_confirm(a.0.addr, &delayed).await.is_err());
                exchange(&a, &b).await;
            })
            .await
            .unwrap();
        }
    }

    #[tokio::test]
    async fn older_candidate_ack_cannot_retire_a_newer_dial() {
        for candidate_first in [true, false] {
            timeout(Duration::from_secs(5), async {
                let (a, b) = ordered_pair().await;
                let dial = async |candidate: bool| {
                    if candidate {
                        a.1.punch_candidate(b.0.addr).await.map(|_| ())
                    } else {
                        a.1.punch(&b.0).await
                    }
                };
                let older = dial(candidate_first);
                tokio::pin!(older);
                let mut ack = [0u8; 1500];
                let (n, addr) = tokio::select! {
                    _ = &mut older => panic!("unexpected completion"),
                    reply = a.1.socket.recv_from(&mut ack) => reply.unwrap(),
                    _ = until(&b.1, TAG_PUNCH_CONFIRM_V2) => panic!("unexpected confirmation"),
                };
                assert_eq!(ack[0], TAG_PUNCH_ACK_V2);
                let (winner, (), _) = tokio::join!(
                    dial(!candidate_first),
                    async {
                        let confirm = until(&b.1, TAG_PUNCH_CONFIRM_V2).await;
                        b.1.handle_punch_confirm(a.0.addr, &confirm).await.unwrap();
                    },
                    until(&a.1, TAG_CONFIRM_ACK)
                );
                winner.unwrap();
                exchange(&a, &b).await;
                let id = a.1.current(&b.0.node_id).unwrap();
                a.1.ingest(&ack[..n], addr);
                assert!(older.await.is_err());
                assert_eq!(a.1.current(&b.0.node_id), Some(id));
                exchange(&a, &b).await;
            })
            .await
            .unwrap();
        }
    }

    #[tokio::test]
    async fn delayed_crossed_confirmation_cannot_replace_the_winner() {
        for delayed in [false, true] {
            timeout(Duration::from_secs(5), async {
                let ((low, l), (high, h)) = ordered_pair().await;
                let punch = |hp: Arc<HolePuncher>, ep: Endpoint| {
                    tokio::spawn(async move { hp.punch(&ep).await })
                };
                let mut winner = punch(l.clone(), high.clone());
                let loser = punch(h.clone(), low.clone());
                let (other, preferred) = tokio::join!(
                    until(&l, TAG_PUNCH_CONFIRM_V2),
                    until(&h, TAG_PUNCH_CONFIRM_V2)
                );
                h.handle_punch_confirm(low.addr, &preferred).await.unwrap();
                until(&l, TAG_CONFIRM_ACK).await;
                if delayed {
                    (&mut winner).await.unwrap().unwrap();
                }
                assert!(l.handle_punch_confirm(high.addr, &other).await.is_err());
                if !delayed {
                    winner.await.unwrap().unwrap();
                }
                loser.abort();
                let _ = loser.await;
                exchange(&(low, l), &(high, h)).await;
            })
            .await
            .unwrap();
        }
    }

    #[tokio::test]
    async fn test_holepuncher_session_count_starts_zero() {
        let socket = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
        let kp = NodeKeypair::generate();
        let hp = HolePuncher::new(socket, kp);
        assert_eq!(hp.session_count().await, 0);
    }

    #[tokio::test]
    async fn test_holepuncher_is_connected_false_for_unknown() {
        let socket = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
        let kp = NodeKeypair::generate();
        let hp = HolePuncher::new(socket, kp);
        assert!(!hp.is_connected("unknown_node_id").await);
    }

    #[tokio::test]
    async fn session_snapshot_maps_active_node_ids_to_remote_addrs() {
        let socket = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
        let kp = NodeKeypair::generate();
        let local_pub = *kp.public.as_bytes();
        let hp = HolePuncher::new(socket, kp);
        assert!(hp.session_snapshot().await.is_empty());

        let peer_id = hex::encode([0x44u8; 32]);
        let peer_addr: SocketAddr = "127.0.0.1:41000".parse().unwrap();
        hp.sessions.lock().unwrap().active.insert(
            peer_id.clone(),
            PeerSession {
                id: ConnectionId::fresh(),
                remote_endpoint: Endpoint::new(peer_id.clone(), peer_addr),
                remote_addr: peer_addr,
                shared_key: SharedKey::from_raw([9u8; 32]),
                remote_pubkey: [0x44u8; 32],
                local_pubkey: local_pub,
                send_counter: 0,
                recv_counter: 0,
                created_at: tokio::time::Instant::now(),
            },
        );
        let snapshot = hp.session_snapshot().await;
        assert_eq!(snapshot.len(), 1);
        assert_eq!(snapshot.get(&peer_id), Some(&peer_addr));
    }

    #[tokio::test]
    async fn test_full_authenticated_handshake_over_udp() {
        // Two HolePunchers on loopback with a minimal central dispatch that
        // mirrors what the overlay receive_loop does.
        let sock_a = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
        let sock_b = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
        let addr_b = sock_b.local_addr().unwrap();

        let kp_a = NodeKeypair::generate();
        let kp_b = NodeKeypair::generate();
        let id_a = kp_a.node_id();
        let id_b = kp_b.node_id();

        let hp_a = Arc::new(HolePuncher::new(sock_a.clone(), kp_a));
        let hp_b = Arc::new(HolePuncher::new(sock_b.clone(), kp_b));

        // Central loops: read each socket, feed into ingest + handle tags.
        async fn central_loop(hp: Arc<HolePuncher>, sock: Arc<UdpSocket>) {
            let mut buf = [0u8; 65536];
            loop {
                let (n, from) = match sock.recv_from(&mut buf).await {
                    Ok(r) => r,
                    Err(_) => break,
                };
                let data = &buf[..n];
                hp.ingest(data, from);
                match data[0] {
                    TAG_PUNCH_V2 | TAG_PUNCH_COOKIE_V2 => {
                        if let Err(e) = hp.handle_punch(from, data).await {
                            eprintln!("handle_punch error: {}", e);
                        }
                    }
                    TAG_PUNCH_CONFIRM_V2 => {
                        if let Err(e) = hp.handle_punch_confirm(from, data).await {
                            eprintln!("handle_punch_confirm error: {}", e);
                        }
                    }
                    _ => {}
                }
            }
        }

        let loop_a = tokio::spawn(central_loop(hp_a.clone(), sock_a.clone()));
        let loop_b = tokio::spawn(central_loop(hp_b.clone(), sock_b.clone()));

        let endpoint_b = Endpoint::new(id_b.clone(), addr_b);
        hp_a.punch(&endpoint_b)
            .await
            .expect("handshake must succeed");

        // The initiator's session exists immediately; the responder's session
        // is established when its central loop processes the CONFIRM, which
        // races our assert — poll briefly.
        assert!(hp_a.is_connected(&id_b).await);
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
        while !hp_b.is_connected(&id_a).await {
            assert!(
                tokio::time::Instant::now() < deadline,
                "responder session was not established"
            );
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }

        // Both sides must derive the same hybrid key before data can work.
        let key_a = hp_a.session_key_bytes(&id_b).await.unwrap();
        let key_b = hp_b.session_key_bytes(&id_a).await.unwrap();
        assert_eq!(key_a, key_b, "both sides must derive the same session key");

        // Encrypted data flows both ways.
        hp_a.send_data(&id_b, b"hello bob").await.unwrap();
        hp_b.send_data(&id_a, b"hi alice").await.unwrap();

        loop_a.abort();
        loop_b.abort();
    }

    #[tokio::test]
    async fn ack_v2_learns_the_static_key_for_an_unknown_candidate() {
        let sock_a = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
        let sock_b = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
        let addr_b = sock_b.local_addr().unwrap();
        let kp_a = NodeKeypair::generate();
        let kp_b = NodeKeypair::generate();
        let id_a = kp_a.node_id();
        let id_b = kp_b.node_id();
        let hp_a = Arc::new(HolePuncher::new(sock_a.clone(), kp_a));
        let hp_b = Arc::new(HolePuncher::new(sock_b.clone(), kp_b));

        async fn central_loop(hp: Arc<HolePuncher>, sock: Arc<UdpSocket>) {
            let mut buf = [0u8; 65536];
            loop {
                let (n, from) = match sock.recv_from(&mut buf).await {
                    Ok(r) => r,
                    Err(_) => break,
                };
                let data = &buf[..n];
                hp.ingest(data, from);
                match data[0] {
                    TAG_PUNCH_V2 => {
                        let _ = hp.handle_punch(from, data).await;
                    }
                    TAG_PUNCH_CONFIRM_V2 => {
                        let _ = hp.handle_punch_confirm(from, data).await;
                    }
                    _ => {}
                }
            }
        }

        let loop_a = tokio::spawn(central_loop(hp_a.clone(), sock_a.clone()));
        let loop_b = tokio::spawn(central_loop(hp_b.clone(), sock_b.clone()));

        let learned = hp_a
            .punch_candidate(addr_b)
            .await
            .expect("unknown candidate must complete");
        assert_eq!(learned.node_id, id_b);
        assert!(hp_a.is_connected(&id_b).await);
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
        while !hp_b.is_connected(&id_a).await {
            assert!(tokio::time::Instant::now() < deadline);
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!(
            hp_a.session_key_bytes(&id_b).await.unwrap(),
            hp_b.session_key_bytes(&id_a).await.unwrap()
        );

        loop_a.abort();
        loop_b.abort();
    }

    #[tokio::test]
    async fn self_punch_is_rejected() {
        let sock = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
        let kp = NodeKeypair::generate();
        let local_pub = *kp.public.as_bytes();
        let hp = HolePuncher::new(sock, kp);
        let peer = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let mut punch = Vec::with_capacity(65);
        punch.push(TAG_PUNCH_V2);
        punch.extend_from_slice(&local_pub);
        punch.extend_from_slice(&[0x22; 32]);
        assert!(hp
            .handle_punch(peer.local_addr().unwrap(), &punch)
            .await
            .is_err());
        assert!(hp.pending.read().await.is_empty());
    }

    #[tokio::test]
    async fn cookies_are_bound_to_the_source_ip_and_epoch() {
        let hp_sock = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
        let hp = HolePuncher::new(hp_sock, NodeKeypair::generate());
        let ip: IpAddr = "198.51.100.7".parse().unwrap();
        let other: IpAddr = "198.51.100.8".parse().unwrap();
        let epoch = now_epoch();
        let cookie = hp.cookie_for(ip, epoch);
        assert!(hp.verify_cookie(ip, &cookie));
        assert!(hp.verify_cookie(ip, &hp.cookie_for(ip, epoch.saturating_sub(1))));
        assert!(!hp.verify_cookie(other, &cookie));
        assert!(!hp.verify_cookie(ip, &[0u8; COOKIE_LEN]));
    }

    #[tokio::test]
    async fn invalid_cookie_earns_only_a_fresh_challenge() {
        let hp_sock = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
        let peer_sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let peer_addr = peer_sock.local_addr().unwrap();
        let hp = HolePuncher::new(hp_sock, NodeKeypair::generate());
        let initiator = NodeKeypair::generate();
        let eph = EphemeralKeypair::generate();
        let mut punch = Vec::with_capacity(65 + COOKIE_LEN);
        punch.push(TAG_PUNCH_COOKIE_V2);
        punch.extend_from_slice(initiator.public.as_bytes());
        punch.extend_from_slice(&eph.public_bytes());
        punch.extend_from_slice(&[0u8; COOKIE_LEN]);

        hp.handle_punch(peer_addr, &punch).await.unwrap();
        let mut buf = [0u8; 2048];
        let (n, _) = peer_sock.recv_from(&mut buf).await.unwrap();
        assert_eq!(
            n,
            1 + COOKIE_LEN,
            "invalid cookie must yield a 17-byte challenge"
        );
        assert_eq!(buf[0], TAG_COOKIE_V2);
        assert!(
            hp.pending.read().await.is_empty(),
            "an unverified cookie must not create state"
        );
    }

    #[tokio::test]
    async fn handshake_completes_after_cookie_challenge() {
        // Mirror the overlay receive path, including the cookie tag.
        async fn central_loop(hp: Arc<HolePuncher>, sock: Arc<UdpSocket>) {
            let mut buf = [0u8; 65536];
            loop {
                let (n, from) = match sock.recv_from(&mut buf).await {
                    Ok(r) => r,
                    Err(_) => break,
                };
                let data = &buf[..n];
                hp.ingest(data, from);
                match data[0] {
                    TAG_PUNCH_V2 | TAG_PUNCH_COOKIE_V2 => {
                        let _ = hp.handle_punch(from, data).await;
                    }
                    TAG_PUNCH_CONFIRM_V2 => {
                        let _ = hp.handle_punch_confirm(from, data).await;
                    }
                    _ => {}
                }
            }
        }

        let sock_a = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
        let sock_b = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
        let addr_b = sock_b.local_addr().unwrap();
        let kp_a = NodeKeypair::generate();
        let kp_b = NodeKeypair::generate();
        let id_a = kp_a.node_id();
        let id_b = kp_b.node_id();
        let hp_a = Arc::new(HolePuncher::new(sock_a.clone(), kp_a));
        let hp_b = Arc::new(HolePuncher::new(sock_b.clone(), kp_b));

        // Force the responder over its no-cookie ACK budget.
        let source_ip = sock_a.local_addr().unwrap().ip();
        for _ in 0..ACK_BURST_PER_IP as usize {
            assert!(hp_b.allow_ack(source_ip));
        }
        assert!(!hp_b.allow_ack(source_ip));

        let loop_a = tokio::spawn(central_loop(hp_a.clone(), sock_a.clone()));
        let loop_b = tokio::spawn(central_loop(hp_b.clone(), sock_b.clone()));

        hp_a.punch(&Endpoint::new(id_b.clone(), addr_b))
            .await
            .expect("cookie challenge must complete the handshake");
        assert!(hp_a.is_connected(&id_b).await);
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
        while !hp_b.is_connected(&id_a).await {
            assert!(tokio::time::Instant::now() < deadline);
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }

        loop_a.abort();
        loop_b.abort();
    }

    #[tokio::test]
    async fn test_handshake_rejects_wrong_identity() {
        // The initiator targets node B's ID but node C (different static key)
        // answers. mac1 verification must fail and NO session may be stored.
        let sock_a = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
        let sock_c = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
        let addr_c = sock_c.local_addr().unwrap();

        let kp_a = NodeKeypair::generate();
        let kp_b = NodeKeypair::generate(); // claimed identity
        let kp_c = NodeKeypair::generate(); // actual attacker
        let id_b = kp_b.node_id();

        let hp_a = Arc::new(HolePuncher::new(sock_a.clone(), kp_a));

        // The initiator also needs a receive loop so its `punch` sees the ACK
        // through the fan-out channel instead of timing out.
        let a_for_loop = hp_a.clone();
        let a_sock = sock_a.clone();
        let loop_a = tokio::spawn(async move {
            let mut buf = [0u8; 65536];
            loop {
                let (n, from) = a_sock.recv_from(&mut buf).await.unwrap();
                a_for_loop.ingest(&buf[..n], from);
            }
        });

        // Attacker C runs a responder loop using ITS OWN keypair.
        let hp_c = Arc::new(HolePuncher::new(sock_c.clone(), kp_c));
        let c_for_handle = hp_c.clone();
        let loop_c = tokio::spawn(async move {
            let mut buf = [0u8; 65536];
            loop {
                let (n, from) = sock_c.recv_from(&mut buf).await.unwrap();
                let data = &buf[..n];
                if data[0] == TAG_PUNCH_V2 {
                    let _ = c_for_handle.handle_punch(from, data).await;
                }
            }
        });

        let started = std::time::Instant::now();
        let result = hp_a.punch(&Endpoint::new(id_b, addr_c)).await;
        let elapsed = started.elapsed();
        assert!(
            matches!(result, Err(OverlayError::StaticKeyMismatch)),
            "MITM impersonation must fail as a static-key mismatch: {result:?}"
        );
        assert!(
            elapsed < Duration::from_secs(3),
            "a poisoned endpoint must surface before the full punch timeout (took {elapsed:?})"
        );
        // And no session was established against the wrong identity.
        let count = hp_a.session_count().await;
        assert_eq!(count, 0, "no session should exist after failed auth");

        loop_c.abort();
        loop_a.abort();
    }

    #[tokio::test]
    async fn handle_punch_rejects_our_own_static_key() {
        let sock = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
        let peer = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let peer_addr = peer.local_addr().unwrap();
        let kp = NodeKeypair::generate();
        let our_static = *kp.public.as_bytes();
        let hp = HolePuncher::new(sock, kp);
        let eph = EphemeralKeypair::generate();
        let mut punch = Vec::with_capacity(65);
        punch.push(TAG_PUNCH_V2);
        punch.extend_from_slice(&our_static);
        punch.extend_from_slice(&eph.public_bytes());
        assert!(hp.handle_punch(peer_addr, &punch).await.is_err());
        assert!(
            hp.pending.read().await.is_empty(),
            "a duplicate overlay.key must not create a pending handshake"
        );
    }

    #[tokio::test]
    async fn handshake_v2_rejects_degenerate_x25519() {
        let hp_sock = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
        let peer_sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let peer_addr = peer_sock.local_addr().unwrap();
        let hp = HolePuncher::new(hp_sock, NodeKeypair::generate());
        let mut punch = Vec::with_capacity(65);
        punch.push(TAG_PUNCH_V2);
        punch.extend_from_slice(&[0u8; 32]);
        punch.extend_from_slice(&[0u8; 32]);
        assert!(hp.handle_punch(peer_addr, &punch).await.is_err());
        assert!(hp.pending.read().await.is_empty());
    }

    #[test]
    fn handshake_v2_macs_bind_mlkem_material() {
        let dh = [1u8; 32];
        let static_key = [2u8; 32];
        let eph = [3u8; 32];
        let responder_eph = [4u8; 32];
        let ek = vec![5u8; 1184];
        let responder_static = [7u8; 32];
        let mac1 = HolePuncher::mac1_v2(
            &dh,
            &static_key,
            &eph,
            &responder_eph,
            &responder_static,
            &ek,
        );
        let mut tampered_ek = ek.clone();
        tampered_ek[0] ^= 0xff;
        assert_ne!(
            mac1,
            HolePuncher::mac1_v2(
                &dh,
                &static_key,
                &eph,
                &responder_eph,
                &responder_static,
                &tampered_ek
            )
        );

        let ct = vec![6u8; 1088];
        let mac2 = HolePuncher::mac2_v2(&dh, &static_key, &eph, &responder_eph, &ct);
        let mut tampered_ct = ct.clone();
        tampered_ct[0] ^= 0xff;
        assert_ne!(
            mac2,
            HolePuncher::mac2_v2(&dh, &static_key, &eph, &responder_eph, &tampered_ct)
        );
    }

    #[test]
    fn handshake_v2_packets_fit_the_udp_mtu() {
        let mtu = 1500;
        let ack_len = 1 + 32 + 32 + 1184 + 32;
        let confirm_len = 1 + 32 + 32 + 1088 + 32;
        assert!(ack_len < mtu);
        assert!(confirm_len < mtu);
    }

    #[tokio::test]
    async fn handshake_v2_rejects_a_tampered_mlkem_ciphertext() {
        let responder_sock = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
        let initiator_sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let responder_addr = responder_sock.local_addr().unwrap();
        let initiator_addr = initiator_sock.local_addr().unwrap();
        let responder_static_key = NodeKeypair::generate();
        let responder = HolePuncher::new(responder_sock, responder_static_key.clone());

        let initiator_static = NodeKeypair::generate();
        let initiator_eph = EphemeralKeypair::generate();
        let initiator_eph_pub = initiator_eph.public_bytes();
        let mut punch = Vec::with_capacity(65);
        punch.push(TAG_PUNCH_V2);
        punch.extend_from_slice(initiator_static.public.as_bytes());
        punch.extend_from_slice(&initiator_eph_pub);
        responder
            .handle_punch(initiator_addr, &punch)
            .await
            .unwrap();

        let mut ack = [0u8; 2048];
        let (n, from) = initiator_sock.recv_from(&mut ack).await.unwrap();
        assert_eq!(from, responder_addr);
        assert_eq!(n, 1281);
        let responder_static: [u8; 32] = ack[1..33].try_into().unwrap();
        let responder_eph: [u8; 32] = ack[33..65].try_into().unwrap();
        let ek = ack[65..1249].to_vec();
        let mac1: [u8; 32] = ack[1249..1281].try_into().unwrap();
        assert_eq!(responder_static, *responder_static_key.public.as_bytes());

        let (dh_ee, dh_es, dh_se) = initiator_handshake_dhs(
            &initiator_eph,
            &initiator_static,
            &responder_eph,
            responder_static_key.public.as_bytes(),
        );
        let expected_mac1 = HolePuncher::mac1_v2(
            &dh_es,
            initiator_static.public.as_bytes(),
            &initiator_eph_pub,
            &responder_eph,
            &responder_static,
            &ek,
        );
        assert_eq!(mac1, expected_mac1);

        let (mlkem_ct, _mlkem_ss) = mlkem_encapsulate(&ek).unwrap();
        let mac2 = HolePuncher::mac2_v2(
            &dh_se,
            initiator_static.public.as_bytes(),
            &initiator_eph_pub,
            &responder_eph,
            &mlkem_ct,
        );
        let mut tampered_ct = mlkem_ct.clone();
        tampered_ct[0] ^= 0xff;
        let mut confirm = Vec::with_capacity(1185);
        confirm.push(TAG_PUNCH_CONFIRM_V2);
        confirm.extend_from_slice(initiator_static.public.as_bytes());
        confirm.extend_from_slice(&initiator_eph_pub);
        confirm.extend_from_slice(&tampered_ct);
        confirm.extend_from_slice(&mac2);

        assert!(responder
            .handle_punch_confirm(initiator_addr, &confirm)
            .await
            .is_err());
        assert!(!responder.is_connected(&initiator_static.node_id()).await);

        // A failed CONFIRM must not destroy the pending handshake: the valid
        // retransmission still promotes the session.
        let mut valid = Vec::with_capacity(1185);
        valid.push(TAG_PUNCH_CONFIRM_V2);
        valid.extend_from_slice(initiator_static.public.as_bytes());
        valid.extend_from_slice(&initiator_eph_pub);
        valid.extend_from_slice(&mlkem_ct);
        valid.extend_from_slice(&mac2);
        assert!(responder
            .handle_punch_confirm(initiator_addr, &valid)
            .await
            .is_ok());
        assert!(responder.is_connected(&initiator_static.node_id()).await);
        let _ = dh_ee;
    }

    #[tokio::test]
    async fn handshake_v2_resends_the_same_ack_for_a_duplicate_punch() {
        let hp_sock = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
        let peer_sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let peer_addr = peer_sock.local_addr().unwrap();
        let hp = HolePuncher::new(hp_sock, NodeKeypair::generate());
        let initiator = NodeKeypair::generate();
        let eph = EphemeralKeypair::generate();
        let mut punch = Vec::with_capacity(65);
        punch.push(TAG_PUNCH_V2);
        punch.extend_from_slice(initiator.public.as_bytes());
        punch.extend_from_slice(&eph.public_bytes());

        hp.handle_punch(peer_addr, &punch).await.unwrap();
        let mut first = [0u8; 2048];
        let (n1, _) = peer_sock.recv_from(&mut first).await.unwrap();
        assert_eq!(n1, 1281);

        hp.handle_punch(peer_addr, &punch).await.unwrap();
        let mut second = [0u8; 2048];
        let (n2, _) = peer_sock.recv_from(&mut second).await.unwrap();
        assert_eq!(n2, 1281);
        assert_eq!(&first[..n1], &second[..n2]);
    }

    #[test]
    fn token_bucket_refills_and_caps_the_burst() {
        let now = tokio::time::Instant::now();
        let mut bucket = TokenBucket::new(2.0, now);
        assert!(bucket.try_take(2.0, 1.0, now));
        assert!(bucket.try_take(2.0, 1.0, now));
        assert!(!bucket.try_take(2.0, 1.0, now));
        assert!(bucket.try_take(2.0, 1.0, now + Duration::from_secs(1)));
        // An hour of idleness refills only to the capacity, not beyond it.
        let later = now + Duration::from_secs(3600);
        assert!(bucket.try_take(2.0, 1.0, later));
        assert!(bucket.try_take(2.0, 1.0, later));
        assert!(!bucket.try_take(2.0, 1.0, later));
    }

    #[test]
    fn ack_throttle_bounds_each_ip_without_blocking_others() {
        let now = tokio::time::Instant::now();
        let mut throttle = AckThrottle::new(now);
        let noisy: IpAddr = "198.51.100.7".parse().unwrap();
        let quiet: IpAddr = "198.51.100.8".parse().unwrap();
        for _ in 0..ACK_BURST_PER_IP as usize {
            assert!(throttle.allow(noisy, now));
        }
        assert!(!throttle.allow(noisy, now));
        assert!(throttle.allow(quiet, now));
        assert!(throttle.allow(noisy, now + Duration::from_secs(1)));
    }

    #[test]
    fn ack_throttle_has_a_global_ceiling() {
        let now = tokio::time::Instant::now();
        let mut throttle = AckThrottle::new(now);
        for i in 0..ACK_BURST_GLOBAL as usize {
            let ip: IpAddr = IpAddr::V4(std::net::Ipv4Addr::from((i as u32).to_be_bytes()));
            assert!(throttle.allow(ip, now), "global token {i} should pass");
        }
        let extra: IpAddr = "203.0.113.1".parse().unwrap();
        assert!(!throttle.allow(extra, now));
        assert!(throttle.allow(extra, now + Duration::from_secs(1)));
    }
}
