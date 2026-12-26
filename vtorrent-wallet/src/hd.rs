use std::sync::LazyLock;

use secp256k1::{All, PublicKey, Scalar, Secp256k1, SecretKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha512};
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use crate::error::{Result, WalletError};

static SECP256K1: LazyLock<Secp256k1<All>> = LazyLock::new(Secp256k1::new);

/// BIP44 coin type used for VTR HD derivation.
pub const VTR_HD_COIN_TYPE: u32 = 198;
/// Default consecutive-unused gap for HD discovery.
pub const HD_GAP_LIMIT: u32 = 20;
/// Largest configurable consecutive-unused gap.
pub const HD_MAX_GAP_LIMIT: u32 = 1_000;
/// Hard cap on derived indices per chain during discovery.
pub const HD_MAX_SCAN_INDEX: u32 = 10_000;
/// Standard BIP32 mainnet public extended-key version bytes.
pub const XPUB_VERSION: [u8; 4] = [0x04, 0x88, 0xB2, 0x1E];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HdChain {
    Receive,
    Change,
}

/// A BIP39 mnemonic phrase, zeroized on drop.
#[derive(Clone, Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
pub struct Mnemonic {
    words: zeroize::Zeroizing<String>,
}

/// HD account metadata stored in the wallet.
///
/// The `Debug` impl redacts the mnemonic so the seed phrase is never logged.
/// The mnemonic is stored in a `Zeroizing<String>` to ensure it is zeroed on
/// drop, preventing seed phrase recovery from freed heap memory.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HdAccount {
    /// The BIP39 mnemonic phrase (space-separated words).
    pub mnemonic: zeroize::Zeroizing<String>,
    /// Word count (12 or 24).
    pub word_count: usize,
    /// Unix timestamp when HD was enabled.
    pub created_at: u64,
    /// Next receive-chain index to derive.
    #[serde(default)]
    pub receive_next: u32,
    /// Next change-chain index to derive.
    #[serde(default)]
    pub change_next: u32,
}

impl HdAccount {
    pub fn derive_vtr_key(&self, chain: HdChain, index: u32) -> Result<DerivedHdKey> {
        HdKeyDeriver::from_account(self)?.derive_vtr_key(chain, index)
    }

    pub fn next_index(&self, chain: HdChain) -> u32 {
        match chain {
            HdChain::Receive => self.receive_next,
            HdChain::Change => self.change_next,
        }
    }

    pub fn set_next_index(&mut self, chain: HdChain, next: u32) {
        match chain {
            HdChain::Receive => self.receive_next = next,
            HdChain::Change => self.change_next = next,
        }
    }
}

impl std::fmt::Debug for HdAccount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HdAccount")
            .field("mnemonic", &"[REDACTED]")
            .field("word_count", &self.word_count)
            .field("created_at", &self.created_at)
            .finish()
    }
}

/// Result of a bounded gap-limit HD address scan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HdScanResult {
    pub receive_used: Vec<u32>,
    pub change_used: Vec<u32>,
    pub receive_next: u32,
    pub change_next: u32,
}

/// Non-secret HD account status exposed to the desktop UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HdWalletStatus {
    pub enabled: bool,
    pub receive_next: u32,
    pub change_next: u32,
}

impl HdWalletStatus {
    pub fn disabled() -> Self {
        Self {
            enabled: false,
            receive_next: 0,
            change_next: 0,
        }
    }
}

/// A key derived from the HD mnemonic. Debug output intentionally omits the WIF.
#[derive(Clone)]
pub struct DerivedHdKey {
    pub chain: HdChain,
    pub index: u32,
    pub address: String,
    pub wif: zeroize::Zeroizing<String>,
}

impl std::fmt::Debug for DerivedHdKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DerivedHdKey")
            .field("chain", &self.chain)
            .field("index", &self.index)
            .field("address", &self.address)
            .field("wif", &"[REDACTED]")
            .finish()
    }
}

struct ExtendedKey {
    secret: [u8; 32],
    chain_code: [u8; 32],
}

