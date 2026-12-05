# PQ cold-stake wallet slice (design)

**Status: proposed 2026-12-05.** Scope: wallet keys, encrypted spending-seed
export/restore, and the offline P2PQCS spend builder. Tauri commands, UI, SPV
proofs, and governance ownership are follow-ups.

## Intent

The P2PQCS script and consensus/producer path are implemented. A user still
cannot create, export, restore, or spend a PQ cold-stake contract. This slice
gives the wallet crate the same cold-stake lifecycle that P2CS already has, for
ML-DSA-65 keys.

## Goals

- Generate a hot staking ML-DSA key and a cold spending ML-DSA key, plus the
  P2PQCS script and its two `Q…` addresses.
- Persist the hot staking seed in the encrypted wallet, as P2CS persists its
  hot WIF.
- Export only the cold spending seed to a dedicated encrypted file protected by
  its own passphrase; never serialize it in the wallet.
- Restore a contract from that file after verifying the seed reproduces the
  spending address and the rebuilt P2PQCS script.
- Build and sign an offline cold spend for a raw P2PQCS output and a
  P2SH-wrapped P2PQCS output.
- Keep the existing P2CS/Ecdsa path untouched.

## Non-goals

- Tauri commands and the Staking page UI.
- Starting the staking producer from an imported hot seed.
- P2PQCS governance vote ownership.
- SPV verification of P2PQCS stake proofs.
- Any P2PQCS consensus-rule change.

## Constraints

- `Transaction.sighash(index, subscript)` clears auth signatures. The ML-DSA
  signature commits to the UTXO's scriptPubKey, not the redeem script, because
  the node computes `tx.sighash(input_index, &utxo.script_pubkey)` for every
  input, including P2SH inputs.
- `OP_CHECKSIG_PQ` reads `Transaction.auth[index]`; the witness never enters
  the stack. The scriptSig therefore carries only the small index, the branch
  selector, and (for P2SH) the redeem script.
- The cold branch is `<index> OP_FALSE`. The hot branch is `<index> OP_TRUE`;
  a non-coinstake spend must not use it.
- `MAX_PUSH_SIZE` is untouched: the P2PQCS redeem script is ~53 bytes.
- Wallet files use `#[serde(deny_unknown_fields)]`; adding a field is a format
  change even with `#[serde(default)]`.
- A P2SH-wrapped P2PQCS output is spendable by the cold key but is not stakeable
  (`is_stakeable_with` admits only raw P2PQCS), matching P2CS today. The wrapper
  is for compatibility/holding, not for staking.

## Approaches considered

1. **Parallel PQ types (chosen).** Add `PqColdStakeKeys`, a
   `pq_cold_stake_export` module, and `build_p2pqcs_spend` beside the existing
   P2CS types. Mirrors the proven path, keeps seeds typed as seeds, and does not
   touch P2CS storage, export, or callers. Cost: some duplicated validation
   shape.
2. **Scheme-generic cold stake.** One enum-tagged type for ECDSA and ML-DSA.
   Less duplication, but rewrites existing P2CS storage/export and every
   caller for no immediate gain.
3. **Reuse the P2CS structs.** Store seed hex in `staking_wif`/`spending_wif`.
   Smallest diff, but the field names and WIF parsing lie; rejected.

## Wallet format 4

`WALLET_FORMAT_VERSION` becomes `4`. Load accepts `1..=4`; `migrate_to_v3`
becomes `migrate_to_current` and keeps its existing PQ-key migration, then sets
version 4. A v4 file cannot be read by a v3 binary (`deny_unknown_fields`), which
is acceptable because the chain has not launched and the version must not lie.

`WalletData` gains:

```rust
#[serde(default)]
pub pq_cold_stake: Vec<PqColdStakeKeys>,
```

```rust
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PqColdStakeKeys {
    /// Hot staking ML-DSA seed, hex. Encrypted with the wallet.
    pub staking_seed: zeroize::Zeroizing<String>,
    /// Cold spending ML-DSA seed, hex. Never serialized; exported separately.
    #[serde(default, skip_serializing)]
    pub spending_seed: zeroize::Zeroizing<String>,
    pub staking_address: String,
    pub spending_address: String,
    pub script_pubkey: Vec<u8>,
    pub locktime: u32,
    pub label: Option<String>,
    pub created_at: u64,
}
```

`Debug` redacts both seeds.

## Wallet API

```rust
pub fn generate_pq_cold_stake_keys(&self, locktime: u32, label: Option<&str>)
    -> Result<PqColdStakeKeys>;
pub fn record_pq_cold_stake(&mut self, keys: &PqColdStakeKeys);
pub fn restore_pq_cold_stake(&mut self, keys: PqColdStakeKeys, spending_seed_hex: &str)
    -> Result<()>;
pub fn has_pq_cold_stake_script(&self, script_pubkey: &[u8]) -> bool;
pub fn pq_cold_stake_keys(&self) -> &[PqColdStakeKeys];
```

Generation draws two random 32-byte seeds, builds `PqKeypair::from_seed`, takes
each `Q…` address, and calls `vtorrent_script::build_p2pqcs` with the two
address hashes and the locktime.

Record clears `spending_seed` before pushing, exactly as `record_cold_stake`
clears `spending_wif`. Restore:

1. parse the spending seed and rebuild the keypair;
2. require its `Q…` address to equal `spending_address`;
3. parse `staking_address` as a `PqAddress`;
4. if `keys.staking_seed` is non-empty, rebuild that keypair and require its
   address to equal `staking_address`;
