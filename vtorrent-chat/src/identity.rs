use std::fmt;
use std::net::SocketAddr;

use rand::rngs::OsRng;
use rand::RngCore;
use secp256k1::{SecretKey, SECP256K1};
use serde::{Deserialize, Serialize};
use x25519_dalek::{PublicKey as X25519PublicKey, StaticSecret};
use zeroize::Zeroizing;

use crate::contact::{ContactRecord, INVITATION_TTL_SECS};
use crate::error::{ChatError, Result};

/// Maximum length of a local contact alias, in bytes.
pub const MAX_ALIAS_BYTES: usize = 64;

/// Network a chat identity belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChatNetwork {
    Mainnet,
    Testnet,
    Regtest,
}

impl ChatNetwork {
    /// Canonical network name used for store paths and wallet keys.
    pub const fn as_str(self) -> &'static str {
        match self {
            ChatNetwork::Mainnet => "vtorrent-mainnet",
            ChatNetwork::Testnet => "vtorrent-testnet",
            ChatNetwork::Regtest => "vtorrent-regtest",
        }
    }

    /// Parse a canonical network name.
    pub fn parse(value: &str) -> Result<Self> {
        match value {
            "vtorrent-mainnet" => Ok(ChatNetwork::Mainnet),
            "vtorrent-testnet" => Ok(ChatNetwork::Testnet),
            "vtorrent-regtest" => Ok(ChatNetwork::Regtest),
            _ => Err(ChatError::InvalidQr(format!(
                "unknown chat network {value}"
            ))),
        }
    }

    /// Byte used in the contact record.
    pub const fn byte(self) -> u8 {
        match self {
            ChatNetwork::Mainnet => 0,
            ChatNetwork::Testnet => 1,
            ChatNetwork::Regtest => 2,
        }
    }

    /// Parse a contact-record network byte.
    pub fn from_byte(byte: u8) -> Result<Self> {
        match byte {
            0 => Ok(ChatNetwork::Mainnet),
            1 => Ok(ChatNetwork::Testnet),
            2 => Ok(ChatNetwork::Regtest),
            _ => Err(ChatError::InvalidQr(format!(
                "unknown chat network byte {byte}"
            ))),
        }
    }
}

impl Serialize for ChatNetwork {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for ChatNetwork {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        ChatNetwork::parse(&value).map_err(serde::de::Error::custom)
    }
}

/// Random per-network chat secrets stored in the encrypted wallet.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChatSecrets {
    /// Random 16-byte profile identifier, hex encoded.
    pub profile_id: String,
    /// Random 32-byte secp256k1 signing seed, hex encoded.
    pub signing_seed: Zeroizing<String>,
    /// Random 32-byte X25519 Noise seed, hex encoded.
    pub noise_seed: Zeroizing<String>,
    /// Random 32-byte symmetric history key, hex encoded.
    pub history_key: Zeroizing<String>,
    /// Unix timestamp when these secrets were created.
    pub created_at: u64,
}

impl fmt::Debug for ChatSecrets {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChatSecrets")
            .field("profile_id", &self.profile_id)
            .field("signing_seed", &"[REDACTED]")
            .field("noise_seed", &"[REDACTED]")
            .field("history_key", &"[REDACTED]")
            .field("created_at", &self.created_at)
            .finish()
    }
}

impl ChatSecrets {
    /// Generate random chat secrets for a new profile.
    pub fn generate(now: u64) -> Self {
        let mut profile_id = [0u8; 16];
        let mut signing_seed = Zeroizing::new([0u8; 32]);
        let mut noise_seed = Zeroizing::new([0u8; 32]);
        let mut history_key = Zeroizing::new([0u8; 32]);
        OsRng.fill_bytes(&mut profile_id);
        loop {
            OsRng.fill_bytes(&mut *signing_seed);
            if SecretKey::from_slice(&*signing_seed).is_ok() {
                break;
            }
        }
        OsRng.fill_bytes(&mut *noise_seed);
        OsRng.fill_bytes(&mut *history_key);
        Self::from_parts(profile_id, *signing_seed, *noise_seed, *history_key, now)
    }

