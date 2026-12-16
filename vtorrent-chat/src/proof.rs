use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::error::{ChatError, Result};
use crate::identity::ChatNetwork;
use crate::wire::{MAX_CLOCK_SKEW_SECS, MAX_FRAGMENT_BODY};

/// Current address-proof payload version.
pub const CHAT_PROOF_VERSION: u8 = 1;
/// Maximum lifetime of an address proof in seconds.
pub const ADDRESS_PROOF_MAX_TTL_SECS: u64 = 86_400;
const ADDRESS_PROOF_DOMAIN: &str = "vtorrent-chat-address-proof-v1";
const MAX_PROOF_ADDRESS_LEN: usize = 128;

mod hex_array_33 {
    use super::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(
        value: &[u8; 33],
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(&hex::encode(value))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<[u8; 33], D::Error> {
        let text = String::deserialize(deserializer)?;
        let bytes = hex::decode(&text).map_err(serde::de::Error::custom)?;
        bytes
            .try_into()
            .map_err(|_| serde::de::Error::custom("expected 33 bytes"))
    }
}

mod hex_array_16 {
    use super::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(
        value: &[u8; 16],
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(&hex::encode(value))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<[u8; 16], D::Error> {
        let text = String::deserialize(deserializer)?;
        let bytes = hex::decode(&text).map_err(serde::de::Error::custom)?;
        bytes
            .try_into()
            .map_err(|_| serde::de::Error::custom("expected 16 bytes"))
    }
}

/// Build the exact domain-separated message signed for an address proof.
pub fn address_proof_message(
    network: ChatNetwork,
    from_signing_key: &[u8; 33],
    to_signing_key: &[u8; 33],
    address: &str,
    challenge: &[u8; 16],
    issued_at: u64,
    expires_at: u64,
) -> String {
    format!(
        "{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}",
        ADDRESS_PROOF_DOMAIN,
        network.as_str(),
        hex::encode(from_signing_key),
        hex::encode(to_signing_key),
        address,
        hex::encode(challenge),
        issued_at,
        expires_at,
    )
}

/// Validate a proof lifetime against the current clock.
pub fn validate_address_proof_window(issued_at: u64, expires_at: u64, now: u64) -> Result<()> {
    if issued_at > now.saturating_add(MAX_CLOCK_SKEW_SECS) {
        return Err(ChatError::Serialization(
            "chat address proof was issued in the future".into(),
        ));
    }
    if expires_at <= now {
        return Err(ChatError::Expired);
    }
    if expires_at <= issued_at {
        return Err(ChatError::Serialization(
            "chat address proof expires before it is issued".into(),
        ));
    }
    if expires_at - issued_at > ADDRESS_PROOF_MAX_TTL_SECS {
        return Err(ChatError::Serialization(
            "chat address proof lifetime exceeds 24 hours".into(),
        ));
    }
    Ok(())
}

/// Verified address ownership proof received from a chat contact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedAddressProof {
    pub address: String,
    pub from_signing_key: [u8; 33],
    pub to_signing_key: [u8; 33],
    pub challenge: [u8; 16],
    pub issued_at: u64,
    pub expires_at: u64,
}

/// Wallet-address proof carried inside a `Proof` transport frame.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ChatProofPayload {
    pub version: u8,
    pub network: ChatNetwork,
    #[serde(with = "hex_array_33")]
    pub from_signing_key: [u8; 33],
    #[serde(with = "hex_array_33")]
    pub to_signing_key: [u8; 33],
    pub address: String,
    #[serde(with = "hex_array_16")]
    pub challenge: [u8; 16],
    pub issued_at: u64,
    pub expires_at: u64,
    pub signature_b64: String,
}

impl ChatProofPayload {
    /// Canonical JSON encoding, capped to one transport frame body.
    pub fn encode(&self) -> Result<Vec<u8>> {
        if self.version != CHAT_PROOF_VERSION {
            return Err(ChatError::Serialization(format!(
                "unsupported chat address proof version {}",
                self.version
            )));
        }
        let bytes = serde_json::to_vec(self)?;
        if bytes.len() > MAX_FRAGMENT_BODY {
            return Err(ChatError::Serialization(format!(
                "chat address proof exceeds {MAX_FRAGMENT_BODY} bytes"
            )));
        }
        Ok(bytes)
    }