impl Drop for ExtendedKey {
    fn drop(&mut self) {
        self.secret.zeroize();
        self.chain_code.zeroize();
    }
}

fn hmac_sha512(key: &[u8], data: &[u8]) -> Zeroizing<[u8; 64]> {
    let mut key_block = Zeroizing::new([0u8; 128]);
    if key.len() > 128 {
        let digest = Sha512::digest(key);
        key_block[..64].copy_from_slice(&digest);
    } else {
        key_block[..key.len()].copy_from_slice(key);
    }
    let mut inner = Sha512::new();
    for byte in key_block.iter() {
        inner.update([byte ^ 0x36]);
    }
    inner.update(data);
    let inner_hash = inner.finalize();
    let mut outer = Sha512::new();
    for byte in key_block.iter() {
        outer.update([byte ^ 0x5c]);
    }
    outer.update(inner_hash);
    let result = outer.finalize();
    let mut out = Zeroizing::new([0u8; 64]);
    out.copy_from_slice(&result);
    out
}

fn master_key(seed: &[u8]) -> Result<ExtendedKey> {
    let digest = hmac_sha512(b"Bitcoin seed", seed);
    SecretKey::from_slice(&digest[..32])
        .map_err(|error| WalletError::HdError(format!("invalid master key: {error}")))?;
    let mut secret = [0u8; 32];
    secret.copy_from_slice(&digest[..32]);
    let mut chain_code = [0u8; 32];
    chain_code.copy_from_slice(&digest[32..]);
    Ok(ExtendedKey { secret, chain_code })
}

fn derive_child(parent: &ExtendedKey, index: u32) -> Result<ExtendedKey> {
    let mut data = Zeroizing::new([0u8; 37]);
    if index & 0x8000_0000 != 0 {
        data[0] = 0;
        data[1..33].copy_from_slice(&parent.secret);
    } else {
        let secret = SecretKey::from_slice(&parent.secret)
            .map_err(|error| WalletError::HdError(error.to_string()))?;
        let public = PublicKey::from_secret_key(&SECP256K1, &secret);
        data[..33].copy_from_slice(&public.serialize());
    }
    data[33..].copy_from_slice(&index.to_be_bytes());
    let digest = hmac_sha512(&parent.chain_code, &data[..]);
    let tweak_bytes = Zeroizing::new(
        digest[..32]
            .try_into()
            .map_err(|_| WalletError::HdError("invalid tweak length".into()))?,
    );
    let tweak = Scalar::from_be_bytes(*tweak_bytes)
        .map_err(|error| WalletError::HdError(format!("invalid child tweak: {error}")))?;
    let parent_secret = SecretKey::from_slice(&parent.secret)
        .map_err(|error| WalletError::HdError(error.to_string()))?;
    let child = parent_secret
        .add_tweak(&tweak)
        .map_err(|error| WalletError::HdError(format!("invalid child key: {error}")))?;
    let mut secret = [0u8; 32];
    secret.copy_from_slice(&child.secret_bytes());
    let mut chain_code = [0u8; 32];
    chain_code.copy_from_slice(&digest[32..]);
    Ok(ExtendedKey { secret, chain_code })
}

fn derive_account_key(seed: &[u8]) -> Result<ExtendedKey> {
    let mut key = master_key(seed)?;
    for component in [
        44 | 0x8000_0000,
        VTR_HD_COIN_TYPE | 0x8000_0000,
        0x8000_0000,
    ] {
        key = derive_child(&key, component)?;
    }
    Ok(key)
}

fn public_from_secret(key: &ExtendedKey) -> Result<PublicKey> {
    let secret = SecretKey::from_slice(&key.secret)
        .map_err(|error| WalletError::HdError(error.to_string()))?;
    Ok(PublicKey::from_secret_key(&SECP256K1, &secret))
}

fn address_from_public(public: &PublicKey) -> String {
    vtorrent_core::address::Address::from_pubkey(
        public,
        true,
        vtorrent_core::network::mainnet::PUBKEY_ADDRESS_PREFIX,
    )
    .to_string()
}

