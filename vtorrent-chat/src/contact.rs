use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use secp256k1::{ecdsa::Signature, Message, PublicKey, SecretKey, SECP256K1};
use vtorrent_core::crypto::sha256d;

use crate::error::{ChatError, Result};
use crate::identity::ChatNetwork;

/// Prefix of a chat contact code.
pub const CONTACT_QR_PREFIX: &str = "vtrchat1:";
/// Domain separator for contact-record signatures.
pub const CONTACT_DOMAIN: &[u8] = b"vtorrent-chat-contact-v1";
/// Lifetime of a contact invitation.
pub const INVITATION_TTL_SECS: u64 = 24 * 60 * 60;
/// Allowed clock skew for a contact record issued in the future.
pub const CLOCK_SKEW_SECS: u64 = 5 * 60;
/// Maximum accepted contact code length.
pub const MAX_QR_LEN: usize = 1_024;

const RECORD_VERSION: u8 = 1;
const FLAG_OVERLAY: u8 = 1;
const FLAG_ENDPOINT: u8 = 2;
const SIGNATURE_LEN: usize = 64;
const FIXED_LEN: usize = 1 + 1 + 33 + 32 + 1 + 8 + 8 + 32;

/// A signed chat contact record.
#[derive(Clone, PartialEq, Eq)]
pub struct ContactRecord {
    pub version: u8,
    pub network: ChatNetwork,
    pub signing_key: [u8; 33],
    pub noise_key: [u8; 32],
    pub overlay_node_id: Option<[u8; 32]>,
    pub invitation: [u8; 32],
    pub issued_at: u64,
    pub expires_at: u64,
    pub endpoint: Option<SocketAddr>,
}

impl std::fmt::Debug for ContactRecord {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ContactRecord")
            .field("version", &self.version)
            .field("network", &self.network)
            .field("signing_key", &self.signing_key)
            .field("noise_key", &self.noise_key)
            .field("overlay_node_id", &self.overlay_node_id)
            .field("invitation", &"[REDACTED]")
            .field("issued_at", &self.issued_at)
            .field("expires_at", &self.expires_at)
            .field("endpoint", &self.endpoint)
            .finish()
    }
}

/// A contact record whose signature and lifetime have been verified.
#[derive(Clone, PartialEq, Eq)]
pub struct VerifiedContact {
    pub record: ContactRecord,
    pub invitation: [u8; 32],
    pub invitation_digest: [u8; 32],
}

impl std::fmt::Debug for VerifiedContact {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VerifiedContact")
            .field("record", &self.record)
            .field("invitation", &"[REDACTED]")
            .field("invitation_digest", &self.invitation_digest)
            .finish()
    }
}

impl ContactRecord {
    /// Canonical contact-record encoding.
    pub fn encode(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(FIXED_LEN + 32 + 19);
        bytes.push(self.version);
        bytes.push(self.network.byte());
        bytes.extend_from_slice(&self.signing_key);
        bytes.extend_from_slice(&self.noise_key);
        let mut flags = 0u8;
        if self.overlay_node_id.is_some() {
            flags |= FLAG_OVERLAY;
        }
        if self.endpoint.is_some() {
            flags |= FLAG_ENDPOINT;
        }
        bytes.push(flags);
        if let Some(overlay) = self.overlay_node_id {
            bytes.extend_from_slice(&overlay);
        }
        bytes.extend_from_slice(&self.issued_at.to_le_bytes());
        bytes.extend_from_slice(&self.expires_at.to_le_bytes());
        if let Some(endpoint) = self.endpoint {
            encode_endpoint(&mut bytes, endpoint);
        }
        bytes.extend_from_slice(&self.invitation);
        bytes
    }

