use chacha20poly1305::aead::AeadInPlace;
use chacha20poly1305::{ChaCha20Poly1305, Key, KeyInit, Nonce, Tag};
use rand::rngs::OsRng;
use rand::RngCore;
use sha2::{Digest, Sha256};
use snow::params::{CipherChoice, DHChoice, HashChoice, NoiseParams};
use snow::resolvers::CryptoResolver;
use snow::types::{Cipher, Dh, Hash, Random};
use snow::{Builder, HandshakeState};
use x25519_dalek::{PublicKey as X25519PublicKey, StaticSecret};

use crate::error::{ChatError, Result};
use crate::identity::{ChatIdentity, ChatNetwork};
use crate::session::Session;

const NOISE_PATTERN: &str = "Noise_IK_25519_ChaChaPoly_SHA256";
const MAX_NOISE_MESSAGE: usize = 65_535;
const TAG_LEN: usize = 16;

pub(crate) fn snow_error(error: snow::Error) -> ChatError {
    match error {
        snow::Error::Decrypt => ChatError::Decrypt,
        snow::Error::State(snow::error::StateProblem::Exhausted) => ChatError::SessionExhausted,
        other => ChatError::Noise(other.to_string()),
    }
}

/// Reject low-order X25519 public keys before they reach a Diffie-Hellman exchange.
pub fn validate_x25519_public(key: &[u8; 32]) -> Result<()> {
    let validator = StaticSecret::from([0x42u8; 32]);
    let shared = validator.diffie_hellman(&X25519PublicKey::from(*key));
    if shared.as_bytes().iter().all(|byte| *byte == 0) {
        return Err(ChatError::Noise("low-order X25519 public key".into()));
    }
    Ok(())
}

struct SnowRng;

impl Random for SnowRng {
    fn try_fill_bytes(&mut self, dest: &mut [u8]) -> std::result::Result<(), snow::Error> {
        <OsRng as RngCore>::try_fill_bytes(&mut OsRng, dest).map_err(|_| snow::Error::Rng)
    }
}

struct X25519Dh {
    secret: StaticSecret,
    public: [u8; 32],
}

impl Default for X25519Dh {
    fn default() -> Self {
        Self {
            secret: StaticSecret::from([0u8; 32]),
            public: [0u8; 32],
        }
    }
}

impl Dh for X25519Dh {
    fn name(&self) -> &'static str {
        "25519"
    }

    fn pub_len(&self) -> usize {
        32
    }

    fn priv_len(&self) -> usize {
        32
    }

    fn set(&mut self, privkey: &[u8]) {
        let mut bytes = [0u8; 32];
        let len = privkey.len().min(32);
        bytes[..len].copy_from_slice(&privkey[..len]);
        self.secret = StaticSecret::from(bytes);
        self.public = X25519PublicKey::from(&self.secret).to_bytes();
    }

    fn generate(&mut self, rng: &mut dyn Random) -> std::result::Result<(), snow::Error> {
        let mut bytes = [0u8; 32];
        rng.try_fill_bytes(&mut bytes)?;
        self.secret = StaticSecret::from(bytes);
        self.public = X25519PublicKey::from(&self.secret).to_bytes();
        Ok(())
    }

    fn pubkey(&self) -> &[u8] {
        &self.public
    }

    fn privkey(&self) -> &[u8] {
        self.secret.as_bytes()
    }

    fn dh(&self, pubkey: &[u8], out: &mut [u8]) -> std::result::Result<(), snow::Error> {
        if pubkey.len() < 32 || out.len() < 32 {
            return Err(snow::Error::Dh);
        }
        let mut peer = [0u8; 32];
        peer.copy_from_slice(&pubkey[..32]);
        let shared = self.secret.diffie_hellman(&X25519PublicKey::from(peer));
        if shared.as_bytes().iter().all(|byte| *byte == 0) {
            return Err(snow::Error::Dh);
        }
        out[..32].copy_from_slice(shared.as_bytes());
        Ok(())
    }
}

struct Sha256Hash {
    hasher: Sha256,
}

impl Default for Sha256Hash {
    fn default() -> Self {
        Self {
            hasher: Sha256::new(),
        }
    }
}

impl Hash for Sha256Hash {
    fn name(&self) -> &'static str {
        "SHA256"
    }

    fn block_len(&self) -> usize {
        64
    }

    fn hash_len(&self) -> usize {
        32
    }

    fn reset(&mut self) {
        self.hasher = Sha256::new();
    }

    fn input(&mut self, data: &[u8]) {
        self.hasher.update(data);
    }

    fn result(&mut self, out: &mut [u8]) {
        let digest = self.hasher.finalize_reset();
        let len = out.len().min(digest.len());
        out[..len].copy_from_slice(&digest[..len]);
    }
}

