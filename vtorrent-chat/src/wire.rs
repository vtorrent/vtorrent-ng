use secp256k1::{ecdsa::Signature, Message, PublicKey, SecretKey, SECP256K1};
use vtorrent_core::crypto::sha256d;

use crate::error::{ChatError, Result};
use crate::identity::{ChatIdentity, ChatNetwork};
use crate::noise::validate_x25519_public;

/// Current chat wire protocol version.
pub const CHAT_WIRE_VERSION: u8 = 1;
/// Maximum encoded outer chat frame, excluding the NetMessage envelope.
pub const MAX_CHAT_FRAME: usize = 1_131;
/// Maximum body bytes carried by one transport fragment.
pub const MAX_FRAGMENT_BODY: usize = 960;
/// Maximum reassembled message body bytes.
pub const MAX_MESSAGE_BODY: usize = 8_192;
/// Maximum fragments in one message.
pub const MAX_FRAGMENTS: usize = 9;
/// Maximum total overlay UDP payload.
pub const MAX_CHAT_DATAGRAM: usize = 1_200;
/// Allowed clock skew for assertion and frame timestamps.
pub const MAX_CLOCK_SKEW_SECS: u64 = 300;
/// Maximum identity assertion lifetime.
pub const MAX_IDENTITY_TTL_SECS: u64 = 86_400;
/// Flag marking a `Message` frame as carrying a structured JSON payload.
pub const FLAG_STRUCTURED: u8 = 0x01;

const IDENTITY_DOMAIN: &[u8] = b"vtorrent-chat-identity-v1";
const ASSERTION_LEN: usize = 179;
const ASSERTION_FIELDS_LEN: usize = ASSERTION_LEN - 64;
const HANDSHAKE_BASE_LEN: usize = 1 + 2 + ASSERTION_LEN + 1;
const HANDSHAKE_MAX_LEN: usize = HANDSHAKE_BASE_LEN + 32;
const OUTER_HEADER_LEN: usize = 1 + 1 + 16;
const OUTER_TRANSPORT_HEADER_LEN: usize = OUTER_HEADER_LEN + 8;
const TRANSPORT_HEADER_LEN: usize = 1 + 1 + 1 + 1 + 1 + 16 + 16 + 8 + 32 + 32 + 2;

fn read_array<const N: usize>(bytes: &[u8], offset: usize) -> Result<[u8; N]> {
    let end = offset
        .checked_add(N)
        .ok_or_else(|| ChatError::Serialization("chat wire length overflow".into()))?;
    let slice = bytes
        .get(offset..end)
        .ok_or_else(|| ChatError::Serialization("truncated chat wire record".into()))?;
    slice
        .try_into()
        .map_err(|_| ChatError::Serialization("truncated chat wire record".into()))
}

fn validate_identity_lifetime(issued_at: u64, expires_at: u64) -> Result<()> {
    if expires_at <= issued_at {
        return Err(ChatError::Serialization(
            "chat identity assertion expires before it is issued".into(),
        ));
    }
    if expires_at - issued_at > MAX_IDENTITY_TTL_SECS {
        return Err(ChatError::Serialization(
            "chat identity assertion lifetime exceeds 24 hours".into(),
        ));
    }
    Ok(())
}

fn identity_digest(fields: &[u8]) -> [u8; 32] {
    let mut message = Vec::with_capacity(IDENTITY_DOMAIN.len() + fields.len());
    message.extend_from_slice(IDENTITY_DOMAIN);
    message.extend_from_slice(fields);
    sha256d(&message)
}

/// Signed binding of a chat signing key, Noise key, and overlay node ID.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatIdentityAssertion {
    pub version: u8,
    pub network: ChatNetwork,
    pub signing_key: [u8; 33],
    pub noise_key: [u8; 32],
    pub overlay_node_id: [u8; 32],
    pub issued_at: u64,
    pub expires_at: u64,
    pub signature: [u8; 64],
}

impl ChatIdentityAssertion {
    /// Build and sign an identity assertion with the chat signing key.
    pub fn sign(
        identity: &ChatIdentity,
        network: ChatNetwork,
        overlay_node_id: [u8; 32],
        issued_at: u64,
        expires_at: u64,
    ) -> Result<Self> {
        validate_identity_lifetime(issued_at, expires_at)?;
        let mut assertion = Self {
            version: CHAT_WIRE_VERSION,
            network,
            signing_key: identity.signing_public(),
            noise_key: identity.noise_public(),
            overlay_node_id,
            issued_at,
            expires_at,
            signature: [0u8; 64],
        };
        let secret = SecretKey::from_slice(identity.signing_seed())
            .map_err(|_| ChatError::Serialization("invalid chat signing seed".into()))?;
        let digest = identity_digest(&assertion.fields_bytes());
        let signature = SECP256K1.sign_ecdsa(&Message::from_digest(digest), &secret);
        assertion.signature = signature.serialize_compact();
        Ok(assertion)
    }

