use std::collections::BTreeMap;

use crate::{
    encryption::{decrypt_wallet, encrypt_wallet, EncryptedWallet},
    error::{Result, WalletError},
    otp::{OtpConfig, TotpSecret},
};
/// Main wallet management module.
///
/// Provides the `Wallet` struct which manages:
/// - Key generation and storage
/// - Passphrase-based encryption/decryption (Argon2id + ChaCha20-Poly1305)
/// - TOTP 2FA enable/disable/verify
/// - Import from legacy wallet.dat (via vtorrent-migrate)
/// - Serialization to/from the new encrypted wallet file format
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use vtorrent_core::{address::Address, keys::PrivateKey, network::mainnet};
use vtorrent_pq::{PqAddress, PqKeypair};
use vtorrent_script;

/// The wallet file format version.
const WALLET_FORMAT_VERSION: u32 = 7;

/// Oldest wallet version this build migrates on load.
const MIN_SUPPORTED_WALLET_VERSION: u32 = 1;

/// A key entry stored in the wallet.
///
/// The `Debug` impl redacts the WIF private key so a wallet can never be
/// logged with key material exposed.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WalletKeyEntry {
    /// The new-chain vTorrent address (starts with 'V').
    pub address: String,
    /// WIF-encoded private key, zeroized on drop.
    pub wif: zeroize::Zeroizing<String>,
    /// Whether this key was imported from a legacy wallet.
    pub is_legacy_import: bool,
    /// The legacy address this key was imported from (if applicable).
    pub legacy_address: Option<String>,
    /// User-defined label for this address.
    pub label: Option<String>,
    /// Unix timestamp when this key was added.
    pub created_at: u64,
    /// Cached balance in satoshis (updated by the node sync layer).
    pub balance: u64,
}

impl std::fmt::Debug for WalletKeyEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WalletKeyEntry")
            .field("address", &self.address)
            .field("wif", &"[REDACTED]")
            .field("is_legacy_import", &self.is_legacy_import)
            .field("legacy_address", &self.legacy_address)
            .field("label", &self.label)
            .field("created_at", &self.created_at)
            .field("balance", &self.balance)
            .finish()
    }
}

/// A post-quantum key entry stored in the wallet.
///
/// The seed is the only secret retained: the expanded ML-DSA signing key is
/// rebuilt on demand, as with [`vtorrent_pq::PqKeypair`].
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PqKeyEntry {
    /// The new-chain `Q…` address (version byte 58).
    pub address: String,
    /// Hex-encoded 32-byte ML-DSA seed. The wallet plaintext is encrypted.
    pub seed: zeroize::Zeroizing<String>,
    /// User-defined label for this address.
    pub label: Option<String>,
    /// Unix timestamp when this key was added.
    pub created_at: u64,
    /// Cached balance in satoshis (updated by the node sync layer).
    pub balance: u64,
}

impl std::fmt::Debug for PqKeyEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PqKeyEntry")
            .field("address", &self.address)
            .field("seed", &"[REDACTED]")
            .field("label", &self.label)
            .field("created_at", &self.created_at)
            .field("balance", &self.balance)
            .finish()
    }
}

/// A public watched address. It never carries signing material.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct WatchOnlyEntry {
    pub address: String,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub xpub: Option<String>,
    pub created_at: u64,
    #[serde(default)]
    pub balance: u64,
}

/// A public-only account-level extended public key tracked without signing
/// material. Derived addresses are stored as [`WatchOnlyEntry`] records.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct WatchOnlyXpub {
    pub xpub: String,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub receive_next: u32,
    #[serde(default)]
    pub change_next: u32,
    pub created_at: u64,
}

impl WatchOnlyXpub {
    fn next_index(&self, chain: crate::hd::HdChain) -> u32 {
        match chain {
            crate::hd::HdChain::Receive => self.receive_next,
            crate::hd::HdChain::Change => self.change_next,
        }
    }

    fn set_next_index(&mut self, chain: crate::hd::HdChain, next: u32) {
        match chain {
            crate::hd::HdChain::Receive => self.receive_next = next,
            crate::hd::HdChain::Change => self.change_next = next,
        }
    }
}

/// The plaintext wallet data (serialized to JSON before encryption).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WalletData {
    pub version: u32,
    pub keys: Vec<WalletKeyEntry>,
    pub default_address: Option<String>,
    pub otp_config: Option<OtpConfig>,
    /// Last TOTP step consumed by this encrypted wallet.
    #[serde(default)]
    pub last_totp_step: Option<u64>,
    /// Optional HD account (BIP39 mnemonic) used as the shared seed.
    #[serde(default)]
    pub hd: Option<crate::hd::HdAccount>,
    /// Cold-staking key pairs (P2CS). `#[serde(default)]` keeps old wallets valid.
    #[serde(default)]
    pub cold_stake: Vec<ColdStakeKeys>,
    /// Post-quantum cold-staking key pairs (P2PQCS).
    #[serde(default)]
    pub pq_cold_stake: Vec<PqColdStakeKeys>,
    /// ML-DSA key entries. `#[serde(default)]` lets v1 wallets deserialize.
    #[serde(default)]
    pub pq_keys: Vec<PqKeyEntry>,
    /// Public watch-only addresses. Never signable.
    #[serde(default)]
    pub watch_only: Vec<WatchOnlyEntry>,
    /// Public-only watch accounts derived from account-level xpubs.
    #[serde(default)]
    pub watch_only_xpubs: Vec<WatchOnlyXpub>,
    /// Default `Q…` receive address.
    #[serde(default)]
    pub default_pq_address: Option<String>,
    /// Per-network chat secrets. Older wallets omit this field.
    #[serde(default)]
    pub chat_secrets: BTreeMap<String, vtorrent_chat::ChatSecrets>,
    pub created_at: u64,
    pub last_modified: u64,
}

/// A cold-staking key pair and its raw P2CS script.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ColdStakeKeys {
    /// The hot staking key (WIF) — export to the staking node.
    pub staking_wif: zeroize::Zeroizing<String>,
    /// The cold spending key (WIF) — returned once; never serialized.
    #[serde(default, skip_serializing)]
    pub spending_wif: zeroize::Zeroizing<String>,
    /// Address derived from the staking key.
    pub staking_address: String,
    /// Address derived from the spending key.
    pub spending_address: String,
    /// The P2CS redeem script (scriptPubKey).
    pub script_pubkey: Vec<u8>,
    /// The spend-path locktime.
    pub locktime: u32,
    pub label: Option<String>,
    pub created_at: u64,
}

impl std::fmt::Debug for ColdStakeKeys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ColdStakeKeys")
            .field("staking_wif", &"[REDACTED]")
            .field("spending_wif", &"[REDACTED]")
            .field("staking_address", &self.staking_address)
            .field("spending_address", &self.spending_address)
            .field("script_pubkey", &self.script_pubkey)
            .field("locktime", &self.locktime)
            .field("label", &self.label)
            .field("created_at", &self.created_at)
            .finish()
    }
}

/// A post-quantum cold-staking key pair and its raw P2PQCS script.
///
/// The hot staking seed is kept in the encrypted wallet so the owner can
/// start the staking node. The cold spending seed is never serialized here:
/// it is written only to the encrypted spending-key export.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PqColdStakeKeys {
    /// The hot staking ML-DSA seed, hex-encoded.
    pub staking_seed: zeroize::Zeroizing<String>,
    /// The cold spending ML-DSA seed, hex-encoded.
    #[serde(default, skip_serializing)]
    pub spending_seed: zeroize::Zeroizing<String>,
    /// `Q…` address derived from the staking seed.
    pub staking_address: String,
    /// `Q…` address derived from the spending seed.
    pub spending_address: String,
    /// The P2PQCS scriptPubKey.
    pub script_pubkey: Vec<u8>,
    /// The cold-spend locktime.
    pub locktime: u32,
    pub label: Option<String>,
    pub created_at: u64,
}

impl std::fmt::Debug for PqColdStakeKeys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PqColdStakeKeys")
            .field("staking_seed", &"[REDACTED]")
            .field("spending_seed", &"[REDACTED]")
            .field("staking_address", &self.staking_address)
            .field("spending_address", &self.spending_address)
            .field("script_pubkey", &self.script_pubkey)
            .field("locktime", &self.locktime)
            .field("label", &self.label)
            .field("created_at", &self.created_at)
            .finish()
    }
}

impl PqColdStakeKeys {
    /// Rebuild the hot staking keypair, or `None` for a spend-only record.
    pub fn staking_keypair(&self) -> Option<PqKeypair> {
        if self.staking_seed.is_empty() {
            return None;
        }
        pq_seed_from_hex(self.staking_seed.as_str())
            .ok()
            .map(PqKeypair::from_seed)
    }
}

/// Generate a PQ cold-staking key pair and the P2PQCS script/address,
/// **without** persisting it.
///
/// The staking key is hot (for the node); the spending key is cold (keep
/// offline). See `docs/pq-cold-staking-design.md`.
pub fn generate_pq_cold_stake_keys(locktime: u32, label: Option<&str>) -> Result<PqColdStakeKeys> {
    use rand::RngCore;
    let mut staking_seed = zeroize::Zeroizing::new([0u8; 32]);
    let mut spending_seed = zeroize::Zeroizing::new([0u8; 32]);
    rand::thread_rng().fill_bytes(&mut *staking_seed);
    rand::thread_rng().fill_bytes(&mut *spending_seed);

    let staking = PqKeypair::from_seed(*staking_seed);
    let spending = PqKeypair::from_seed(*spending_seed);
    let script = vtorrent_script::standard::build_p2pqcs(
        &staking.address().hash,
        &spending.address().hash,
        locktime,
    )
    .map_err(|error| WalletError::KeyGeneration(format!("P2PQCS build failed: {error}")))?;

    Ok(PqColdStakeKeys {
        staking_seed: hex::encode(*staking_seed).into(),
        spending_seed: hex::encode(*spending_seed).into(),
        staking_address: staking.address().encode(),
        spending_address: spending.address().encode(),
        script_pubkey: script.as_bytes().to_vec(),
        locktime,
        label: label.map(str::to_string),
        created_at: unix_now(),
    })
}

/// Generate a cold-staking key pair and the P2CS script/address, **without**
/// persisting it. The staking key is hot (for the node); the spending key is
/// cold (keep offline). See `docs/cold-staking-p2cs-design.md`.
pub fn generate_cold_stake_keys(locktime: u32, label: Option<&str>) -> Result<ColdStakeKeys> {
    let staking = generate_private_key()?;
    let spending = generate_private_key()?;
    let staking_pubkey = staking.public_key().map_err(WalletError::Core)?;
    let spending_pubkey = spending.public_key().map_err(WalletError::Core)?;
    let staking_hash = vtorrent_core::crypto::hash160(&staking_pubkey.serialize());
    let spending_hash = vtorrent_core::crypto::hash160(&spending_pubkey.serialize());
    let staking_address = vtorrent_core::address::Address::from_pubkey(
        &staking_pubkey,
        true,
        mainnet::PUBKEY_ADDRESS_PREFIX,
    )
    .to_string();
    let spending_address = vtorrent_core::address::Address::from_pubkey(
        &spending_pubkey,
        true,
        mainnet::PUBKEY_ADDRESS_PREFIX,
    )
    .to_string();
    let script = vtorrent_script::standard::build_p2cs(&staking_hash, &spending_hash, locktime)
        .map_err(|e| WalletError::KeyGeneration(format!("P2CS build failed: {e}")))?;

    Ok(ColdStakeKeys {
        staking_wif: staking.to_wif(mainnet::SECRET_KEY_PREFIX).into(),
        spending_wif: spending.to_wif(mainnet::SECRET_KEY_PREFIX).into(),
        staking_address,
        spending_address,
        script_pubkey: script.as_bytes().to_vec(),
        locktime,
        label: label.map(|s| s.to_string()),
        created_at: unix_now(),
    })
}

/// Generate a fresh compressed secp256k1 private key.
fn generate_private_key() -> Result<PrivateKey> {
    use rand::RngCore;
    use secp256k1::SecretKey;
    let mut bytes = zeroize::Zeroizing::new([0u8; 32]);
    for _ in 0..1000 {
        rand::thread_rng().fill_bytes(&mut *bytes);
        if SecretKey::from_slice(&*bytes).is_ok() {
            return PrivateKey::from_bytes(*bytes, true).map_err(WalletError::Core);
        }
    }
    Err(WalletError::KeyGeneration(
        "failed to generate valid key after 1000 attempts".into(),
    ))
}

/// The wallet file as stored on disk.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WalletFile {
    pub format_version: u32,
    pub encrypted: EncryptedWallet,
}

/// The in-memory wallet, unlocked and ready to use.
pub struct Wallet {
    data: WalletData,
    /// Passphrase used to encrypt this wallet (held in memory while unlocked).
    passphrase: zeroize::Zeroizing<String>,
    /// A generated TOTP secret awaiting confirmation. It is intentionally not
    /// part of `WalletData`, so setup cannot enable 2FA before the user proves
    /// possession of the authenticator secret.
    pending_otp: Option<crate::otp::OtpConfig>,
}

impl Drop for Wallet {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        self.passphrase.zeroize();
    }
}

/// Minimum length for a newly created or imported wallet passphrase.
/// Existing shorter passphrases still unlock; this applies only to new wallets.
pub const MIN_PASSPHRASE_CHARS: usize = 8;

pub fn validate_new_passphrase(passphrase: &str) -> Result<()> {
    if passphrase.chars().count() < MIN_PASSPHRASE_CHARS {
        return Err(WalletError::WeakPassphrase);
    }
    Ok(())
}

fn validate_hd_gap_limit(gap_limit: Option<u32>) -> Result<u32> {
    let gap_limit = gap_limit.unwrap_or(crate::hd::HD_GAP_LIMIT);
    if !(1..=crate::hd::HD_MAX_GAP_LIMIT).contains(&gap_limit) {
        return Err(WalletError::HdError(format!(
            "HD gap limit must be between 1 and {}",
            crate::hd::HD_MAX_GAP_LIMIT
        )));
    }
    Ok(gap_limit)
}