#[derive(Default)]
struct ChaChaPolyCipher {
    key: [u8; 32],
}

impl ChaChaPolyCipher {
    fn cipher(&self) -> ChaCha20Poly1305 {
        ChaCha20Poly1305::new(Key::from_slice(&self.key))
    }

    fn nonce(counter: u64) -> Nonce {
        let mut bytes = [0u8; 12];
        bytes[4..].copy_from_slice(&counter.to_le_bytes());
        *Nonce::from_slice(&bytes)
    }
}

impl Cipher for ChaChaPolyCipher {
    fn name(&self) -> &'static str {
        "ChaChaPoly"
    }

    fn set(&mut self, key: &[u8; 32]) {
        self.key = *key;
    }

    fn encrypt(&self, nonce: u64, authtext: &[u8], plaintext: &[u8], out: &mut [u8]) -> usize {
        let cipher = self.cipher();
        let nonce = Self::nonce(nonce);
        let body = &mut out[..plaintext.len()];
        body.copy_from_slice(plaintext);
        let tag = cipher
            .encrypt_in_place_detached(&nonce, authtext, body)
            .expect("ChaChaPoly encryption cannot fail for in-memory buffers");
        out[plaintext.len()..plaintext.len() + TAG_LEN].copy_from_slice(&tag);
        plaintext.len() + TAG_LEN
    }

    fn decrypt(
        &self,
        nonce: u64,
        authtext: &[u8],
        ciphertext: &[u8],
        out: &mut [u8],
    ) -> std::result::Result<usize, snow::Error> {
        if ciphertext.len() < TAG_LEN || out.len() < ciphertext.len() - TAG_LEN {
            return Err(snow::Error::Decrypt);
        }
        let (message, tag) = ciphertext.split_at(ciphertext.len() - TAG_LEN);
        let body = &mut out[..message.len()];
        body.copy_from_slice(message);
        let cipher = self.cipher();
        let nonce = Self::nonce(nonce);
        cipher
            .decrypt_in_place_detached(&nonce, authtext, body, Tag::from_slice(tag))
            .map_err(|_| snow::Error::Decrypt)?;
        Ok(message.len())
    }
}

struct ChatResolver;

impl CryptoResolver for ChatResolver {
    fn resolve_rng(&self) -> Option<Box<dyn Random>> {
        Some(Box::new(SnowRng))
    }

    fn resolve_dh(&self, choice: &DHChoice) -> Option<Box<dyn Dh>> {
        match choice {
            DHChoice::Curve25519 => Some(Box::new(X25519Dh::default())),
            _ => None,
        }
    }

    fn resolve_hash(&self, choice: &HashChoice) -> Option<Box<dyn Hash>> {
        match choice {
            HashChoice::SHA256 => Some(Box::new(Sha256Hash::default())),
            _ => None,
        }
    }

    fn resolve_cipher(&self, choice: &CipherChoice) -> Option<Box<dyn Cipher>> {
        match choice {
            CipherChoice::ChaChaPoly => Some(Box::new(ChaChaPolyCipher::default())),
            _ => None,
        }
    }
}

fn prologue(
    network: ChatNetwork,
    session_id: [u8; 16],
    initiator_overlay: [u8; 32],
    responder_overlay: [u8; 32],
) -> Vec<u8> {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(b"vtorrent-chat-v1\0");
    bytes.extend_from_slice(network.as_str().as_bytes());
    bytes.push(0);
    bytes.extend_from_slice(&session_id);
    bytes.extend_from_slice(&initiator_overlay);
    bytes.extend_from_slice(&responder_overlay);
    bytes
}

fn noise_params() -> Result<NoiseParams> {
    NOISE_PATTERN.parse().map_err(snow_error)
}

/// Noise IK handshake wrapper for a chat session.
pub struct Handshake {
    state: HandshakeState,
    session_id: [u8; 16],
}

impl Handshake {
    /// Start an IK handshake pinned to the responder's Noise key.
    pub fn initiator(
        identity: &ChatIdentity,
        remote_noise: [u8; 32],
        network: ChatNetwork,
        session_id: [u8; 16],
        initiator_overlay: [u8; 32],
        responder_overlay: [u8; 32],
    ) -> Result<Self> {
        validate_x25519_public(&identity.noise_public())?;
        validate_x25519_public(&remote_noise)?;
        let prologue = prologue(network, session_id, initiator_overlay, responder_overlay);
        let builder = Builder::with_resolver(noise_params()?, Box::new(ChatResolver))
            .local_private_key(identity.noise_secret())
            .map_err(snow_error)?
            .remote_public_key(&remote_noise)
            .map_err(snow_error)?
            .prologue(&prologue)
            .map_err(snow_error)?;
        let state = builder.build_initiator().map_err(snow_error)?;
        Ok(Self { state, session_id })
    }

