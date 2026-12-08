# PQ wallet design (stage 2)

**Status: implemented for the desktop wallet (2026-12-04).** The daemon/RPC hot
wallet remains a single-WIF ECDSA wallet, and staking, governance, cold-stake,
and swap legs are still stage 3.
Wire format and `OP_CHECKSIG_PQ` are in `docs/post-quantum-migration.md` and
`vtorrent-script`. This document covers wallet keys, addresses, and signing.

## Scope

Stage 2 adds ML-DSA-65 keys to the wallet and makes the transaction builder
able to receive and spend `Q…` (P2PQH) outputs. It does not change staking,
governance, cold-stake, swaps, or the desktop UI beyond exposing the new
address and send path. Those are stage 3 and the UI slice of stage 2.

## Wallet format v4

`WalletData.version` and `WalletFile.format_version` become `4`. Load accepts
versions `1..=4`:

- v1, v2, and v3 data are migrated on load: if no PQ key exists, one is derived
  from the wallet's first key and persisted on the next save.
- v0 and versions above 4 are rejected.
- `WalletData` keeps `#[serde(deny_unknown_fields)]`; new fields use
  `#[serde(default)]` so a v1 plaintext still deserializes.
- Format 4 adds `pq_cold_stake: Vec<PqColdStakeKeys>`. The hot staking seed
  lives there, not in `pq_keys`; the cold spending seed is written only to the
  encrypted spending-key export.

New fields:

```rust
pub struct PqKeyEntry {
    /// Base58Check Q… address (version byte 58).
    pub address: String,
    /// 32-byte ML-DSA seed, hex-encoded; the wallet plaintext is encrypted.
    pub seed: zeroize::Zeroizing<String>,
    pub label: Option<String>,
    pub created_at: u64,
    pub balance: u64,
}

// WalletData
#[serde(default)]
pub pq_keys: Vec<PqKeyEntry>,
#[serde(default)]
pub default_pq_address: Option<String>,
```

`PqKeyEntry` has a custom `Debug` that redacts `seed`, matching
`WalletKeyEntry`'s WIF redaction. The encrypted wallet file is the backup
artifact: because the seed lives in `WalletData`, backup and restore need no
separate key file.

### Seed derivation and migration

- A new wallet generates its first ECDSA key as today, then derives the first
  PQ seed as `SHA256("vtorrent-ng-pq-seed-v1" || first_wif_bytes)`. That makes
  a pre-migration backup reproduce the same PQ key after migration.
- `generate_pq_key` generates a fresh random 32-byte seed for additional PQ
  addresses. Every seed is persisted, so later deletion of the first ECDSA key
  cannot change an existing PQ key.
- A wallet with no ECDSA key (not produced by `Wallet::create`) generates a
  random PQ seed instead.

## Wallet API

```rust
impl Wallet {
    pub fn generate_pq_key(&mut self, label: Option<&str>) -> Result<String>;
    pub fn pq_addresses(&self) -> Vec<&str>;
    pub fn default_pq_address(&self) -> Option<&str>;
    pub fn set_default_pq_address(&mut self, address: &str) -> Result<()>;
    pub fn pq_keypair_for_address(&self, address: &str) -> Option<PqKeypair>;
    pub fn pq_keypairs(&self) -> Vec<PqKeypair>;
    pub fn pq_script_pubkey_for_address(&self, address: &str) -> Option<Vec<u8>>;
}
```

`list_addresses` stays the ECDSA list so existing balance, staking, and swap
callers keep their meaning. The new `pq_addresses` list is the Q-address
surface; the RPC/UI model adds a kind field when it consumes both.

## Transaction builder

`TxBuilder` gains PQ keys and a PQ-aware output/signing path:

```rust
pub fn sign_with_pq_key(mut self, key: PqKeypair) -> Self;
```

Build flow:

1. Resolve every recipient to a script: `Q…` to
   `build_p2pqh(hash160(pubkey))`, `V…` to P2PKH.