    /// Build secrets from raw parts. Callers must persist them before use.
    pub fn from_parts(
        profile_id: [u8; 16],
        signing_seed: [u8; 32],
        noise_seed: [u8; 32],
        history_key: [u8; 32],
        created_at: u64,
    ) -> Self {
        let signing_seed = Zeroizing::new(signing_seed);
        let noise_seed = Zeroizing::new(noise_seed);
        let history_key = Zeroizing::new(history_key);
        Self {
            profile_id: hex::encode(profile_id),
            signing_seed: Zeroizing::new(hex::encode(&signing_seed[..])),
            noise_seed: Zeroizing::new(hex::encode(&noise_seed[..])),
            history_key: Zeroizing::new(hex::encode(&history_key[..])),
            created_at,
        }
    }

    /// Validate every hex field and its expected length.
    pub fn validate(&self) -> Result<()> {
        self.profile_id_bytes()?;
        self.signing_seed_bytes()?;
        self.noise_seed_bytes()?;
        self.history_key_bytes()?;
        Ok(())
    }

    /// Decode the profile identifier.
    pub fn profile_id_bytes(&self) -> Result<[u8; 16]> {
        decode_hex(&self.profile_id, "profile id")
    }

    /// Decode the secp256k1 signing seed.
    pub fn signing_seed_bytes(&self) -> Result<Zeroizing<[u8; 32]>> {
        Ok(Zeroizing::new(decode_hex(
            self.signing_seed.as_str(),
            "signing seed",
        )?))
    }

    /// Decode the X25519 Noise seed.
    pub fn noise_seed_bytes(&self) -> Result<Zeroizing<[u8; 32]>> {
        Ok(Zeroizing::new(decode_hex(
            self.noise_seed.as_str(),
            "noise seed",
        )?))
    }

    /// Decode the symmetric history key.
    pub fn history_key_bytes(&self) -> Result<Zeroizing<[u8; 32]>> {
        Ok(Zeroizing::new(decode_hex(
            self.history_key.as_str(),
            "history key",
        )?))
    }
}

/// A chat identity with independent signing and Noise keys.
pub struct ChatIdentity {
    signing_seed: Zeroizing<[u8; 32]>,
    signing_public: [u8; 33],
    noise_secret: Zeroizing<[u8; 32]>,
    noise_public: [u8; 32],
}

impl fmt::Debug for ChatIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChatIdentity")
            .field("signing_public", &hex::encode(self.signing_public))
            .field("noise_public", &hex::encode(self.noise_public))
            .finish_non_exhaustive()
    }
}

impl ChatIdentity {
    /// Build an identity from stored secrets.
    pub fn from_secrets(secrets: &ChatSecrets) -> Result<Self> {
        secrets.validate()?;
        let signing_seed = secrets.signing_seed_bytes()?;
        let secret = SecretKey::from_slice(&signing_seed[..]).map_err(|_| {
            ChatError::Serialization("signing seed is not a valid secp256k1 key".into())
        })?;
        let signing_public = secret.public_key(SECP256K1).serialize();
        let noise_secret = secrets.noise_seed_bytes()?;
        let noise_key = StaticSecret::from(*noise_secret);
        let noise_public = X25519PublicKey::from(&noise_key).to_bytes();
        Ok(Self {
            signing_seed,
            signing_public,
            noise_secret,
            noise_public,
        })
    }

    /// Compressed secp256k1 contact-signing public key.
    pub fn signing_public(&self) -> [u8; 33] {
        self.signing_public
    }

    /// X25519 Noise public key.
    pub fn noise_public(&self) -> [u8; 32] {
        self.noise_public
    }

    pub(crate) fn signing_seed(&self) -> &[u8; 32] {
        &self.signing_seed
    }

    pub(crate) fn noise_secret(&self) -> &[u8; 32] {
        &self.noise_secret
    }

    /// Human-checkable fingerprint of the network and both public keys.
    pub fn fingerprint(&self, network: ChatNetwork) -> String {
        let mut message = Vec::with_capacity(32 + 32 + 33 + 32);
        message.extend_from_slice(b"vtorrent-chat-fingerprint-v1");
        message.extend_from_slice(network.as_str().as_bytes());
        message.extend_from_slice(&self.signing_public);
        message.extend_from_slice(&self.noise_public);
        let digest = vtorrent_core::crypto::sha256d(&message);
        let encoded = hex::encode(&digest[..16]);
        encoded
            .as_bytes()
            .chunks(4)
            .map(|chunk| std::str::from_utf8(chunk).unwrap_or_default())
            .collect::<Vec<_>>()
            .join("-")
    }