fn normalize_label(label: Option<&str>) -> Option<String> {
    label
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn watch_xpub_label(account_label: Option<&str>, chain: crate::hd::HdChain, index: u32) -> String {
    let base = account_label.unwrap_or("Watch");
    match chain {
        crate::hd::HdChain::Receive => format!("{base} Receive #{index}"),
        crate::hd::HdChain::Change => format!("{base} Change #{index}"),
    }
}

/// Validate and add/canonicalize an account-level xpub in a watch-only list.
///
/// Shared by the desktop wallet and RPC hot-wallet paths so both enforce the
/// same spendable-collision, own-wallet, and duplicate-label rules.
pub fn add_watch_only_xpub_record(
    accounts: &mut Vec<WatchOnlyXpub>,
    xpub: &str,
    label: Option<&str>,
    own_xpub: Option<&str>,
    is_spendable: impl Fn(&str) -> bool,
) -> Result<WatchOnlyXpub> {
    let deriver = crate::hd::XpubDeriver::parse(xpub)?;
    let canonical = deriver.canonical_xpub().to_string();
    if own_xpub == Some(canonical.as_str()) {
        return Err(WalletError::HdError(
            "xpub belongs to this wallet's HD account".into(),
        ));
    }
    for chain in [crate::hd::HdChain::Receive, crate::hd::HdChain::Change] {
        for index in 0..crate::hd::HD_GAP_LIMIT {
            let address = deriver.derive_vtr_address(chain, index)?;
            if is_spendable(&address) {
                return Err(WalletError::Serialization(
                    "xpub derives a spendable wallet address".into(),
                ));
            }
        }
    }
    if let Some(existing) = accounts.iter_mut().find(|entry| entry.xpub == canonical) {
        if let Some(label) = normalize_label(label) {
            existing.label = Some(label);
        }
        return Ok(existing.clone());
    }
    let entry = WatchOnlyXpub {
        xpub: canonical,
        label: normalize_label(label),
        receive_next: 0,
        change_next: 0,
        created_at: unix_now(),
    };
    accounts.push(entry.clone());
    Ok(entry)
}

/// Remove an xpub account and all watch-only entries derived from it.
pub fn remove_watch_only_xpub_records(
    accounts: &mut Vec<WatchOnlyXpub>,
    entries: &mut Vec<WatchOnlyEntry>,
    xpub: &str,
) -> bool {
    let canonical = crate::hd::XpubDeriver::parse(xpub)
        .map(|deriver| deriver.canonical_xpub().to_string())
        .unwrap_or_else(|_| xpub.trim().to_string());
    let before_accounts = accounts.len();
    let before_entries = entries.len();
    accounts.retain(|entry| entry.xpub != canonical);
    entries.retain(|entry| entry.xpub.as_deref() != Some(canonical.as_str()));
    accounts.len() != before_accounts || entries.len() != before_entries
}

fn scan_derived_chain(
    chain: &vtorrent_node::chain::Chain,
    gap_limit: u32,
    existing_next: u32,
    mut derive: impl FnMut(u32) -> Result<String>,
) -> Result<(Vec<u32>, u32)> {
    let mut used = Vec::new();
    let mut highest_used: Option<u32> = None;
    let mut consecutive_unused = 0u32;
    let mut index = 0u32;
    while index < crate::hd::HD_MAX_SCAN_INDEX {
        let batch_end = index
            .saturating_add(gap_limit)
            .min(crate::hd::HD_MAX_SCAN_INDEX);
        let mut batch = Vec::with_capacity((batch_end - index) as usize);
        for candidate in index..batch_end {
            batch.push((candidate, derive(candidate)?));
        }
        let addresses: Vec<String> = batch.iter().map(|(_, address)| address.clone()).collect();
        let active = chain.find_addresses_with_outputs(&addresses);
        let mut stop = false;
        for (candidate, address) in batch {
            if active.contains(&address) {
                consecutive_unused = 0;
                highest_used = Some(candidate);
                used.push(candidate);
            } else {
                consecutive_unused = consecutive_unused.saturating_add(1);
                if consecutive_unused >= gap_limit {
                    stop = true;
                    break;
                }
            }
            index = candidate.saturating_add(1);
        }
        if stop || index >= crate::hd::HD_MAX_SCAN_INDEX {
            break;
        }
    }
    let next = highest_used
        .map(|value| value.saturating_add(1))
        .unwrap_or(0)
        .max(existing_next)
        .min(crate::hd::HD_MAX_SCAN_INDEX);
    Ok((used, next))
}

/// Scan an account-level xpub with the gap limit, materializing only used
/// watch-only entries and preserving monotonic next indices.
pub fn scan_watch_only_xpub_records(
    account: &mut WatchOnlyXpub,
    entries: &mut Vec<WatchOnlyEntry>,
    chain: &vtorrent_node::chain::Chain,
    gap_limit: Option<u32>,
    is_spendable: impl Fn(&str) -> bool,
) -> Result<crate::hd::HdScanResult> {
    let gap_limit = validate_hd_gap_limit(gap_limit)?;
    let deriver = crate::hd::XpubDeriver::parse(&account.xpub)?;
    let canonical = deriver.canonical_xpub().to_string();
    account.xpub = canonical.clone();
    let mut receive_used = Vec::new();
    let mut change_used = Vec::new();
    let mut used_entries: Vec<(crate::hd::HdChain, u32, String)> = Vec::new();
    for hd_chain in [crate::hd::HdChain::Receive, crate::hd::HdChain::Change] {
        let (used, next) =
            scan_derived_chain(chain, gap_limit, account.next_index(hd_chain), |index| {
                deriver.derive_vtr_address(hd_chain, index)
            })?;
        for index in &used {
            let address = deriver.derive_vtr_address(hd_chain, *index)?;
            used_entries.push((hd_chain, *index, address));
        }
        account.set_next_index(hd_chain, next);
        match hd_chain {
            crate::hd::HdChain::Receive => receive_used = used,
            crate::hd::HdChain::Change => change_used = used,
        }
    }
    for (hd_chain, index, address) in used_entries {
        if is_spendable(&address) {
            continue;
        }
        if let Some(existing) = entries.iter_mut().find(|entry| entry.address == address) {
            if existing.xpub.is_none() {
                existing.xpub = Some(canonical.clone());
            }
            continue;
        }
        entries.push(WatchOnlyEntry {
            address,
            label: Some(watch_xpub_label(account.label.as_deref(), hd_chain, index)),
            xpub: Some(canonical.clone()),
            created_at: unix_now(),
            balance: 0,
        });
    }
    Ok(crate::hd::HdScanResult {
        receive_used,
        change_used,
        receive_next: account.receive_next,
        change_next: account.change_next,
    })
}

/// Generate the next watched address from an account-level xpub.
pub fn generate_watch_only_xpub_record(
    account: &mut WatchOnlyXpub,
    entries: &mut Vec<WatchOnlyEntry>,
    chain: crate::hd::HdChain,
    is_spendable: impl Fn(&str) -> bool,
) -> Result<WatchOnlyEntry> {
    let deriver = crate::hd::XpubDeriver::parse(&account.xpub)?;
    let canonical = deriver.canonical_xpub().to_string();
    account.xpub = canonical.clone();
    let index = account.next_index(chain);
    if index >= crate::hd::HD_MAX_SCAN_INDEX {
        return Err(WalletError::HdError(
            "HD derivation index limit reached".into(),
        ));
    }
    let address = deriver.derive_vtr_address(chain, index)?;
    if is_spendable(&address) {
        return Err(WalletError::Serialization(
            "xpub derives a spendable wallet address".into(),
        ));
    }
    let label = watch_xpub_label(account.label.as_deref(), chain, index);
    let entry = if let Some(existing) = entries.iter_mut().find(|entry| entry.address == address) {
        if existing.xpub.is_none() {
            existing.xpub = Some(canonical.clone());
        }
        if existing.label.is_none() {
            existing.label = Some(label);
        }
        existing.clone()
    } else {
        let entry = WatchOnlyEntry {
            address,
            label: Some(label),
            xpub: Some(canonical.clone()),
            created_at: unix_now(),
            balance: 0,
        };
        entries.push(entry.clone());
        entry
    };
    account.set_next_index(chain, index + 1);
    Ok(entry)
}

impl WalletData {
    /// Upgrade v1/v2 wallet data to the PQ-aware format.
    ///
    /// A wallet that never had a PQ key gets one derived from its first ECDSA
    /// key, so a pre-migration backup reproduces the same PQ key after the
    /// upgrade. Later PQ keys are random and persisted individually.
    fn migrate_to_current(&mut self) -> Result<()> {
        if self.version >= WALLET_FORMAT_VERSION {
            self.version = WALLET_FORMAT_VERSION;
            return Ok(());
        }
        if self.pq_keys.is_empty() {
            let seed = initial_pq_seed(self.keys.first());
            let keypair = PqKeypair::from_seed(seed);
            let address = keypair.address().encode();
            self.pq_keys.push(PqKeyEntry {
                address: address.clone(),
                seed: hex::encode(seed).into(),
                label: Some("Primary PQ Address".to_string()),
                created_at: self.created_at,
                balance: 0,
            });
            if self.default_pq_address.is_none() {
                self.default_pq_address = Some(address);
            }
        }
        self.version = WALLET_FORMAT_VERSION;
        Ok(())
    }
}

/// Derive the first PQ seed from the wallet's first ECDSA key.
///
/// Domain-separated so the PQ key is deterministic from a v1 backup without
/// reusing the ECDSA scalar. Falls back to OS randomness if the wallet has no
/// ECDSA key at all.
fn initial_pq_seed(first_key: Option<&WalletKeyEntry>) -> [u8; 32] {
    match first_key {
        Some(key) => {
            let mut hasher = Sha256::new();
            hasher.update(b"vtorrent-ng-pq-seed-v1");
            hasher.update(key.wif.as_bytes());
            hasher.finalize().into()
        }
        None => {
            use rand::RngCore;
            let mut seed = [0u8; 32];
            rand::thread_rng().fill_bytes(&mut seed);
            seed
        }
    }
}

fn pq_keypair_from_entry(entry: &PqKeyEntry) -> Option<PqKeypair> {
    let bytes = hex::decode(entry.seed.as_str()).ok()?;
    let seed: [u8; 32] = bytes.try_into().ok()?;
    Some(PqKeypair::from_seed(seed))
}

fn pq_seed_from_hex(value: &str) -> Result<[u8; 32]> {
    let bytes = zeroize::Zeroizing::new(
        hex::decode(value)
            .map_err(|error| WalletError::Serialization(format!("invalid PQ seed: {error}")))?,
    );
    bytes
        .as_slice()
        .try_into()
        .map_err(|_| WalletError::Serialization("PQ seed must be 32 bytes".into()))
}

fn write_wallet_file(path: &std::path::Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| WalletError::Io(e.to_string()))?;
    }
    // A unique temp name plus O_EXCL: a predictable name could be
    // pre-created as a symlink by a local attacker, and a stale temp from
    // one failed save must not block every later save in this process.
    let tmp = crate::atomic_file::temp_path(path, "json.tmp");
    let write_result = (|| -> Result<()> {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options
            .open(&tmp)
            .map_err(|e| WalletError::Io(e.to_string()))?;
        use std::io::Write as _;
        file.write_all(bytes)
            .map_err(|e| WalletError::Io(e.to_string()))?;
        file.sync_all()
            .map_err(|e| WalletError::Io(e.to_string()))?;
        drop(file);
        std::fs::rename(&tmp, path).map_err(|e| WalletError::Io(e.to_string()))?;
        Ok(())
    })();
    if write_result.is_err() {
        let _ = std::fs::remove_file(&tmp);
        write_result?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
        if let Some(parent) = path.parent() {
            if let Ok(dir) = std::fs::File::open(parent) {
                let _ = dir.sync_all();
            }
        }
    }
    Ok(())
}

impl Wallet {
    // ─── Construction ─────────────────────────────────────────────────────────

    /// Create a new empty wallet encrypted with the given passphrase.
    /// Automatically generates the first receiving address.
    pub fn create(passphrase: &str) -> Result<Self> {
        let now = unix_now();
        let mut wallet = Self {
            data: WalletData {
                version: WALLET_FORMAT_VERSION,
                keys: Vec::new(),
                default_address: None,
                otp_config: None,
                last_totp_step: None,
                hd: None,
                cold_stake: Vec::new(),
                pq_cold_stake: Vec::new(),
                pq_keys: Vec::new(),
                watch_only: Vec::new(),
                watch_only_xpubs: Vec::new(),
                default_pq_address: None,
                chat_secrets: BTreeMap::new(),
                created_at: now,
                last_modified: now,
            },
            passphrase: passphrase.to_string().into(),
            pending_otp: None,
        };
        // Generate the first receiving address
        wallet.generate_key(Some("Primary Address"))?;
        wallet.ensure_pq_key()?;
        Ok(wallet)
    }

    /// Load and decrypt a wallet from a file path.
    /// If 2FA is enabled, `otp_code` must be provided to verify.
    pub fn load(path: &std::path::Path, passphrase: &str, otp_code: Option<&str>) -> Result<Self> {
        Self::load_inner(path, passphrase, otp_code, true)
    }

    /// Load and verify a wallet without consuming the TOTP step.
    ///
    /// Used for read-only checks such as backup previews so a subsequent
    /// restore can use the same code.
    pub fn load_verify_only(
        path: &std::path::Path,
        passphrase: &str,
        otp_code: Option<&str>,
    ) -> Result<Self> {
        Self::load_inner(path, passphrase, otp_code, false)
    }

    fn load_inner(
        path: &std::path::Path,
        passphrase: &str,
        otp_code: Option<&str>,
        consume_otp: bool,
    ) -> Result<Self> {
        let json = std::fs::read_to_string(path).map_err(|e| WalletError::Io(e.to_string()))?;
        let wallet_file: WalletFile =
            serde_json::from_str(&json).map_err(|e| WalletError::Serialization(e.to_string()))?;
        if !(MIN_SUPPORTED_WALLET_VERSION..=WALLET_FORMAT_VERSION)
            .contains(&wallet_file.format_version)
        {
            return Err(WalletError::UnsupportedWalletVersion(
                wallet_file.format_version,
                WALLET_FORMAT_VERSION,
            ));
        }
        let plaintext = decrypt_wallet(&wallet_file.encrypted, passphrase)?;
        let mut data: WalletData = serde_json::from_slice(&plaintext)
            .map_err(|e| WalletError::Serialization(e.to_string()))?;
        if !(MIN_SUPPORTED_WALLET_VERSION..=WALLET_FORMAT_VERSION).contains(&data.version) {
            return Err(WalletError::UnsupportedWalletVersion(
                data.version,
                WALLET_FORMAT_VERSION,
            ));
        }
        let migrated = data.version < WALLET_FORMAT_VERSION;
        if migrated {
            data.migrate_to_current()?;
        }

        let mut replay_guard = None;
        // If 2FA is enabled, verify the OTP code before returning the wallet
        if let Some(config) = &data.otp_config {
            if config.enabled {
                let code = otp_code.ok_or(WalletError::OtpRequired)?;
                let step = config
                    .verify_step(code)?
                    .ok_or(WalletError::OtpInvalidCode)?;
                if consume_otp {
                    replay_guard = Some(config.consume_step(path, step, data.last_totp_step)?);
                    data.last_totp_step = Some(step);
                } else if data.last_totp_step.is_some_and(|last| step <= last)
                    || crate::otp::account_step_consumed(path, &config.secret_base32(), step)?
                {
                    // Verify-only callers must still honor the wallet and
                    // account replay floors: a code already used to unlock or
                    // restore any wallet on this host cannot be reused for a
                    // backup preview.
                    return Err(WalletError::OtpReplay);
                }
            }
        }

        let used_otp = consume_otp
            && data.last_totp_step.is_some()
            && data
                .otp_config
                .as_ref()
                .is_some_and(|config| config.enabled);
        let wallet = Self {
            data,
            passphrase: passphrase.to_string().into(),
            pending_otp: None,
        };
        if used_otp {
            if std::fs::read_to_string(path).map_err(|error| WalletError::Io(error.to_string()))?
                != json
            {
                return Err(WalletError::Io(
                    "wallet changed during TOTP verification".into(),
                ));
            }
            // The account-scoped replay sidecar already consumed this step.
            // A read-only disk must not turn that into an unopenable wallet;
            // the next unlock uses a fresh code.
            if let Err(error) = wallet.save(path) {
                tracing::warn!(
                    wallet = %path.display(),
                    %error,
                    "Could not persist the consumed TOTP step into the wallet"
                );
            }
        }
        if migrated && !used_otp {
            if let Err(error) = wallet.save(path) {
                tracing::warn!(
                    wallet = %path.display(),
                    %error,
                    "Could not persist the migrated PQ wallet key"
                );
            }
        }
        drop(replay_guard);
        Ok(wallet)
    }

    /// Save the wallet to a file path (encrypts with the stored passphrase).
    ///
    /// Atomic: writes to a temp file with `0600` before renaming, so a crash
    /// cannot leave a truncated wallet and the key material is never
    /// world-readable — matches the RPC persistence path's guarantees.
    pub fn save(&self, path: &std::path::Path) -> Result<()> {
        let json = self.serialize_wallet_file(&self.passphrase)?;
        write_wallet_file(path, json.as_bytes())
    }

    fn serialize_wallet_file(&self, passphrase: &str) -> Result<String> {
        let capacity = 1024 + self.data.keys.len().saturating_mul(512);
        let mut plaintext = zeroize::Zeroizing::new(Vec::with_capacity(capacity));
        serde_json::to_writer(&mut *plaintext, &self.data)
            .map_err(|e| WalletError::Serialization(e.to_string()))?;
        let encrypted = encrypt_wallet(&plaintext, passphrase)?;
        let wallet_file = WalletFile {
            format_version: WALLET_FORMAT_VERSION,
            encrypted,
        };
        serde_json::to_string_pretty(&wallet_file)
            .map_err(|e| WalletError::Serialization(e.to_string()))
    }