    /// Start an IK responder handshake for the local chat identity.
    pub fn responder(
        identity: &ChatIdentity,
        network: ChatNetwork,
        session_id: [u8; 16],
        initiator_overlay: [u8; 32],
        responder_overlay: [u8; 32],
    ) -> Result<Self> {
        Self::responder_with_public(
            identity.noise_secret(),
            &identity.noise_public(),
            network,
            session_id,
            initiator_overlay,
            responder_overlay,
        )
    }

    fn responder_with_public(
        noise_secret: &[u8; 32],
        noise_public: &[u8; 32],
        network: ChatNetwork,
        session_id: [u8; 16],
        initiator_overlay: [u8; 32],
        responder_overlay: [u8; 32],
    ) -> Result<Self> {
        validate_x25519_public(noise_public)?;
        let prologue = prologue(network, session_id, initiator_overlay, responder_overlay);
        let builder = Builder::with_resolver(noise_params()?, Box::new(ChatResolver))
            .local_private_key(noise_secret)
            .map_err(snow_error)?
            .prologue(&prologue)
            .map_err(snow_error)?;
        let state = builder.build_responder().map_err(snow_error)?;
        Ok(Self { state, session_id })
    }

    /// Write the next handshake message carrying `payload`.
    pub fn write(&mut self, payload: &[u8]) -> Result<Vec<u8>> {
        if payload.len() > MAX_NOISE_MESSAGE {
            return Err(ChatError::Noise("handshake payload too large".into()));
        }
        let mut message = vec![0u8; payload.len() + 128];
        let len = self
            .state
            .write_message(payload, &mut message)
            .map_err(snow_error)?;
        message.truncate(len);
        Ok(message)
    }

    /// Read the next handshake message and return its payload.
    pub fn read(&mut self, message: &[u8]) -> Result<Vec<u8>> {
        if message.len() > MAX_NOISE_MESSAGE {
            return Err(ChatError::Noise("handshake message too large".into()));
        }
        let mut payload = vec![0u8; message.len()];
        let len = self
            .state
            .read_message(message, &mut payload)
            .map_err(snow_error)?;
        payload.truncate(len);
        Ok(payload)
    }

    /// Authenticated remote static Noise key, once known.
    pub fn remote_static(&self) -> Option<[u8; 32]> {
        let bytes = self.state.get_remote_static()?;
        if bytes.len() < 32 {
            return None;
        }
        let mut key = [0u8; 32];
        key.copy_from_slice(&bytes[..32]);
        Some(key)
    }

    /// Finish the handshake and turn it into a stateless transport session.
    pub fn into_session(self) -> Result<Session> {
        if !self.state.is_handshake_finished() {
            return Err(ChatError::Noise("handshake is not finished".into()));
        }
        let Self { state, session_id } = self;
        let transport = state.into_stateless_transport_mode().map_err(snow_error)?;
        Ok(Session::new(transport, session_id))
    }
}

#[cfg(test)]
mod tests {
    use crate::identity::{ChatIdentity, ChatNetwork, ChatSecrets};
    use crate::noise::{validate_x25519_public, Handshake};

    fn identity(tag: u8) -> ChatIdentity {
        let secrets = ChatSecrets::from_parts(
            [tag; 16],
            [tag.wrapping_add(1); 32],
            [tag.wrapping_add(2); 32],
            [tag.wrapping_add(3); 32],
            1_700_000_000,
        );
        ChatIdentity::from_secrets(&secrets).unwrap()
    }

    fn handshake_pair() -> (Handshake, Handshake, ChatIdentity, ChatIdentity) {
        let initiator_id = identity(0x11);
        let responder_id = identity(0x22);
        let session_id = [0x44; 16];
        let initiator_overlay = [0xaa; 32];
        let responder_overlay = [0xbb; 32];
        let initiator = Handshake::initiator(
            &initiator_id,
            responder_id.noise_public(),
            ChatNetwork::Testnet,
            session_id,
            initiator_overlay,
            responder_overlay,
        )
        .unwrap();
        let responder = Handshake::responder(
            &responder_id,
            ChatNetwork::Testnet,
            session_id,
            initiator_overlay,
            responder_overlay,
        )
        .unwrap();
        (initiator, responder, initiator_id, responder_id)
    }