fn address_from_extended(key: &ExtendedKey) -> Result<String> {
    Ok(address_from_public(&public_from_secret(key)?))
}

fn derived_from_extended(chain: HdChain, index: u32, key: &ExtendedKey) -> Result<DerivedHdKey> {
    let address = address_from_extended(key)?;
    let private = vtorrent_core::keys::PrivateKey::from_bytes(key.secret, true)?;
    let wif = private.to_wif(vtorrent_core::network::mainnet::SECRET_KEY_PREFIX);
    Ok(DerivedHdKey {
        chain,
        index,
        address,
        wif: zeroize::Zeroizing::new(wif),
    })
}

/// Caches the account and receive/change chain roots derived from the mnemonic
/// seed so scans derive each index without repeating PBKDF2 or hardened steps.
pub(crate) struct HdKeyDeriver {
    receive_parent: ExtendedKey,
    change_parent: ExtendedKey,
}

impl HdKeyDeriver {
    pub(crate) fn from_mnemonic(mnemonic: &Mnemonic) -> Result<Self> {
        let seed = mnemonic.to_seed()?;
        Self::from_seed(&seed[..])
    }

    pub(crate) fn from_account(account: &HdAccount) -> Result<Self> {
        let mnemonic = Mnemonic::from_phrase(&account.mnemonic)?;
        Self::from_mnemonic(&mnemonic)
    }

    fn from_seed(seed: &[u8]) -> Result<Self> {
        let account = derive_account_key(seed)?;
        let receive_parent = derive_child(&account, 0)?;
        let change_parent = derive_child(&account, 1)?;
        Ok(Self {
            receive_parent,
            change_parent,
        })
    }

    fn parent_for(&self, chain: HdChain) -> &ExtendedKey {
        match chain {
            HdChain::Receive => &self.receive_parent,
            HdChain::Change => &self.change_parent,
        }
    }

    pub(crate) fn derive_vtr_address(&self, chain: HdChain, index: u32) -> Result<String> {
        let key = derive_child(self.parent_for(chain), index)?;
        address_from_extended(&key)
    }

    pub(crate) fn derive_vtr_key(&self, chain: HdChain, index: u32) -> Result<DerivedHdKey> {
        let key = derive_child(self.parent_for(chain), index)?;
        derived_from_extended(chain, index, &key)
    }
}

#[derive(Clone)]
struct ExtendedPublicKey {
    public: PublicKey,
    chain_code: [u8; 32],
    depth: u8,
    parent_fingerprint: [u8; 4],
    child_number: u32,
}

fn fingerprint(public: &PublicKey) -> [u8; 4] {
    let hash = vtorrent_core::crypto::hash160(&public.serialize());
    [hash[0], hash[1], hash[2], hash[3]]
}

impl ExtendedPublicKey {
    fn encode(&self) -> String {
        let mut payload = Vec::with_capacity(78);
        payload.extend_from_slice(&XPUB_VERSION);
        payload.push(self.depth);
        payload.extend_from_slice(&self.parent_fingerprint);
        payload.extend_from_slice(&self.child_number.to_be_bytes());
        payload.extend_from_slice(&self.chain_code);
        payload.extend_from_slice(&self.public.serialize());
        vtorrent_core::crypto::encode_base58check(&payload)
    }