    /// Decode a proof body, rejecting malformed, unknown-version, and oversized data.
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.is_empty() || bytes.len() > MAX_FRAGMENT_BODY {
            return Err(ChatError::Serialization(
                "invalid chat address proof body length".into(),
            ));
        }
        let payload: Self = serde_json::from_slice(bytes)?;
        if payload.version != CHAT_PROOF_VERSION {
            return Err(ChatError::Serialization(format!(
                "unsupported chat address proof version {}",
                payload.version
            )));
        }
        Ok(payload)
    }

    /// Exact domain message covered by the wallet signature.
    pub fn domain_message(&self) -> String {
        address_proof_message(
            self.network,
            &self.from_signing_key,
            &self.to_signing_key,
            &self.address,
            &self.challenge,
            self.issued_at,
            self.expires_at,
        )
    }

    /// Verify fields, lifetime, address ownership, and the wallet signature.
    pub fn verify(
        &self,
        now: u64,
        expected_network: ChatNetwork,
        expected_from: [u8; 33],
        expected_to: [u8; 33],
    ) -> Result<VerifiedAddressProof> {
        if self.version != CHAT_PROOF_VERSION {
            return Err(ChatError::Serialization(format!(
                "unsupported chat address proof version {}",
                self.version
            )));
        }
        if self.network != expected_network {
            return Err(ChatError::WrongNetwork);
        }
        if self.from_signing_key != expected_from || self.to_signing_key != expected_to {
            return Err(ChatError::IdentityChanged);
        }
        if self.address.is_empty()
            || self.address.len() > MAX_PROOF_ADDRESS_LEN
            || self.address.chars().any(char::is_control)
            || vtorrent_core::address::Address::parse(&self.address).is_err()
        {
            return Err(ChatError::Serialization(
                "invalid chat address proof address".into(),
            ));
        }
        validate_address_proof_window(self.issued_at, self.expires_at, now)?;
        let message = self.domain_message();
        match vtorrent_core::message::verify_message(&self.address, &message, &self.signature_b64) {
            Ok(true) => Ok(VerifiedAddressProof {
                address: self.address.clone(),
                from_signing_key: self.from_signing_key,
                to_signing_key: self.to_signing_key,
                challenge: self.challenge,
                issued_at: self.issued_at,
                expires_at: self.expires_at,
            }),
            _ => Err(ChatError::BadSignature),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::{ChatIdentity, ChatNetwork, ChatSecrets};
    use vtorrent_core::keys::PrivateKey;
    use vtorrent_core::message::sign_message;

    const NOW: u64 = 1_700_000_000;

    fn identity(byte: u8) -> ChatIdentity {
        let secrets = ChatSecrets::from_parts(
            [byte; 16],
            [byte.wrapping_add(1); 32],
            [byte.wrapping_add(2); 32],
            [byte.wrapping_add(3); 32],
            1,
        );
        ChatIdentity::from_secrets(&secrets).unwrap()
    }

    fn wallet(byte: u8) -> (PrivateKey, String) {
        let key = PrivateKey::from_bytes([byte; 32], true).unwrap();
        let address = sign_message(&key, "address").unwrap().address;
        (key, address)
    }

    #[allow(clippy::too_many_arguments)]
    fn signed_payload(
        network: ChatNetwork,
        from: [u8; 33],
        to: [u8; 33],
        address: &str,
        challenge: [u8; 16],
        issued_at: u64,
        expires_at: u64,
        signer: &PrivateKey,
    ) -> ChatProofPayload {
        let mut payload = ChatProofPayload {
            version: CHAT_PROOF_VERSION,
            network,
            from_signing_key: from,
            to_signing_key: to,
            address: address.to_string(),
            challenge,
            issued_at,
            expires_at,
            signature_b64: String::new(),
        };
        let message = payload.domain_message();
        payload.signature_b64 = sign_message(signer, &message).unwrap().signature;
        payload
    }

    fn sample() -> (ChatProofPayload, PrivateKey, String) {
        let from = identity(0x11).signing_public();
        let to = identity(0x55).signing_public();
        let (key, address) = wallet(0x31);
        let payload = signed_payload(
            ChatNetwork::Testnet,
            from,
            to,
            &address,
            [0x44; 16],
            NOW,
            NOW + 3_600,
            &key,
        );
        (payload, key, address)
    }

    #[test]
    fn domain_message_has_exact_shape() {
        let (payload, _, address) = sample();
        let expected = format!(
            "vtorrent-chat-address-proof-v1\nvtorrent-testnet\n{}\n{}\n{}\n{}\n{}\n{}",
            hex::encode(payload.from_signing_key),
            hex::encode(payload.to_signing_key),
            address,
            hex::encode(payload.challenge),
            NOW,
            NOW + 3_600,
        );
        assert_eq!(payload.domain_message(), expected);
        assert!(!expected.ends_with('\n'));
    }

    #[test]
    fn valid_proof_verifies_and_binds_parties() {
        let (payload, _, address) = sample();
        let from = payload.from_signing_key;
        let to = payload.to_signing_key;
        let verified = payload
            .verify(NOW + 1, ChatNetwork::Testnet, from, to)
            .unwrap();
        assert_eq!(verified.address, address);
        assert_eq!(verified.from_signing_key, from);
        assert_eq!(verified.to_signing_key, to);
        assert_eq!(verified.challenge, [0x44; 16]);
        assert_eq!(verified.issued_at, NOW);
        assert_eq!(verified.expires_at, NOW + 3_600);

        assert!(payload
            .verify(NOW + 1, ChatNetwork::Mainnet, from, to)
            .is_err());
        assert!(payload
            .verify(NOW + 1, ChatNetwork::Testnet, [0x99; 33], to)
            .is_err());
        assert!(payload
            .verify(NOW + 1, ChatNetwork::Testnet, from, [0x99; 33])
            .is_err());
    }

    #[test]
    fn tampered_expired_and_future_proofs_are_rejected() {
        let (payload, key, address) = sample();
        let from = payload.from_signing_key;
        let to = payload.to_signing_key;

        let mut bad_signature = payload.clone();
        let mut chars: Vec<char> = bad_signature.signature_b64.chars().collect();
        chars[0] = if chars[0] == 'A' { 'B' } else { 'A' };
        bad_signature.signature_b64 = chars.into_iter().collect();
        assert!(bad_signature
            .verify(NOW + 1, ChatNetwork::Testnet, from, to)
            .is_err());

        let mut wrong_message = signed_payload(
            ChatNetwork::Testnet,
            from,
            to,
            &address,
            [0x44; 16],
            NOW,
            NOW + 3_600,
            &key,
        );
        wrong_message.address = wallet(0x32).1;
        assert!(wrong_message
            .verify(NOW + 1, ChatNetwork::Testnet, from, to)
            .is_err());

        let mut invalid_address = payload.clone();
        invalid_address.address = "not-an-address".into();
        assert!(invalid_address
            .verify(NOW + 1, ChatNetwork::Testnet, from, to)
            .is_err());

        assert!(payload
            .verify(NOW + 3_600, ChatNetwork::Testnet, from, to)
            .is_err());
        assert!(payload
            .verify(NOW - 301, ChatNetwork::Testnet, from, to)
            .is_err());

        let long_lived = signed_payload(
            ChatNetwork::Testnet,
            from,
            to,
            &address,
            [0x44; 16],
            NOW,
            NOW + 86_401,
            &key,
        );
        assert!(long_lived
            .verify(NOW + 1, ChatNetwork::Testnet, from, to)
            .is_err());

        let mut unknown_version = payload.clone();
        unknown_version.version = 2;
        assert!(unknown_version
            .verify(NOW + 1, ChatNetwork::Testnet, from, to)
            .is_err());
    }

    #[test]
    fn encoding_rejects_malformed_trailing_unknown_and_oversized_data() {
        let (payload, _, _) = sample();
        let encoded = payload.encode().unwrap();
        assert_eq!(ChatProofPayload::decode(&encoded).unwrap(), payload);

        let mut trailing = encoded.clone();
        trailing.extend_from_slice(b"{}");
        assert!(ChatProofPayload::decode(&trailing).is_err());

        let mut value: serde_json::Value = serde_json::from_slice(&encoded).unwrap();
        value["extra"] = serde_json::json!(true);
        assert!(ChatProofPayload::decode(&serde_json::to_vec(&value).unwrap()).is_err());

        let mut value: serde_json::Value = serde_json::from_slice(&encoded).unwrap();
        value["version"] = serde_json::json!(2);
        assert!(ChatProofPayload::decode(&serde_json::to_vec(&value).unwrap()).is_err());

        assert!(ChatProofPayload::decode(b"").is_err());
        assert!(ChatProofPayload::decode(b"{not json").is_err());
        assert!(ChatProofPayload::decode(&vec![0u8; MAX_FRAGMENT_BODY + 1]).is_err());
    }
}