    #[test]
    fn ik_handshake_round_trips_with_payloads() {
        let (mut initiator, mut responder, initiator_id, responder_id) = handshake_pair();

        let message1 = initiator.write(b"token").unwrap();
        assert_eq!(responder.read(&message1).unwrap(), b"token");
        assert_eq!(
            responder.remote_static().unwrap(),
            initiator_id.noise_public()
        );

        let message2 = responder.write(b"assertion").unwrap();
        assert_eq!(initiator.read(&message2).unwrap(), b"assertion");
        assert_eq!(
            initiator.remote_static().unwrap(),
            responder_id.noise_public()
        );

        let mut initiator_session = initiator.into_session().unwrap();
        let mut responder_session = responder.into_session().unwrap();
        assert_eq!(initiator_session.session_id(), [0x44; 16]);
        assert_eq!(responder_session.session_id(), [0x44; 16]);

        let (nonce, ciphertext) = initiator_session.seal(b"header", b"hello").unwrap();
        assert_eq!(nonce, 0);
        assert_eq!(
            responder_session
                .open(nonce, b"header", &ciphertext)
                .unwrap(),
            b"hello"
        );

        let (nonce, ciphertext) = responder_session.seal(b"header", b"world").unwrap();
        assert_eq!(nonce, 0);
        assert_eq!(
            initiator_session
                .open(nonce, b"header", &ciphertext)
                .unwrap(),
            b"world"
        );
    }

    #[test]
    fn ik_rejects_wrong_prologue_pinned_key_and_tampering() {
        let initiator_id = identity(0x11);
        let responder_id = identity(0x22);
        let session_id = [0x44; 16];
        let initiator_overlay = [0xaa; 32];
        let responder_overlay = [0xbb; 32];

        let mut initiator = Handshake::initiator(
            &initiator_id,
            responder_id.noise_public(),
            ChatNetwork::Testnet,
            session_id,
            initiator_overlay,
            responder_overlay,
        )
        .unwrap();
        let message1 = initiator.write(b"token").unwrap();

        let mut wrong_prologue = Handshake::responder(
            &responder_id,
            ChatNetwork::Testnet,
            session_id,
            [0xab; 32],
            responder_overlay,
        )
        .unwrap();
        assert!(wrong_prologue.read(&message1).is_err());

        let mut wrong_network = Handshake::responder(
            &responder_id,
            ChatNetwork::Mainnet,
            session_id,
            initiator_overlay,
            responder_overlay,
        )
        .unwrap();
        assert!(wrong_network.read(&message1).is_err());

        let mut wrong_pinned = responder_id.noise_public();
        wrong_pinned[0] ^= 0x01;
        let mut wrong_initiator = Handshake::initiator(
            &initiator_id,
            wrong_pinned,
            ChatNetwork::Testnet,
            session_id,
            initiator_overlay,
            responder_overlay,
        )
        .unwrap();
        let wrong_message1 = wrong_initiator.write(b"token").unwrap();
        let mut responder = Handshake::responder(
            &responder_id,
            ChatNetwork::Testnet,
            session_id,
            initiator_overlay,
            responder_overlay,
        )
        .unwrap();
        assert!(responder.read(&wrong_message1).is_err());

        let mut tampered = message1.clone();
        let last = tampered.len() - 1;
        tampered[last] ^= 0x01;
        let mut responder = Handshake::responder(
            &responder_id,
            ChatNetwork::Testnet,
            session_id,
            initiator_overlay,
            responder_overlay,
        )
        .unwrap();
        assert!(responder.read(&tampered).is_err());
    }

    #[test]
    fn ik_rejects_low_order_keys() {
        let initiator_id = identity(0x11);
        let responder_id = identity(0x22);
        let session_id = [0x44; 16];
        let initiator_overlay = [0xaa; 32];
        let responder_overlay = [0xbb; 32];
        let mut one = [0u8; 32];
        one[0] = 1;

        for key in [[0u8; 32], one] {
            assert!(validate_x25519_public(&key).is_err());
            assert!(Handshake::initiator(
                &initiator_id,
                key,
                ChatNetwork::Testnet,
                session_id,
                initiator_overlay,
                responder_overlay,
            )
            .is_err());
            assert!(Handshake::responder_with_public(
                responder_id.noise_secret(),
                &key,
                ChatNetwork::Testnet,
                session_id,
                initiator_overlay,
                responder_overlay,
            )
            .is_err());
        }

        let (mut initiator, mut responder, _, _) = handshake_pair();
        let message1 = initiator.write(b"token").unwrap();
        let mut tampered1 = message1.clone();
        tampered1[..32].copy_from_slice(&[0u8; 32]);
        assert!(responder.read(&tampered1).is_err());

        let mut responder = Handshake::responder(
            &responder_id,
            ChatNetwork::Testnet,
            session_id,
            initiator_overlay,
            responder_overlay,
        )
        .unwrap();
        assert_eq!(responder.read(&message1).unwrap(), b"token");
        let message2 = responder.write(b"assertion").unwrap();
        let mut tampered2 = message2;
        tampered2[..32].copy_from_slice(&one);
        assert!(initiator.read(&tampered2).is_err());
    }
}