    /// Decode a canonical contact record, rejecting trailing bytes.
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        let mut cursor = 0usize;
        let version = take_u8(bytes, &mut cursor)?;
        if version != RECORD_VERSION {
            return Err(ChatError::InvalidQr(format!(
                "unsupported contact record version {version}"
            )));
        }
        let network = ChatNetwork::from_byte(take_u8(bytes, &mut cursor)?)?;
        let signing_key: [u8; 33] = take(bytes, &mut cursor, 33)?
            .try_into()
            .map_err(|_| ChatError::InvalidQr("bad signing key length".into()))?;
        PublicKey::from_slice(&signing_key)
            .map_err(|_| ChatError::InvalidQr("invalid signing key".into()))?;
        let noise_key: [u8; 32] = take(bytes, &mut cursor, 32)?
            .try_into()
            .map_err(|_| ChatError::InvalidQr("bad Noise key length".into()))?;
        let noise_public = x25519_dalek::PublicKey::from(noise_key);
        let probe = x25519_dalek::StaticSecret::from([0x42u8; 32]);
        if probe.diffie_hellman(&noise_public).as_bytes() == &[0u8; 32] {
            return Err(ChatError::InvalidQr("invalid Noise key".into()));
        }
        let flags = take_u8(bytes, &mut cursor)?;
        if flags & !(FLAG_OVERLAY | FLAG_ENDPOINT) != 0 {
            return Err(ChatError::InvalidQr("unknown contact flags".into()));
        }
        let overlay_node_id = if flags & FLAG_OVERLAY != 0 {
            Some(
                take(bytes, &mut cursor, 32)?
                    .try_into()
                    .map_err(|_| ChatError::InvalidQr("bad overlay node id".into()))?,
            )
        } else {
            None
        };
        let issued_at = take_u64(bytes, &mut cursor)?;
        let expires_at = take_u64(bytes, &mut cursor)?;
        if expires_at <= issued_at || expires_at - issued_at > INVITATION_TTL_SECS {
            return Err(ChatError::InvalidQr("invalid contact lifetime".into()));
        }
        let endpoint = if flags & FLAG_ENDPOINT != 0 {
            Some(decode_endpoint(bytes, &mut cursor)?)
        } else {
            None
        };
        let invitation: [u8; 32] = take(bytes, &mut cursor, 32)?
            .try_into()
            .map_err(|_| ChatError::InvalidQr("bad invitation token".into()))?;
        if cursor != bytes.len() {
            return Err(ChatError::InvalidQr("trailing contact bytes".into()));
        }
        Ok(Self {
            version,
            network,
            signing_key,
            noise_key,
            overlay_node_id,
            invitation,
            issued_at,
            expires_at,
            endpoint,
        })
    }

    /// Sign the record and return a complete contact code.
    pub fn sign(&self, signing_seed: &[u8; 32]) -> Result<String> {
        if self.expires_at <= self.issued_at
            || self.expires_at - self.issued_at > INVITATION_TTL_SECS
        {
            return Err(ChatError::InvalidQr("invalid contact lifetime".into()));
        }
        let secret = SecretKey::from_slice(signing_seed)
            .map_err(|_| ChatError::Serialization("invalid signing seed".into()))?;
        let digest = contact_digest(&self.encode());
        let signature = SECP256K1.sign_ecdsa(&Message::from_digest(digest), &secret);
        let mut payload = self.encode();
        payload.extend_from_slice(&signature.serialize_compact());
        Ok(format!(
            "{CONTACT_QR_PREFIX}{}",
            URL_SAFE_NO_PAD.encode(payload)
        ))
    }

    /// Verify a compact signature against this record's signing key.
    pub fn verify_signature(&self, signature: &[u8; SIGNATURE_LEN]) -> Result<()> {
        let public =
            PublicKey::from_slice(&self.signing_key).map_err(|_| ChatError::BadSignature)?;
        let signature = Signature::from_compact(signature).map_err(|_| ChatError::BadSignature)?;
        let digest = contact_digest(&self.encode());
        SECP256K1
            .verify_ecdsa(&Message::from_digest(digest), &signature, &public)
            .map_err(|_| ChatError::BadSignature)
    }
}

/// Parse and verify a complete chat contact code.
pub fn parse_contact_qr(qr: &str, now: u64, expected: ChatNetwork) -> Result<VerifiedContact> {
    if qr.len() > MAX_QR_LEN {
        return Err(ChatError::InvalidQr("contact code is too long".into()));
    }
    let encoded = qr
        .strip_prefix(CONTACT_QR_PREFIX)
        .ok_or_else(|| ChatError::InvalidQr("missing contact code prefix".into()))?;
    let payload = URL_SAFE_NO_PAD
        .decode(encoded)
        .map_err(|_| ChatError::InvalidQr("contact code is not valid base64url".into()))?;
    if payload.len() < FIXED_LEN + SIGNATURE_LEN {
        return Err(ChatError::InvalidQr("contact code is too short".into()));
    }
    let (record_bytes, signature) = payload.split_at(payload.len() - SIGNATURE_LEN);
    let signature: &[u8; SIGNATURE_LEN] = signature
        .try_into()
        .map_err(|_| ChatError::InvalidQr("bad signature length".into()))?;
    let record = ContactRecord::decode(record_bytes)?;
    if record.network != expected {
        return Err(ChatError::WrongNetwork);
    }
    record.verify_signature(signature)?;
    if record.issued_at > now.saturating_add(CLOCK_SKEW_SECS) {
        return Err(ChatError::InvalidQr(
            "contact invitation was issued in the future".into(),
        ));
    }
    if record.expires_at <= now {
        return Err(ChatError::Expired);
    }
    let invitation = record.invitation;
    Ok(VerifiedContact {
        invitation,
        invitation_digest: invitation_digest(&invitation),
        record,
    })
}