    /// Change the wallet encryption passphrase with a fresh salt and nonce.
    ///
    /// Requires the current passphrase and, when 2FA is enabled, a fresh TOTP
    /// code. The old wallet file is restored if writing or verifying the new
    /// file fails.
    pub fn change_passphrase(
        &mut self,
        path: &std::path::Path,
        old_passphrase: &str,
        new_passphrase: &str,
        otp_code: Option<&str>,
    ) -> Result<()> {
        validate_new_passphrase(new_passphrase)?;
        if old_passphrase == new_passphrase {
            return Err(WalletError::EncryptionError(
                "New passphrase must differ from the current passphrase".into(),
            ));
        }
        if !self.verify_passphrase(old_passphrase) {
            return Err(WalletError::IncorrectPassphrase);
        }
        let old_file = match std::fs::read(path) {
            Ok(bytes) => Some(bytes),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(WalletError::Io(error.to_string())),
        };
        let old_step = self.data.last_totp_step;
        let mut next_step = old_step;
        let mut replay_guard = None;
        if let Some(config) = &self.data.otp_config {
            if config.enabled {
                let code = otp_code.ok_or(WalletError::OtpRequired)?;
                let step = config
                    .verify_step(code)?
                    .ok_or(WalletError::OtpInvalidCode)?;
                replay_guard = Some(config.consume_step(path, step, old_step)?);
                next_step = Some(step);
            }
        }
        self.data.last_totp_step = next_step;
        let result = (|| -> Result<()> {
            let json = self.serialize_wallet_file(new_passphrase)?;
            let candidate: WalletFile = serde_json::from_str(&json)
                .map_err(|error| WalletError::Serialization(error.to_string()))?;
            if decrypt_wallet(&candidate.encrypted, old_passphrase).is_ok() {
                return Err(WalletError::EncryptionError(
                    "New wallet encryption reused the old passphrase".into(),
                ));
            }
            let plaintext = decrypt_wallet(&candidate.encrypted, new_passphrase)?;
            let data: WalletData = serde_json::from_slice(&plaintext)
                .map_err(|error| WalletError::Serialization(error.to_string()))?;
            if serde_json::to_value(&data).map_err(|error| WalletError::Json(error.to_string()))?
                != serde_json::to_value(&self.data)
                    .map_err(|error| WalletError::Json(error.to_string()))?
            {
                return Err(WalletError::EncryptionError(
                    "Wallet verification failed after passphrase change".into(),
                ));
            }
            write_wallet_file(path, json.as_bytes())?;
            let on_disk = std::fs::read_to_string(path)
                .map_err(|error| WalletError::Io(error.to_string()))?;
            let disk_file: WalletFile = serde_json::from_str(&on_disk)
                .map_err(|error| WalletError::Serialization(error.to_string()))?;
            if decrypt_wallet(&disk_file.encrypted, old_passphrase).is_ok() {
                return Err(WalletError::EncryptionError(
                    "Restored wallet file still decrypts with the old passphrase".into(),
                ));
            }
            let disk_plaintext = decrypt_wallet(&disk_file.encrypted, new_passphrase)?;
            let disk_data: WalletData = serde_json::from_slice(&disk_plaintext)
                .map_err(|error| WalletError::Serialization(error.to_string()))?;
            if serde_json::to_value(&disk_data)
                .map_err(|error| WalletError::Json(error.to_string()))?
                != serde_json::to_value(&self.data)
                    .map_err(|error| WalletError::Json(error.to_string()))?
            {
                return Err(WalletError::EncryptionError(
                    "Restored wallet verification failed after passphrase change".into(),
                ));
            }
            Ok(())
        })();
        if let Err(error) = result {
            self.data.last_totp_step = old_step;
            if let Some(bytes) = old_file {
                let _ = write_wallet_file(path, &bytes);
            } else {
                let _ = std::fs::remove_file(path);
            }
            drop(replay_guard);
            return Err(error);
        }
        self.passphrase = zeroize::Zeroizing::new(new_passphrase.to_string());
        drop(replay_guard);
        Ok(())
    }

    // ─── Key management ───────────────────────────────────────────────────────

    /// Generate a new key and add it to the wallet. Returns the new address.
    pub fn generate_key(&mut self, label: Option<&str>) -> Result<String> {
        use rand::RngCore;
        use secp256k1::SecretKey;

        let mut bytes = zeroize::Zeroizing::new([0u8; 32]);
        let mut attempts = 0u32;
        loop {
            rand::thread_rng().fill_bytes(&mut *bytes);
            if SecretKey::from_slice(&*bytes).is_ok() {
                break;
            }
            attempts += 1;
            if attempts >= 1000 {
                return Err(WalletError::KeyGeneration(
                    "failed to generate valid key after 1000 attempts".into(),
                ));
            }
        }

        let privkey = PrivateKey::from_bytes(*bytes, true)?;
        let pubkey = privkey.public_key().map_err(WalletError::Core)?;
        let address = Address::from_pubkey(&pubkey, true, mainnet::PUBKEY_ADDRESS_PREFIX);
        let address_str = address.to_string();
        let wif = privkey.to_wif(mainnet::SECRET_KEY_PREFIX);

        let entry = WalletKeyEntry {
            address: address_str.clone(),
            wif: wif.into(),
            is_legacy_import: false,
            legacy_address: None,
            label: label.map(|s| s.to_string()),
            created_at: unix_now(),
            balance: 0,
        };

        self.data.keys.push(entry);
        if self.data.default_address.is_none() {
            self.data.default_address = Some(address_str.clone());
        }
        self.data.last_modified = unix_now();
        Ok(address_str)
    }

    /// Ensure the wallet has at least one PQ key, deriving the first one from
    /// the wallet's first ECDSA key for v1/v2 migrations.
    fn ensure_pq_key(&mut self) -> Result<()> {
        if !self.data.pq_keys.is_empty() {
            return Ok(());
        }
        let seed = initial_pq_seed(self.data.keys.first());
        self.add_pq_key(seed, Some("Primary PQ Address"))?;
        Ok(())
    }

    /// Generate a fresh ML-DSA key and add it to the wallet.
    ///
    /// Returns the new `Q…` receiving address.
    pub fn generate_pq_key(&mut self, label: Option<&str>) -> Result<String> {
        use rand::RngCore;
        let mut seed = zeroize::Zeroizing::new([0u8; 32]);
        rand::thread_rng().fill_bytes(&mut *seed);
        self.add_pq_key(*seed, label)
    }

    fn add_pq_key(&mut self, seed: [u8; 32], label: Option<&str>) -> Result<String> {
        let seed = zeroize::Zeroizing::new(seed);
        let keypair = PqKeypair::from_seed(*seed);
        let address = keypair.address().encode();
        if self.data.pq_keys.iter().any(|key| key.address == address) {
            return Ok(address);
        }

        self.data.pq_keys.push(PqKeyEntry {
            address: address.clone(),
            seed: hex::encode(*seed).into(),
            label: label.map(str::to_string),
            created_at: unix_now(),
            balance: 0,
        });
        if self.data.default_pq_address.is_none() {
            self.data.default_pq_address = Some(address.clone());
        }
        self.data.last_modified = unix_now();
        Ok(address)
    }

    /// All `Q…` addresses in the wallet.
    pub fn pq_addresses(&self) -> Vec<&str> {
        self.data
            .pq_keys
            .iter()
            .map(|key| key.address.as_str())
            .collect()
    }

    /// The default `Q…` receive address.
    pub fn default_pq_address(&self) -> Option<&str> {
        self.data.default_pq_address.as_deref()
    }

    /// Set the default `Q…` receive address.
    pub fn set_default_pq_address(&mut self, address: &str) -> Result<()> {
        if !self.data.pq_keys.iter().any(|key| key.address == address) {
            return Err(WalletError::KeyNotFound(address.to_string()));
        }
        self.data.default_pq_address = Some(address.to_string());
        self.data.last_modified = unix_now();
        Ok(())
    }

    /// Rebuild the ML-DSA keypair for a `Q…` address.
    ///
    /// Returns `None` if the address is not in this wallet or its stored seed
    /// does not reproduce that address.
    pub fn pq_keypair_for_address(&self, address: &str) -> Option<PqKeypair> {
        let entry = self
            .data
            .pq_keys
            .iter()
            .find(|key| key.address == address)?;
        let keypair = pq_keypair_from_entry(entry)?;
        (keypair.address().encode() == address).then_some(keypair)
    }

    /// Rebuild every ML-DSA keypair in the wallet for coin selection/signing.
    pub fn pq_keypairs(&self) -> Vec<PqKeypair> {
        self.data
            .pq_keys
            .iter()
            .filter_map(pq_keypair_from_entry)
            .collect()
    }

    /// The P2PQH scriptPubKey for one of this wallet's `Q…` addresses.
    pub fn pq_script_pubkey_for_address(&self, address: &str) -> Option<Vec<u8>> {
        let keypair = self.pq_keypair_for_address(address)?;
        vtorrent_script::build_p2pqh(&keypair.address().hash)
            .ok()
            .map(|script| script.as_bytes().to_vec())
    }

    /// List PQ addresses with their labels and cached balances.
    pub fn list_pq_addresses(&self) -> Vec<(String, String, u64)> {
        self.data
            .pq_keys
            .iter()
            .map(|key| {
                (
                    key.address.clone(),
                    key.label
                        .clone()
                        .unwrap_or_else(|| "PQ Address".to_string()),
                    key.balance,
                )
            })
            .collect()
    }

    /// Generate a cold-staking key pair without recording it.
    ///
    /// The caller must export and round-trip the spending key before calling
    /// [`Self::record_cold_stake`]. Recording first would leave a fundable
    /// P2CS script whose spending key was never persisted if the export
    /// failed, and `spending_wif` is deliberately skipped during wallet
    /// serialization.
    pub fn generate_cold_stake_keys(
        &self,
        locktime: u32,
        label: Option<&str>,
    ) -> Result<ColdStakeKeys> {
        generate_cold_stake_keys(locktime, label)
    }

    /// Record a verified cold-staking script.
    ///
    /// The spending key is not retained: the encrypted export is the only
    /// copy, and persisting the pairing without it would advertise a script
    /// the wallet could never spend.
    pub fn record_cold_stake(&mut self, keys: &ColdStakeKeys) {
        let mut stored = keys.clone();
        stored.spending_wif = zeroize::Zeroizing::new(String::new());
        self.data.cold_stake.push(stored);
        self.data.last_modified = unix_now();
    }

    /// Re-import a cold-stake record from an exported spending-key file.
    ///
    /// The spending key is verified against the record's spending address and
    /// its P2CS script, so a wrong or swapped file cannot register a script the
    /// wallet cannot spend. The WIF stays in the encrypted export; it is never
    /// stored in the wallet.
    pub fn restore_cold_stake(&mut self, keys: ColdStakeKeys, spending_wif: &str) -> Result<()> {
        let privkey = PrivateKey::from_wif(spending_wif)?;
        let pubkey = privkey.public_key().map_err(WalletError::Core)?;
        let address = Address::from_pubkey(
            &pubkey,
            privkey.is_compressed(),
            mainnet::PUBKEY_ADDRESS_PREFIX,
        );
        if address.to_string() != keys.spending_address {
            return Err(WalletError::Core(
                vtorrent_core::error::CoreError::InvalidPrivateKey,
            ));
        }
        let staking_hash = vtorrent_core::address::Address::parse(&keys.staking_address)
            .map(|address| address.hash)
            .map_err(WalletError::Core)?;
        let spending_hash = vtorrent_core::crypto::hash160(&pubkey.serialize());
        let expected =
            vtorrent_script::standard::build_p2cs(&staking_hash, &spending_hash, keys.locktime)
                .map_err(|error| {
                    WalletError::Serialization(format!("P2CS build failed: {error}"))
                })?;
        if expected.as_bytes() != keys.script_pubkey.as_slice() {
            return Err(WalletError::Serialization(
                "spending key does not match the cold-stake script".into(),
            ));
        }
        if !self
            .data
            .cold_stake
            .iter()
            .any(|existing| existing.script_pubkey == keys.script_pubkey)
        {
            self.record_cold_stake(&keys);
        }
        Ok(())
    }

    /// Generate a PQ cold-staking key pair without recording it.
    ///
    /// The caller must export and round-trip the spending seed before calling
    /// [`Self::record_pq_cold_stake`]. Recording first would leave a fundable
    /// P2PQCS script whose spending key was never persisted.
    pub fn generate_pq_cold_stake_keys(
        &self,
        locktime: u32,
        label: Option<&str>,
    ) -> Result<PqColdStakeKeys> {
        generate_pq_cold_stake_keys(locktime, label)
    }

    /// Record a verified PQ cold-staking script.
    ///
    /// The spending seed is not retained: the encrypted export is the only
    /// copy, and persisting it in the wallet would defeat the offline key.
    pub fn record_pq_cold_stake(&mut self, keys: &PqColdStakeKeys) {
        let mut stored = keys.clone();
        stored.spending_seed = zeroize::Zeroizing::new(String::new());
        self.data.pq_cold_stake.push(stored);
        self.data.last_modified = unix_now();
    }

    /// Re-import a PQ cold-stake record from an exported spending seed.
    ///
    /// The seed is verified against the record's spending address and its
    /// rebuilt P2PQCS script, so a wrong or swapped file cannot register a
    /// script the wallet cannot spend. An empty hot seed is allowed: the
    /// record is spend-only and cannot stake.
    pub fn restore_pq_cold_stake(
        &mut self,
        keys: PqColdStakeKeys,
        spending_seed_hex: &str,
    ) -> Result<()> {
        let spending_seed = pq_seed_from_hex(spending_seed_hex)?;
        let spending = PqKeypair::from_seed(spending_seed);
        if spending.address().encode() != keys.spending_address {
            return Err(WalletError::Serialization(
                "spending seed does not match the cold-stake record".into(),
            ));
        }
        let staking = PqAddress::parse(&keys.staking_address)
            .map_err(|error| WalletError::InvalidAddress(error.to_string()))?;
        if !keys.staking_seed.is_empty() {
            let hot_seed = pq_seed_from_hex(keys.staking_seed.as_str())?;
            let hot = PqKeypair::from_seed(hot_seed);
            if hot.address().encode() != keys.staking_address {
                return Err(WalletError::Serialization(
                    "staking seed does not match the staking address".into(),
                ));
            }
        }
        let expected = vtorrent_script::standard::build_p2pqcs(
            &staking.hash,
            &spending.address().hash,
            keys.locktime,
        )
        .map_err(|error| WalletError::Serialization(format!("P2PQCS build failed: {error}")))?;
        if expected.as_bytes() != keys.script_pubkey.as_slice() {
            return Err(WalletError::Serialization(
                "spending key does not match the cold-stake script".into(),
            ));
        }
        if let Some(existing) = self
            .data
            .pq_cold_stake
            .iter_mut()
            .find(|existing| existing.script_pubkey == keys.script_pubkey)
        {
            if existing.staking_seed.is_empty() && !keys.staking_seed.is_empty() {
                existing.staking_seed = keys.staking_seed.clone();
                self.data.last_modified = unix_now();
            }
            return Ok(());
        }
        self.record_pq_cold_stake(&keys);
        Ok(())
    }

    /// Restore a PQ cold-stake record from a spending-key export.
    ///
    /// The export carries the two addresses and the locktime, so the caller
    /// does not have to reassemble the script. The resulting record is
    /// spend-only: the hot staking seed is not in the export.
    pub fn restore_pq_cold_stake_from_export(
        &mut self,
        export: &crate::pq_cold_stake_export::PqSpendingKeyExport,
        label: Option<&str>,
    ) -> Result<()> {
        let spending = PqAddress::parse(&export.spending_address)
            .map_err(|error| WalletError::InvalidAddress(error.to_string()))?;
        let staking = PqAddress::parse(&export.staking_address)
            .map_err(|error| WalletError::InvalidAddress(error.to_string()))?;
        let script =
            vtorrent_script::standard::build_p2pqcs(&staking.hash, &spending.hash, export.locktime)
                .map_err(|error| {
                    WalletError::Serialization(format!("P2PQCS build failed: {error}"))
                })?;
        let keys = PqColdStakeKeys {
            staking_seed: zeroize::Zeroizing::new(String::new()),
            spending_seed: zeroize::Zeroizing::new(String::new()),
            staking_address: export.staking_address.clone(),
            spending_address: export.spending_address.clone(),
            script_pubkey: script.as_bytes().to_vec(),
            locktime: export.locktime,
            label: label.map(str::to_string),
            created_at: unix_now(),
        };
        self.restore_pq_cold_stake(keys, export.seed.as_str())
    }

    /// Whether a PQ cold-stake script was generated or imported by this wallet.
    pub fn has_pq_cold_stake_script(&self, script_pubkey: &[u8]) -> bool {
        self.data
            .pq_cold_stake
            .iter()
            .any(|keys| keys.script_pubkey == script_pubkey)
    }

    /// The wallet's PQ cold-stake records.
    pub fn pq_cold_stake_keys(&self) -> &[PqColdStakeKeys] {
        &self.data.pq_cold_stake
    }

