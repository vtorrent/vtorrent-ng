//! Post-quantum primitives for vTorrent.
//!
//! The chain authorises every value transfer with secp256k1 ECDSA, which
//! Shor's algorithm breaks. This crate holds the replacement primitives so the
//! migration can be built and reviewed without touching consensus: ML-DSA
//! (FIPS 204) keys and signatures, and a PQ address format.
//!
//! `vtorrent-script` depends on this crate for `OP_CHECKSIG_PQ`. The script
//! opcode reads keys and signatures from `Transaction.auth`, so these
//! primitives are part of the consensus graph; they are not yet used by the
//! wallet, staking producer, or address UI.
//!
//! # Sizes, measured on this workspace
//!
//! | Item | ML-DSA-65 | secp256k1 today |
//! |---|---|---|
//! | Public key | 1,952 B | 33 B |
//! | Signature | 3,309 B | 71-72 B |
//! | Secret seed | 32 B | 32 B |
//! | Verify | ~101 µs | ~50 µs |
//!
//! The signature is 46x larger, which is why the migration needs a new script
//! type: `MAX_PUSH_SIZE` in `vtorrent-script` is 520 bytes and a PQ signature
//! does not fit in a push.

use ml_dsa::signature::{Keypair, Signer, Verifier};
use ml_dsa::{Generate, MlDsa65, Signature, SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use vtorrent_core::crypto::{checksum, hash160};

/// Encoded ML-DSA-65 verifying key length.
pub const PUBLIC_KEY_LEN: usize = 1952;
/// Encoded ML-DSA-65 signature length.
pub const SIGNATURE_LEN: usize = 3309;
/// Seed length for deterministic key generation.
pub const SEED_LEN: usize = 32;
/// Signature schemes the address format can name.
///
/// The version byte is a *registry*, not a constant: reserving numbers now
/// means a future scheme can be added with a new script type and a soft fork,
/// instead of an address-format migration that would strand balances.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PqScheme {
    /// ML-DSA-65 (FIPS 204), NIST category 3. The only scheme implemented.
    MlDsa65,
    /// ML-DSA-44, reserved for a smaller-signature variant.
    MlDsa44,
    /// Falcon-512, reserved if a mature constant-time implementation lands.
    Falcon512,
    /// SLH-DSA (SPHINCS+), reserved as a hash-based fallback.
    SlhDsa,
}

impl PqScheme {
    /// The address version byte that names this scheme.
    pub const fn version_byte(self) -> u8 {
        match self {
            PqScheme::MlDsa65 => vtorrent_core::address::PQ_ADDRESS_VERSION,
            PqScheme::MlDsa44 => 59,
            PqScheme::Falcon512 => 60,
            PqScheme::SlhDsa => 61,
        }
    }

    /// The scheme a version byte names, if it is a reserved PQ one.
    pub const fn from_version_byte(version: u8) -> Option<Self> {
        match version {
            58 => Some(PqScheme::MlDsa65),
            59 => Some(PqScheme::MlDsa44),
            60 => Some(PqScheme::Falcon512),
            61 => Some(PqScheme::SlhDsa),
            _ => None,
        }
    }
}

/// Address version byte for a post-quantum address.
///
/// Version 58 yields a stable `Q...` prefix (verified over 5,000 random
/// hashes); 70 yields `V...`. Distinct from 70 so a PQ address can never be mistaken for a
/// secp256k1 one, which would send funds to a script the sender cannot spend
/// from a legacy wallet.
pub const PQ_ADDRESS_VERSION: u8 = vtorrent_core::address::PQ_ADDRESS_VERSION;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum PqError {
    #[error("invalid seed length: expected {SEED_LEN}, got {0}")]
    InvalidSeed(usize),
    #[error("invalid public key length: expected {PUBLIC_KEY_LEN}, got {0}")]
    InvalidPublicKey(usize),
    #[error("invalid signature length: expected {SIGNATURE_LEN}, got {0}")]
    InvalidSignature(usize),
    #[error("signature verification failed")]
    VerificationFailed,
    #[error("invalid post-quantum address")]
    InvalidAddress,
    #[error("address checksum mismatch")]
    ChecksumMismatch,
}

