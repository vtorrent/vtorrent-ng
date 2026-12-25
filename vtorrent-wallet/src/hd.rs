use secp256k1::{PublicKey, Scalar, Secp256k1, SecretKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha512};
use zeroize::{Zeroize, ZeroizeOnDrop};

use crate::error::{Result, WalletError};

/// BIP44 coin type used for VTR HD derivation.
pub const VTR_HD_COIN_TYPE: u32 = 198;
/// Default consecutive-unused gap for HD discovery.
pub const HD_GAP_LIMIT: u32 = 20;
/// Hard cap on derived indices per chain during discovery.
pub const HD_MAX_SCAN_INDEX: u32 = 10_000;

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
        Mnemonic::from_phrase(&self.mnemonic)?.derive_vtr_key(chain, index)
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

fn hmac_sha512(key: &[u8], data: &[u8]) -> [u8; 64] {
    let mut key_block = [0u8; 128];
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
    let mut out = [0u8; 64];
    out.copy_from_slice(&result);
    out
}

fn master_key(seed: &[u8; 64]) -> Result<ExtendedKey> {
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
    let mut data = [0u8; 37];
    if index & 0x8000_0000 != 0 {
        data[0] = 0;
        data[1..33].copy_from_slice(&parent.secret);
    } else {
        let secret = SecretKey::from_slice(&parent.secret)
            .map_err(|error| WalletError::HdError(error.to_string()))?;
        let public = PublicKey::from_secret_key(&Secp256k1::new(), &secret);
        data[..33].copy_from_slice(&public.serialize());
    }
    data[33..].copy_from_slice(&index.to_be_bytes());
    let digest = hmac_sha512(&parent.chain_code, &data);
    let tweak_bytes: [u8; 32] = digest[..32]
        .try_into()
        .map_err(|_| WalletError::HdError("invalid tweak length".into()))?;
    let tweak = Scalar::from_be_bytes(tweak_bytes)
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

fn derive_path(seed: &[u8; 64], chain: HdChain, index: u32) -> Result<ExtendedKey> {
    let mut key = master_key(seed)?;
    let change = match chain {
        HdChain::Receive => 0,
        HdChain::Change => 1,
    };
    for component in [
        44 | 0x8000_0000,
        VTR_HD_COIN_TYPE | 0x8000_0000,
        0x8000_0000,
        change,
        index,
    ] {
        key = derive_child(&key, component)?;
    }
    Ok(key)
}

impl Mnemonic {
    /// Derive a VTR key at `m/44'/198'/0'/<change>/<index>`.
    pub fn derive_vtr_key(&self, chain: HdChain, index: u32) -> Result<DerivedHdKey> {
        let seed = self.to_seed()?;
        let key = derive_path(&seed, chain, index)?;
        let private = vtorrent_core::keys::PrivateKey::from_bytes(key.secret, true)?;
        let public = private.public_key().map_err(WalletError::Core)?;
        let address = vtorrent_core::address::Address::from_pubkey(
            &public,
            true,
            vtorrent_core::network::mainnet::PUBKEY_ADDRESS_PREFIX,
        )
        .to_string();
        let wif = private.to_wif(vtorrent_core::network::mainnet::SECRET_KEY_PREFIX);
        Ok(DerivedHdKey {
            chain,
            index,
            address,
            wif: zeroize::Zeroizing::new(wif),
        })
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
    pub fn to_seed(&self) -> crate::error::Result<zeroize::Zeroizing<[u8; 64]>> {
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
}