    /// Rebuild the hot staking key for a `Q…` address.
    ///
    /// Checks the general PQ receive keys first, then a cold-stake record's hot
    /// seed. A spend-only cold-stake record returns `None`.
    pub fn pq_staking_keypair_for_address(&self, address: &str) -> Option<PqKeypair> {
        self.pq_keypair_for_address(address).or_else(|| {
            self.data
                .pq_cold_stake
                .iter()
                .find(|keys| keys.staking_address == address)
                .and_then(PqColdStakeKeys::staking_keypair)
        })
    }

    /// Import a WIF-encoded private key (from legacy wallet migration).
    /// Returns the new-chain address for this key.
    pub fn import_wif(&mut self, wif: &str, legacy_address: Option<&str>) -> Result<String> {
        let privkey = PrivateKey::from_wif(wif)?;
        let pubkey = privkey.public_key().map_err(WalletError::Core)?;
        let new_address = Address::from_pubkey(
            &pubkey,
            privkey.is_compressed(),
            mainnet::PUBKEY_ADDRESS_PREFIX,
        );
        let new_address_str = new_address.to_string();
        let new_wif = privkey.to_wif(mainnet::SECRET_KEY_PREFIX);

        // Avoid duplicate imports
        if self.data.keys.iter().any(|k| k.address == new_address_str) {
            return Ok(new_address_str);
        }

        let label = legacy_address
            .map(|a| {
                // Char-boundary-safe truncation: legacy addresses come from
                // parsed wallet.dat records and may not be ASCII.
                let end = a.char_indices().nth(8).map(|(i, _)| i).unwrap_or(a.len());
                format!("Legacy {}", &a[..end])
            })
            .unwrap_or_else(|| "Imported Key".to_string());

        let entry = WalletKeyEntry {
            address: new_address_str.clone(),
            wif: new_wif.into(),
            is_legacy_import: true,
            legacy_address: legacy_address.map(|s| s.to_string()),
            label: Some(label),
            created_at: unix_now(),
            balance: 0,
        };

        self.data.keys.push(entry);
        if self.data.default_address.is_none() {
            self.data.default_address = Some(new_address_str.clone());
        }
        self.data.last_modified = unix_now();
        Ok(new_address_str)
    }

    /// Get all addresses in the wallet.
    pub fn addresses(&self) -> Vec<&str> {
        self.data.keys.iter().map(|k| k.address.as_str()).collect()
    }

    /// Set the default (receive) address to an existing key.
    ///
    /// Used after a legacy import so the returned default address, the UI,
    /// `authorize_wallet`, and the swap identity all name the same key.
    pub fn set_default_address(&mut self, address: &str) -> Result<()> {
        if !self.data.keys.iter().any(|key| key.address == address) {
            return Err(WalletError::KeyNotFound(address.to_string()));
        }
        self.data.default_address = Some(address.to_string());
        self.data.last_modified = unix_now();
        Ok(())
    }

    /// WIF used to derive the app's BTC wallet seed when no mnemonic exists.
    ///
    /// This is the first non-imported key (the key generated with the wallet),
    /// not necessarily the current default address. Legacy import rebinds the
    /// VTR default to an imported key but must not change the already-created
    /// BTC state's seed.
    pub fn btc_identity_wif(&self) -> Option<&str> {
        self.data
            .keys
            .iter()
            .find(|key| !key.is_legacy_import)
            .or_else(|| {
                let default_addr = self.data.default_address.as_deref()?;
                self.data
                    .keys
                    .iter()
                    .find(|key| key.address == default_addr)
            })
            .map(|key| key.wif.as_str())
    }

    /// Get the default (receive) address.
    pub fn default_address(&self) -> Option<&str> {
        self.data.default_address.as_deref()
    }

    /// Return the stored chat secrets for a network, generating and inserting
    /// them on first use. The caller must save the wallet before advertising
    /// the identity or writing chat history.
    pub fn ensure_chat_secrets(
        &mut self,
        network: vtorrent_chat::ChatNetwork,
        now: u64,
    ) -> Result<(vtorrent_chat::ChatSecrets, bool)> {
        if let Some(existing) = self.data.chat_secrets.get(network.as_str()) {
            return Ok((existing.clone(), false));
        }
        let secrets = vtorrent_chat::ChatSecrets::generate(now);
        secrets.validate()?;
        self.data
            .chat_secrets
            .insert(network.as_str().to_string(), secrets.clone());
        Ok((secrets, true))
    }

    /// Stored chat secrets for a network, if chat has been set up.
    pub fn chat_secrets(
        &self,
        network: vtorrent_chat::ChatNetwork,
    ) -> Option<&vtorrent_chat::ChatSecrets> {
        self.data.chat_secrets.get(network.as_str())
    }

    /// Remove stored chat secrets, used to roll back an unsaved key generation.
    pub fn remove_chat_secrets(
        &mut self,
        network: vtorrent_chat::ChatNetwork,
    ) -> Option<vtorrent_chat::ChatSecrets> {
        self.data.chat_secrets.remove(network.as_str())
    }

    /// Get the WIF private key for a specific wallet address.
    ///
    /// Used by desktop staking so a manually selected imported key is signed
    /// with its own WIF rather than the default key.
    pub fn wif_for_address(&self, address: &str) -> Option<&str> {
        self.data
            .keys
            .iter()
            .find(|key| key.address == address)
            .map(|key| key.wif.as_str())
    }

    /// Get the WIF private key for the default address.
    ///
    /// Used by the Tauri `send_vtr` command to sign transactions.
    /// The wallet must already be unlocked (loaded into memory) — no passphrase
    /// is required here because the WIF is stored in plaintext in `WalletData`
    /// after decryption.
    pub fn get_default_wif(&self) -> Option<&str> {
        let default_addr = self.data.default_address.as_deref()?;
        self.data
            .keys
            .iter()
            .find(|k| k.address == default_addr)
            .map(|k| k.wif.as_str())
    }

    /// Get every WIF in the wallet, for coin selection across imported keys.
    pub fn all_wifs(&self) -> Vec<&str> {
        self.data.keys.iter().map(|k| k.wif.as_str()).collect()
    }

    /// Get the number of keys in the wallet.
    pub fn key_count(&self) -> usize {
        self.data.keys.len()
    }

    /// The wallet data format version.
    pub fn format_version(&self) -> u32 {
        self.data.version
    }

    /// Alias for key_count (used by Tauri command layer).
    pub fn address_count(&self) -> usize {
        self.data.keys.len()
    }

    /// Get the number of imported legacy keys.
    pub fn legacy_import_count(&self) -> usize {
        self.data.keys.iter().filter(|k| k.is_legacy_import).count()
    }

    /// List all addresses with their labels, balances, and import status.
    /// Returns: Vec<(address, label, balance, is_legacy_import)>
    pub fn list_addresses(&self) -> Vec<(String, String, u64, bool)> {
        self.data
            .keys
            .iter()
            .map(|k| {
                (
                    k.address.clone(),
                    k.label.clone().unwrap_or_else(|| "Address".to_string()),
                    k.balance,
                    k.is_legacy_import,
                )
            })
            .collect()
    }

    // ─── 2FA / OTP ────────────────────────────────────────────────────────────

    /// Begin TOTP 2FA enrollment.
    ///
    /// The generated secret is held as pending state and is not written to the
    /// wallet file. Call [`Self::confirm_pending_2fa`] with a valid code to
    /// activate it. Returns the pending config so the caller can display the
    /// URI and secret.
    pub fn enable_2fa(&mut self) -> Result<OtpConfig> {
        if self.has_2fa() {
            return Err(WalletError::OtpAlreadyEnabled);
        }
        let secret = TotpSecret::generate();
        let config = OtpConfig::new(&secret);
        self.pending_otp = Some(config.clone());
        Ok(config)
    }

    /// Whether a TOTP enrollment is waiting for confirmation.
    pub fn has_pending_2fa(&self) -> bool {
        self.pending_otp.is_some()
    }

    /// Clone the pending TOTP config so a failed persistence can be rolled back.
    pub fn pending_2fa_config(&self) -> Option<OtpConfig> {
        self.pending_otp.clone()
    }

    /// Restore a pending enrollment after a failed activation persist.
    pub fn restore_pending_2fa(&mut self, pending: OtpConfig) {
        self.data.otp_config = None;
        self.pending_otp = Some(pending);
    }

    /// Confirm a pending TOTP enrollment with a code from the authenticator.
    ///
    /// Returns `Ok(true)` and activates 2FA when the code matches. An invalid
    /// code returns `Ok(false)` and leaves the pending secret in place so the
    /// user can retry. The caller must persist the wallet after `Ok(true)`.
    pub fn confirm_pending_2fa(&mut self, code: &str) -> Result<bool> {
        let Some(pending) = self.pending_otp.as_ref() else {
            return Err(WalletError::OtpNotEnabled);
        };
        let Some(step) = pending.verify_step(code)? else {
            return Ok(false);
        };
        let mut config = pending.clone();
        config.enabled = true;
        config.enabled_at = unix_now();
        self.data.otp_config = Some(config);
        self.data.last_totp_step = Some(step);
        self.pending_otp = None;
        self.data.last_modified = unix_now();
        Ok(true)
    }

    /// Disable TOTP 2FA on the wallet.
    pub fn disable_2fa(&mut self) -> Result<()> {
        self.data.otp_config = None;
        self.pending_otp = None;
        self.data.last_modified = unix_now();
        Ok(())
    }

    /// Whether this wallet generated the given P2CS script.
    pub fn has_cold_stake_script(&self, script_pubkey: &[u8]) -> bool {
        self.data
            .cold_stake
            .iter()
            .any(|keys| keys.script_pubkey == script_pubkey)
    }

    /// All stored P2CS and P2PQCS scriptPubKeys owned by this wallet.
    pub fn cold_stake_scripts(&self) -> Vec<Vec<u8>> {
        let mut scripts = Vec::new();
        for keys in &self.data.cold_stake {
            if !keys.script_pubkey.is_empty() {
                scripts.push(keys.script_pubkey.clone());
            }
        }
        for keys in &self.data.pq_cold_stake {
            if !keys.script_pubkey.is_empty() {
                scripts.push(keys.script_pubkey.clone());
            }
        }
        scripts
    }

    /// Check whether 2FA is enabled.
    /// Compare a candidate passphrase with the one that unlocked this wallet.
    pub fn verify_passphrase(&self, candidate: &str) -> bool {
        self.passphrase.as_bytes() == candidate.as_bytes()
    }

    pub fn has_2fa(&self) -> bool {
        self.data
            .otp_config
            .as_ref()
            .map(|c| c.enabled)
            .unwrap_or(false)
    }