/// An ML-DSA-65 keypair held as its 32-byte seed.
///
/// The seed is the only secret retained; the expanded signing key is
/// recomputed on demand, so a copy of this struct is 32 bytes plus the public
/// key rather than the full expanded key.
#[derive(Clone)]
pub struct PqKeypair {
    seed: Zeroizing<[u8; SEED_LEN]>,
    public: VerifyingKey<MlDsa65>,
}

impl PqKeypair {
    /// Generate a fresh keypair from the platform RNG.
    pub fn generate() -> Self {
        let signing = SigningKey::<MlDsa65>::generate();
        let seed = signing.to_seed();
        let mut bytes = [0u8; SEED_LEN];
        bytes.copy_from_slice(seed.as_slice());
        Self {
            seed: Zeroizing::new(bytes),
            public: signing.verifying_key(),
        }
    }

    /// Rebuild a keypair from its seed.
    pub fn from_seed(seed: [u8; SEED_LEN]) -> Self {
        let signing = signing_key_from_seed(&seed);
        Self {
            seed: Zeroizing::new(seed),
            public: signing.verifying_key(),
        }
    }

    /// The public key, encoded.
    pub fn public_key_bytes(&self) -> Vec<u8> {
        self.public.encode().to_vec()
    }

    /// Sign a 32-byte digest.
    ///
    /// The caller passes a digest rather than a message so this maps onto the
    /// existing sighash flow: `sighash` already commits to every field and is
    /// what secp256k1 signs today.
    pub fn sign_digest(&self, digest: &[u8; 32]) -> Vec<u8> {
        let signing = signing_key_from_seed(&self.seed);
        signing.sign(digest).encode().to_vec()
    }

    /// Derive the PQ address for this keypair.
    pub fn address(&self) -> PqAddress {
        PqAddress::from_public_key(&self.public_key_bytes())
    }
}

fn signing_key_from_seed(seed: &[u8; SEED_LEN]) -> SigningKey<MlDsa65> {
    let seed = ml_dsa::Seed::try_from(seed.as_slice()).expect("seed length is checked by the type");
    SigningKey::from_seed(&seed)
}

/// Verify a signature over a digest against an encoded public key.
pub fn verify_digest(
    public_key: &[u8],
    digest: &[u8; 32],
    signature: &[u8],
) -> Result<(), PqError> {
    if public_key.len() != PUBLIC_KEY_LEN {
        return Err(PqError::InvalidPublicKey(public_key.len()));
    }
    if signature.len() != SIGNATURE_LEN {
        return Err(PqError::InvalidSignature(signature.len()));
    }
    let encoded = ml_dsa::EncodedVerifyingKey::<MlDsa65>::try_from(public_key)
        .map_err(|_| PqError::InvalidPublicKey(public_key.len()))?;
    let key = VerifyingKey::<MlDsa65>::decode(&encoded);
    let sig = Signature::<MlDsa65>::try_from(signature)
        .map_err(|_| PqError::InvalidSignature(signature.len()))?;
    key.verify(digest, &sig)
        .map_err(|_| PqError::VerificationFailed)
}

/// A post-quantum address: Base58Check over version byte + `hash160(pubkey)`.
///
/// The encoding matches the existing address format, so wallets, QR codes, and
/// the UI need no structural change — only the version byte distinguishes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PqAddress {
    pub hash: [u8; 20],
    pub version: u8,
}

impl PqAddress {
    pub fn from_public_key(public_key: &[u8]) -> Self {
        Self {
            hash: hash160(public_key),
            version: PQ_ADDRESS_VERSION,
        }
    }

    pub fn parse(value: &str) -> Result<Self, PqError> {
        let decoded = bs58::decode(value)
            .into_vec()
            .map_err(|_| PqError::InvalidAddress)?;
        if decoded.len() != 25 {
            return Err(PqError::InvalidAddress);
        }
        let (payload, check) = decoded.split_at(21);
        if check != checksum(payload) {
            return Err(PqError::ChecksumMismatch);
        }
        if payload[0] != PQ_ADDRESS_VERSION {
            return Err(PqError::InvalidAddress);
        }
        let mut hash = [0u8; 20];
        hash.copy_from_slice(&payload[1..]);
        Ok(Self {
            hash,
            version: payload[0],
        })
    }

    /// The signature scheme this address names.
    pub fn scheme(&self) -> Option<PqScheme> {
        PqScheme::from_version_byte(self.version)
    }

