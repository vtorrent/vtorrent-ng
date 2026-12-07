/// Cryptographic primitives for the overlay.
///
/// Key exchange:  hybrid X25519 + ephemeral ML-KEM-768
/// Encryption:    ChaCha20-Poly1305 AEAD (same as WireGuard)
/// Node identity: Curve25519 public key  (32 bytes); PQ authentication is not
///                claimed for the overlay identity.
///
/// Wire format for an encrypted packet:
///   [4 bytes  nonce counter LE] [N bytes ciphertext+tag]
/// The full 96-bit nonce is: counter(4) || sender_pubkey[0..8]
use chacha20poly1305::{
    aead::{Aead, KeyInit},
    ChaCha20Poly1305, Key, Nonce,
};
use ml_kem::kem::{Decapsulate, Encapsulate};
use ml_kem::KeyExport;
use rand::rngs::OsRng;
use rand::RngCore;
use sha2::{Digest, Sha256};
use x25519_dalek::{PublicKey, StaticSecret};
use zeroize::{Zeroize, Zeroizing};

use crate::error::{OverlayError, Result};

/// A node's long-term identity keypair.
#[derive(Clone)]
pub struct NodeKeypair {
    pub secret: StaticSecret,
    pub public: PublicKey,
}

impl NodeKeypair {
    /// Generate a new random keypair.
    pub fn generate() -> Self {
        let secret = StaticSecret::random_from_rng(OsRng);
        let public = PublicKey::from(&secret);
        Self { secret, public }
    }

    /// Load from raw 32-byte secret key bytes.
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        let secret = StaticSecret::from(bytes);
        let public = PublicKey::from(&secret);
        Self { secret, public }
    }

    /// Export the secret key bytes (for persistence).
    pub fn secret_bytes(&self) -> [u8; 32] {
        self.secret.to_bytes()
    }

    /// The node ID is the hex-encoded public key.
    pub fn node_id(&self) -> String {
        hex::encode(self.public.as_bytes())
    }

    /// Raw X25519 DH against a remote public key (32 bytes, unhashed).
    pub fn dh_raw(&self, remote_public: &PublicKey) -> [u8; 32] {
        *self.secret.diffie_hellman(remote_public).as_bytes()
    }

    /// Derive a shared symmetric key with a remote public key.
    pub fn shared_key(&self, remote_public: &PublicKey) -> SharedKey {
        let dh = self.secret.diffie_hellman(remote_public);
        // Hash the DH output to get a uniform 32-byte key (HKDF-lite)
        let mut hasher = Sha256::new();
        hasher.update(dh.as_bytes());
        hasher.update(b"vtorrent-overlay-v1");
        let key_bytes: [u8; 32] = hasher.finalize().into();
        SharedKey(key_bytes)
    }
}

/// Domain-separated SHA256 over a sequence of byte slices.
///
/// Used for handshake MACs and session-key derivation. Length-prefixed
/// fields prevent concatenation ambiguity.
pub fn hash_transcript(domains: &[&[u8]], parts: &[&[u8]]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    for part in domains.iter().chain(parts.iter()) {
        hasher.update((part.len() as u64).to_le_bytes());
        hasher.update(part);
    }
    hasher.finalize().into()
}

/// A symmetric session key derived from X25519 DH.
pub struct SharedKey([u8; 32]);

impl SharedKey {
    /// Create a SharedKey from raw bytes (used when the key was derived externally).
    pub fn from_raw(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }
}

impl Drop for SharedKey {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

impl SharedKey {
    #[cfg(test)]
    pub fn as_bytes(&self) -> [u8; 32] {
        self.0
    }

    /// Encrypt a plaintext payload. Returns ciphertext with 4-byte nonce prefix.
    pub fn encrypt(
        &self,
        counter: u32,
        sender_pubkey: &[u8; 32],
        plaintext: &[u8],
    ) -> Result<Vec<u8>> {
        let cipher = ChaCha20Poly1305::new(Key::from_slice(&self.0));
        let nonce = build_nonce(counter, sender_pubkey);
        let ct = cipher
            .encrypt(&nonce, plaintext)
            .map_err(|e| OverlayError::Crypto(e.to_string()))?;

        let mut out = Vec::with_capacity(4 + ct.len());
        out.extend_from_slice(&counter.to_le_bytes());
        out.extend_from_slice(&ct);
        Ok(out)
    }