    fn decode(value: &str) -> Result<Self> {
        let trimmed = value.trim();
        let payload = vtorrent_core::crypto::decode_base58check(trimmed)
            .ok_or_else(|| WalletError::HdError("invalid xpub encoding or checksum".into()))?;
        if payload.len() != 78 {
            return Err(WalletError::HdError("invalid xpub payload length".into()));
        }
        if payload[..4] != XPUB_VERSION {
            return Err(WalletError::HdError(
                "unsupported extended public key version".into(),
            ));
        }
        let depth = payload[4];
        let parent_fingerprint: [u8; 4] = payload[5..9]
            .try_into()
            .map_err(|_| WalletError::HdError("invalid xpub parent fingerprint".into()))?;
        let child_number = u32::from_be_bytes(
            payload[9..13]
                .try_into()
                .map_err(|_| WalletError::HdError("invalid xpub child number".into()))?,
        );
        let mut chain_code = [0u8; 32];
        chain_code.copy_from_slice(&payload[13..45]);
        let key_bytes = &payload[45..78];
        if key_bytes[0] != 2 && key_bytes[0] != 3 {
            return Err(WalletError::HdError(
                "xpub key must be a compressed public key".into(),
            ));
        }
        let public = PublicKey::from_slice(key_bytes)
            .map_err(|_| WalletError::HdError("invalid xpub public key".into()))?;
        Ok(Self {
            public,
            chain_code,
            depth,
            parent_fingerprint,
            child_number,
        })
    }
}

fn derive_public_child(parent: &ExtendedPublicKey, index: u32) -> Result<ExtendedPublicKey> {
    if index & 0x8000_0000 != 0 {
        return Err(WalletError::HdError(
            "cannot derive a hardened child from an xpub".into(),
        ));
    }
    let mut data = Zeroizing::new([0u8; 37]);
    data[..33].copy_from_slice(&parent.public.serialize());
    data[33..].copy_from_slice(&index.to_be_bytes());
    let digest = hmac_sha512(&parent.chain_code, &data[..]);
    if digest[..32].iter().all(|byte| *byte == 0) {
        return Err(WalletError::HdError("invalid child tweak".into()));
    }
    let tweak_bytes = Zeroizing::new(
        digest[..32]
            .try_into()
            .map_err(|_| WalletError::HdError("invalid tweak length".into()))?,
    );
    let tweak = Scalar::from_be_bytes(*tweak_bytes)
        .map_err(|error| WalletError::HdError(format!("invalid child tweak: {error}")))?;
    let public = parent
        .public
        .add_exp_tweak(&SECP256K1, &tweak)
        .map_err(|error| WalletError::HdError(format!("invalid child public key: {error}")))?;
    let depth = parent
        .depth
        .checked_add(1)
        .ok_or_else(|| WalletError::HdError("xpub depth overflow".into()))?;
    let mut chain_code = [0u8; 32];
    chain_code.copy_from_slice(&digest[32..]);
    Ok(ExtendedPublicKey {
        public,
        chain_code,
        depth,
        parent_fingerprint: fingerprint(&parent.public),
        child_number: index,
    })
}

fn derive_account_public(seed: &[u8]) -> Result<ExtendedPublicKey> {
    let mut key = master_key(seed)?;
    let mut depth = 0u8;
    let mut parent_fingerprint = [0u8; 4];
    let mut child_number = 0u32;
    for component in [
        44 | 0x8000_0000,
        VTR_HD_COIN_TYPE | 0x8000_0000,
        0x8000_0000,
    ] {
        let parent_public = public_from_secret(&key)?;
        parent_fingerprint = fingerprint(&parent_public);
        key = derive_child(&key, component)?;
        depth = depth
            .checked_add(1)
            .ok_or_else(|| WalletError::HdError("xpub depth overflow".into()))?;
        child_number = component;
    }
    let public = public_from_secret(&key)?;
    let mut chain_code = [0u8; 32];
    chain_code.copy_from_slice(&key.chain_code);
    Ok(ExtendedPublicKey {
        public,
        chain_code,
        depth,
        parent_fingerprint,
        child_number,
    })
}

/// Derives public-only VTR addresses from an account-level xpub at
/// `m/44'/198'/0'` using relative receive/change paths.
pub struct XpubDeriver {
    account_xpub: String,
    receive_parent: ExtendedPublicKey,
    change_parent: ExtendedPublicKey,
}