/// Compute the digest of a contact invitation token.
pub fn invitation_digest(invitation: &[u8; 32]) -> [u8; 32] {
    let mut digest_input = Vec::with_capacity(32 + 32);
    digest_input.extend_from_slice(b"vtorrent-chat-invitation-v1");
    digest_input.extend_from_slice(invitation);
    sha256d(&digest_input)
}

fn contact_digest(record: &[u8]) -> [u8; 32] {
    let mut message = Vec::with_capacity(CONTACT_DOMAIN.len() + record.len());
    message.extend_from_slice(CONTACT_DOMAIN);
    message.extend_from_slice(record);
    sha256d(&message)
}

fn take<'a>(bytes: &'a [u8], cursor: &mut usize, len: usize) -> Result<&'a [u8]> {
    let end = cursor
        .checked_add(len)
        .ok_or_else(|| ChatError::InvalidQr("contact length overflow".into()))?;
    let slice = bytes
        .get(*cursor..end)
        .ok_or_else(|| ChatError::InvalidQr("truncated contact record".into()))?;
    *cursor = end;
    Ok(slice)
}

fn take_u8(bytes: &[u8], cursor: &mut usize) -> Result<u8> {
    Ok(take(bytes, cursor, 1)?[0])
}

fn take_u64(bytes: &[u8], cursor: &mut usize) -> Result<u64> {
    let slice: [u8; 8] = take(bytes, cursor, 8)?
        .try_into()
        .map_err(|_| ChatError::InvalidQr("bad timestamp".into()))?;
    Ok(u64::from_le_bytes(slice))
}

fn encode_endpoint(bytes: &mut Vec<u8>, endpoint: SocketAddr) {
    match endpoint {
        SocketAddr::V4(v4) => {
            bytes.push(4);
            bytes.extend_from_slice(&v4.ip().octets());
            bytes.extend_from_slice(&v4.port().to_be_bytes());
        }
        SocketAddr::V6(v6) => {
            bytes.push(6);
            bytes.extend_from_slice(&v6.ip().octets());
            bytes.extend_from_slice(&v6.port().to_be_bytes());
        }
    }
}

fn decode_endpoint(bytes: &[u8], cursor: &mut usize) -> Result<SocketAddr> {
    match take_u8(bytes, cursor)? {
        4 => {
            let octets: [u8; 4] = take(bytes, cursor, 4)?
                .try_into()
                .map_err(|_| ChatError::InvalidQr("bad IPv4 endpoint".into()))?;
            let port = take_port(bytes, cursor)?;
            Ok(SocketAddr::V4(SocketAddrV4::new(
                Ipv4Addr::from(octets),
                port,
            )))
        }
        6 => {
            let octets: [u8; 16] = take(bytes, cursor, 16)?
                .try_into()
                .map_err(|_| ChatError::InvalidQr("bad IPv6 endpoint".into()))?;
            let port = take_port(bytes, cursor)?;
            Ok(SocketAddr::V6(SocketAddrV6::new(
                Ipv6Addr::from(octets),
                port,
                0,
                0,
            )))
        }
        other => Err(ChatError::InvalidQr(format!(
            "unknown endpoint family {other}"
        ))),
    }
}