    /// Build a signed QR code with a fresh random invitation token.
    pub fn contact_qr(
        &self,
        network: ChatNetwork,
        overlay_node_id: Option<[u8; 32]>,
        endpoint: Option<SocketAddr>,
        now: u64,
    ) -> Result<String> {
        let mut token = [0u8; 32];
        OsRng.fill_bytes(&mut token);
        self.contact_qr_with_token(
            network,
            overlay_node_id,
            endpoint,
            token,
            now,
            now.saturating_add(INVITATION_TTL_SECS),
        )
    }

    /// Build a signed QR code with a caller-supplied invitation token.
    pub fn contact_qr_with_token(
        &self,
        network: ChatNetwork,
        overlay_node_id: Option<[u8; 32]>,
        endpoint: Option<SocketAddr>,
        token: [u8; 32],
        issued_at: u64,
        expires_at: u64,
    ) -> Result<String> {
        let record = ContactRecord {
            version: 1,
            network,
            signing_key: self.signing_public,
            noise_key: self.noise_public,
            overlay_node_id,
            invitation: token,
            issued_at,
            expires_at,
            endpoint,
        };
        record.sign(self.signing_seed())
    }
}

fn decode_hex<const N: usize>(value: &str, label: &str) -> Result<[u8; N]> {
    let bytes = hex::decode(value)
        .map_err(|_| ChatError::Serialization(format!("invalid {label}: not hex")))?;
    bytes
        .try_into()
        .map_err(|_| ChatError::Serialization(format!("{label} must be {N} bytes")))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::contact::{parse_contact_qr, CONTACT_QR_PREFIX, MAX_QR_LEN};

    pub(crate) fn test_secrets() -> ChatSecrets {
        ChatSecrets::from_parts(
            [0x11; 16],
            [0x22; 32],
            [0x33; 32],
            [0x44; 32],
            1_700_000_000,
        )
    }

    #[test]
    fn contact_qr_round_trips_and_verifies() {
        let identity = ChatIdentity::from_secrets(&test_secrets()).unwrap();
        let qr = identity
            .contact_qr(ChatNetwork::Testnet, None, None, 1_700_000_000)
            .unwrap();
        let verified = parse_contact_qr(&qr, 1_700_000_100, ChatNetwork::Testnet).unwrap();
        assert_eq!(verified.record.signing_key, identity.signing_public());
        assert_eq!(verified.record.noise_key, identity.noise_public());
        assert_eq!(
            verified.record.expires_at,
            1_700_000_000 + INVITATION_TTL_SECS
        );
    }

    #[test]
    fn chat_secrets_validate_and_redact() {
        let secrets = test_secrets();
        secrets.validate().unwrap();
        let debug = format!("{secrets:?}");
        assert!(!debug.contains(secrets.signing_seed.as_str()));
        assert!(!debug.contains(secrets.noise_seed.as_str()));
        assert!(!debug.contains(secrets.history_key.as_str()));
        assert!(debug.contains("REDACTED"));
    }

    #[test]
    fn random_qr_tokens_differ() {
        let identity = ChatIdentity::from_secrets(&test_secrets()).unwrap();
        let first = identity
            .contact_qr(ChatNetwork::Testnet, None, None, 1_700_000_000)
            .unwrap();
        let second = identity
            .contact_qr(ChatNetwork::Testnet, None, None, 1_700_000_000)
            .unwrap();
        assert_ne!(first, second);
        let first_record = parse_contact_qr(&first, 1_700_000_100, ChatNetwork::Testnet)
            .unwrap()
            .record;
        let second_record = parse_contact_qr(&second, 1_700_000_100, ChatNetwork::Testnet)
            .unwrap()
            .record;
        assert_ne!(first_record.invitation, second_record.invitation);
        assert_eq!(first_record.signing_key, second_record.signing_key);
        assert!(CONTACT_QR_PREFIX.len() < MAX_QR_LEN);
    }

    #[test]
    fn fingerprint_is_stable_and_network_scoped() {
        let identity = ChatIdentity::from_secrets(&test_secrets()).unwrap();
        let first = identity.fingerprint(ChatNetwork::Testnet);
        let second = identity.fingerprint(ChatNetwork::Testnet);
        assert_eq!(first, second);
        assert_eq!(first.len(), 39);
        assert_ne!(first, identity.fingerprint(ChatNetwork::Mainnet));
    }

    #[test]
    fn identity_debug_redacts_seeds() {
        let identity = ChatIdentity::from_secrets(&test_secrets()).unwrap();
        let debug = format!("{identity:?}");
        assert!(!debug.contains(&hex::encode([0x22; 32])));
        assert!(!debug.contains(&hex::encode([0x33; 32])));
    }
}