impl XpubDeriver {
    pub fn parse(xpub: &str) -> Result<Self> {
        let account = ExtendedPublicKey::decode(xpub)?;
        let account_xpub = account.encode();
        let receive_parent = derive_public_child(&account, 0)?;
        let change_parent = derive_public_child(&account, 1)?;
        Ok(Self {
            account_xpub,
            receive_parent,
            change_parent,
        })
    }

    pub fn canonical_xpub(&self) -> &str {
        &self.account_xpub
    }

    pub fn derive_vtr_address(&self, chain: HdChain, index: u32) -> Result<String> {
        let parent = match chain {
            HdChain::Receive => &self.receive_parent,
            HdChain::Change => &self.change_parent,
        };
        let child = derive_public_child(parent, index)?;
        Ok(address_from_public(&child.public))
    }
}

impl std::str::FromStr for XpubDeriver {
    type Err = WalletError;

    fn from_str(xpub: &str) -> Result<Self> {
        Self::parse(xpub)
    }
}

impl Mnemonic {
    /// Derive the account-level xpub at `m/44'/198'/0'`.
    pub fn derive_account_xpub(&self) -> Result<String> {
        let seed = self.to_seed()?;
        Ok(derive_account_public(&seed[..])?.encode())
    }

    /// Derive a VTR key at `m/44'/198'/0'/<change>/<index>`.
    pub fn derive_vtr_key(&self, chain: HdChain, index: u32) -> Result<DerivedHdKey> {
        HdKeyDeriver::from_mnemonic(self)?.derive_vtr_key(chain, index)
    }

    /// Generate a new 24-word mnemonic.
    pub fn generate() -> crate::error::Result<Self> {
        use bip39::{Language, Mnemonic as Bip39Mnemonic};
        let m = Bip39Mnemonic::generate_in(Language::English, 24)
            .map_err(|e| crate::error::WalletError::MnemonicError(e.to_string()))?;
        Ok(Self {
            words: zeroize::Zeroizing::new(m.to_string()),
        })
    }

    /// Parse a mnemonic from a phrase string.
    pub fn from_phrase(phrase: &str) -> crate::error::Result<Self> {
        use bip39::Mnemonic as Bip39Mnemonic;
        Bip39Mnemonic::parse_in_normalized(bip39::Language::English, phrase)
            .map_err(|e| crate::error::WalletError::MnemonicError(e.to_string()))?;
        Ok(Self {
            words: zeroize::Zeroizing::new(phrase.to_string()),
        })
    }

    /// The mnemonic phrase as a string.
    pub fn phrase(&self) -> &str {
        &self.words
    }