    fn fields_bytes(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(ASSERTION_FIELDS_LEN);
        bytes.push(self.version);
        bytes.push(self.network.byte());
        bytes.extend_from_slice(&self.signing_key);
        bytes.extend_from_slice(&self.noise_key);
        bytes.extend_from_slice(&self.overlay_node_id);
        bytes.extend_from_slice(&self.issued_at.to_le_bytes());
        bytes.extend_from_slice(&self.expires_at.to_le_bytes());
        bytes
    }

    /// Canonical assertion encoding.
    pub fn encode(&self) -> Vec<u8> {
        let mut bytes = self.fields_bytes();
        bytes.extend_from_slice(&self.signature);
        bytes
    }

    /// Decode an assertion, rejecting malformed lengths, keys, and versions.
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() != ASSERTION_LEN {
            return Err(ChatError::Serialization(format!(
                "chat identity assertion must be {ASSERTION_LEN} bytes"
            )));
        }
        let version = bytes[0];
        if version != CHAT_WIRE_VERSION {
            return Err(ChatError::Serialization(format!(
                "unsupported chat identity assertion version {version}"
            )));
        }
        let network = ChatNetwork::from_byte(bytes[1])?;
        let signing_key = read_array::<33>(bytes, 2)?;
        PublicKey::from_slice(&signing_key)
            .map_err(|_| ChatError::Serialization("invalid chat signing key".into()))?;
        let noise_key = read_array::<32>(bytes, 35)?;
        validate_x25519_public(&noise_key)
            .map_err(|_| ChatError::Serialization("invalid chat Noise key".into()))?;
        let overlay_node_id = read_array::<32>(bytes, 67)?;
        let issued_at = u64::from_le_bytes(read_array::<8>(bytes, 99)?);
        let expires_at = u64::from_le_bytes(read_array::<8>(bytes, 107)?);
        validate_identity_lifetime(issued_at, expires_at)?;
        let signature = read_array::<64>(bytes, 115)?;
        Ok(Self {
            version,
            network,
            signing_key,
            noise_key,
            overlay_node_id,
            issued_at,
            expires_at,
            signature,
        })
    }

    /// Verify signature, lifetime, and key/overlay binding.
    pub fn verify(
        &self,
        now: u64,
        expected_network: ChatNetwork,
        expected_noise: [u8; 32],
        expected_overlay: [u8; 32],
    ) -> Result<()> {
        if self.version != CHAT_WIRE_VERSION {
            return Err(ChatError::Serialization(format!(
                "unsupported chat identity assertion version {}",
                self.version
            )));
        }
        validate_identity_lifetime(self.issued_at, self.expires_at)?;
        if self.network != expected_network {
            return Err(ChatError::WrongNetwork);
        }
        validate_x25519_public(&self.noise_key)?;
        if self.noise_key != expected_noise {
            return Err(ChatError::IdentityChanged);
        }
        if self.overlay_node_id != expected_overlay {
            return Err(ChatError::IdentityChanged);
        }
        if self.issued_at > now.saturating_add(MAX_CLOCK_SKEW_SECS) {
            return Err(ChatError::Serialization(
                "chat identity assertion was issued in the future".into(),
            ));
        }
        if self.expires_at <= now {
            return Err(ChatError::Expired);
        }
        let public =
            PublicKey::from_slice(&self.signing_key).map_err(|_| ChatError::BadSignature)?;
        let signature =
            Signature::from_compact(&self.signature).map_err(|_| ChatError::BadSignature)?;
        let digest = identity_digest(&self.fields_bytes());
        SECP256K1
            .verify_ecdsa(&Message::from_digest(digest), &signature, &public)
            .map_err(|_| ChatError::BadSignature)
    }
}

/// Handshake message payload carrying an identity assertion and optional token.
#[derive(Clone, PartialEq, Eq)]
pub struct HandshakePayload {
    pub assertion: ChatIdentityAssertion,
    pub invitation_token: Option<[u8; 32]>,
}

impl std::fmt::Debug for HandshakePayload {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HandshakePayload")
            .field("assertion", &self.assertion)
            .field(
                "invitation_token",
                &self.invitation_token.as_ref().map(|_| "[REDACTED]"),
            )
            .finish()
    }
}

impl HandshakePayload {
    /// Canonical handshake payload encoding.
    pub fn encode(&self) -> Vec<u8> {
        let assertion = self.assertion.encode();
        let mut bytes = Vec::with_capacity(HANDSHAKE_MAX_LEN);
        bytes.push(CHAT_WIRE_VERSION);
        bytes.extend_from_slice(&(ASSERTION_LEN as u16).to_le_bytes());
        bytes.extend_from_slice(&assertion);
        match self.invitation_token {
            Some(token) => {
                bytes.push(1);
                bytes.extend_from_slice(&token);
            }
            None => bytes.push(0),
        }
        bytes
    }