    pub fn encode(&self) -> String {
        let mut payload = Vec::with_capacity(21);
        payload.push(self.version);
        payload.extend_from_slice(&self.hash);
        let check = checksum(&payload);
        payload.extend_from_slice(&check);
        bs58::encode(payload).into_string()
    }
}

impl std::fmt::Display for PqAddress {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.encode())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_match_the_published_parameters() {
        let key = PqKeypair::generate();
        let pk = key.public_key_bytes();
        assert_eq!(pk.len(), PUBLIC_KEY_LEN);
        let sig = key.sign_digest(&[7u8; 32]);
        assert_eq!(sig.len(), SIGNATURE_LEN);
        assert_eq!(SEED_LEN, 32);
    }

    #[test]
    fn signs_and_verifies_a_digest() {
        let key = PqKeypair::generate();
        let digest = [3u8; 32];
        let sig = key.sign_digest(&digest);
        verify_digest(&key.public_key_bytes(), &digest, &sig).expect("valid signature");
    }

    #[test]
    fn rejects_a_different_digest() {
        let key = PqKeypair::generate();
        let sig = key.sign_digest(&[3u8; 32]);
        assert_eq!(
            verify_digest(&key.public_key_bytes(), &[4u8; 32], &sig),
            Err(PqError::VerificationFailed)
        );
    }

    #[test]
    fn rejects_a_tampered_signature() {
        let key = PqKeypair::generate();
        let digest = [5u8; 32];
        let mut sig = key.sign_digest(&digest);
        sig[0] ^= 0xff;
        assert!(verify_digest(&key.public_key_bytes(), &digest, &sig).is_err());
    }

    #[test]
    fn rejects_wrong_length_inputs_before_parsing() {
        assert_eq!(
            verify_digest(&[0u8; 10], &[0u8; 32], &[0u8; SIGNATURE_LEN]),
            Err(PqError::InvalidPublicKey(10))
        );
        assert_eq!(
            verify_digest(&[0u8; PUBLIC_KEY_LEN], &[0u8; 32], &[0u8; 5]),
            Err(PqError::InvalidSignature(5))
        );
    }

    #[test]
    fn seed_round_trip_is_deterministic() {
        let key = PqKeypair::generate();
        let seed = *key.seed;
        let restored = PqKeypair::from_seed(seed);
        assert_eq!(key.public_key_bytes(), restored.public_key_bytes());
        let digest = [9u8; 32];
        assert_eq!(key.sign_digest(&digest), restored.sign_digest(&digest));
    }

    #[test]
    fn address_round_trips_and_is_version_distinct() {
        let key = PqKeypair::generate();
        let address = key.address();
        let encoded = address.encode();
        assert_eq!(PqAddress::parse(&encoded).unwrap(), address);
        assert_eq!(address.version, PQ_ADDRESS_VERSION);
        // A legacy address must not parse as a PQ one.
        assert!(PqAddress::parse("VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k").is_err());
    }

    #[test]
    fn version_byte_is_a_scheme_registry() {
        assert_eq!(PqScheme::MlDsa65.version_byte(), 58);
        assert_eq!(PqScheme::from_version_byte(58), Some(PqScheme::MlDsa65));
        // Reserved, distinct, and never the legacy 70.
        let reserved = [
            PqScheme::MlDsa65,
            PqScheme::MlDsa44,
            PqScheme::Falcon512,
            PqScheme::SlhDsa,
        ];
        let mut seen = std::collections::HashSet::new();
        for scheme in reserved {
            let byte = scheme.version_byte();
            assert_ne!(byte, 70, "reserved byte collides with legacy addresses");
            assert!(seen.insert(byte), "duplicate reserved byte {byte}");
            assert_eq!(PqScheme::from_version_byte(byte), Some(scheme));
        }
        assert_eq!(PqScheme::from_version_byte(70), None);
        assert_eq!(PqScheme::from_version_byte(0), None);
    }

    #[test]
    fn address_reports_its_scheme() {
        let key = PqKeypair::generate();
        assert_eq!(key.address().scheme(), Some(PqScheme::MlDsa65));
    }

    #[test]
    fn address_prefix_is_reported() {
        let address = PqAddress {
            hash: [0u8; 20],
            version: PQ_ADDRESS_VERSION,
        };
        let encoded = address.encode();
        println!("PQ address prefix example: {encoded}");
        assert!(encoded.starts_with('Q'), "unexpected prefix: {encoded}");
    }
}