    /// Decrypt a payload produced by `encrypt`. Returns plaintext.
    pub fn decrypt(&self, sender_pubkey: &[u8; 32], packet: &[u8]) -> Result<Vec<u8>> {
        if packet.len() < 4 {
            return Err(OverlayError::Crypto("packet too short".into()));
        }
        let counter = u32::from_le_bytes([packet[0], packet[1], packet[2], packet[3]]);
        let cipher = ChaCha20Poly1305::new(Key::from_slice(&self.0));
        let nonce = build_nonce(counter, sender_pubkey);
        cipher
            .decrypt(&nonce, &packet[4..])
            .map_err(|e| OverlayError::Crypto(e.to_string()))
    }
}

/// Build a 12-byte ChaCha20 nonce from a 32-bit counter and the first 8 bytes
/// of the sender's public key. This is deterministic and unique per (session, counter).
fn build_nonce(counter: u32, sender_pubkey: &[u8; 32]) -> Nonce {
    let mut n = [0u8; 12];
    n[0..4].copy_from_slice(&counter.to_le_bytes());
    n[4..12].copy_from_slice(&sender_pubkey[0..8]);
    Nonce::from(n)
}

/// An ephemeral X25519 keypair used for one-shot key agreement during the
/// hole-punch handshake.
///
/// The handshake derives TWO shared secrets from each ephemeral (against the
/// peer's ephemeral and static keys, as in Noise KK), so the underlying
/// scalar is held as a reusable `StaticSecret`; single-use semantics are
/// enforced by consuming the keypair at derivation time.
pub struct EphemeralKeypair {
    secret: StaticSecret,
    public: [u8; 32],
}

impl EphemeralKeypair {
    /// Generate a fresh ephemeral keypair.
    pub fn generate() -> Self {
        let secret = StaticSecret::random_from_rng(OsRng);
        let public = PublicKey::from(&secret);
        Self {
            secret,
            public: *public.as_bytes(),
        }
    }

    /// The ephemeral public key to send to the peer.
    pub fn public_bytes(&self) -> [u8; 32] {
        self.public
    }

    /// Raw X25519 DH against a remote public key (32 bytes, unhashed).
    /// Consumes the keypair (single-use).
    pub fn dh_raw(self, remote_public: &[u8; 32]) -> [u8; 32] {
        let remote = PublicKey::from(*remote_public);
        *self.secret.diffie_hellman(&remote).as_bytes()
    }

    /// Derive the session key from our ephemeral secret and the peer's
    /// ephemeral public key. Consumes the keypair (single-use).
    pub fn shared_key(self, remote_public: &[u8; 32]) -> [u8; 32] {
        let shared = self.dh_raw(remote_public);
        let mut hasher = Sha256::new();
        hasher.update(shared);
        hasher.update(b"vtorrent-overlay-eph-v1");
        hasher.finalize().into()
    }
}

/// Derive the hybrid session key from the three X25519 DH outputs and the
/// ML-KEM shared secret.
pub fn derive_session_key_v2(
    dh_ee: [u8; 32],
    dh_es: [u8; 32],
    dh_se: [u8; 32],
    mlkem_ss: [u8; 32],
) -> [u8; 32] {
    hash_transcript(
        &[b"vtorrent-overlay-sess-v3"],
        &[&dh_ee, &dh_es, &dh_se, &mlkem_ss],
    )
}

/// Reject degenerate X25519 DH outputs.
///
/// X25519 returns zero for low-order points such as all-zero public keys.
/// Without this check, an initiator can force all three DH terms to zero and
/// forge the handshake MACs without any static secret.
pub fn reject_degenerate_dh(dh_ee: &[u8; 32], dh_es: &[u8; 32], dh_se: &[u8; 32]) -> Result<()> {
    if *dh_ee == [0u8; 32] || *dh_es == [0u8; 32] || *dh_se == [0u8; 32] {
        return Err(OverlayError::Crypto(
            "degenerate X25519 handshake output".into(),
        ));
    }
    Ok(())
}

/// An ephemeral ML-KEM-768 keypair used for one handshake.
///
/// Only the 64-byte FIPS 203 seed is retained; the expanded key is derived on
/// demand. The seed is zeroized on drop.
#[derive(Clone)]
pub struct MlKemEphemeral {
    seed: Zeroizing<[u8; 64]>,
}

impl MlKemEphemeral {
    /// Generate a fresh ephemeral keypair.
    pub fn generate() -> Self {
        let mut seed = [0u8; 64];
        rand::rngs::OsRng.fill_bytes(&mut seed);
        Self {
            seed: Zeroizing::new(seed),
        }
    }