fn take_port(bytes: &[u8], cursor: &mut usize) -> Result<u16> {
    let slice: [u8; 2] = take(bytes, cursor, 2)?
        .try_into()
        .map_err(|_| ChatError::InvalidQr("bad endpoint port".into()))?;
    Ok(u16::from_be_bytes(slice))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::tests::test_secrets;
    use crate::identity::ChatIdentity;

    #[test]
    fn contact_record_encoding_is_stable() {
        let record = ContactRecord {
            version: 1,
            network: ChatNetwork::Testnet,
            signing_key: [0x02; 33],
            noise_key: [0x03; 32],
            overlay_node_id: None,
            invitation: [0x04; 32],
            issued_at: 1_700_000_000,
            expires_at: 1_700_086_400,
            endpoint: None,
        };
        let bytes = record.encode();
        assert_eq!(bytes.len(), 116);
        let expected_prefix = format!(
            "0101{}{}00{}{}{}",
            "02".repeat(33),
            "03".repeat(32),
            hex::encode(1_700_000_000u64.to_le_bytes()),
            hex::encode(1_700_086_400u64.to_le_bytes()),
            "04".repeat(32),
        );
        assert_eq!(hex::encode(&bytes), expected_prefix);
    }

    #[test]
    fn contact_qr_rejects_tampering_wrong_network_and_expiry() {
        use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};

        let identity = ChatIdentity::from_secrets(&test_secrets()).unwrap();
        let qr = identity
            .contact_qr(ChatNetwork::Testnet, None, None, 1_700_000_000)
            .unwrap();
        let mut payload = URL_SAFE_NO_PAD
            .decode(qr.trim_start_matches(CONTACT_QR_PREFIX))
            .unwrap();
        payload[2] ^= 0x01;
        let tampered = format!("{CONTACT_QR_PREFIX}{}", URL_SAFE_NO_PAD.encode(payload));
        assert!(parse_contact_qr(&tampered, 1_700_000_100, ChatNetwork::Testnet).is_err());
        assert!(parse_contact_qr(&qr, 1_700_000_100, ChatNetwork::Mainnet).is_err());
        assert!(parse_contact_qr(
            &qr,
            1_700_000_000 + INVITATION_TTL_SECS + 1,
            ChatNetwork::Testnet
        )
        .is_err());
        assert!(
            parse_contact_qr("vtrchat1:not-base64!", 1_700_000_100, ChatNetwork::Testnet).is_err()
        );
        let oversized = format!("{CONTACT_QR_PREFIX}{}", "A".repeat(MAX_QR_LEN));
        assert!(parse_contact_qr(&oversized, 1_700_000_100, ChatNetwork::Testnet).is_err());
    }

    #[test]
    fn overlay_and_endpoint_round_trip() {
        let identity = ChatIdentity::from_secrets(&test_secrets()).unwrap();
        let overlay = [0x55; 32];
        let endpoint = "192.0.2.10:22526".parse().unwrap();
        let qr = identity
            .contact_qr(
                ChatNetwork::Testnet,
                Some(overlay),
                Some(endpoint),
                1_700_000_000,
            )
            .unwrap();
        let record = parse_contact_qr(&qr, 1_700_000_100, ChatNetwork::Testnet)
            .unwrap()
            .record;
        assert_eq!(record.overlay_node_id, Some(overlay));
        assert_eq!(record.endpoint, Some(endpoint));
    }

    #[test]
    fn ipv6_endpoint_round_trips() {
        let identity = ChatIdentity::from_secrets(&test_secrets()).unwrap();
        let endpoint: SocketAddr = "[2001:db8::1]:22526".parse().unwrap();
        let qr = identity
            .contact_qr(ChatNetwork::Testnet, None, Some(endpoint), 1_700_000_000)
            .unwrap();
        let record = parse_contact_qr(&qr, 1_700_000_100, ChatNetwork::Testnet)
            .unwrap()
            .record;
        assert_eq!(record.endpoint, Some(endpoint));
    }

    #[test]
    fn rejects_zero_and_low_order_noise_keys() {
        let identity = ChatIdentity::from_secrets(&test_secrets()).unwrap();
        for noise in [[0u8; 32], {
            let mut point = [0u8; 32];
            point[0] = 1;
            point
        }] {
            let record = ContactRecord {
                version: 1,
                network: ChatNetwork::Testnet,
                signing_key: identity.signing_public(),
                noise_key: noise,
                overlay_node_id: None,
                invitation: [0x04; 32],
                issued_at: 1_700_000_000,
                expires_at: 1_700_086_400,
                endpoint: None,
            };
            assert!(ContactRecord::decode(&record.encode()).is_err());
        }
    }

    #[test]
    fn network_and_identity_bytes_round_trip() {
        assert_eq!(
            ChatNetwork::parse("vtorrent-testnet").unwrap(),
            ChatNetwork::Testnet
        );
        assert_eq!(ChatNetwork::from_byte(1).unwrap(), ChatNetwork::Testnet);
        assert_eq!(ChatNetwork::Testnet.byte(), 1);
        assert!(ChatNetwork::from_byte(9).is_err());
    }
}