    /// Decode a handshake payload, rejecting wrong assertion lengths and trailing bytes.
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() > HANDSHAKE_MAX_LEN {
            return Err(ChatError::Serialization(
                "chat handshake payload exceeds maximum size".into(),
            ));
        }
        if bytes.len() < HANDSHAKE_BASE_LEN {
            return Err(ChatError::Serialization(
                "truncated chat handshake payload".into(),
            ));
        }
        let version = bytes[0];
        if version != CHAT_WIRE_VERSION {
            return Err(ChatError::Serialization(format!(
                "unsupported chat handshake payload version {version}"
            )));
        }
        let assertion_len = u16::from_le_bytes([bytes[1], bytes[2]]);
        if assertion_len as usize != ASSERTION_LEN {
            return Err(ChatError::Serialization(format!(
                "chat identity assertion must be {ASSERTION_LEN} bytes"
            )));
        }
        let assertion = ChatIdentityAssertion::decode(
            bytes
                .get(3..3 + ASSERTION_LEN)
                .ok_or_else(|| ChatError::Serialization("truncated chat assertion".into()))?,
        )?;
        let flag_offset = 3 + ASSERTION_LEN;
        let invitation_token = match bytes[flag_offset] {
            0 => {
                if bytes.len() != HANDSHAKE_BASE_LEN {
                    return Err(ChatError::Serialization(
                        "trailing bytes in chat handshake payload".into(),
                    ));
                }
                None
            }
            1 => {
                if bytes.len() < HANDSHAKE_MAX_LEN {
                    return Err(ChatError::Serialization(
                        "truncated chat invitation token".into(),
                    ));
                }
                if bytes.len() != HANDSHAKE_MAX_LEN {
                    return Err(ChatError::Serialization(
                        "trailing bytes in chat handshake payload".into(),
                    ));
                }
                Some(read_array::<32>(bytes, HANDSHAKE_BASE_LEN)?)
            }
            other => {
                return Err(ChatError::Serialization(format!(
                    "invalid chat invitation token flag {other}"
                )));
            }
        };
        Ok(Self {
            assertion,
            invitation_token,
        })
    }
}

/// Outer chat frame wrapping a Noise handshake or transport message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OuterFrame {
    Handshake {
        session_id: [u8; 16],
        message: Vec<u8>,
    },
    Transport {
        session_id: [u8; 16],
        nonce: u64,
        ciphertext: Vec<u8>,
    },
}

impl OuterFrame {
    /// Canonical outer frame encoding.
    pub fn encode(&self) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.push(CHAT_WIRE_VERSION);
        match self {
            Self::Handshake {
                session_id,
                message,
            } => {
                bytes.push(0);
                bytes.extend_from_slice(session_id);
                bytes.extend_from_slice(message);
            }
            Self::Transport {
                session_id,
                nonce,
                ciphertext,
            } => {
                bytes.push(1);
                bytes.extend_from_slice(session_id);
                bytes.extend_from_slice(&nonce.to_le_bytes());
                bytes.extend_from_slice(ciphertext);
            }
        }
        bytes
    }

    /// Decode an outer frame, rejecting frames over `MAX_CHAT_FRAME`.
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() > MAX_CHAT_FRAME {
            return Err(ChatError::Serialization(format!(
                "chat frame exceeds {MAX_CHAT_FRAME} bytes"
            )));
        }
        if bytes.len() < OUTER_HEADER_LEN {
            return Err(ChatError::Serialization(
                "truncated chat outer frame".into(),
            ));
        }
        let version = bytes[0];
        if version != CHAT_WIRE_VERSION {
            return Err(ChatError::Serialization(format!(
                "unsupported chat outer frame version {version}"
            )));
        }
        let frame_type = bytes[1];
        let session_id = read_array::<16>(bytes, 2)?;
        match frame_type {
            0 => Ok(Self::Handshake {
                session_id,
                message: bytes[OUTER_HEADER_LEN..].to_vec(),
            }),
            1 => {
                let nonce = u64::from_le_bytes(read_array::<8>(bytes, OUTER_HEADER_LEN)?);
                let ciphertext = bytes
                    .get(OUTER_TRANSPORT_HEADER_LEN..)
                    .ok_or_else(|| {
                        ChatError::Serialization("truncated chat transport frame".into())
                    })?
                    .to_vec();
                Ok(Self::Transport {
                    session_id,
                    nonce,
                    ciphertext,
                })
            }
            other => Err(ChatError::Serialization(format!(
                "unknown chat outer frame type {other}"
            ))),
        }
    }
}

/// Kind of inner transport frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransportKind {
    Message = 1,
    Ack = 2,
    Accept = 3,
    Decline = 4,
    Presence = 5,
    Proof = 6,
}

fn validate_flags(kind: TransportKind, flags: u8) -> Result<()> {
    let allowed = match kind {
        TransportKind::Message => flags == 0 || flags == FLAG_STRUCTURED,
        _ => flags == 0,
    };
    if !allowed {
        return Err(ChatError::Serialization(format!(
            "invalid chat transport frame flags {flags:#04x}"
        )));
    }
    Ok(())
}