    /// Rebuild from the FIPS 203 64-byte seed.
    pub fn from_seed(seed: [u8; 64]) -> Self {
        Self {
            seed: Zeroizing::new(seed),
        }
    }

    /// Export the seed for pending-handshake storage.
    pub fn seed_bytes(&self) -> Zeroizing<[u8; 64]> {
        Zeroizing::new(*self.seed)
    }

    /// The encoded ML-KEM-768 encapsulation key (1184 bytes).
    pub fn public_bytes(&self) -> Vec<u8> {
        self.decapsulation_key()
            .encapsulation_key()
            .to_bytes()
            .as_slice()
            .to_vec()
    }

    /// Decapsulate a ciphertext to the 32-byte shared secret.
    pub fn decapsulate(&self, ciphertext: &[u8]) -> Result<[u8; 32]> {
        let ct = ml_kem::Ciphertext::<ml_kem::MlKem768>::try_from(ciphertext)
            .map_err(|_| OverlayError::Crypto("invalid ML-KEM ciphertext length".into()))?;
        let shared = self.decapsulation_key().decapsulate(&ct);
        shared
            .as_slice()
            .try_into()
            .map_err(|_| OverlayError::Crypto("invalid ML-KEM shared key length".into()))
    }

    fn decapsulation_key(&self) -> ml_kem::DecapsulationKey<ml_kem::MlKem768> {
        let seed = ml_kem::Seed::try_from(self.seed.as_slice())
            .expect("the ML-KEM seed is always 64 bytes");
        ml_kem::DecapsulationKey::from_seed(seed)
    }
}

/// Encapsulate a shared secret to an encoded ML-KEM-768 public key.
pub fn mlkem_encapsulate(encapsulation_key: &[u8]) -> Result<(Vec<u8>, [u8; 32])> {
    let key =
        ml_kem::Key::<ml_kem::EncapsulationKey<ml_kem::MlKem768>>::try_from(encapsulation_key)
            .map_err(|_| OverlayError::Crypto("invalid ML-KEM public key length".into()))?;
    let ek = ml_kem::EncapsulationKey::<ml_kem::MlKem768>::new(&key)
        .map_err(|_| OverlayError::Crypto("invalid ML-KEM public key".into()))?;
    let (ciphertext, shared) = ek.encapsulate();
    let shared: [u8; 32] = shared
        .as_slice()
        .try_into()
        .map_err(|_| OverlayError::Crypto("invalid ML-KEM shared key length".into()))?;
    Ok((ciphertext.as_slice().to_vec(), shared))
}

/// Compute all three handshake DH outputs as the INITIATOR.
///
/// Returns `(dh_ee, dh_es, dh_se)` where `es` mixes the RESPONDER's static
/// key and `se` mixes the INITIATOR's static key. Borrows the ephemeral.
pub fn initiator_handshake_dhs(
    eph: &EphemeralKeypair,
    our_static: &NodeKeypair,
    peer_eph: &[u8; 32],
    peer_static: &[u8; 32],
) -> ([u8; 32], [u8; 32], [u8; 32]) {
    let peer_eph_pub = PublicKey::from(*peer_eph);
    let peer_static_pub = PublicKey::from(*peer_static);
    let ee = *eph.secret.diffie_hellman(&peer_eph_pub).as_bytes();
    let es = *eph.secret.diffie_hellman(&peer_static_pub).as_bytes();
    let se = our_static.dh_raw(&peer_eph_pub);
    (ee, es, se)
}

/// Compute all three handshake DH outputs as the RESPONDER.
///
/// Returns `(dh_ee, dh_es, dh_se)` matching [`derive_session_key`] argument
/// order (`es` = initiator-ephemeral × OUR static). Borrows the ephemeral.
pub fn responder_handshake_dhs(
    eph: &EphemeralKeypair,
    our_static: &NodeKeypair,
    peer_eph: &[u8; 32],
    peer_static: &[u8; 32],
) -> ([u8; 32], [u8; 32], [u8; 32]) {
    let peer_eph_pub = PublicKey::from(*peer_eph);
    let peer_static_pub = PublicKey::from(*peer_static);
    let ee = *eph.secret.diffie_hellman(&peer_eph_pub).as_bytes();
    let es = our_static.dh_raw(&peer_eph_pub);
    let se = *eph.secret.diffie_hellman(&peer_static_pub).as_bytes();
    (ee, es, se)
}

// ─── Tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_keypair_generate_and_node_id() {
        let kp = NodeKeypair::generate();
        let id = kp.node_id();
        assert_eq!(id.len(), 64); // 32 bytes hex
    }

    #[test]
    fn test_shared_key_encrypt_decrypt_roundtrip() {
        let alice = NodeKeypair::generate();
        let bob = NodeKeypair::generate();

        let alice_shared = alice.shared_key(&bob.public);
        let bob_shared = bob.shared_key(&alice.public);

        let plaintext = b"hello vtorrent overlay";
        let ct = alice_shared
            .encrypt(1, alice.public.as_bytes(), plaintext)
            .unwrap();
        let pt = bob_shared.decrypt(alice.public.as_bytes(), &ct).unwrap();

        assert_eq!(pt, plaintext);
    }

    #[test]
    fn test_shared_key_wrong_counter_fails() {
        let alice = NodeKeypair::generate();
        let bob = NodeKeypair::generate();

        let alice_shared = alice.shared_key(&bob.public);
        let bob_shared = bob.shared_key(&alice.public);

        let plaintext = b"test";
        let mut ct = alice_shared
            .encrypt(1, alice.public.as_bytes(), plaintext)
            .unwrap();
        // Tamper with the counter
        ct[0] ^= 0xff;
        assert!(bob_shared.decrypt(alice.public.as_bytes(), &ct).is_err());
    }

    #[test]
    fn test_keypair_roundtrip_from_bytes() {
        let kp = NodeKeypair::generate();
        let bytes = kp.secret_bytes();
        let kp2 = NodeKeypair::from_bytes(bytes);
        assert_eq!(kp.public.as_bytes(), kp2.public.as_bytes());
    }

    #[test]
    fn test_ephemeral_dh_produces_32_bytes() {
        let a = EphemeralKeypair::generate();
        let b = EphemeralKeypair::generate();
        let a_pub = a.public_bytes();
        let b_pub = b.public_bytes();
        let ka = a.shared_key(&b_pub);
        let kb = b.shared_key(&a_pub);
        assert_eq!(ka.len(), 32);
        assert_eq!(kb.len(), 32);
        assert_eq!(ka, kb);
    }

    #[test]
    fn mlkem_ephemeral_round_trip_and_tamper() {
        let seed = [0x11u8; 64];
        let responder = MlKemEphemeral::from_seed(seed);
        let ek = responder.public_bytes();
        assert_eq!(ek.len(), 1184);

        let (ct, ss_send) = mlkem_encapsulate(&ek).unwrap();
        assert_eq!(ct.len(), 1088);
        assert_eq!(responder.decapsulate(&ct).unwrap(), ss_send);

        let mut tampered = ct.clone();
        tampered[0] ^= 0xff;
        assert_ne!(responder.decapsulate(&tampered).unwrap(), ss_send);

        assert_eq!(
            MlKemEphemeral::from_seed(seed).public_bytes(),
            responder.public_bytes(),
            "the seed must be deterministic"
        );
    }
}