2. Choose the change script from `change_address`; otherwise prefer a Q
   address when only PQ keys are supplied or any recipient is Q, and fall back
   to the first ECDSA key.
3. Estimate size with `P2PKH_INPUT_SIZE` or `P2PQH_INPUT_SIZE` per selected
   UTXO and the actual output script lengths. `TX_OVERHEAD` grows to 40 bytes
   to cover the always-encoded auth vector length prefix.
4. For each selected P2PQH UTXO, match the key by `hash160(pubkey)`, append an
   `AuthWitness { public_key, signature: [] }`, and set the scriptSig to
   `<auth index>`.
5. Set `tx.version = 2` when `auth` is non-empty.
6. Sign each input over `tx.sighash(i, utxo.script_pubkey)`. The sighash clears
   auth signatures, so input order does not matter: ECDSA inputs fill their
   scriptSig, PQ inputs fill `tx.auth[index].signature`.

Unmatched P2PQH UTXOs are a hard error, the same way an unmatched P2PKH UTXO
is today.

`P2PQH_INPUT_SIZE` is `32 + 4 + 8 + 3 + 4` for the input plus
`8 + 1952 + 8 + 3309` for its witness, i.e. 5,328 bytes. A one-input PQ send
therefore pays ~53,000 sat at 10 sat/B before change; this is why the fee model
is not a stage-2 afterthought.

## Test plan

- v1 wallet JSON migrates to v4, preserves every V key, and derives a
  deterministic PQ key from the first WIF.
- Save/load round-trips PQ keys; the seed is absent from `Debug` output.
- New wallets have one V and one Q address; `list_addresses` still reports the
  V key only.
- TxBuilder builds a P2PQH recipient output and spends a P2PQH UTXO; the
  wallet-built input verifies against the script engine, and the node's
  `verify_tx_scripts` path is covered by
  `test_verify_tx_scripts_accepts_pq_witness`.
- A PQ spend fails when the builder has no matching PQ key.
- Fee estimation covers the actual serialized size of a PQ transaction.
- Mixed ECDSA/PQ inputs produce a valid transaction with both scriptSigs and
  auth entries.

## Implementation notes

- `WALLET_FORMAT_VERSION = 4`; v1/v2/v3 migrate on load. `Wallet::create`
  generates the first PQ key from the first ECDSA WIF; later keys are random
  and persisted in `WalletData`.
- `PqColdStakeKeys` stores the hot staking seed and P2PQCS script; the cold
  spending seed is only in the encrypted export from
  `pq_cold_stake_export`. `build_p2pqcs_spend` signs raw and P2SH-wrapped
  P2PQCS outputs; a spend-only restored record has an empty hot seed.
- `TxBuilder` resolves Q recipients, charges P2PQH inputs their 5,328-byte
  witness size, appends auth entries, sets version 2, and signs after the auth
  set is complete.
- Tauri `get_addresses` merges V and Q entries; quote/send collect V UTXOs and
  Q-script UTXOs, pass all WIFs and PQ keypairs, and use a Q change address
  when sending to Q. The receive card can build a Q payment URI; `PaymentUri`
  now accepts version 58. The RPC hot wallet mirrors this: `get_addresses`
  reports the Q balance, and `send` spends both UTXO sets with the derived
  ML-DSA key.
- Still ECDSA: P2PKH/P2CS staking, the BTC swap leg, order-announcement
  signatures, legacy claims (permanent), DEX/torrent address validation, and
  message signing/receipts. P2PQH staking, PQ governance votes, the PQ
  cold-stake wallet/desktop flow, RPC hot-wallet V/Q sends, and VTR HTLC
  claims/refunds are ML-DSA; see `docs/pq-staking-design.md`,
  `docs/pq-governance-design.md`, `docs/pq-cold-staking-design.md`, and
  `docs/atomic-swap-protocol.md`.