    /// Derive the 64-byte BIP39 seed (empty passphrase).
    ///
    /// Returned in a `Zeroizing` buffer: the seed is the root of all derived
    /// key material and must not be left in freed heap memory.
    pub fn to_seed(&self) -> crate::error::Result<Zeroizing<[u8; 64]>> {
        use bip39::Mnemonic as Bip39Mnemonic;
        let m = Bip39Mnemonic::parse_in_normalized(bip39::Language::English, &self.words)
            .map_err(|e| crate::error::WalletError::MnemonicError(e.to_string()))?;
        Ok(zeroize::Zeroizing::new(m.to_seed("")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_generate_24_words() {
        let m = Mnemonic::generate().unwrap();
        assert_eq!(m.phrase().split_whitespace().count(), 24);
    }

    #[test]
    fn test_seed_is_64_bytes() {
        let m = Mnemonic::generate().unwrap();
        assert_eq!(m.to_seed().unwrap().len(), 64);
    }

    #[test]
    fn test_roundtrip_phrase() {
        let m = Mnemonic::generate().unwrap();
        let parsed = Mnemonic::from_phrase(m.phrase()).unwrap();
        assert_eq!(parsed.phrase(), m.phrase());
    }

    #[test]
    fn test_vtr_hd_derivation_is_deterministic_and_distinct() {
        let phrase = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
        let mnemonic = Mnemonic::from_phrase(phrase).unwrap();
        let receive0 = mnemonic.derive_vtr_key(HdChain::Receive, 0).unwrap();
        let receive0_again = mnemonic.derive_vtr_key(HdChain::Receive, 0).unwrap();
        let receive1 = mnemonic.derive_vtr_key(HdChain::Receive, 1).unwrap();
        let change0 = mnemonic.derive_vtr_key(HdChain::Change, 0).unwrap();
        assert_eq!(receive0.address, receive0_again.address);
        assert_eq!(receive0.wif.as_str(), receive0_again.wif.as_str());
        assert_ne!(receive0.address, receive1.address);
        assert_ne!(receive0.address, change0.address);
        assert!(receive0.address.starts_with('V'));
        let parsed = vtorrent_core::keys::PrivateKey::from_wif(receive0.wif.as_str()).unwrap();
        let public = parsed.public_key().unwrap();
        let expected = vtorrent_core::address::Address::from_pubkey(
            &public,
            true,
            vtorrent_core::network::mainnet::PUBKEY_ADDRESS_PREFIX,
        )
        .to_string();
        assert_eq!(expected, receive0.address);
        assert!(!format!("{:?}", receive0).contains(receive0.wif.as_str()));
    }

    #[test]
    fn test_old_hd_account_json_defaults_indices() {
        let old = r#"{"mnemonic":"abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about","word_count":12,"created_at":1}"#;
        let account: HdAccount = serde_json::from_str(old).unwrap();
        assert_eq!(account.receive_next, 0);
        assert_eq!(account.change_next, 0);
    }

    #[test]
    fn bip32_vector_one_matches_known_keys() {
        let seed = [
            0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d,
            0x0e, 0x0f,
        ];
        let master = master_key(&seed).unwrap();
        assert_eq!(
            hex::encode(master.secret),
            "e8f32e723decf4051aefac8e2c93c9c5b214313817cdb01a1494b917c8436b35"
        );
        assert_eq!(
            hex::encode(master.chain_code),
            "873dff81c02f525623fd1fe5167eac3a55a049de3d314bb42ee227ffed37d508"
        );
        let hardened = derive_child(&master, 0x8000_0000).unwrap();
        assert_eq!(
            hex::encode(hardened.secret),
            "edb2e14f9ee77d26dd93b4ecede8d16ed408ce149b6cd80b0715a2d911a0afea"
        );
        assert_eq!(
            hex::encode(hardened.chain_code),
            "47fdacbd0f1097043b78c63c20c34ef4ed9a111d980047ad16282c7ae6236141"
        );
        let next = derive_child(&hardened, 1).unwrap();
        assert_eq!(
            hex::encode(next.secret),
            "3c6cb8d0f6a264c91ea8b5030fadaa8e538b020f0a387421a12de9319dc93368"
        );
        assert_eq!(
            hex::encode(next.chain_code),
            "2a7857631386ba23dacac34180dd1983734e444fdbf774041578e9b6adb37c19"
        );
    }

    #[test]
    fn bip44_fixed_vectors_match_independent_reference() {
        let phrase = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
        let mnemonic = Mnemonic::from_phrase(phrase).unwrap();
        let deriver = HdKeyDeriver::from_mnemonic(&mnemonic).unwrap();
        let expected = [
            (
                HdChain::Receive,
                0,
                "VGvDMCxJRh6spAZzZKnBZ4RRf1AANBhaHH",
                "WJCbktPpjqxixF9ftLwpJbHHWJFGayuC5iYAkzaH8rDKSBrfAcG5",
            ),
            (
                HdChain::Receive,
                1,
                "VHZ1Qtgtk2MYD5s5s2Lg5ec5JgpvaH5peH",
                "WLwxjKrBWJScTNWpFtB5x43q96asGPgDuTgPrDBNmzZHKCRiyk8w",
            ),
            (
                HdChain::Receive,
                25,
                "VQkWPw2aYR6R1dsX5hvwCZr8GuK5tVZdtt",
                "WJAaYKUDXVFWBN6g5K6KxqTUixShLZHWT6niFcZ3J6deG66wJohk",
            ),
            (
                HdChain::Change,
                0,
                "VMZwM6dBSHJynyZNpnrkZcFRGzawbrBB4f",
                "WSL9VR8ecYEqUPiypa57jTYChjAGPQRe1ExBprKEe7WvoZJ4WLqQ",
            ),
            (
                HdChain::Change,
                1,
                "VVvf7yNt7wpHRFdhz9N8a5y7YYJ1jAhnZg",
                "WRtzf4TYX3VeiwA5CCZFVV98GFnHGLE9N1PnKVwNkGivNJfxaSaD",
            ),
        ];
        for (chain, index, address, wif) in expected {
            assert_eq!(deriver.derive_vtr_address(chain, index).unwrap(), address);
            let from_deriver = deriver.derive_vtr_key(chain, index).unwrap();
            let from_mnemonic = mnemonic.derive_vtr_key(chain, index).unwrap();
            assert_eq!(from_deriver.address, address);
            assert_eq!(from_deriver.wif.as_str(), wif);
            assert_eq!(from_mnemonic.address, address);
            assert_eq!(from_mnemonic.wif.as_str(), wif);
        }
    }

    #[test]
    fn account_xpub_and_public_derivation_match_seed_vectors() {
        let phrase = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
        let mnemonic = Mnemonic::from_phrase(phrase).unwrap();
        let xpub = mnemonic.derive_account_xpub().unwrap();
        assert_eq!(
            xpub,
            "xpub6CtjAbob73tijYg9GjXukXKoUeF4ciuS1Adr7YucbJGKJUrGr3EjaZTrMfnRRBjGQ2DzaLpURxWuSf3YWhNoWPEHvwtewFfDdYDvazkSBpf"
        );
        let deriver = XpubDeriver::parse(&xpub).unwrap();
        assert_eq!(deriver.canonical_xpub(), xpub);
        let expected = [
            (HdChain::Receive, 0, "VGvDMCxJRh6spAZzZKnBZ4RRf1AANBhaHH"),
            (HdChain::Receive, 1, "VHZ1Qtgtk2MYD5s5s2Lg5ec5JgpvaH5peH"),
            (HdChain::Receive, 25, "VQkWPw2aYR6R1dsX5hvwCZr8GuK5tVZdtt"),
            (HdChain::Change, 0, "VMZwM6dBSHJynyZNpnrkZcFRGzawbrBB4f"),
            (HdChain::Change, 1, "VVvf7yNt7wpHRFdhz9N8a5y7YYJ1jAhnZg"),
            (HdChain::Change, 25, "VUaVyd3WjmRzxJosaukNopTNSv1sLJoUpw"),
        ];
        for (chain, index, address) in expected {
            assert_eq!(deriver.derive_vtr_address(chain, index).unwrap(), address);
            assert_eq!(
                mnemonic.derive_vtr_key(chain, index).unwrap().address,
                address
            );
        }
        assert!(deriver
            .derive_vtr_address(HdChain::Receive, 0x8000_0000)
            .is_err());
    }

    #[test]
    fn xpub_decode_rejects_tampering_and_foreign_versions() {
        let phrase = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
        let mnemonic = Mnemonic::from_phrase(phrase).unwrap();
        let xpub = mnemonic.derive_account_xpub().unwrap();
        assert!(XpubDeriver::parse("").is_err());
        assert!(XpubDeriver::parse("not-an-xpub").is_err());
        let mut tampered = xpub.clone();
        let last = tampered.pop().unwrap();
        tampered.push(if last == '1' { '2' } else { '1' });
        assert!(XpubDeriver::parse(&tampered).is_err());

        let mut payload = vtorrent_core::crypto::decode_base58check(&xpub).unwrap();
        payload[..4].copy_from_slice(&[0x04, 0x35, 0x87, 0xcf]);
        let tpub = vtorrent_core::crypto::encode_base58check(&payload);
        assert!(tpub.starts_with("tpub"));
        assert!(XpubDeriver::parse(&tpub).is_err());
    }
}