    /// Verify an OTP code against the wallet's 2FA secret.
    /// Returns Ok(true) if valid, Ok(false) if invalid, Err if 2FA not enabled.
    pub fn verify_2fa(&self, code: &str) -> Result<bool> {
        let config = self
            .data
            .otp_config
            .as_ref()
            .ok_or(WalletError::OtpNotEnabled)?;
        match config.verify_code(code) {
            Ok(()) => Ok(true),
            Err(WalletError::OtpInvalidCode) => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// Verify and consume a TOTP code using the wallet's persistent replay state.
    pub fn verify_2fa_once(&mut self, code: &str, path: &std::path::Path) -> Result<bool> {
        let config = self
            .data
            .otp_config
            .as_ref()
            .ok_or(WalletError::OtpNotEnabled)?;
        let Some(step) = config.verify_step(code)? else {
            return Ok(false);
        };
        let _replay_guard = config.consume_step(path, step, self.data.last_totp_step)?;
        self.data.last_totp_step = Some(step);
        self.save(path)?;
        Ok(true)
    }

    // ─── HD / seed ────────────────────────────────────────────────────────────

    /// Enable HD on this wallet by generating a BIP39 mnemonic.
    /// Returns the mnemonic phrase so the caller can display it for backup.
    pub fn enable_hd(&mut self) -> Result<String> {
        if let Some(hd) = &self.data.hd {
            return Ok(hd.mnemonic.to_string());
        }
        let mnemonic = crate::hd::Mnemonic::generate()?;
        let phrase = mnemonic.phrase().to_string();
        self.data.hd = Some(crate::hd::HdAccount {
            mnemonic: phrase.clone().into(),
            word_count: 24,
            created_at: unix_now(),
            receive_next: 0,
            change_next: 0,
        });
        self.data.last_modified = unix_now();
        Ok(phrase)
    }

    /// Restore an HD account from an existing BIP39 phrase.
    pub fn restore_hd_mnemonic(&mut self, phrase: &str) -> Result<()> {
        let mnemonic = crate::hd::Mnemonic::from_phrase(phrase)?;
        let word_count = mnemonic.phrase().split_whitespace().count();
        if word_count != 12 && word_count != 24 {
            return Err(WalletError::MnemonicError(
                "HD mnemonic must contain 12 or 24 words".into(),
            ));
        }
        if let Some(existing) = &self.data.hd {
            if existing.mnemonic.as_str() == mnemonic.phrase() {
                return Ok(());
            }
            return Err(WalletError::Serialization(
                "wallet already has a different HD mnemonic".into(),
            ));
        }
        self.data.hd = Some(crate::hd::HdAccount {
            mnemonic: mnemonic.phrase().to_string().into(),
            word_count,
            created_at: unix_now(),
            receive_next: 0,
            change_next: 0,
        });
        self.data.last_modified = unix_now();
        Ok(())
    }

    /// Whether this wallet has an HD account (mnemonic) set.
    pub fn has_hd(&self) -> bool {
        self.data.hd.is_some()
    }

    /// Get the mnemonic phrase, if HD is enabled.
    pub fn mnemonic(&self) -> Option<&str> {
        self.data.hd.as_ref().map(|h| h.mnemonic.as_str())
    }

    /// Derive the next receive or change address from the HD mnemonic and
    /// store its key in the encrypted wallet.
    pub fn hd_next_address(&mut self, chain: crate::hd::HdChain) -> Result<String> {
        let hd = self
            .data
            .hd
            .as_ref()
            .ok_or(WalletError::HdError("No HD mnemonic configured".into()))?;
        let index = hd.next_index(chain);
        if index >= crate::hd::HD_MAX_SCAN_INDEX {
            return Err(WalletError::HdError(
                "HD derivation index limit reached".into(),
            ));
        }
        let key = hd.derive_vtr_key(chain, index)?;
        let address = key.address.clone();
        self.import_hd_key(&key);
        let hd = self
            .data
            .hd
            .as_mut()
            .ok_or(WalletError::HdError("No HD mnemonic configured".into()))?;
        hd.set_next_index(chain, index + 1);
        self.data.last_modified = unix_now();
        Ok(address)
    }

    /// Generate/persist a fresh receive address for internal wallet flows such
    /// as consolidation: the next HD receive address when HD is enabled, else a
    /// newly generated random key.
    pub fn fresh_receive_address(&mut self, label: &str) -> Result<String> {
        if self.data.hd.is_some() {
            self.hd_next_address(crate::hd::HdChain::Receive)
        } else {
            self.generate_key(Some(label))
        }
    }

    /// Export the current HD account's public extended key at `m/44'/198'/0'`.
    pub fn export_hd_xpub(&self) -> Result<String> {
        let hd = self
            .data
            .hd
            .as_ref()
            .ok_or(WalletError::HdError("No HD mnemonic configured".into()))?;
        let mnemonic = crate::hd::Mnemonic::from_phrase(&hd.mnemonic)?;
        mnemonic.derive_account_xpub()
    }

    /// Current non-secret HD account status.
    pub fn hd_status(&self) -> crate::hd::HdWalletStatus {
        match &self.data.hd {
            Some(hd) => crate::hd::HdWalletStatus {
                enabled: true,
                receive_next: hd.receive_next,
                change_next: hd.change_next,
            },
            None => crate::hd::HdWalletStatus::disabled(),
        }
    }

    /// Scan both HD chains with the standard consecutive-unused gap limit,
    /// import every used derived key, and persist next indices in the v7 wallet.
    pub fn scan_hd_addresses(
        &mut self,
        chain: &vtorrent_node::chain::Chain,
        gap_limit: Option<u32>,
    ) -> Result<crate::hd::HdScanResult> {
        let gap_limit = validate_hd_gap_limit(gap_limit)?;
        let hd = self
            .data
            .hd
            .clone()
            .ok_or(WalletError::HdError("No HD mnemonic configured".into()))?;
        let deriver = crate::hd::HdKeyDeriver::from_account(&hd)?;
        let (receive_used, receive_next) = scan_derived_chain(
            chain,
            gap_limit,
            hd.next_index(crate::hd::HdChain::Receive),
            |index| deriver.derive_vtr_address(crate::hd::HdChain::Receive, index),
        )?;
        let (change_used, change_next) = scan_derived_chain(
            chain,
            gap_limit,
            hd.next_index(crate::hd::HdChain::Change),
            |index| deriver.derive_vtr_address(crate::hd::HdChain::Change, index),
        )?;
        if let Some(account) = self.data.hd.as_mut() {
            account.set_next_index(crate::hd::HdChain::Receive, receive_next);
            account.set_next_index(crate::hd::HdChain::Change, change_next);
        }
        for index in &receive_used {
            let key = deriver.derive_vtr_key(crate::hd::HdChain::Receive, *index)?;
            self.import_hd_key(&key);
        }
        for index in &change_used {
            let key = deriver.derive_vtr_key(crate::hd::HdChain::Change, *index)?;
            self.import_hd_key(&key);
        }
        let hd = self
            .data
            .hd
            .as_ref()
            .ok_or(WalletError::HdError("No HD mnemonic configured".into()))?;
        self.data.last_modified = unix_now();
        Ok(crate::hd::HdScanResult {
            receive_used,
            change_used,
            receive_next: hd.receive_next,
            change_next: hd.change_next,
        })
    }

    fn import_hd_key(&mut self, key: &crate::hd::DerivedHdKey) {
        self.data
            .watch_only
            .retain(|entry| entry.address != key.address);
        if !self
            .data
            .keys
            .iter()
            .any(|entry| entry.address == key.address)
        {
            self.data.keys.push(WalletKeyEntry {
                address: key.address.clone(),
                wif: key.wif.clone(),
                is_legacy_import: false,
                legacy_address: None,
                label: Some(match key.chain {
                    crate::hd::HdChain::Receive => format!("HD Receive #{}", key.index),
                    crate::hd::HdChain::Change => format!("HD Change #{}", key.index),
                }),
                created_at: unix_now(),
                balance: 0,
            });
        }
        if self.data.default_address.is_none() {
            self.data.default_address = Some(key.address.clone());
        }
    }

    // ─── Watch-only ──────────────────────────────────────────────────────────

    fn is_spendable_address(&self, address: &str) -> bool {
        self.data.keys.iter().any(|key| key.address == address)
            || self.data.pq_keys.iter().any(|key| key.address == address)
            || self
                .data
                .default_pq_address
                .as_deref()
                .is_some_and(|pq| pq == address)
    }

    pub fn watch_only_entries(&self) -> &[WatchOnlyEntry] {
        &self.data.watch_only
    }

    pub fn watch_only_xpubs(&self) -> &[WatchOnlyXpub] {
        &self.data.watch_only_xpubs
    }

    pub fn is_watch_only_address(&self, address: &str) -> bool {
        self.data
            .watch_only
            .iter()
            .any(|entry| entry.address == address)
    }

    pub fn add_watch_only_address(
        &mut self,
        address: &str,
        label: Option<&str>,
        xpub: Option<&str>,
    ) -> Result<WatchOnlyEntry> {
        let address = address.trim();
        vtorrent_core::address::validate_vtr_address(address).map_err(WalletError::Core)?;
        if xpub.is_some_and(|value| !value.trim().is_empty()) {
            return Err(WalletError::HdError(
                "use the watch-only xpub import path for extended public keys".into(),
            ));
        }
        if self.is_spendable_address(address) {
            return Err(WalletError::Serialization(
                "address is already a spendable wallet address".into(),
            ));
        }
        if let Some(existing) = self
            .data
            .watch_only
            .iter_mut()
            .find(|entry| entry.address == address)
        {
            if label.is_some() {
                existing.label = label.map(str::to_string);
            }
            if xpub.is_some() {
                existing.xpub = xpub.map(str::to_string);
            }
            self.data.last_modified = unix_now();
            return Ok(existing.clone());
        }
        let entry = WatchOnlyEntry {
            address: address.to_string(),
            label: label.map(str::to_string),
            xpub: xpub.map(str::to_string),
            created_at: unix_now(),
            balance: 0,
        };
        self.data.watch_only.push(entry.clone());
        self.data.last_modified = unix_now();
        Ok(entry)
    }

    fn spendable_addresses(&self) -> std::collections::HashSet<String> {
        let mut spendable: std::collections::HashSet<String> = self
            .data
            .keys
            .iter()
            .map(|key| key.address.clone())
            .collect();
        spendable.extend(self.data.pq_keys.iter().map(|key| key.address.clone()));
        if let Some(pq) = &self.data.default_pq_address {
            spendable.insert(pq.clone());
        }
        spendable
    }

    pub fn add_watch_only_xpub(
        &mut self,
        xpub: &str,
        label: Option<&str>,
    ) -> Result<WatchOnlyXpub> {
        let own = if let Some(hd) = &self.data.hd {
            Some(crate::hd::Mnemonic::from_phrase(&hd.mnemonic)?.derive_account_xpub()?)
        } else {
            None
        };
        let spendable = self.spendable_addresses();
        let entry = add_watch_only_xpub_record(
            &mut self.data.watch_only_xpubs,
            xpub,
            label,
            own.as_deref(),
            |address| spendable.contains(address),
        )?;
        self.data.last_modified = unix_now();
        Ok(entry)
    }

    pub fn remove_watch_only_xpub(&mut self, xpub: &str) -> bool {
        let removed = remove_watch_only_xpub_records(
            &mut self.data.watch_only_xpubs,
            &mut self.data.watch_only,
            xpub,
        );
        if removed {
            self.data.last_modified = unix_now();
        }
        removed
    }

    pub fn scan_watch_only_xpub(
        &mut self,
        xpub: &str,
        chain: &vtorrent_node::chain::Chain,
        gap_limit: Option<u32>,
    ) -> Result<crate::hd::HdScanResult> {
        let canonical = crate::hd::XpubDeriver::parse(xpub)?
            .canonical_xpub()
            .to_string();
        let account_idx = self
            .data
            .watch_only_xpubs
            .iter()
            .position(|entry| entry.xpub == canonical)
            .ok_or_else(|| WalletError::HdError("watch-only xpub not found".into()))?;
        let spendable = self.spendable_addresses();
        let data = &mut self.data;
        let result = scan_watch_only_xpub_records(
            &mut data.watch_only_xpubs[account_idx],
            &mut data.watch_only,
            chain,
            gap_limit,
            |address| spendable.contains(address),
        )?;
        self.data.last_modified = unix_now();
        Ok(result)
    }

    pub fn generate_watch_only_xpub_address(
        &mut self,
        xpub: &str,
        chain: crate::hd::HdChain,
    ) -> Result<WatchOnlyEntry> {
        let canonical = crate::hd::XpubDeriver::parse(xpub)?
            .canonical_xpub()
            .to_string();
        let account_idx = self
            .data
            .watch_only_xpubs
            .iter()
            .position(|entry| entry.xpub == canonical)
            .ok_or_else(|| WalletError::HdError("watch-only xpub not found".into()))?;
        let spendable = self.spendable_addresses();
        let data = &mut self.data;
        let entry = generate_watch_only_xpub_record(
            &mut data.watch_only_xpubs[account_idx],
            &mut data.watch_only,
            chain,
            |address| spendable.contains(address),
        )?;
        self.data.last_modified = unix_now();
        Ok(entry)
    }

    pub fn remove_watch_only_address(&mut self, address: &str) -> bool {
        let before = self.data.watch_only.len();
        self.data
            .watch_only
            .retain(|entry| entry.address != address.trim());
        let removed = self.data.watch_only.len() != before;
        if removed {
            self.data.last_modified = unix_now();
        }
        removed
    }

    // ─── Serialization helpers ────────────────────────────────────────────────

    /// Serialize the wallet to an in-memory JSON string (for testing).
    pub fn to_json_file(&self, passphrase: &str) -> Result<String> {
        let capacity = 1024 + self.data.keys.len().saturating_mul(512);
        let mut plaintext = zeroize::Zeroizing::new(Vec::with_capacity(capacity));
        serde_json::to_writer(&mut *plaintext, &self.data)
            .map_err(|e| WalletError::Serialization(e.to_string()))?;
        let encrypted = encrypt_wallet(&plaintext, passphrase)?;
        let wallet_file = WalletFile {
            format_version: WALLET_FORMAT_VERSION,
            encrypted,
        };
        serde_json::to_string_pretty(&wallet_file)
            .map_err(|e| WalletError::Serialization(e.to_string()))
    }

    /// Load a wallet from a JSON string (for testing).
    pub fn from_json_file(json: &str, passphrase: &str, otp_code: Option<&str>) -> Result<Self> {
        let wallet_file: WalletFile =
            serde_json::from_str(json).map_err(|e| WalletError::Serialization(e.to_string()))?;
        if !(MIN_SUPPORTED_WALLET_VERSION..=WALLET_FORMAT_VERSION)
            .contains(&wallet_file.format_version)
        {
            return Err(WalletError::UnsupportedWalletVersion(
                wallet_file.format_version,
                WALLET_FORMAT_VERSION,
            ));
        }
        let plaintext = decrypt_wallet(&wallet_file.encrypted, passphrase)?;
        let mut data: WalletData = serde_json::from_slice(&plaintext)
            .map_err(|e| WalletError::Serialization(e.to_string()))?;
        if !(MIN_SUPPORTED_WALLET_VERSION..=WALLET_FORMAT_VERSION).contains(&data.version) {
            return Err(WalletError::UnsupportedWalletVersion(
                data.version,
                WALLET_FORMAT_VERSION,
            ));
        }
        if data.version < WALLET_FORMAT_VERSION {
            data.migrate_to_current()?;
        }

        // If 2FA is enabled, verify the OTP code before returning the wallet
        if let Some(config) = &data.otp_config {
            if config.enabled {
                let code = otp_code.ok_or(WalletError::OtpRequired)?;
                let step = config
                    .verify_step(code)?
                    .ok_or(WalletError::OtpInvalidCode)?;
                config.consume_step_unbound(step, data.last_totp_step)?;
                data.last_totp_step = Some(step);
            }
        }

        Ok(Self {
            data,
            passphrase: passphrase.to_string().into(),
            pending_otp: None,
        })
    }
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[cfg(test)]
mod tests {
    /// Wait until the current TOTP step has most of its window left.
    ///
    /// These tests enrol with a code and then replay it after some work. A TOTP
    /// code is only valid inside its 30-second step, so starting near the end of
    /// one makes the replays look like *invalid* codes rather than *replayed*
    /// ones. That is a wall-clock assumption, not a behaviour under test, and it
    /// is why both 2FA tests failed under instrumentation, where the same work
    /// takes longer.
    fn wait_for_fresh_totp_step() {
        use std::time::{Duration, SystemTime, UNIX_EPOCH};
        loop {
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs();
            // 25 seconds of headroom in a 30-second step.
            if now % 30 <= 5 {
                return;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    }

    use super::*;

    #[test]
    fn test_wallet_debug_redacts_otp_secret() {
        let mut wallet = Wallet::create("test-passphrase").unwrap();
        let config = OtpConfig::new(&TotpSecret::generate());
        let secret = config.secret_base32();
        wallet.data.otp_config = Some(config);
        let debug = format!("{:?}", wallet.data);
        assert!(!debug.contains(&secret));
        assert!(debug.contains("[REDACTED]"));
    }

    #[test]
    fn cold_stake_scripts_lists_stored_ecdsa_and_pq_scripts() {
        let mut wallet = Wallet::create("test-passphrase").unwrap();
        let ecdsa = generate_cold_stake_keys(0, None).unwrap();
        let pq = generate_pq_cold_stake_keys(0, None).unwrap();
        wallet.record_cold_stake(&ecdsa);
        wallet.record_pq_cold_stake(&pq);
        let scripts = wallet.cold_stake_scripts();
        assert_eq!(scripts.len(), 2);
        assert!(scripts.contains(&ecdsa.script_pubkey));
        assert!(scripts.contains(&pq.script_pubkey));
    }

    #[test]
    fn cold_stake_debug_redacts_wifs() {
        let keys = generate_cold_stake_keys(0, None).unwrap();
        let text = format!("{keys:?}");
        assert!(!text.contains(keys.staking_wif.as_str()));
        assert!(!text.contains(keys.spending_wif.as_str()));
        assert!(text.contains("REDACTED"));
    }

    #[test]
    fn test_wallet_create_and_generate_key() {
        let wallet = Wallet::create("test-pass-123").expect("Create failed");
        // create() auto-generates the first key
        assert_eq!(wallet.key_count(), 1);
        let addr = wallet.default_address().expect("No default address");
        assert!(
            addr.starts_with('V'),
            "Address should start with 'V', got: {}",
            addr
        );
    }

    #[test]
    fn test_wallet_save_and_load() {
        let wallet = Wallet::create("test-passphrase-123").expect("Create failed");
        let passphrase = "test-passphrase-123";
        let json = wallet.to_json_file(passphrase).expect("Save failed");
        assert!(!json.is_empty());

        let loaded = Wallet::from_json_file(&json, passphrase, None).expect("Load failed");
        assert_eq!(loaded.key_count(), wallet.key_count());
        assert_eq!(loaded.addresses(), wallet.addresses());
    }

    #[test]
    fn wallet_rejects_a_future_format_version() {
        let dir = std::env::temp_dir().join(format!(
            "vtr-wallet-version-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("wallet.json");
        let wallet = Wallet::create("test-passphrase").unwrap();
        wallet.save(&path).unwrap();
        let mut json: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        json["format_version"] = serde_json::json!(WALLET_FORMAT_VERSION + 1);
        std::fs::write(&path, serde_json::to_vec(&json).unwrap()).unwrap();

        let error = match Wallet::load(&path, "test-passphrase", None) {
            Ok(_) => panic!("a future wallet format must not load"),
            Err(error) => error,
        };
        assert!(matches!(
            error,
            WalletError::UnsupportedWalletVersion(version, _)
                if version == WALLET_FORMAT_VERSION + 1
        ));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn wallet_rejects_unknown_fields() {
        let wallet = Wallet::create("test-passphrase").unwrap();
        let mut value = serde_json::to_value(&wallet.data).unwrap();
        value["future_field"] = serde_json::json!(true);
        assert!(serde_json::from_value::<WalletData>(value).is_err());

        let file = WalletFile {
            format_version: WALLET_FORMAT_VERSION,
            encrypted: encrypt_wallet(b"{}", "test-passphrase").unwrap(),
        };
        let mut value = serde_json::to_value(&file).unwrap();
        value["future_field"] = serde_json::json!(true);
        assert!(serde_json::from_value::<WalletFile>(value).is_err());
    }

    #[test]
    fn new_passphrases_must_meet_the_minimum_length() {
        assert!(validate_new_passphrase("1234567").is_err());
        assert!(validate_new_passphrase("12345678").is_ok());
    }

    #[test]
    fn test_wallet_wrong_passphrase_fails() {
        let wallet = Wallet::create("correct-pass").expect("Create failed");
        let json = wallet.to_json_file("correct-pass").expect("Save failed");
        let result = Wallet::from_json_file(&json, "wrong-pass", None);
        assert!(result.is_err());
    }

    #[test]
    fn enrollment_does_not_enable_2fa_before_confirmation() {
        let mut wallet = Wallet::create("test-pass").unwrap();
        wallet.enable_2fa().unwrap();
        assert!(!wallet.has_2fa());
        let json = wallet.to_json_file("test-pass").unwrap();
        assert!(Wallet::from_json_file(&json, "test-pass", None).is_ok());
    }

    #[test]
    fn test_wallet_2fa_enable_and_verify() {
        let mut wallet = Wallet::create("test-pass").expect("Create failed");
        let config = wallet.enable_2fa().expect("Enable 2FA failed");

        let uri = config.to_uri("vTorrent-Wallet");
        let base32 = config.secret_base32();
        assert!(uri.starts_with("otpauth://totp/"));
        assert!(!base32.is_empty());
        assert!(!wallet.has_2fa(), "enrollment must stay pending");
        assert!(wallet.has_pending_2fa());

        // Generate the current code and confirm enrollment.
        let secret = TotpSecret::from_base32(&base32).expect("Base32 decode failed");
        let code = secret.current_code().expect("Code generation failed");
        assert!(wallet.confirm_pending_2fa(&code).expect("Confirm failed"));
        assert!(wallet.has_2fa());
        assert!(!wallet.has_pending_2fa());

        let valid = wallet.verify_2fa(&code).expect("Verify failed");
        assert!(valid, "Valid code should be accepted");
    }

    #[test]
    fn test_wallet_2fa_required_on_load() {
        wait_for_fresh_totp_step();
        let mut wallet = Wallet::create("test-pass").expect("Create failed");
        let config = wallet.enable_2fa().expect("Enable 2FA failed");
        let base32 = config.secret_base32();
        let secret = TotpSecret::from_base32(&base32).expect("Base32 decode failed");
        let code = secret.current_code().expect("Code generation failed");
        assert!(wallet.confirm_pending_2fa(&code).expect("Confirm failed"));

        let passphrase = "test-pass";
        let json = wallet.to_json_file(passphrase).expect("Save failed");

        // Loading without OTP code should fail
        let result = Wallet::from_json_file(&json, passphrase, None);
        assert!(matches!(result, Err(WalletError::OtpRequired)));

        // The enrollment code has already been consumed and cannot be replayed.
        //
        // A TOTP code is only valid inside its 30-second step, so if the step
        // rolls before this call the code is rejected as *stale* rather than
        // *replayed*. Both are rejections; asserting only OtpReplay made the
        // test fail whenever the machine was slow (it did under instrumentation).
        // The guard's mechanism is asserted separately below by checking that
        // the consumed step was recorded, which is what makes an in-step replay
        // detectable at all.
        match Wallet::from_json_file(&json, passphrase, Some(&code)) {
            Err(WalletError::OtpReplay) => {}
            Err(WalletError::OtpInvalidCode) => {
                let saved: WalletFile =
                    serde_json::from_slice(json.as_bytes()).expect("wallet file parses");
                let plaintext =
                    decrypt_wallet(&saved.encrypted, passphrase).expect("wallet decrypts");
                let data: WalletData =
                    serde_json::from_slice(&plaintext).expect("wallet data parses");
                assert!(
                    data.last_totp_step.is_some(),
                    "a stale rejection is only acceptable if the consumed step was recorded"
                );
            }
            other => panic!(
                "a used enrollment code must be rejected, got {:?}",
                other.is_ok()
            ),
        }
    }

    #[test]
    fn wallet_copy_cannot_reuse_otp_and_consumed_step_is_encrypted() {
        wait_for_fresh_totp_step();
        // tempfile owns uniqueness; a pid+timestamp name can collide because
        // SystemTime is not unique across concurrent calls.
        let dir = tempfile::tempdir().unwrap().keep();
        let first = dir.join("wallet-a.vtr");
        let second = dir.join("wallet-b.vtr");
        let mut wallet = Wallet::create("test-pass").unwrap();
        let config = wallet.enable_2fa().unwrap();
        let code = TotpSecret::from_base32(&config.secret_base32())
            .unwrap()
            .current_code()
            .unwrap();
        assert!(wallet.confirm_pending_2fa(&code).unwrap());
        wallet.data.last_totp_step = None;
        wallet.save(&first).unwrap();
        std::fs::copy(&first, &second).unwrap();
        let loaded = Wallet::load(&first, "test-pass", Some(&code)).unwrap();
        assert!(loaded.data.last_totp_step.is_some());
        assert!(matches!(
            Wallet::load(&second, "test-pass", Some(&code)),
            Err(WalletError::OtpReplay)
        ));
        let file: WalletFile = serde_json::from_slice(&std::fs::read(&first).unwrap()).unwrap();
        let plaintext = decrypt_wallet(&file.encrypted, "test-pass").unwrap();
        let data: WalletData = serde_json::from_slice(&plaintext).unwrap();
        assert_eq!(data.last_totp_step, loaded.data.last_totp_step);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn test_wallet_import_wif() {
        let mut wallet = Wallet::create("test-pass").expect("Create failed");
        let initial_count = wallet.key_count();

        // Generate a key in another wallet and import its WIF
        let other = Wallet::create("other-pass").expect("Create failed");
        let other_addr = other.default_address().unwrap().to_string();
        let other_wif = other.data.keys[0].wif.clone();

        let imported_addr = wallet
            .import_wif(&other_wif, Some(&other_addr))
            .expect("Import failed");
        assert_eq!(wallet.key_count(), initial_count + 1);
        assert_eq!(imported_addr, other_addr);

        // Importing the same key again should be idempotent
        wallet
            .import_wif(&other_wif, Some(&other_addr))
            .expect("Re-import failed");
        assert_eq!(
            wallet.key_count(),
            initial_count + 1,
            "Duplicate import should be ignored"
        );
    }

    #[test]
    fn wif_for_address_returns_the_selected_key() {
        let mut wallet = Wallet::create("test-pass").expect("Create failed");
        let generated_addr = wallet.default_address().unwrap().to_string();
        let generated_wif = wallet.get_default_wif().unwrap().to_string();

        let other = Wallet::create("other-pass").expect("Create failed");
        let other_addr = other.default_address().unwrap().to_string();
        let other_wif = other.data.keys[0].wif.clone();
        let imported = wallet
            .import_wif(&other_wif, Some(&other_addr))
            .expect("Import failed");

        assert_eq!(
            wallet.wif_for_address(&generated_addr),
            Some(generated_wif.as_str())
        );
        assert_eq!(wallet.wif_for_address(&imported), Some(other_wif.as_str()));
        assert!(wallet.wif_for_address("Vmissing").is_none());
    }

    #[test]
    fn import_rebinds_default_without_changing_btc_identity() {
        let mut wallet = Wallet::create("test-pass").expect("Create failed");
        let generated_wif = wallet.get_default_wif().unwrap().to_string();
        assert_eq!(wallet.btc_identity_wif().unwrap(), generated_wif);

        let other = Wallet::create("other-pass").expect("Create failed");
        let other_addr = other.default_address().unwrap().to_string();
        let other_wif = other.data.keys[0].wif.clone();
        let imported = wallet
            .import_wif(&other_wif, Some(&other_addr))
            .expect("Import failed");
        wallet
            .set_default_address(&imported)
            .expect("Rebind failed");

        assert_eq!(wallet.default_address(), Some(imported.as_str()));
        assert_eq!(wallet.get_default_wif().unwrap(), other_wif.as_str());
        assert_eq!(
            wallet.btc_identity_wif().unwrap(),
            generated_wif,
            "BTC state is keyed by the generated key, not the imported default"
        );
        assert!(matches!(
            wallet.set_default_address("Vmissing"),
            Err(WalletError::KeyNotFound(_))
        ));
    }

    #[test]
    fn test_wallet_list_addresses() {
        let wallet = Wallet::create("test-pass").expect("Create failed");
        let list = wallet.list_addresses();
        assert_eq!(list.len(), 1);
        let (addr, _label, balance, is_import) = &list[0];
        assert!(addr.starts_with('V'));
        assert_eq!(*balance, 0);
        assert!(!is_import);
    }

    #[test]
    fn test_enable_hd() {
        let mut wallet = Wallet::create("test-pass").expect("Create failed");
        assert!(wallet.data.hd.is_none());

        let mnemonic = wallet.enable_hd().expect("enable_hd failed");
        assert_eq!(mnemonic.split_whitespace().count(), 24);
        assert!(wallet.data.hd.is_some());
        assert!(wallet.has_hd());
        let hd = wallet.data.hd.as_ref().unwrap();
        assert_eq!(hd.receive_next, 0);
        assert_eq!(hd.change_next, 0);
    }

    #[test]
    fn v5_wallet_migrates_to_v7_with_default_hd_indices_and_empty_watch_only() {
        let phrase = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
        let wallet = Wallet::create("test-pass").unwrap();
        let mut old_data = serde_json::to_value(wallet.data.clone()).unwrap();
        old_data["version"] = serde_json::json!(5);
        old_data.as_object_mut().unwrap().remove("watch_only");
        old_data.as_object_mut().unwrap().remove("watch_only_xpubs");
        old_data["hd"] = serde_json::json!({
            "mnemonic": phrase,
            "word_count": 12,
            "created_at": 1
        });
        let plaintext = serde_json::to_vec(&old_data).unwrap();
        let encrypted = encrypt_wallet(&plaintext, "test-pass").unwrap();
        let old_json = serde_json::to_string(&WalletFile {
            format_version: 5,
            encrypted,
        })
        .unwrap();
        let loaded = Wallet::from_json_file(&old_json, "test-pass", None).unwrap();
        assert_eq!(loaded.data.version, 7);
        assert_eq!(WALLET_FORMAT_VERSION, 7);
        assert!(loaded.data.watch_only.is_empty());
        assert!(loaded.data.watch_only_xpubs.is_empty());
        let hd = loaded.data.hd.as_ref().unwrap();
        assert_eq!(hd.receive_next, 0);
        assert_eq!(hd.change_next, 0);
        let saved = loaded.to_json_file("test-pass").unwrap();
        let reloaded = Wallet::from_json_file(&saved, "test-pass", None).unwrap();
        assert_eq!(reloaded.data.version, 7);
    }

    #[test]
    fn v6_wallet_migrates_to_v7_preserving_hd_and_watch_only_entries() {
        let phrase = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
        let mnemonic = crate::hd::Mnemonic::from_phrase(phrase).unwrap();
        let watched = mnemonic
            .derive_vtr_key(crate::hd::HdChain::Receive, 12)
            .unwrap()
            .address;
        let mut wallet = Wallet::create("test-pass").unwrap();
        wallet.restore_hd_mnemonic(phrase).unwrap();
        wallet
            .add_watch_only_address(&watched, Some("Legacy watch"), None)
            .unwrap();
        let mut old_data = serde_json::to_value(wallet.data.clone()).unwrap();
        old_data["version"] = serde_json::json!(6);
        old_data.as_object_mut().unwrap().remove("watch_only_xpubs");
        let plaintext = serde_json::to_vec(&old_data).unwrap();
        let encrypted = encrypt_wallet(&plaintext, "test-pass").unwrap();
        let old_json = serde_json::to_string(&WalletFile {
            format_version: 6,
            encrypted,
        })
        .unwrap();
        let loaded = Wallet::from_json_file(&old_json, "test-pass", None).unwrap();
        assert_eq!(loaded.data.version, 7);
        assert_eq!(loaded.mnemonic(), Some(phrase));
        assert!(loaded.watch_only_xpubs().is_empty());
        assert!(loaded.is_watch_only_address(&watched));
        let saved = loaded.to_json_file("test-pass").unwrap();
        let reloaded = Wallet::from_json_file(&saved, "test-pass", None).unwrap();
        assert_eq!(reloaded.data.version, 7);
        assert!(reloaded.is_watch_only_address(&watched));
    }

    #[test]
    fn hd_gap_scan_discovers_receive_change_and_persists_next_indices() {
        let phrase = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
        let mnemonic = crate::hd::Mnemonic::from_phrase(phrase).unwrap();
        let mut chain = vtorrent_node::chain::Chain::new_regtest().unwrap();
        let used = [
            (crate::hd::HdChain::Receive, 0),
            (crate::hd::HdChain::Receive, 5),
            (crate::hd::HdChain::Receive, 25),
            (crate::hd::HdChain::Change, 2),
        ];
        for (hd_chain, index) in used {
            let key = mnemonic.derive_vtr_key(hd_chain, index).unwrap();
            chain.mint_to_address(&key.address, 10_000_000).unwrap();
        }
        let mut wallet = Wallet::create("test-pass").unwrap();
        wallet.restore_hd_mnemonic(phrase).unwrap();
        let scanned = wallet.scan_hd_addresses(&chain, None).unwrap();
        assert_eq!(scanned.receive_used, vec![0, 5, 25]);
        assert_eq!(scanned.change_used, vec![2]);
        assert_eq!(scanned.receive_next, 26);
        assert_eq!(scanned.change_next, 3);
        for (hd_chain, index) in used {
            let expected = mnemonic.derive_vtr_key(hd_chain, index).unwrap();
            assert!(wallet.addresses().contains(&expected.address.as_str()));
        }

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("wallet.vtr");
        wallet.save(&path).unwrap();
        let mut reloaded = Wallet::load(&path, "test-pass", None).unwrap();
        let hd = reloaded.data.hd.as_ref().unwrap();
        assert_eq!(hd.receive_next, 26);
        assert_eq!(hd.change_next, 3);
        let next = reloaded
            .hd_next_address(crate::hd::HdChain::Receive)
            .unwrap();
        assert_eq!(
            next,
            mnemonic
                .derive_vtr_key(crate::hd::HdChain::Receive, 26)
                .unwrap()
                .address
        );
        assert_eq!(reloaded.data.hd.as_ref().unwrap().receive_next, 27);
    }

    #[test]
    fn hd_gap_limit_stops_after_consecutive_unused_indices() {
        let phrase = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
        let mnemonic = crate::hd::Mnemonic::from_phrase(phrase).unwrap();
        let mut chain = vtorrent_node::chain::Chain::new_regtest().unwrap();
        for (hd_chain, index) in [
            (crate::hd::HdChain::Receive, 0),
            (crate::hd::HdChain::Receive, 21),
        ] {
            let key = mnemonic.derive_vtr_key(hd_chain, index).unwrap();
            chain.mint_to_address(&key.address, 10_000_000).unwrap();
        }
        let mut wallet = Wallet::create("test-pass").unwrap();
        wallet.restore_hd_mnemonic(phrase).unwrap();
        let scanned = wallet.scan_hd_addresses(&chain, Some(20)).unwrap();
        assert_eq!(scanned.receive_used, vec![0]);
        assert_eq!(scanned.receive_next, 1);
    }

    #[test]
    fn hd_next_address_rejects_index_at_scan_limit() {
        let phrase = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
        let mut wallet = Wallet::create("test-pass").unwrap();
        wallet.restore_hd_mnemonic(phrase).unwrap();
        wallet.data.hd.as_mut().unwrap().receive_next = crate::hd::HD_MAX_SCAN_INDEX;
        let key_count = wallet.key_count();
        assert!(matches!(
            wallet.hd_next_address(crate::hd::HdChain::Receive),
            Err(WalletError::HdError(_))
        ));
        assert_eq!(wallet.key_count(), key_count);
    }

    #[test]
    fn v7_wallet_json_roundtrip_preserves_hd_and_watch_only_fields() {
        let phrase = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
        let mnemonic = crate::hd::Mnemonic::from_phrase(phrase).unwrap();
        let watched = mnemonic
            .derive_vtr_key(crate::hd::HdChain::Change, 7)
            .unwrap()
            .address;
        let mut wallet = Wallet::create("test-pass").unwrap();
        wallet.restore_hd_mnemonic(phrase).unwrap();
        wallet.hd_next_address(crate::hd::HdChain::Receive).unwrap();
        wallet.hd_next_address(crate::hd::HdChain::Change).unwrap();
        wallet
            .add_watch_only_address(&watched, Some("Watch"), None)
            .unwrap();
        let backup = wallet.to_json_file("test-pass").unwrap();
        let loaded = Wallet::from_json_file(&backup, "test-pass", None).unwrap();
        assert_eq!(loaded.mnemonic(), Some(phrase));
        assert_eq!(loaded.hd_status().receive_next, 1);
        assert_eq!(loaded.hd_status().change_next, 1);
        assert!(loaded.is_watch_only_address(&watched));
        assert!(loaded.wif_for_address(&watched).is_none());
    }

    #[test]
    fn fresh_receive_address_uses_next_hd_or_new_random_key() {
        let mut wallet = Wallet::create("test-pass").unwrap();
        let original = wallet.default_address().unwrap().to_string();
        let fresh = wallet.fresh_receive_address("Consolidation").unwrap();
        assert_ne!(fresh, original);
        assert!(wallet.wif_for_address(&fresh).is_some());

        let phrase = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
        let mnemonic = crate::hd::Mnemonic::from_phrase(phrase).unwrap();
        let mut hd_wallet = Wallet::create("test-pass").unwrap();
        hd_wallet.restore_hd_mnemonic(phrase).unwrap();
        let first = hd_wallet.fresh_receive_address("Consolidation").unwrap();
        assert_eq!(
            first,
            mnemonic
                .derive_vtr_key(crate::hd::HdChain::Receive, 0)
                .unwrap()
                .address
        );
        assert_eq!(hd_wallet.hd_status().receive_next, 1);
        let second = hd_wallet.fresh_receive_address("Consolidation").unwrap();
        assert_eq!(
            second,
            mnemonic
                .derive_vtr_key(crate::hd::HdChain::Receive, 1)
                .unwrap()
                .address
        );
        assert_eq!(hd_wallet.hd_status().receive_next, 2);
        assert!(hd_wallet.wif_for_address(&first).is_some());
        assert!(hd_wallet.wif_for_address(&second).is_some());
    }

    #[test]
    fn hd_scan_rejects_out_of_range_gap_limits() {
        let phrase = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
        let chain = vtorrent_node::chain::Chain::new_regtest().unwrap();
        let mut wallet = Wallet::create("test-pass").unwrap();
        wallet.restore_hd_mnemonic(phrase).unwrap();
        assert!(matches!(
            wallet.scan_hd_addresses(&chain, Some(0)),
            Err(WalletError::HdError(_))
        ));
        assert!(matches!(
            wallet.scan_hd_addresses(&chain, Some(1_001)),
            Err(WalletError::HdError(_))
        ));
    }

    #[test]
    fn hd_scan_applies_change_chain_gap_independently() {
        let phrase = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
        let mnemonic = crate::hd::Mnemonic::from_phrase(phrase).unwrap();
        let mut chain = vtorrent_node::chain::Chain::new_regtest().unwrap();
        for (hd_chain, index) in [
            (crate::hd::HdChain::Receive, 0),
            (crate::hd::HdChain::Change, 0),
            (crate::hd::HdChain::Change, 21),
        ] {
            let key = mnemonic.derive_vtr_key(hd_chain, index).unwrap();
            chain.mint_to_address(&key.address, 10_000_000).unwrap();
        }
        let mut wallet = Wallet::create("test-pass").unwrap();
        wallet.restore_hd_mnemonic(phrase).unwrap();
        let scanned = wallet.scan_hd_addresses(&chain, Some(20)).unwrap();
        assert_eq!(scanned.receive_used, vec![0]);
        assert_eq!(scanned.change_used, vec![0]);
        assert_eq!(scanned.receive_next, 1);
        assert_eq!(scanned.change_next, 1);
    }

    #[test]
    fn watch_only_entries_persist_without_becoming_spendable() {
        let phrase = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
        let mnemonic = crate::hd::Mnemonic::from_phrase(phrase).unwrap();
        let watched = mnemonic
            .derive_vtr_key(crate::hd::HdChain::Receive, 100)
            .unwrap()
            .address;
        let mut wallet = Wallet::create("test-pass").unwrap();
        let key_count = wallet.key_count();
        let wif_count = wallet.all_wifs().len();
        let entry = wallet
            .add_watch_only_address(&watched, Some("Treasury"), None)
            .unwrap();
        assert_eq!(entry.address, watched);
        assert_eq!(entry.label.as_deref(), Some("Treasury"));
        assert!(wallet.is_watch_only_address(&watched));
        assert!(!wallet.addresses().contains(&watched.as_str()));
        assert!(wallet.wif_for_address(&watched).is_none());
        assert_eq!(wallet.key_count(), key_count);
        assert_eq!(wallet.all_wifs().len(), wif_count);
        assert_ne!(wallet.get_default_wif(), Some(watched.as_str()));
        let spendable = wallet.default_address().unwrap().to_string();
        assert!(wallet
            .add_watch_only_address(&spendable, None, None)
            .is_err());

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("wallet.vtr");
        wallet.save(&path).unwrap();
        let mut loaded = Wallet::load(&path, "test-pass", None).unwrap();
        assert_eq!(loaded.watch_only_entries().len(), 1);
        assert_eq!(loaded.watch_only_entries()[0].address, watched);
        assert_eq!(
            loaded.watch_only_entries()[0].label.as_deref(),
            Some("Treasury")
        );
        assert!(loaded.remove_watch_only_address(&watched));
        assert!(loaded.watch_only_entries().is_empty());
        assert!(!loaded.remove_watch_only_address(&watched));
    }

    #[test]
    fn watch_only_xpub_scan_generate_and_remove_are_public_only() {
        let phrase = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
        let mnemonic = crate::hd::Mnemonic::from_phrase(phrase).unwrap();
        let xpub = mnemonic.derive_account_xpub().unwrap();
        let mut chain = vtorrent_node::chain::Chain::new_regtest().unwrap();
        let used = [
            (crate::hd::HdChain::Receive, 0),
            (crate::hd::HdChain::Receive, 5),
            (crate::hd::HdChain::Change, 1),
        ];
        for (hd_chain, index) in used {
            let address = mnemonic.derive_vtr_key(hd_chain, index).unwrap().address;
            chain.mint_to_address(&address, 10_000_000).unwrap();
        }
        let mut wallet = Wallet::create("test-pass").unwrap();
        let key_count = wallet.key_count();
        let wif_count = wallet.all_wifs().len();
        let account = wallet.add_watch_only_xpub(&xpub, Some("Treasury")).unwrap();
        assert_eq!(account.xpub, xpub);
        assert_eq!(account.label.as_deref(), Some("Treasury"));
        assert_eq!(account.receive_next, 0);
        assert_eq!(account.change_next, 0);
        assert_eq!(wallet.watch_only_xpubs().len(), 1);
        assert!(wallet.watch_only_entries().is_empty());

        let scanned = wallet.scan_watch_only_xpub(&xpub, &chain, None).unwrap();
        assert_eq!(scanned.receive_used, vec![0, 5]);
        assert_eq!(scanned.change_used, vec![1]);
        assert_eq!(scanned.receive_next, 6);
        assert_eq!(scanned.change_next, 2);
        assert_eq!(wallet.watch_only_entries().len(), 3);
        for (hd_chain, index) in used {
            let address = mnemonic.derive_vtr_key(hd_chain, index).unwrap().address;
            assert!(wallet.is_watch_only_address(&address));
            assert!(!wallet.addresses().contains(&address.as_str()));
            assert!(wallet.wif_for_address(&address).is_none());
            assert!(wallet
                .watch_only_entries()
                .iter()
                .find(|entry| entry.address == address)
                .is_some_and(|entry| entry.xpub.as_deref() == Some(xpub.as_str())));
        }
        assert_eq!(wallet.key_count(), key_count);
        assert_eq!(wallet.all_wifs().len(), wif_count);

        let again = wallet.scan_watch_only_xpub(&xpub, &chain, None).unwrap();
        assert_eq!(again.receive_next, 6);
        assert_eq!(again.change_next, 2);
        assert_eq!(wallet.watch_only_entries().len(), 3);

        let next_receive = wallet
            .generate_watch_only_xpub_address(&xpub, crate::hd::HdChain::Receive)
            .unwrap();
        assert_eq!(
            next_receive.address,
            mnemonic
                .derive_vtr_key(crate::hd::HdChain::Receive, 6)
                .unwrap()
                .address
        );
        assert_eq!(next_receive.label.as_deref(), Some("Treasury Receive #6"));
        assert_eq!(next_receive.xpub.as_deref(), Some(xpub.as_str()));
        let next_change = wallet
            .generate_watch_only_xpub_address(&xpub, crate::hd::HdChain::Change)
            .unwrap();
        assert_eq!(
            next_change.address,
            mnemonic
                .derive_vtr_key(crate::hd::HdChain::Change, 2)
                .unwrap()
                .address
        );
        assert_eq!(next_change.label.as_deref(), Some("Treasury Change #2"));
        let account = &wallet.watch_only_xpubs()[0];
        assert_eq!(account.receive_next, 7);
        assert_eq!(account.change_next, 3);
        assert_eq!(wallet.key_count(), key_count);
        assert_eq!(wallet.all_wifs().len(), wif_count);

        let single = mnemonic
            .derive_vtr_key(crate::hd::HdChain::Receive, 40)
            .unwrap()
            .address;
        wallet
            .add_watch_only_address(&single, Some("Single"), None)
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("wallet.vtr");
        wallet.save(&path).unwrap();
        let mut loaded = Wallet::load(&path, "test-pass", None).unwrap();
        assert_eq!(loaded.watch_only_xpubs().len(), 1);
        assert_eq!(loaded.watch_only_xpubs()[0].receive_next, 7);
        assert_eq!(loaded.watch_only_xpubs()[0].change_next, 3);
        assert_eq!(loaded.watch_only_entries().len(), 6);
        assert!(loaded.wif_for_address(&next_receive.address).is_none());
        assert_eq!(loaded.all_wifs().len(), wif_count);
        assert!(loaded.remove_watch_only_xpub(&xpub));
        assert!(loaded.watch_only_xpubs().is_empty());
        assert_eq!(loaded.watch_only_entries().len(), 1);
        assert!(loaded.is_watch_only_address(&single));
        assert!(!loaded.remove_watch_only_xpub(&xpub));
        assert!(matches!(
            loaded.scan_watch_only_xpub(&xpub, &chain, None),
            Err(WalletError::HdError(_))
        ));
    }

    #[test]
    fn watch_only_xpub_rejects_own_wallet_xpub_and_invalid_limits() {
        let phrase = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
        let mut own = Wallet::create("test-pass").unwrap();
        assert!(matches!(own.export_hd_xpub(), Err(WalletError::HdError(_))));
        own.restore_hd_mnemonic(phrase).unwrap();
        let own_xpub = own.export_hd_xpub().unwrap();
        assert_eq!(
            own_xpub,
            "xpub6CtjAbob73tijYg9GjXukXKoUeF4ciuS1Adr7YucbJGKJUrGr3EjaZTrMfnRRBjGQ2DzaLpURxWuSf3YWhNoWPEHvwtewFfDdYDvazkSBpf"
        );
        assert!(own.add_watch_only_xpub(&own_xpub, None).is_err());
        assert!(own.add_watch_only_xpub("not-an-xpub", None).is_err());

        let other = crate::hd::Mnemonic::generate()
            .unwrap()
            .derive_account_xpub()
            .unwrap();
        let mut wallet = Wallet::create("test-pass").unwrap();
        wallet.add_watch_only_xpub(&other, Some("Watch")).unwrap();
        let chain = vtorrent_node::chain::Chain::new_regtest().unwrap();
        assert!(matches!(
            wallet.scan_watch_only_xpub(&other, &chain, Some(0)),
            Err(WalletError::HdError(_))
        ));
        assert!(matches!(
            wallet.scan_watch_only_xpub(&other, &chain, Some(1_001)),
            Err(WalletError::HdError(_))
        ));
        wallet.data.watch_only_xpubs[0].receive_next = crate::hd::HD_MAX_SCAN_INDEX;
        let entries = wallet.watch_only_entries().len();
        assert!(matches!(
            wallet.generate_watch_only_xpub_address(&other, crate::hd::HdChain::Receive),
            Err(WalletError::HdError(_))
        ));
        assert_eq!(wallet.watch_only_entries().len(), entries);
    }

    #[test]
    fn cold_stake_keys_generate_p2cs() {
        let mut w = Wallet::create("pw").unwrap();
        let keys = w
            .generate_cold_stake_keys(1_700_000_000, Some("cold"))
            .unwrap();
        // The script is a P2CS and commits to distinct staking/spending keys.
        let script = vtorrent_script::Script::from_bytes(keys.script_pubkey.clone()).unwrap();
        match vtorrent_script::classify_script(&script) {
            vtorrent_script::ScriptType::P2CS { locktime, .. } => {
                assert_eq!(locktime, 1_700_000_000);
            }
            other => panic!("expected P2CS, got {other:?}"),
        }
        // The staking and spending WIFs differ.
        assert_ne!(*keys.staking_wif, *keys.spending_wif);
        // Generation alone does not advertise a fundable script.
        assert_eq!(w.data.cold_stake.len(), 0);
        w.record_cold_stake(&keys);
        assert_eq!(w.data.cold_stake.len(), 1);
        assert_eq!(w.data.cold_stake[0].script_pubkey, keys.script_pubkey);
        // The wallet never retains the cold spending key.
        assert!(w.data.cold_stake[0].spending_wif.is_empty());
    }

    #[test]
    fn new_wallet_has_one_pq_key_and_a_q_address() {
        let wallet = Wallet::create("test-pass").expect("Create failed");
        assert_eq!(wallet.key_count(), 1);
        assert_eq!(wallet.pq_keypairs().len(), 1);
        let addresses = wallet.pq_addresses();
        assert_eq!(addresses.len(), 1);
        assert!(addresses[0].starts_with('Q'), "got {}", addresses[0]);
        assert_eq!(wallet.default_pq_address(), Some(addresses[0]));

        let script = wallet
            .pq_script_pubkey_for_address(addresses[0])
            .expect("P2PQH script");
        assert_eq!(script.len(), 22);
        assert_eq!(script[0], 0x14);
        assert_eq!(script[21], 0xb3);
    }

    #[test]
    fn pq_seed_is_redacted_from_debug() {
        let wallet = Wallet::create("test-pass").expect("Create failed");
        let entry = &wallet.data.pq_keys[0];
        let seed = entry.seed.to_string();
        let debug = format!("{entry:?}");
        assert!(!debug.contains(&seed));
        assert!(debug.contains("[REDACTED]"));
    }

    #[test]
    fn pq_keys_survive_save_and_load() {
        let wallet = Wallet::create("test-pass").expect("Create failed");
        let json = wallet.to_json_file("test-pass").expect("save");
        let loaded = Wallet::from_json_file(&json, "test-pass", None).expect("load");
        assert_eq!(loaded.pq_addresses(), wallet.pq_addresses());
        assert_eq!(loaded.default_pq_address(), wallet.default_pq_address());
        assert_eq!(loaded.pq_keypairs().len(), 1);
    }

    #[test]
    fn v1_wallet_migrates_to_a_deterministic_pq_key() {
        let wallet = Wallet::create("test-pass").expect("Create failed");
        let first_wif = wallet.get_default_wif().unwrap().to_string();

        let mut old_data = wallet.data.clone();
        old_data.version = 1;
        old_data.pq_keys.clear();
        old_data.default_pq_address = None;
        let plaintext = serde_json::to_vec(&old_data).expect("serialize v1 data");
        let encrypted = encrypt_wallet(&plaintext, "test-pass").expect("encrypt");
        let old_json = serde_json::to_string(&WalletFile {
            format_version: 1,
            encrypted,
        })
        .expect("serialize v1 wallet");

        let loaded = Wallet::from_json_file(&old_json, "test-pass", None).expect("migrate");
        assert_eq!(loaded.get_default_wif(), Some(first_wif.as_str()));
        assert_eq!(loaded.data.version, WALLET_FORMAT_VERSION);
        assert_eq!(loaded.data.pq_keys.len(), 1);

        // The migrated key is derived from the first ECDSA WIF, so restoring
        // the same v1 backup reproduces the same Q… address.
        let expected = PqKeypair::from_seed(initial_pq_seed(loaded.data.keys.first()));
        let expected_address = expected.address().encode();
        assert_eq!(loaded.pq_addresses(), vec![expected_address.as_str()]);
    }

    #[test]
    fn pq_cold_stake_keys_generate_p2pqcs() {
        let mut w = Wallet::create("pw").unwrap();
        let keys = w
            .generate_pq_cold_stake_keys(1_700_000_000, Some("cold"))
            .unwrap();
        let script = vtorrent_script::Script::from_bytes(keys.script_pubkey.clone()).unwrap();
        match vtorrent_script::classify_script(&script) {
            vtorrent_script::ScriptType::P2PQCS {
                staking_hash,
                spending_hash,
                locktime,
            } => {
                assert_eq!(locktime, 1_700_000_000);
                assert_eq!(
                    staking_hash,
                    PqAddress::parse(&keys.staking_address).unwrap().hash
                );
                assert_eq!(
                    spending_hash,
                    PqAddress::parse(&keys.spending_address).unwrap().hash
                );
            }
            other => panic!("expected P2PQCS, got {other:?}"),
        }
        assert!(keys.staking_address.starts_with('Q'));
        assert!(keys.spending_address.starts_with('Q'));
        assert_ne!(keys.staking_address, keys.spending_address);
        assert!(keys.staking_keypair().is_some());
        assert_eq!(w.data.pq_cold_stake.len(), 0);

        w.record_pq_cold_stake(&keys);
        assert_eq!(w.data.pq_cold_stake.len(), 1);
        assert_eq!(w.data.pq_cold_stake[0].script_pubkey, keys.script_pubkey);
        assert!(w.data.pq_cold_stake[0].spending_seed.is_empty());
        assert!(!w.data.pq_cold_stake[0].staking_seed.is_empty());
    }

    #[test]
    fn pq_cold_stake_debug_redacts_seeds() {
        let keys = generate_pq_cold_stake_keys(0, None).unwrap();
        let text = format!("{keys:?}");
        assert!(!text.contains(keys.staking_seed.as_str()));
        assert!(!text.contains(keys.spending_seed.as_str()));
        assert!(text.contains("REDACTED"));
    }

    #[test]
    fn pq_cold_stake_survives_save_and_load() {
        let mut wallet = Wallet::create("test-pass").unwrap();
        let keys = wallet.generate_pq_cold_stake_keys(0, Some("cold")).unwrap();
        wallet.record_pq_cold_stake(&keys);
        let json = wallet.to_json_file("test-pass").unwrap();
        let loaded = Wallet::from_json_file(&json, "test-pass", None).unwrap();
        assert_eq!(loaded.pq_cold_stake_keys().len(), 1);
        let stored = &loaded.pq_cold_stake_keys()[0];
        assert_eq!(stored.staking_address, keys.staking_address);
        assert_eq!(stored.spending_address, keys.spending_address);
        assert_eq!(stored.script_pubkey, keys.script_pubkey);
        assert_eq!(stored.locktime, keys.locktime);
        assert_eq!(stored.staking_seed.as_str(), keys.staking_seed.as_str());
        assert!(stored.spending_seed.is_empty());
    }

    #[test]
    fn chat_secrets_are_created_once_and_survive_save() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("wallet.json");
        let mut wallet = Wallet::create("passphrase").unwrap();
        let (first, created) = wallet
            .ensure_chat_secrets(vtorrent_chat::ChatNetwork::Testnet, 1_700_000_000)
            .unwrap();
        assert!(created);
        wallet.save(&path).unwrap();
        let mut restored = Wallet::load(&path, "passphrase", None).unwrap();
        let (second, created) = restored
            .ensure_chat_secrets(vtorrent_chat::ChatNetwork::Testnet, 1_700_000_001)
            .unwrap();
        assert!(!created);
        assert_eq!(first.profile_id, second.profile_id);
        assert_eq!(first.signing_seed, second.signing_seed);
    }

    #[test]
    fn chat_secrets_are_network_scoped() {
        let mut wallet = Wallet::create("passphrase").unwrap();
        let (testnet, _) = wallet
            .ensure_chat_secrets(vtorrent_chat::ChatNetwork::Testnet, 1)
            .unwrap();
        let (mainnet, _) = wallet
            .ensure_chat_secrets(vtorrent_chat::ChatNetwork::Mainnet, 1)
            .unwrap();
        assert_ne!(testnet.profile_id, mainnet.profile_id);
        assert_ne!(testnet.signing_seed.as_str(), mainnet.signing_seed.as_str());
    }

    #[test]
    fn chat_secret_debug_is_redacted() {
        let mut wallet = Wallet::create("passphrase").unwrap();
        let (secrets, _) = wallet
            .ensure_chat_secrets(vtorrent_chat::ChatNetwork::Testnet, 1)
            .unwrap();
        let debug = format!("{secrets:?}");
        assert!(!debug.contains(secrets.signing_seed.as_str()));
        assert!(!debug.contains(secrets.history_key.as_str()));
        assert!(debug.contains("REDACTED"));
        let wallet_debug = format!("{:?}", wallet.data);
        assert!(!wallet_debug.contains(secrets.signing_seed.as_str()));
    }

    #[test]
    fn v4_wallet_without_chat_secrets_migrates_to_v5() {
        let wallet = Wallet::create("test-pass").unwrap();
        let mut old_data = serde_json::to_value(wallet.data.clone()).unwrap();
        old_data["version"] = serde_json::json!(4);
        old_data.as_object_mut().unwrap().remove("chat_secrets");
        let plaintext = serde_json::to_vec(&old_data).unwrap();
        let encrypted = encrypt_wallet(&plaintext, "test-pass").unwrap();
        let old_json = serde_json::to_string(&WalletFile {
            format_version: 4,
            encrypted,
        })
        .unwrap();
        let loaded = Wallet::from_json_file(&old_json, "test-pass", None).unwrap();
        assert_eq!(loaded.data.version, WALLET_FORMAT_VERSION);
        assert_eq!(WALLET_FORMAT_VERSION, 7);
        assert!(loaded.data.chat_secrets.is_empty());
        let saved = loaded.to_json_file("test-pass").unwrap();
        let reloaded = Wallet::from_json_file(&saved, "test-pass", None).unwrap();
        assert_eq!(reloaded.data.version, 7);
        assert!(reloaded.data.chat_secrets.is_empty());
    }

    #[test]
    fn v3_wallet_migrates_to_the_current_format() {
        let wallet = Wallet::create("test-pass").unwrap();
        let mut old_data = wallet.data.clone();
        old_data.version = 3;
        old_data.chat_secrets.clear();
        let plaintext = serde_json::to_vec(&old_data).unwrap();
        let encrypted = encrypt_wallet(&plaintext, "test-pass").unwrap();
        let old_json = serde_json::to_string(&WalletFile {
            format_version: 3,
            encrypted,
        })
        .unwrap();
        let loaded = Wallet::from_json_file(&old_json, "test-pass", None).unwrap();
        assert_eq!(loaded.data.version, WALLET_FORMAT_VERSION);
        assert_eq!(WALLET_FORMAT_VERSION, 7);
    }

    #[test]
    fn restore_pq_cold_stake_accepts_matching_spending_seed() {
        let mut w = Wallet::create("pw").unwrap();
        let keys = generate_pq_cold_stake_keys(0, Some("cold")).unwrap();
        let spending = keys.spending_seed.to_string();
        w.restore_pq_cold_stake(keys.clone(), &spending).unwrap();
        assert_eq!(w.data.pq_cold_stake.len(), 1);
        assert!(w.data.pq_cold_stake[0].spending_seed.is_empty());
        assert_eq!(
            w.data.pq_cold_stake[0].staking_seed.as_str(),
            keys.staking_seed.as_str()
        );
    }

    #[test]
    fn restore_pq_cold_stake_rejects_a_wrong_spending_seed() {
        let mut w = Wallet::create("pw").unwrap();
        let keys = generate_pq_cold_stake_keys(0, None).unwrap();
        let wrong = hex::encode([9u8; 32]);
        assert!(w.restore_pq_cold_stake(keys, &wrong).is_err());
        assert_eq!(w.data.pq_cold_stake.len(), 0);
    }

    #[test]
    fn restore_pq_cold_stake_accepts_an_empty_hot_seed() {
        let mut w = Wallet::create("pw").unwrap();
        let mut keys = generate_pq_cold_stake_keys(0, None).unwrap();
        let spending = keys.spending_seed.to_string();
        keys.staking_seed = zeroize::Zeroizing::new(String::new());
        w.restore_pq_cold_stake(keys, &spending).unwrap();
        assert_eq!(w.data.pq_cold_stake.len(), 1);
        assert!(w.data.pq_cold_stake[0].staking_keypair().is_none());
    }

    #[test]
    fn restore_pq_cold_stake_rejects_a_mismatched_hot_seed() {
        let mut w = Wallet::create("pw").unwrap();
        let mut keys = generate_pq_cold_stake_keys(0, None).unwrap();
        let spending = keys.spending_seed.to_string();
        keys.staking_seed = hex::encode([9u8; 32]).into();
        assert!(w.restore_pq_cold_stake(keys, &spending).is_err());
        assert_eq!(w.data.pq_cold_stake.len(), 0);
    }

    #[test]
    fn restore_pq_cold_stake_rejects_a_mismatched_script() {
        let mut w = Wallet::create("pw").unwrap();
        let mut keys = generate_pq_cold_stake_keys(0, None).unwrap();
        let spending = keys.spending_seed.to_string();
        keys.script_pubkey[0] ^= 0xff;
        assert!(w.restore_pq_cold_stake(keys, &spending).is_err());
        assert_eq!(w.data.pq_cold_stake.len(), 0);
    }

    #[test]
    fn restore_pq_cold_stake_is_idempotent() {
        let mut w = Wallet::create("pw").unwrap();
        let keys = generate_pq_cold_stake_keys(0, None).unwrap();
        let spending = keys.spending_seed.to_string();
        w.restore_pq_cold_stake(keys.clone(), &spending).unwrap();
        w.restore_pq_cold_stake(keys, &spending).unwrap();
        assert_eq!(w.data.pq_cold_stake.len(), 1);
    }

    #[test]
    fn restore_pq_cold_stake_upgrades_a_spend_only_record_with_the_hot_seed() {
        let mut w = Wallet::create("pw").unwrap();
        let keys = generate_pq_cold_stake_keys(0, None).unwrap();
        let spending = keys.spending_seed.to_string();
        let mut spend_only = keys.clone();
        spend_only.staking_seed = zeroize::Zeroizing::new(String::new());
        w.restore_pq_cold_stake(spend_only, &spending).unwrap();
        assert!(w.data.pq_cold_stake[0].staking_keypair().is_none());

        w.restore_pq_cold_stake(keys, &spending).unwrap();
        assert_eq!(w.data.pq_cold_stake.len(), 1);
        assert!(w.data.pq_cold_stake[0].staking_keypair().is_some());
    }

    #[test]
    fn export_load_and_restore_produces_a_spend_only_record() {
        let dir = std::env::temp_dir().join(format!(
            "vtr-pq-cold-e2e-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("spending-key");
        let keys = generate_pq_cold_stake_keys(0, Some("cold")).unwrap();
        crate::pq_cold_stake_export::export_pq_spending_key(
            &path,
            keys.spending_seed.as_str(),
            &keys.spending_address,
            &keys.staking_address,
            keys.locktime,
            "strong-pass",
        )
        .unwrap();
        let export =
            crate::pq_cold_stake_export::load_pq_spending_key(&path, "strong-pass").unwrap();
        let mut w = Wallet::create("pw").unwrap();
        w.restore_pq_cold_stake_from_export(&export, None).unwrap();
        assert_eq!(w.data.pq_cold_stake.len(), 1);
        let stored = &w.data.pq_cold_stake[0];
        assert_eq!(stored.spending_address, keys.spending_address);
        assert_eq!(stored.script_pubkey, keys.script_pubkey);
        assert!(stored.staking_keypair().is_none());
        assert!(stored.spending_seed.is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn pq_staking_keypair_for_address_prefers_pq_keys_then_cold_stake() {
        let mut w = Wallet::create("pw").unwrap();
        let own = w.pq_addresses()[0].to_string();
        assert!(w.pq_staking_keypair_for_address(&own).is_some());

        let cold = w.generate_pq_cold_stake_keys(0, Some("cold")).unwrap();
        w.record_pq_cold_stake(&cold);
        assert!(w
            .pq_staking_keypair_for_address(&cold.staking_address)
            .is_some());
        assert!(w
            .pq_staking_keypair_for_address("Qnot-a-wallet-address")
            .is_none());
    }

    #[test]
    fn pq_staking_keypair_for_address_returns_none_for_a_spend_only_record() {
        let mut w = Wallet::create("pw").unwrap();
        let mut keys = w.generate_pq_cold_stake_keys(0, None).unwrap();
        let spending = keys.spending_seed.to_string();
        keys.staking_seed = zeroize::Zeroizing::new(String::new());
        w.restore_pq_cold_stake(keys, &spending).unwrap();
        let stored = &w.data.pq_cold_stake[0];
        assert!(w
            .pq_staking_keypair_for_address(&stored.staking_address)
            .is_none());
    }

    #[test]
    fn restore_pq_cold_stake_from_export_preserves_the_label() {
        let keys = generate_pq_cold_stake_keys(0, None).unwrap();
        let export = crate::pq_cold_stake_export::PqSpendingKeyExport {
            seed: keys.spending_seed.clone(),
            spending_address: keys.spending_address.clone(),
            staking_address: keys.staking_address.clone(),
            locktime: keys.locktime,
        };
        let mut w = Wallet::create("pw").unwrap();
        w.restore_pq_cold_stake_from_export(&export, Some("Delegated"))
            .unwrap();
        assert_eq!(w.data.pq_cold_stake[0].label.as_deref(), Some("Delegated"));
    }

    #[test]
    fn change_passphrase_reencrypts_with_fresh_salt_and_preserves_keys() {
        let dir = std::env::temp_dir().join(format!(
            "vtr-change-passphrase-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("wallet.vtr");
        let mut wallet = Wallet::create("old-passphrase").unwrap();
        wallet.save(&path).unwrap();
        let old_file: WalletFile = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let address = wallet.default_address().unwrap().to_string();
        wallet
            .change_passphrase(&path, "old-passphrase", "new-passphrase", None)
            .unwrap();
        let new_file: WalletFile = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_ne!(old_file.encrypted.salt, new_file.encrypted.salt);
        assert_ne!(old_file.encrypted.nonce, new_file.encrypted.nonce);
        assert!(Wallet::load(&path, "old-passphrase", None).is_err());
        let loaded = Wallet::load(&path, "new-passphrase", None).unwrap();
        assert_eq!(loaded.default_address().unwrap().to_string(), address);
        assert!(wallet
            .change_passphrase(&path, "old-passphrase", "third-passphrase", None)
            .is_err());
        assert!(wallet
            .change_passphrase(&path, "new-passphrase", "new-passphrase", None)
            .is_err());
        assert!(wallet
            .change_passphrase(&path, "new-passphrase", "short", None)
            .is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn change_passphrase_preserves_v7_hd_and_watch_only_fields() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("wallet.vtr");
        let phrase = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
        let mnemonic = crate::hd::Mnemonic::from_phrase(phrase).unwrap();
        let watched = mnemonic
            .derive_vtr_key(crate::hd::HdChain::Receive, 40)
            .unwrap()
            .address;
        let other_xpub = crate::hd::Mnemonic::generate()
            .unwrap()
            .derive_account_xpub()
            .unwrap();
        let mut wallet = Wallet::create("old-passphrase").unwrap();
        wallet.restore_hd_mnemonic(phrase).unwrap();
        wallet.hd_next_address(crate::hd::HdChain::Receive).unwrap();
        wallet
            .add_watch_only_address(&watched, Some("Treasury"), None)
            .unwrap();
        wallet
            .add_watch_only_xpub(&other_xpub, Some("Watched account"))
            .unwrap();
        let watched_xpub_address = wallet
            .generate_watch_only_xpub_address(&other_xpub, crate::hd::HdChain::Receive)
            .unwrap()
            .address;
        wallet.save(&path).unwrap();
        wallet
            .change_passphrase(&path, "old-passphrase", "new-passphrase", None)
            .unwrap();
        let loaded = Wallet::load(&path, "new-passphrase", None).unwrap();
        assert_eq!(loaded.mnemonic(), Some(phrase));
        let hd = loaded.data.hd.as_ref().unwrap();
        assert_eq!(hd.receive_next, 1);
        assert_eq!(hd.change_next, 0);
        assert_eq!(loaded.watch_only_entries().len(), 2);
        assert!(loaded.is_watch_only_address(&watched));
        assert!(loaded.is_watch_only_address(&watched_xpub_address));
        assert_eq!(loaded.watch_only_xpubs().len(), 1);
        assert_eq!(loaded.watch_only_xpubs()[0].xpub, other_xpub);
        assert_eq!(
            loaded.watch_only_xpubs()[0].label.as_deref(),
            Some("Watched account")
        );
        assert_eq!(loaded.watch_only_xpubs()[0].receive_next, 1);
        assert_eq!(loaded.watch_only_xpubs()[0].change_next, 0);
        assert!(loaded.wif_for_address(&watched).is_none());
        assert!(loaded.wif_for_address(&watched_xpub_address).is_none());
    }

    #[test]
    fn change_passphrase_requires_otp_when_two_factor_is_enabled() {
        let dir = std::env::temp_dir().join(format!(
            "vtr-change-passphrase-otp-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("wallet.vtr");
        let mut wallet = Wallet::create("old-passphrase").unwrap();
        let pending = wallet.enable_2fa().unwrap();
        let code = TotpSecret::from_base32(&pending.secret_base32)
            .unwrap()
            .current_code()
            .unwrap();
        assert!(wallet.confirm_pending_2fa(&code).unwrap());
        wallet.save(&path).unwrap();
        let before = std::fs::read(&path).unwrap();
        assert!(matches!(
            wallet.change_passphrase(&path, "old-passphrase", "new-passphrase", None),
            Err(WalletError::OtpRequired)
        ));
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert!(wallet
            .change_passphrase(&path, "old-passphrase", "new-passphrase", Some("000000"))
            .is_err());
        assert_eq!(std::fs::read(&path).unwrap(), before);
        let _ = std::fs::remove_dir_all(dir);
    }
}