impl TransportKind {
    /// Wire byte for this frame kind.
    pub const fn byte(self) -> u8 {
        self as u8
    }

    /// Parse a wire frame kind byte.
    pub fn from_byte(byte: u8) -> Result<Self> {
        match byte {
            1 => Ok(Self::Message),
            2 => Ok(Self::Ack),
            3 => Ok(Self::Accept),
            4 => Ok(Self::Decline),
            5 => Ok(Self::Presence),
            6 => Ok(Self::Proof),
            _ => Err(ChatError::Serialization(format!(
                "unknown chat transport frame kind {byte}"
            ))),
        }
    }
}

/// Plaintext inner transport frame encrypted by the Noise session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransportFrame {
    pub version: u8,
    pub kind: TransportKind,
    pub flags: u8,
    pub fragment_index: u8,
    pub fragment_count: u8,
    pub session_id: [u8; 16],
    pub message_id: [u8; 16],
    pub timestamp: u64,
    pub from_overlay_id: [u8; 32],
    pub to_overlay_id: [u8; 32],
    pub body: Vec<u8>,
}

impl TransportFrame {
    /// Validate version, flags, fragmentation metadata, and body size.
    pub fn validate(&self) -> Result<()> {
        if self.version != CHAT_WIRE_VERSION {
            return Err(ChatError::Serialization(format!(
                "unsupported chat transport frame version {}",
                self.version
            )));
        }
        validate_flags(self.kind, self.flags)?;
        if self.fragment_count == 0 || self.fragment_count as usize > MAX_FRAGMENTS {
            return Err(ChatError::Serialization(format!(
                "invalid chat fragment count {}",
                self.fragment_count
            )));
        }
        if self.fragment_index >= self.fragment_count {
            return Err(ChatError::Serialization(format!(
                "invalid chat fragment index {} for count {}",
                self.fragment_index, self.fragment_count
            )));
        }
        if self.body.len() > MAX_FRAGMENT_BODY {
            return Err(ChatError::Serialization(format!(
                "chat fragment body exceeds {MAX_FRAGMENT_BODY} bytes"
            )));
        }
        Ok(())
    }

    /// Canonical transport frame encoding.
    pub fn encode(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(TRANSPORT_HEADER_LEN + self.body.len());
        bytes.push(self.version);
        bytes.push(self.kind.byte());
        bytes.push(self.flags);
        bytes.push(self.fragment_index);
        bytes.push(self.fragment_count);
        bytes.extend_from_slice(&self.session_id);
        bytes.extend_from_slice(&self.message_id);
        bytes.extend_from_slice(&self.timestamp.to_le_bytes());
        bytes.extend_from_slice(&self.from_overlay_id);
        bytes.extend_from_slice(&self.to_overlay_id);
        let body_len = u16::try_from(self.body.len()).unwrap_or(u16::MAX);
        bytes.extend_from_slice(&body_len.to_le_bytes());
        bytes.extend_from_slice(&self.body);
        bytes
    }