5. rebuild `build_p2pqcs(staking_hash, spending_hash, locktime)` and require it
   to equal `script_pubkey`;
6. append only if the script is not already recorded.

### Restore semantics (spend-only records)

The spending-key export deliberately does not carry the hot staking seed. An
imported record therefore has an empty `staking_seed`: it can spend the
contract offline but cannot stake it. This mirrors `import_cold_stake`, where
an imported P2CS record has an empty `staking_wif`. The hot key travels in the
separate staking package, not in the spending-key file. If a caller supplies a
non-empty `staking_seed`, restore still verifies it against
`staking_address`; a mismatch is an error rather than a silently unusable hot
key. `PqColdStakeKeys::staking_keypair()` returns `None` for an empty seed.

### Key model

The hot staking key lives only in `WalletData.pq_cold_stake`. It is not added to
`pq_keys`: `pq_keys` are general receive/spend addresses, and putting a
delegated hot key there would pollute address lists, the default-PQ-address
choice, and balance tracking. The staking follow-up must resolve a `Q…`
staking address through both `pq_keys` and the hot seeds in `pq_cold_stake`.
Funding a contract pays the P2PQCS script, not the hot `Q…` address.

## Encrypted spending-seed export

New module `vtorrent_wallet::pq_cold_stake_export`, format version 1. It reuses
`encrypt_wallet`/`decrypt_wallet` and the atomic 0600 write pattern from
`cold_stake_export`, but the plaintext carries a seed, not a WIF:

```rust
pub struct PqSpendingKeyExport {
    pub seed: zeroize::Zeroizing<String>,
    pub spending_address: String,
    pub staking_address: String,
    pub locktime: u32,
}
```

`export_pq_spending_key` refuses to replace an existing path and validates the
dedicated passphrase with `validate_new_passphrase`. The file records only the
spending address in cleartext, as the P2CS export does.

## Offline spend builder

```rust
pub struct P2pqcsSpendInput {
    pub txid: [u8; 32],
    pub vout: u32,
    pub value_satoshis: u64,
    pub script_pubkey: Vec<u8>,
    /// Redeem script when `script_pubkey` is P2SH; `None` for a raw P2PQCS.
    pub redeem_script: Option<Vec<u8>>,
}

pub fn build_p2pqcs_spend(
    input: &P2pqcsSpendInput,
    spending_key: &PqKeypair,
    recipient: &str,
    amount_satoshis: u64,
    fee_satoshis: u64,
    change_address: Option<&str>,
    tx_lock_time: u32,
) -> Result<Transaction>;

pub fn p2sh_p2pqcs_script_pubkey(redeem_script: &[u8]) -> Result<Vec<u8>>;
```

Shape rules:

- Raw P2PQCS: classify `script_pubkey`; use its `spending_hash` and `locktime`.
- P2SH: require `redeem_script`, require `hash160(redeem_script)` to equal the
  P2SH hash, and classify the redeem script as P2PQCS.
- Require `hash160(spending_key.public_key_bytes()) == spending_hash`.
- Require `tx_lock_time >= locktime`; the engine also enforces height-vs-time
  and chain height/time.
- Outputs use `output_script_for_address`, so a `V…` or `Q…` recipient and
  change address both work.
- Fee, dust, change, and exact-sum rules match `build_p2cs_spend`.
- Input sequence is `0xffff_fffe` for CLTV.
- `tx.version = 2`; `tx.auth = [AuthWitness { public_key, signature: [] }]`;
  sign `tx.sighash(0, &input.script_pubkey)` and store the signature.
- scriptSig: `<0> OP_FALSE` for raw; `<0> OP_FALSE <redeem_script>` for P2SH.

## Test plan

Wallet:

- generation yields two distinct `Q…` addresses and a script that classifies as
  `P2PQCS` with the expected hashes/locktime;
- record drops the spending seed; save/load round-trips the hot seed and
  addresses; `Debug` redacts both seeds;
- v1/v2/v3 wallet JSON still loads and migrates to 4;
- restore accepts the matching seed and rejects a wrong seed, wrong staking
  address, wrong locktime, and a mismatched script; it is idempotent;
- restore accepts an empty hot seed (spend-only import) and rejects a
  non-empty hot seed that does not reproduce `staking_address`;
- `staking_keypair()` is `None` after a spend-only import and `Some` after
  generation.

Export:

- round-trip, wrong passphrase rejected, short passphrase rejected, 0600 on
  Unix, and an existing file is never replaced.

Builder:

- raw cold spend verifies through the script engine with the auth vector;
- P2SH-wrapped spend verifies and the scriptSig pushes the redeem script;
- a non-matching spending key is rejected;
- a locktime below the script is rejected;
- exact-sum-without-change and dust/change rules behave like P2CS;
- a `Q…` recipient and `Q…` change produce P2PQH outputs.

The node's P2SH/P2PQCS cold-branch rule is already implemented; this slice does
not duplicate it. A node-level test that admits the wallet-built P2SH spend is a
follow-up when the Tauri path lands.

## Risks

- Wallet format 4 is forward-incompatible with v3 binaries. Pre-launch, this is
  deliberate and recorded.
- P2SH signing uses the UTXO script as subscript. That matches the node today;
  changing it would be a consensus change.
- The spending seed is the only copy of the cold key. Create/export/import must
  preserve the P2CS rule: export and verify before recording the script.