    /// Decode and validate a transport frame, rejecting trailing bytes.
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() < TRANSPORT_HEADER_LEN {
            return Err(ChatError::Serialization(
                "truncated chat transport frame".into(),
            ));
        }
        let version = bytes[0];
        if version != CHAT_WIRE_VERSION {
            return Err(ChatError::Serialization(format!(
                "unsupported chat transport frame version {version}"
            )));
        }
        let kind = TransportKind::from_byte(bytes[1])?;
        let flags = bytes[2];
        let fragment_index = bytes[3];
        let fragment_count = bytes[4];
        validate_flags(kind, flags)?;
        if fragment_count == 0 || fragment_count as usize > MAX_FRAGMENTS {
            return Err(ChatError::Serialization(format!(
                "invalid chat fragment count {fragment_count}"
            )));
        }
        if fragment_index >= fragment_count {
            return Err(ChatError::Serialization(format!(
                "invalid chat fragment index {fragment_index} for count {fragment_count}"
            )));
        }
        let session_id = read_array::<16>(bytes, 5)?;
        let message_id = read_array::<16>(bytes, 21)?;
        let timestamp = u64::from_le_bytes(read_array::<8>(bytes, 37)?);
        let from_overlay_id = read_array::<32>(bytes, 45)?;
        let to_overlay_id = read_array::<32>(bytes, 77)?;
        let body_len = u16::from_le_bytes(read_array::<2>(bytes, 109)?) as usize;
        if body_len > MAX_FRAGMENT_BODY {
            return Err(ChatError::Serialization(format!(
                "chat fragment body exceeds {MAX_FRAGMENT_BODY} bytes"
            )));
        }
        let remaining = bytes.len() - TRANSPORT_HEADER_LEN;
        if remaining < body_len {
            return Err(ChatError::Serialization(
                "truncated chat transport frame body".into(),
            ));
        }
        if remaining > body_len {
            return Err(ChatError::Serialization(
                "trailing bytes in chat transport frame".into(),
            ));
        }
        let body = bytes[TRANSPORT_HEADER_LEN..].to_vec();
        Ok(Self {
            version,
            kind,
            flags,
            fragment_index,
            fragment_count,
            session_id,
            message_id,
            timestamp,
            from_overlay_id,
            to_overlay_id,
            body,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::tests::test_secrets;
    use crate::identity::{ChatIdentity, ChatNetwork, ChatSecrets};

    fn test_identity() -> ChatIdentity {
        ChatIdentity::from_secrets(&test_secrets()).unwrap()
    }

    fn identity_with(tag: u8) -> ChatIdentity {
        let secrets = ChatSecrets::from_parts(
            [tag; 16],
            [tag.wrapping_add(1); 32],
            [tag.wrapping_add(2); 32],
            [tag.wrapping_add(3); 32],
            1_700_000_000,
        );
        ChatIdentity::from_secrets(&secrets).unwrap()
    }

    fn assertion(
        identity: &ChatIdentity,
        network: ChatNetwork,
        overlay: [u8; 32],
        issued_at: u64,
        expires_at: u64,
    ) -> ChatIdentityAssertion {
        ChatIdentityAssertion::sign(identity, network, overlay, issued_at, expires_at).unwrap()
    }

    fn sample_transport(kind: TransportKind) -> TransportFrame {
        let body = match kind {
            TransportKind::Message | TransportKind::Proof => b"body".to_vec(),
            _ => Vec::new(),
        };
        TransportFrame {
            version: CHAT_WIRE_VERSION,
            kind,
            flags: 0,
            fragment_index: 0,
            fragment_count: 1,
            session_id: [0x44; 16],
            message_id: [0x55; 16],
            timestamp: 1_700_000_000,
            from_overlay_id: [0xaa; 32],
            to_overlay_id: [0xbb; 32],
            body,
        }
    }

    #[test]
    fn assertion_encoding_is_stable() {
        let identity = test_identity();
        let overlay = [0x55; 32];
        let issued_at = 1_700_000_000u64;
        let expires_at = issued_at + 3_600;
        let signed = assertion(
            &identity,
            ChatNetwork::Testnet,
            overlay,
            issued_at,
            expires_at,
        );

        let bytes = signed.encode();
        assert_eq!(bytes.len(), 179);
        assert_eq!(hex::encode(&bytes).len(), 358);
        assert_eq!(bytes[0], 1);
        assert_eq!(bytes[1], ChatNetwork::Testnet.byte());
        assert_eq!(&bytes[2..35], &identity.signing_public());
        assert_eq!(&bytes[35..67], &identity.noise_public());
        assert_eq!(&bytes[67..99], &overlay);
        assert_eq!(&bytes[99..107], &issued_at.to_le_bytes());
        assert_eq!(&bytes[107..115], &expires_at.to_le_bytes());
        assert_eq!(&bytes[115..179], &signed.signature);

        let expected_prefix = format!(
            "0101{}{}{}{}{}",
            hex::encode(identity.signing_public()),
            hex::encode(identity.noise_public()),
            hex::encode(overlay),
            hex::encode(issued_at.to_le_bytes()),
            hex::encode(expires_at.to_le_bytes()),
        );
        assert_eq!(expected_prefix.len(), 230);
        assert!(hex::encode(&bytes).starts_with(&expected_prefix));

        let again = assertion(
            &identity,
            ChatNetwork::Testnet,
            overlay,
            issued_at,
            expires_at,
        );
        assert_eq!(again.encode(), bytes);
        assert_eq!(ChatIdentityAssertion::decode(&bytes).unwrap(), signed);

        assert!(ChatIdentityAssertion::decode(&bytes[..178]).is_err());
        let mut trailing = bytes.clone();
        trailing.push(0);
        assert!(ChatIdentityAssertion::decode(&trailing).is_err());

        let mut bad_version = bytes.clone();
        bad_version[0] = 2;
        assert!(ChatIdentityAssertion::decode(&bad_version).is_err());

        let mut bad_network = bytes.clone();
        bad_network[1] = 9;
        assert!(ChatIdentityAssertion::decode(&bad_network).is_err());

        let mut low_order_noise = bytes.clone();
        low_order_noise[35..67].copy_from_slice(&[0u8; 32]);
        assert!(ChatIdentityAssertion::decode(&low_order_noise).is_err());
    }

    #[test]
    fn handshake_payload_round_trips_with_and_without_token() {
        let identity = test_identity();
        let assertion = assertion(
            &identity,
            ChatNetwork::Testnet,
            [0x55; 32],
            1_700_000_000,
            1_700_003_600,
        );

        for token in [None, Some([0x77; 32])] {
            let payload = HandshakePayload {
                assertion: assertion.clone(),
                invitation_token: token,
            };
            let bytes = payload.encode();
            assert_eq!(bytes[0], 1);
            assert_eq!(u16::from_le_bytes([bytes[1], bytes[2]]), 179);
            let flag_offset = 3 + 179;
            assert_eq!(bytes[flag_offset], u8::from(token.is_some()));
            assert_eq!(bytes.len(), if token.is_some() { 215 } else { 183 });
            if let Some(token) = token {
                assert_eq!(&bytes[flag_offset + 1..], &token);
            }
            assert_eq!(HandshakePayload::decode(&bytes).unwrap(), payload);
            if let Some(token) = token {
                let debug = format!("{payload:?}");
                assert!(!debug.contains(&hex::encode(token)));
                assert!(debug.contains("REDACTED"));
            }

            let mut wrong_len = bytes.clone();
            wrong_len[1..3].copy_from_slice(&178u16.to_le_bytes());
            assert!(HandshakePayload::decode(&wrong_len).is_err());

            let mut trailing = bytes.clone();
            trailing.push(0);
            assert!(HandshakePayload::decode(&trailing).is_err());

            let mut oversized = bytes.clone();
            oversized.resize(216, 0);
            assert!(HandshakePayload::decode(&oversized).is_err());

            let mut bad_flag = bytes.clone();
            bad_flag[flag_offset] = 2;
            assert!(HandshakePayload::decode(&bad_flag).is_err());

            assert!(HandshakePayload::decode(&bytes[..bytes.len() - 1]).is_err());
        }
    }

    #[test]
    fn outer_frame_round_trips_and_rejects_oversize() {
        let session_id = [0x44; 16];
        let max_handshake = OuterFrame::Handshake {
            session_id,
            message: vec![0x22; MAX_CHAT_FRAME - 18],
        };
        let encoded = max_handshake.encode();
        assert_eq!(encoded.len(), MAX_CHAT_FRAME);
        assert_eq!(encoded[0], CHAT_WIRE_VERSION);
        assert_eq!(encoded[1], 0);
        assert_eq!(&encoded[2..18], &session_id);
        assert_eq!(OuterFrame::decode(&encoded).unwrap(), max_handshake);

        let too_big = OuterFrame::Handshake {
            session_id,
            message: vec![0x22; MAX_CHAT_FRAME - 17],
        };
        assert_eq!(too_big.encode().len(), MAX_CHAT_FRAME + 1);
        assert!(OuterFrame::decode(&too_big.encode()).is_err());

        let transport = OuterFrame::Transport {
            session_id,
            nonce: 0x0102_0304_0506_0708,
            ciphertext: vec![0x33; MAX_CHAT_FRAME - 26],
        };
        let encoded_transport = transport.encode();
        assert_eq!(encoded_transport.len(), MAX_CHAT_FRAME);
        assert_eq!(encoded_transport[0], CHAT_WIRE_VERSION);
        assert_eq!(encoded_transport[1], 1);
        assert_eq!(&encoded_transport[2..18], &session_id);
        assert_eq!(
            &encoded_transport[18..26],
            &0x0102_0304_0506_0708u64.to_le_bytes()
        );
        assert_eq!(OuterFrame::decode(&encoded_transport).unwrap(), transport);

        let transport_too_big = OuterFrame::Transport {
            session_id,
            nonce: 0,
            ciphertext: vec![0x33; MAX_CHAT_FRAME - 25],
        };
        assert_eq!(transport_too_big.encode().len(), MAX_CHAT_FRAME + 1);
        assert!(OuterFrame::decode(&transport_too_big.encode()).is_err());

        let small = OuterFrame::Handshake {
            session_id,
            message: b"hello".to_vec(),
        };
        let small_encoded = small.encode();
        assert_eq!(small_encoded.len(), 23);
        assert_eq!(OuterFrame::decode(&small_encoded).unwrap(), small);

        let mut unknown_type = small_encoded.clone();
        unknown_type[1] = 2;
        assert!(OuterFrame::decode(&unknown_type).is_err());

        let mut unknown_version = small_encoded.clone();
        unknown_version[0] = 2;
        assert!(OuterFrame::decode(&unknown_version).is_err());

        assert!(OuterFrame::decode(&small_encoded[..17]).is_err());
        assert!(OuterFrame::decode(&encoded_transport[..25]).is_err());

        let mut over_limit = encoded.clone();
        over_limit.push(0);
        assert!(OuterFrame::decode(&over_limit).is_err());

        let mut transport_over_limit = encoded_transport.clone();
        transport_over_limit.push(0);
        assert!(OuterFrame::decode(&transport_over_limit).is_err());
    }

    #[test]
    fn transport_frame_round_trips_and_checks_metadata() {
        for kind in [
            TransportKind::Message,
            TransportKind::Ack,
            TransportKind::Accept,
            TransportKind::Decline,
            TransportKind::Presence,
            TransportKind::Proof,
        ] {
            let frame = sample_transport(kind);
            let bytes = frame.encode();
            assert_eq!(bytes.len(), 111 + frame.body.len());
            assert_eq!(bytes[0], CHAT_WIRE_VERSION);
            assert_eq!(bytes[1], kind as u8);
            assert_eq!(bytes[2], 0);
            assert_eq!(bytes[3], frame.fragment_index);
            assert_eq!(bytes[4], frame.fragment_count);
            assert_eq!(&bytes[5..21], &frame.session_id);
            assert_eq!(&bytes[21..37], &frame.message_id);
            assert_eq!(&bytes[37..45], &frame.timestamp.to_le_bytes());
            assert_eq!(&bytes[45..77], &frame.from_overlay_id);
            assert_eq!(&bytes[77..109], &frame.to_overlay_id);
            assert_eq!(&bytes[109..111], &(frame.body.len() as u16).to_le_bytes());
            assert_eq!(&bytes[111..], &frame.body[..]);
            frame.validate().unwrap();
            assert_eq!(TransportFrame::decode(&bytes).unwrap(), frame);
        }

        let base = sample_transport(TransportKind::Message);
        let encoded = base.encode();

        let mut unknown_kind = encoded.clone();
        unknown_kind[1] = 0;
        assert!(TransportFrame::decode(&unknown_kind).is_err());
        unknown_kind[1] = 7;
        assert!(TransportFrame::decode(&unknown_kind).is_err());

        let mut bad_version = encoded.clone();
        bad_version[0] = 2;
        assert!(TransportFrame::decode(&bad_version).is_err());

        let mut bad_flags = encoded.clone();
        bad_flags[2] = 0x02;
        assert!(TransportFrame::decode(&bad_flags).is_err());

        let mut bad = base.clone();
        bad.flags = 0x02;
        assert!(TransportFrame::decode(&bad.encode()).is_err());

        let mut bad = base.clone();
        bad.fragment_index = 1;
        bad.fragment_count = 1;
        assert!(TransportFrame::decode(&bad.encode()).is_err());

        let mut bad = base.clone();
        bad.fragment_count = 0;
        bad.fragment_index = 0;
        assert!(TransportFrame::decode(&bad.encode()).is_err());

        let mut bad = base.clone();
        bad.fragment_count = 10;
        bad.fragment_index = 0;
        assert!(TransportFrame::decode(&bad.encode()).is_err());

        let mut bad = base.clone();
        bad.fragment_count = 2;
        bad.fragment_index = 1;
        assert_eq!(TransportFrame::decode(&bad.encode()).unwrap(), bad);

        let mut bad = base.clone();
        bad.body = vec![b'x'; MAX_FRAGMENT_BODY + 1];
        assert!(TransportFrame::decode(&bad.encode()).is_err());

        let mut max_body = base.clone();
        max_body.body = vec![b'x'; MAX_FRAGMENT_BODY];
        assert_eq!(
            TransportFrame::decode(&max_body.encode()).unwrap(),
            max_body
        );

        let mut trailing = encoded.clone();
        trailing.push(0);
        assert!(TransportFrame::decode(&trailing).is_err());

        assert!(TransportFrame::decode(&encoded[..110]).is_err());

        let mut bad_len = encoded.clone();
        bad_len[109..111].copy_from_slice(&((base.body.len() as u16) + 1).to_le_bytes());
        assert!(TransportFrame::decode(&bad_len).is_err());
    }

    #[test]
    fn message_structured_flag_is_only_valid_on_message() {
        let mut structured = sample_transport(TransportKind::Message);
        structured.flags = FLAG_STRUCTURED;
        structured.validate().unwrap();
        assert_eq!(
            TransportFrame::decode(&structured.encode()).unwrap(),
            structured
        );

        for kind in [
            TransportKind::Ack,
            TransportKind::Accept,
            TransportKind::Decline,
            TransportKind::Presence,
            TransportKind::Proof,
        ] {
            let mut frame = sample_transport(kind);
            frame.flags = FLAG_STRUCTURED;
            assert!(frame.validate().is_err());
            assert!(TransportFrame::decode(&frame.encode()).is_err());
        }

        for flags in [0x02u8, 0x03u8] {
            let mut frame = sample_transport(TransportKind::Message);
            frame.flags = flags;
            assert!(frame.validate().is_err());
            assert!(TransportFrame::decode(&frame.encode()).is_err());
        }

        let plain = sample_transport(TransportKind::Message);
        assert_eq!(plain.flags, 0);
        assert_eq!(plain.encode()[2], 0);
    }

    #[test]
    fn datagram_budget_stays_under_1200_bytes() {
        let frame = TransportFrame {
            version: CHAT_WIRE_VERSION,
            kind: TransportKind::Message,
            flags: 0,
            fragment_index: 0,
            fragment_count: 1,
            session_id: [0x44; 16],
            message_id: [0x55; 16],
            timestamp: 1_700_000_000,
            from_overlay_id: [0xaa; 32],
            to_overlay_id: [0xbb; 32],
            body: vec![b'a'; MAX_FRAGMENT_BODY],
        };
        let inner = frame.encode();
        assert_eq!(inner.len(), 111 + MAX_FRAGMENT_BODY);

        let outer = OuterFrame::Transport {
            session_id: [0x44; 16],
            nonce: 7,
            ciphertext: vec![0x99; inner.len() + 16],
        };
        let chat_frame = outer.encode();
        assert_eq!(chat_frame.len(), 26 + inner.len() + 16);
        assert_eq!(chat_frame.len(), 1_113);
        assert!(chat_frame.len() <= MAX_CHAT_FRAME);

        let datagram = 53 + 16 + chat_frame.len();
        assert_eq!(datagram, 1_182);
        assert!(datagram <= MAX_CHAT_DATAGRAM);
        assert_eq!(MAX_CHAT_DATAGRAM, 1_200);
        assert_eq!(MAX_CHAT_FRAME, 1_131);
    }

    #[test]
    fn assertion_signature_and_field_binding() {
        let identity = test_identity();
        let other = identity_with(0x71);
        let overlay = [0x55; 32];
        let issued_at = 1_700_000_000u64;
        let expires_at = issued_at + 3_600;
        let now = issued_at + 100;
        let signed = assertion(
            &identity,
            ChatNetwork::Testnet,
            overlay,
            issued_at,
            expires_at,
        );

        assert!(signed
            .verify(now, ChatNetwork::Testnet, identity.noise_public(), overlay)
            .is_ok());

        assert!(signed
            .verify(now, ChatNetwork::Mainnet, identity.noise_public(), overlay)
            .is_err());

        let mainnet = assertion(
            &identity,
            ChatNetwork::Mainnet,
            overlay,
            issued_at,
            expires_at,
        );
        assert!(mainnet
            .verify(now, ChatNetwork::Testnet, identity.noise_public(), overlay)
            .is_err());

        let mut wrong_signing = signed.clone();
        wrong_signing.signing_key = other.signing_public();
        assert!(wrong_signing
            .verify(now, ChatNetwork::Testnet, identity.noise_public(), overlay)
            .is_err());

        assert!(signed
            .verify(now, ChatNetwork::Testnet, other.noise_public(), overlay)
            .is_err());

        let mut wrong_noise = signed.clone();
        wrong_noise.noise_key = other.noise_public();
        assert!(wrong_noise
            .verify(now, ChatNetwork::Testnet, other.noise_public(), overlay)
            .is_err());

        assert!(signed
            .verify(
                now,
                ChatNetwork::Testnet,
                identity.noise_public(),
                [0x56; 32]
            )
            .is_err());

        let mut wrong_overlay = signed.clone();
        wrong_overlay.overlay_node_id = [0x56; 32];
        assert!(wrong_overlay
            .verify(
                now,
                ChatNetwork::Testnet,
                identity.noise_public(),
                [0x56; 32]
            )
            .is_err());

        assert!(signed
            .verify(
                expires_at,
                ChatNetwork::Testnet,
                identity.noise_public(),
                overlay
            )
            .is_err());
        assert!(signed
            .verify(
                expires_at + 1,
                ChatNetwork::Testnet,
                identity.noise_public(),
                overlay
            )
            .is_err());

        assert!(signed
            .verify(
                issued_at - MAX_CLOCK_SKEW_SECS - 1,
                ChatNetwork::Testnet,
                identity.noise_public(),
                overlay
            )
            .is_err());
        assert!(signed
            .verify(
                issued_at - MAX_CLOCK_SKEW_SECS,
                ChatNetwork::Testnet,
                identity.noise_public(),
                overlay
            )
            .is_ok());

        assert!(ChatIdentityAssertion::sign(
            &identity,
            ChatNetwork::Testnet,
            overlay,
            issued_at,
            issued_at + MAX_IDENTITY_TTL_SECS + 1
        )
        .is_err());
        assert!(ChatIdentityAssertion::sign(
            &identity,
            ChatNetwork::Testnet,
            overlay,
            issued_at,
            issued_at
        )
        .is_err());

        let max_ttl = assertion(
            &identity,
            ChatNetwork::Testnet,
            overlay,
            issued_at,
            issued_at + MAX_IDENTITY_TTL_SECS,
        );
        assert!(max_ttl
            .verify(now, ChatNetwork::Testnet, identity.noise_public(), overlay)
            .is_ok());

        let mut tampered_network = signed.encode();
        tampered_network[1] = ChatNetwork::Mainnet.byte();
        let decoded = ChatIdentityAssertion::decode(&tampered_network).unwrap();
        assert!(decoded
            .verify(now, ChatNetwork::Mainnet, identity.noise_public(), overlay)
            .is_err());

        let mut too_long = signed.clone();
        too_long.expires_at = issued_at + MAX_IDENTITY_TTL_SECS + 1;
        assert!(too_long
            .verify(now, ChatNetwork::Testnet, identity.noise_public(), overlay)
            .is_err());

        let mut low_order = signed.clone();
        low_order.noise_key = [0u8; 32];
        assert!(low_order
            .verify(now, ChatNetwork::Testnet, [0u8; 32], overlay)
            .is_err());
    }
}
