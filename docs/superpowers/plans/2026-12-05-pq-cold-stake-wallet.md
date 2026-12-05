# PQ cold-stake wallet implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Give the wallet crate the full ML-DSA cold-stake lifecycle: generate, persist, export/restore, and spend raw or P2SH-wrapped P2PQCS outputs.

**Architecture:** Add a `PqColdStakeKeys` record beside the existing P2CS one, a dedicated encrypted spending-seed export beside the WIF export, and `build_p2pqcs_spend` beside `build_p2cs_spend`. Wallet format becomes 4. The hot staking seed stays in `pq_cold_stake`; the cold spending seed is never serialized in the wallet.

**Tech Stack:** Rust 2021, `vtorrent-pq` (ML-DSA-65), `vtorrent-script` (`OP_CHECKSIG_PQ`), `serde`, `zeroize`, `tempfile`.

**Spec:** `docs/superpowers/specs/2026-12-05-pq-cold-stake-wallet-design.md`

## Global Constraints

- `WALLET_FORMAT_VERSION` becomes `4`; load accepts `1..=4`.
- A non-empty `Transaction.auth` requires `Transaction.version = 2`.
- The ML-DSA signature commits to `tx.sighash(0, &input.script_pubkey)` — the UTXO script, not the P2SH redeem script.
- Raw P2PQCS scriptSig: `<0> OP_FALSE`. P2SH: `<0> OP_FALSE <redeem_script>`.
- The spending seed is never written into `WalletData`; only the encrypted export holds it.
- Follow the project style: `///` docs on public items, `thiserror` errors, no `println!`, no comments unless they explain a non-obvious decision.
- Run wallet tests with `TMPDIR=/tmp/opencode`.
- Never commit wallet/key files or generated seeds.

## Review Focus

- Restoring from a spending-key file must succeed with an empty hot seed and produce a spend-only record, not a broken staking record.
- A wrong or foreign spending seed must never register a P2PQCS script the wallet cannot spend.
- A transaction locktime below the script locktime must be rejected before signing, not left for the node to reject.
- P2SH spends must sign the UTXO script, not the redeem script; signing the redeem script makes the transaction invalid.
- `Q…` recipients and change must produce P2PQH outputs, while `V…` addresses keep producing P2PKH.
- A v1/v2/v3 wallet must still load and migrate to format 4.

---

### Task 1: Wallet format 4 and `PqColdStakeKeys`

**Files:**
- Modify: `vtorrent-wallet/src/wallet.rs`
- Test: `vtorrent-wallet/src/wallet.rs` (`#[cfg(test)]` module)

**Interfaces:**
- Consumes: `vtorrent_pq::{PqAddress, PqKeypair}`, `vtorrent_script::standard::build_p2pqcs`.
- Produces:
  ```rust
  pub struct PqColdStakeKeys {
      pub staking_seed: zeroize::Zeroizing<String>,
      pub spending_seed: zeroize::Zeroizing<String>, // #[serde(default, skip_serializing)]
      pub staking_address: String,
      pub spending_address: String,
      pub script_pubkey: Vec<u8>,
      pub locktime: u32,
      pub label: Option<String>,
      pub created_at: u64,
  }
  impl PqColdStakeKeys { pub fn staking_keypair(&self) -> Option<PqKeypair>; }
  pub fn generate_pq_cold_stake_keys(locktime: u32, label: Option<&str>) -> Result<PqColdStakeKeys>;
  impl Wallet {
      pub fn generate_pq_cold_stake_keys(&self, locktime: u32, label: Option<&str>) -> Result<PqColdStakeKeys>;
      pub fn record_pq_cold_stake(&mut self, keys: &PqColdStakeKeys);
      pub fn restore_pq_cold_stake(&mut self, keys: PqColdStakeKeys, spending_seed_hex: &str) -> Result<()>;
      pub fn has_pq_cold_stake_script(&self, script_pubkey: &[u8]) -> bool;
      pub fn pq_cold_stake_keys(&self) -> &[PqColdStakeKeys];
  }
  ```

- [ ] **Step 1: Write the failing wallet tests**

Append to the `#[cfg(test)]` module in `vtorrent-wallet/src/wallet.rs`:

```rust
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
fn v3_wallet_migrates_to_format_4() {
    let wallet = Wallet::create("test-pass").unwrap();
    let mut old_data = wallet.data.clone();
    old_data.version = 3;
    let plaintext = serde_json::to_vec(&old_data).unwrap();
    let encrypted = encrypt_wallet(&plaintext, "test-pass").unwrap();
    let old_json = serde_json::to_string(&WalletFile {
        format_version: 3,
        encrypted,
    })
    .unwrap();
    let loaded = Wallet::from_json_file(&old_json, "test-pass", None).unwrap();
    assert_eq!(loaded.data.version, WALLET_FORMAT_VERSION);
    assert_eq!(WALLET_FORMAT_VERSION, 4);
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
```

- [ ] **Step 2: Run the tests to verify they fail**

Run: `TMPDIR=/tmp/opencode cargo test -p vtorrent-wallet --lib pq_cold_stake`
Expected: compile errors / `no method named generate_pq_cold_stake_keys`.

- [ ] **Step 3: Implement the wallet changes**

In `vtorrent-wallet/src/wallet.rs`:

1. Import `PqAddress` and bump the constant:
   ```rust
   use vtorrent_pq::{PqAddress, PqKeypair};
   const WALLET_FORMAT_VERSION: u32 = 4;
   ```
2. Add `#[serde(default)] pub pq_cold_stake: Vec<PqColdStakeKeys>,` to `WalletData`.
3. Add the struct and its redacting `Debug`:
   ```rust
   #[derive(Clone, Serialize, Deserialize)]
   #[serde(deny_unknown_fields)]
   pub struct PqColdStakeKeys {
       pub staking_seed: zeroize::Zeroizing<String>,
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
   `Debug` prints `[REDACTED]` for both seeds and every other field normally.
4. Add `impl PqColdStakeKeys { pub fn staking_keypair(&self) -> Option<PqKeypair> }`, returning `None` for an empty seed and otherwise using the same hex-to-`[u8; 32]` rule as `pq_keypair_from_entry`.
5. Add the free generator:
   ```rust
   pub fn generate_pq_cold_stake_keys(locktime: u32, label: Option<&str>) -> Result<PqColdStakeKeys>
   ```
   Draw two independent 32-byte seeds with `rand::thread_rng().fill_bytes`, build `PqKeypair::from_seed`, take each `address().encode()`, and call `vtorrent_script::standard::build_p2pqcs(&staking.address().hash, &spending.address().hash, locktime)`.
6. Rename `migrate_to_v3` to `migrate_to_current`; keep the existing PQ-key migration and set `self.version = WALLET_FORMAT_VERSION`.
7. Add `pq_cold_stake: Vec::new()` to the `WalletData` literal in `Wallet::create`.
8. Add the `Wallet` methods. `restore_pq_cold_stake`:
   - decode `spending_seed_hex` to `[u8; 32]` and build the keypair;
   - require `keypair.address().encode() == keys.spending_address`;
   - parse `keys.staking_address` with `PqAddress::parse`;
   - if `keys.staking_seed` is non-empty, decode it and require its address to equal `keys.staking_address`;
   - rebuild `build_p2pqcs(&staking.hash, &keypair.address().hash, keys.locktime)` and compare bytes to `keys.script_pubkey`;
   - call `record_pq_cold_stake` only if no recorded script matches.
9. `record_pq_cold_stake` clones the keys, clears `spending_seed`, pushes to `pq_cold_stake`, and updates `last_modified`.

- [ ] **Step 4: Run the tests to verify they pass**

Run: `TMPDIR=/tmp/opencode cargo test -p vtorrent-wallet --lib pq_cold_stake`
Expected: all `pq_cold_stake*` tests pass.

- [ ] **Step 5: Commit**

```bash
git add vtorrent-wallet/src/wallet.rs
git commit -m "feat(wallet): add PQ cold-stake keys and format 4"
```

---

### Task 2: Encrypted PQ spending-seed export

**Files:**
- Create: `vtorrent-wallet/src/pq_cold_stake_export.rs`
- Modify: `vtorrent-wallet/src/lib.rs`
- Test: `vtorrent-wallet/src/pq_cold_stake_export.rs` (`#[cfg(test)]` module)

**Interfaces:**
- Consumes: `crate::encryption::{encrypt_wallet, decrypt_wallet, EncryptedWallet}`, `crate::atomic_file::temp_path`, `crate::wallet::validate_new_passphrase`.
- Produces:
  ```rust
  pub const PQ_SPENDING_KEY_FORMAT_VERSION: u32 = 1;
  pub struct PqSpendingKeyExport {
      pub seed: zeroize::Zeroizing<String>,
      pub spending_address: String,
      pub staking_address: String,
      pub locktime: u32,
  }
  pub fn export_pq_spending_key(
      path: &std::path::Path,
      spending_seed_hex: &str,
      spending_address: &str,
      staking_address: &str,
      locktime: u32,
      passphrase: &str,
  ) -> crate::error::Result<()>;
  pub fn load_pq_spending_key(
      path: &std::path::Path,
      passphrase: &str,
  ) -> crate::error::Result<PqSpendingKeyExport>;
  ```

- [ ] **Step 1: Write the failing export tests**

Create the module with the tests first:

```rust
#[cfg(test)]
mod tests {
    use super::*;

    fn temp_path(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "vtr-pq-cold-{}-{}-{}",
            name,
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("spending-key")
    }

    #[test]
    fn pq_export_round_trips_and_rejects_a_wrong_passphrase() {
        let path = temp_path("roundtrip");
        let seed = hex::encode([7u8; 32]);
        export_pq_spending_key(&path, &seed, "Qspending", "Qstaking", 42, "strong-pass").unwrap();
        let export = load_pq_spending_key(&path, "strong-pass").unwrap();
        assert_eq!(export.seed.as_str(), seed);
        assert_eq!(export.spending_address, "Qspending");
        assert_eq!(export.staking_address, "Qstaking");
        assert_eq!(export.locktime, 42);
        assert!(load_pq_spending_key(&path, "wrong-pass").is_err());
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn pq_export_does_not_replace_existing_file() {
        let path = temp_path("collision");
        export_pq_spending_key(&path, &hex::encode([1u8; 32]), "a", "s", 0, "strong-pass").unwrap();
        let original = std::fs::read(&path).unwrap();
        assert!(export_pq_spending_key(
            &path,
            &hex::encode([2u8; 32]),
            "b",
            "s",
            0,
            "strong-pass"
        )
        .is_err());
        assert_eq!(std::fs::read(&path).unwrap(), original);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn pq_export_rejects_a_short_export_passphrase() {
        let path = temp_path("short");
        assert!(export_pq_spending_key(
            &path,
            &hex::encode([3u8; 32]),
            "a",
            "s",
            0,
            "short"
        )
        .is_err());
        assert!(!path.exists());
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn pq_export_sets_0600_on_unix() {
        use std::os::unix::fs::PermissionsExt;
        let path = temp_path("mode");
        export_pq_spending_key(&path, &hex::encode([4u8; 32]), "a", "s", 0, "strong-pass").unwrap();
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }
}
```

- [ ] **Step 2: Run the tests to verify they fail**

Run: `TMPDIR=/tmp/opencode cargo test -p vtorrent-wallet --lib pq_export`
Expected: compile error / missing functions.

- [ ] **Step 3: Implement the export module**

Add `pub mod pq_cold_stake_export;` to `vtorrent-wallet/src/lib.rs`.

In the new module:

1. Define `PqSpendingKeyFile { format_version, created_at, spending_address, encrypted }` and `PqSpendingKeyPlaintext { seed, address, staking_address, locktime }`, both `#[derive(Serialize, Deserialize)] #[serde(deny_unknown_fields)]`.
2. `export_pq_spending_key`:
   - `validate_new_passphrase(passphrase)?`;
   - serialize the plaintext into `Zeroizing<Vec<u8>>`;
   - `encrypt_wallet(&plaintext, passphrase)?`;
   - serialize the file into `Zeroizing<Vec<u8>>`;
   - reuse the atomic 0600 write pattern from `cold_stake_export::export_spending_key`: `crate::atomic_file::temp_path(path, "pq-spending-key.tmp")`, `create_new`, write + `sync_all`, `hard_link` to the final path, remove the temp, sync the parent directory. A failed `hard_link` must remove the temp and return `WalletError::Io`.
3. `load_pq_spending_key`:
   - read and parse the file;
   - reject `format_version == 0 || > PQ_SPENDING_KEY_FORMAT_VERSION`;
   - `decrypt_wallet`;
   - parse the plaintext and return `PqSpendingKeyExport` with `seed: Zeroizing::new(plaintext.seed)`.
4. No `Debug` on the plaintext; the export struct does not need one.

- [ ] **Step 4: Run the tests to verify they pass**

Run: `TMPDIR=/tmp/opencode cargo test -p vtorrent-wallet --lib pq_export`
Expected: all `pq_export*` tests pass.

- [ ] **Step 5: Commit**

```bash
git add vtorrent-wallet/src/pq_cold_stake_export.rs vtorrent-wallet/src/lib.rs
git commit -m "feat(wallet): add encrypted PQ cold-stake spending-key export"
```

---

### Task 3: Raw P2PQCS cold-spend builder

**Files:**
- Modify: `vtorrent-wallet/src/tx_builder.rs`
- Test: `vtorrent-wallet/src/tx_builder.rs` (`#[cfg(test)]` module)

**Interfaces:**
- Consumes: `PqKeypair`, `P2pqcsSpendInput`, `output_script_for_address`, `Script`, `AuthWitness`, `Transaction`.
- Produces:
  ```rust
  pub struct P2pqcsSpendInput {
      pub txid: [u8; 32],
      pub vout: u32,
      pub value_satoshis: u64,
      pub script_pubkey: Vec<u8>,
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
  ) -> crate::error::Result<Transaction>;
  ```

- [ ] **Step 1: Write the failing raw-spend tests**

Append to the `tx_builder` test module:

```rust
fn pqcs_script_for(staking: &PqKeypair, spending: &PqKeypair, locktime: u32) -> Vec<u8> {
    vtorrent_script::standard::build_p2pqcs(
        &staking.address().hash,
        &spending.address().hash,
        locktime,
    )
    .unwrap()
    .as_bytes()
    .to_vec()
}

fn verify_p2pqcs_input(tx: &Transaction, input: &P2pqcsSpendInput, block_time: u32) {
    let env = ScriptEnv {
        tx_hash: tx.sighash(0, &input.script_pubkey),
        tx_lock_time: tx.lock_time,
        input_sequence: tx.inputs[0].sequence,
        block_time,
        auth: Arc::new(tx.auth.clone()),
        ..Default::default()
    };
    Engine::new(env)
        .execute(
            &Script::from_bytes(tx.inputs[0].script_sig.clone()).unwrap(),
            &Script::from_bytes(input.script_pubkey.clone()).unwrap(),
        )
        .expect("the cold spend must verify");
}

#[test]
fn p2pqcs_spend_signs_with_the_cold_key_and_verifies() {
    let hot = PqKeypair::from_seed([0x31; 32]);
    let cold = PqKeypair::from_seed([0x32; 32]);
    let (_, recipient) = random_wif();
    let (_, change) = random_wif();
    let locktime = 1_700_000_000u32;
    let script = pqcs_script_for(&hot, &cold, locktime);
    let input = P2pqcsSpendInput {
        txid: [0x11; 32],
        vout: 2,
        value_satoshis: 10_000_000,
        script_pubkey: script.clone(),
        redeem_script: None,
    };
    let tx = build_p2pqcs_spend(
        &input,
        &cold,
        &recipient,
        4_000_000,
        10_000,
        Some(&change),
        locktime,
    )
    .unwrap();
    assert_eq!(tx.version, 2);
    assert_eq!(tx.lock_time, locktime);
    assert_eq!(tx.inputs[0].sequence, 0xffff_fffe);
    assert_eq!(tx.auth[0].public_key, cold.public_key_bytes());
    assert_eq!(tx.outputs[0].value, 4_000_000);
    assert_eq!(tx.outputs[1].value, 10_000_000 - 4_000_000 - 10_000);
    assert_eq!(tx.inputs[0].script_sig, vec![0x00, 0x00]);
    verify_p2pqcs_input(&tx, &input, locktime);
}

#[test]
fn p2pqcs_spend_rejects_a_key_that_does_not_match_the_script() {
    let hot = PqKeypair::from_seed([0x41; 32]);
    let cold = PqKeypair::from_seed([0x42; 32]);
    let other = PqKeypair::from_seed([0x43; 32]);
    let (_, recipient) = random_wif();
    let input = P2pqcsSpendInput {
        txid: [0x22; 32],
        vout: 0,
        value_satoshis: 2_000_000,
        script_pubkey: pqcs_script_for(&hot, &cold, 0),
        redeem_script: None,
    };
    let error = build_p2pqcs_spend(&input, &other, &recipient, 1_000_000, 10_000, None, 0)
        .unwrap_err();
    assert!(error.to_string().contains("spending key"), "{error}");
}

#[test]
fn p2pqcs_spend_rejects_a_transaction_locktime_below_the_script() {
    let hot = PqKeypair::from_seed([0x51; 32]);
    let cold = PqKeypair::from_seed([0x52; 32]);
    let (_, recipient) = random_wif();
    let input = P2pqcsSpendInput {
        txid: [0x33; 32],
        vout: 0,
        value_satoshis: 2_000_000,
        script_pubkey: pqcs_script_for(&hot, &cold, 1_700_000_000),
        redeem_script: None,
    };
    let error = build_p2pqcs_spend(&input, &cold, &recipient, 1_000_000, 10_000, None, 0)
        .unwrap_err();
    assert!(error.to_string().contains("locktime"), "{error}");
}

#[test]
fn p2pqcs_spend_without_change_requires_an_exact_sum() {
    let hot = PqKeypair::from_seed([0x61; 32]);
    let cold = PqKeypair::from_seed([0x62; 32]);
    let (_, recipient) = random_wif();
    let input = P2pqcsSpendInput {
        txid: [0x44; 32],
        vout: 1,
        value_satoshis: 1_000_000,
        script_pubkey: pqcs_script_for(&hot, &cold, 0),
        redeem_script: None,
    };
    let exact =
        build_p2pqcs_spend(&input, &cold, &recipient, 990_000, 10_000, None, 0).unwrap();
    assert_eq!(exact.outputs.len(), 1);
    let error =
        build_p2pqcs_spend(&input, &cold, &recipient, 980_000, 10_000, None, 0).unwrap_err();
    assert!(error.to_string().contains("exact"), "{error}");
}

#[test]
fn p2pqcs_spend_pays_a_q_recipient_and_q_change() {
    let hot = PqKeypair::from_seed([0x71; 32]);
    let cold = PqKeypair::from_seed([0x72; 32]);
    let change_key = PqKeypair::from_seed([0x73; 32]);
    let recipient_key = PqKeypair::from_seed([0x74; 32]);
    let input = P2pqcsSpendInput {
        txid: [0x55; 32],
        vout: 0,
        value_satoshis: 10_000_000,
        script_pubkey: pqcs_script_for(&hot, &cold, 0),
        redeem_script: None,
    };
    let tx = build_p2pqcs_spend(
        &input,
        &cold,
        &recipient_key.address().encode(),
        4_000_000,
        10_000,
        Some(&change_key.address().encode()),
        0,
    )
    .unwrap();
    assert_eq!(
        tx.outputs[0].script_pubkey,
        vtorrent_script::build_p2pqh(&recipient_key.address().hash)
            .unwrap()
            .as_bytes()
    );
    assert_eq!(
        tx.outputs[1].script_pubkey,
        vtorrent_script::build_p2pqh(&change_key.address().hash)
            .unwrap()
            .as_bytes()
    );
}
```

- [ ] **Step 2: Run the tests to verify they fail**

Run: `TMPDIR=/tmp/opencode cargo test -p vtorrent-wallet --lib p2pqcs_spend`
Expected: compile error / missing `P2pqcsSpendInput` and `build_p2pqcs_spend`.

- [ ] **Step 3: Implement the raw builder**

In `vtorrent-wallet/src/tx_builder.rs`:

1. Add `P2pqcsSpendInput` next to `P2csSpendInput`.
2. Add a private helper `fn p2pqcs_spend_parts(input: &P2pqcsSpendInput) -> Result<([u8; 20], u32)>`:
   - parse `input.script_pubkey`;
   - raw `P2PQCS` -> return `(spending_hash, locktime)` and reject a supplied `redeem_script`;
   - `P2SH` -> require `redeem_script`, require `build_p2sh(&hash160(redeem))` to equal `input.script_pubkey`, classify the redeem script as `P2PQCS`, return its `(spending_hash, locktime)`;
   - anything else -> `WalletError::BuildError("input script is not a P2PQCS cold-stake script")`.
3. `build_p2pqcs_spend`:
   - get parts and require `hash160(spending_key.public_key_bytes()) == spending_hash`, error text containing `"spending key"`;
   - require `tx_lock_time >= locktime` when `locktime != 0`, error text containing `"locktime"`;
   - enforce dust on the amount and `MIN_ABSOLUTE_FEE_SATS` on the fee, same as `build_p2cs_spend`;
   - build outputs with `output_script_for_address` for recipient and change; keep the same exact-sum/dust change rules as `build_p2cs_spend`;
   - build `Transaction { version: 2, tx_type: TxType::Standard, inputs: [TxInput { script_sig: Vec::new(), sequence: 0xffff_fffe, .. }], outputs, lock_time: tx_lock_time, claim_*: None, auth: [AuthWitness { public_key, signature: Vec::new() }] }`;
   - sign `tx.sighash(0, &input.script_pubkey)` with `spending_key.sign_digest`;
   - set `script_sig` to `push_int(0)` + `push_opcode(0x00)`; no redeem push in this task.

- [ ] **Step 4: Run the tests to verify they pass**

Run: `TMPDIR=/tmp/opencode cargo test -p vtorrent-wallet --lib p2pqcs_spend`
Expected: all `p2pqcs_spend*` tests pass.

- [ ] **Step 5: Commit**

```bash
git add vtorrent-wallet/src/tx_builder.rs
git commit -m "feat(wallet): build raw P2PQCS cold spends"
```

---

### Task 4: P2SH-wrapped P2PQCS construction and spending

**Files:**
- Modify: `vtorrent-wallet/src/tx_builder.rs`
- Test: `vtorrent-wallet/src/tx_builder.rs` (`#[cfg(test)]` module)

**Interfaces:**
- Consumes: Task 3's `P2pqcsSpendInput`, `build_p2pqcs_spend`, `pqcs_script_for`, `verify_p2pqcs_input`.
- Produces:
  ```rust
  pub fn p2sh_p2pqcs_script_pubkey(redeem_script: &[u8]) -> crate::error::Result<Vec<u8>>;
  ```

- [ ] **Step 1: Write the failing P2SH tests**

Append to the `tx_builder` test module:

```rust
#[test]
fn p2sh_p2pqcs_script_pubkey_wraps_a_p2pqcs_redeem_script() {
    let hot = PqKeypair::from_seed([0x81; 32]);
    let cold = PqKeypair::from_seed([0x82; 32]);
    let redeem = pqcs_script_for(&hot, &cold, 0);
    let p2sh = p2sh_p2pqcs_script_pubkey(&redeem).unwrap();
    let script = Script::from_bytes(p2sh.clone()).unwrap();
    assert_eq!(vtorrent_script::classify_script(&script), vtorrent_script::ScriptType::P2SH);
    assert_eq!(
        vtorrent_core::crypto::hash160(&redeem),
        hash160_from_p2sh(&p2sh)
    );
}

#[test]
fn p2sh_p2pqcs_script_pubkey_rejects_a_non_p2pqcs_redeem_script() {
    let (_, address) = random_wif();
    let redeem = p2pkh_script_pubkey(&address).unwrap();
    assert!(p2sh_p2pqcs_script_pubkey(&redeem).is_err());
}

#[test]
fn p2sh_p2pqcs_spend_pushes_the_redeem_and_verifies() {
    let hot = PqKeypair::from_seed([0x91; 32]);
    let cold = PqKeypair::from_seed([0x92; 32]);
    let (_, recipient) = random_wif();
    let redeem = pqcs_script_for(&hot, &cold, 0);
    let p2sh = p2sh_p2pqcs_script_pubkey(&redeem).unwrap();
    let input = P2pqcsSpendInput {
        txid: [0x66; 32],
        vout: 0,
        value_satoshis: 10_000_000,
        script_pubkey: p2sh.clone(),
        redeem_script: Some(redeem.clone()),
    };
    let tx = build_p2pqcs_spend(&input, &cold, &recipient, 4_000_000, 10_000, None, 0).unwrap();
    let script_sig = Script::from_bytes(tx.inputs[0].script_sig.clone()).unwrap();
    let last_push = script_sig
        .iter()
        .filter_map(|item| match item {
            vtorrent_script::script::ScriptItem::PushData(data) => Some(data),
            _ => None,
        })
        .last()
        .unwrap();
    assert_eq!(last_push, redeem.as_slice());
    verify_p2pqcs_input(&tx, &input, 0);
}

#[test]
fn p2sh_p2pqcs_spend_rejects_a_redeem_that_does_not_match() {
    let hot = PqKeypair::from_seed([0xa1; 32]);
    let cold = PqKeypair::from_seed([0xa2; 32]);
    let other = PqKeypair::from_seed([0xa3; 32]);
    let (_, recipient) = random_wif();
    let redeem = pqcs_script_for(&hot, &cold, 0);
    let p2sh = p2sh_p2pqcs_script_pubkey(&redeem).unwrap();
    let wrong_redeem = pqcs_script_for(&hot, &other, 0);
    let input = P2pqcsSpendInput {
        txid: [0x77; 32],
        vout: 0,
        value_satoshis: 2_000_000,
        script_pubkey: p2sh,
        redeem_script: Some(wrong_redeem),
    };
    let error = build_p2pqcs_spend(&input, &cold, &recipient, 1_000_000, 10_000, None, 0)
        .unwrap_err();
    assert!(error.to_string().contains("redeem"), "{error}");
}
```

Add the small test helper beside `verify_p2pqcs_input`:

```rust
fn hash160_from_p2sh(script: &[u8]) -> [u8; 20] {
    // P2SH: OP_HASH160 <20 bytes> OP_EQUAL
    assert_eq!(script.len(), 23);
    assert_eq!(script[0], 0xa9);
    assert_eq!(script[22], 0x87);
    script[2..22].try_into().unwrap()
}
```

- [ ] **Step 2: Run the tests to verify they fail**

Run: `TMPDIR=/tmp/opencode cargo test -p vtorrent-wallet --lib p2sh_p2pqcs`
Expected: compile error / missing `p2sh_p2pqcs_script_pubkey`.

- [ ] **Step 3: Implement P2SH construction and extend the builder**

1. Add `p2sh_p2pqcs_script_pubkey(redeem_script: &[u8]) -> Result<Vec<u8>>`:
   - parse and classify the redeem script; reject anything that is not `P2PQCS` with an error containing `"P2PQCS"`;
   - `vtorrent_script::build_p2sh(&vtorrent_core::crypto::hash160(redeem_script))` and return its bytes.
2. In `build_p2pqcs_spend`, after pushing `push_int(0)` and `push_opcode(0x00)`, push `input.redeem_script` when present. A push failure is a `WalletError::BuildError`.
3. Keep signing over `input.script_pubkey`; do not switch to the redeem script.
4. `p2pqcs_spend_parts` already rejects a redeem script for a raw output and verifies the P2SH hash, so the builder test for a mismatched redeem should fail there with an error containing `"redeem"`.

- [ ] **Step 4: Run the tests to verify they pass**

Run: `TMPDIR=/tmp/opencode cargo test -p vtorrent-wallet --lib p2sh_p2pqcs`
Expected: all `p2sh_p2pqcs*` tests pass.

- [ ] **Step 5: Commit**

```bash
git add vtorrent-wallet/src/tx_builder.rs
git commit -m "feat(wallet): spend P2SH-wrapped P2PQCS outputs"
```

---

### Task 5: Documentation and full verification

**Files:**
- Modify: `docs/pq-cold-staking-design.md`
- Modify: `docs/pq-wallet-design.md`
- Modify: `docs/post-quantum-migration.md`

**Interfaces:**
- Consumes: all prior tasks.
- Produces: no code interface; documentation that matches the shipped wallet slice.

- [ ] **Step 1: Update the cold-stake design status and remaining work**

In `docs/pq-cold-staking-design.md`:

- Change the status to say the wallet key lifecycle and offline spend builder are implemented 2026-12-05; Tauri/UI, governance ownership, and SPV proofs remain.
- Add a short "Wallet slice" section naming `PqColdStakeKeys`, `pq_cold_stake_export`, `build_p2pqcs_spend`, and `p2sh_p2pqcs_script_pubkey`.
- Remove the two completed bullets from "Remaining" ("Wallet `PqColdStakeKeys` generation..." and "PQ cold-spend builder and P2SH-wrapped P2PQCS construction"). Keep the Tauri/UI, governance, and SPV bullets.

- [ ] **Step 2: Update the wallet design format and scope**

In `docs/pq-wallet-design.md`:

- Change every `format 3`/`v3` description that refers to the current format to `format 4`.
- State that format 4 adds `pq_cold_stake: Vec<PqColdStakeKeys>` and that v1/v2/v3 wallets migrate on load.
- Add one sentence: the hot staking seed lives in `pq_cold_stake`, not `pq_keys`, and the spending seed is only in the encrypted export.
- Keep the existing "Still ECDSA" list accurate; remove cold-stake wallet/UI from it only if the slice actually covers it (this slice does not cover UI).

- [ ] **Step 3: Update the migration status**

In `docs/post-quantum-migration.md`, in "What is true today":

- Replace the P2PQCS line's "Wallet export/import and UI are still pending" with a statement that wallet generation/storage, encrypted spending-seed export/restore, and offline raw/P2SH cold spends are implemented, while Tauri/UI, governance ownership, and SPV proofs remain pending.

- [ ] **Step 4: Run formatting**

Run: `cargo fmt --all -- --check`
Expected: no diff. If it reports a diff, run `cargo fmt --all` and commit the formatting with the task.

- [ ] **Step 5: Run clippy**

Run: `cargo clippy -p vtorrent-wallet --all-targets -- -D warnings`
Expected: clean.

- [ ] **Step 6: Run the wallet tests**

Run: `TMPDIR=/tmp/opencode cargo test -p vtorrent-wallet --lib`
Expected: all tests pass.

- [ ] **Step 7: Run the workspace library tests**

Run: `TMPDIR=/tmp/opencode cargo test --workspace --all-features --lib`
Expected: all tests pass. This is the slow run (~25 min); do not replace it with a per-crate run.

- [ ] **Step 8: Commit the documentation and any formatting fixes**

```bash
git add docs/pq-cold-staking-design.md docs/pq-wallet-design.md docs/post-quantum-migration.md
git commit -m "docs(pq): record the cold-stake wallet slice"
```

- [ ] **Step 9: Confirm no secret artifacts were added**

Run: `git status --short`
Expected: clean. Confirm no `*.wallet`, `*.key`, `*.dat`, or seed files are staged.

---

## Self-Review

- **Spec coverage:** Task 1 covers generation, format 4, storage, restore semantics, and the hot-key model. Task 2 covers the encrypted spending-seed export. Task 3 covers raw P2PQCS spending, locktime, dust, change, and Q recipients. Task 4 covers P2SH construction and spending. Task 5 covers documentation and the full test gate.
- **Step scan:** Every task starts with failing tests, then implementation, then a passing run and a commit. No step is a placeholder.
- **Type consistency:** `PqColdStakeKeys`, `P2pqcsSpendInput`, `build_p2pqcs_spend`, and `p2sh_p2pqcs_script_pubkey` are defined once and reused by later tasks. `staking_keypair()` is defined in Task 1 and asserted in Task 1 tests.
- **Review Focus:** Restore-without-hot-seed (Task 1), wrong spending seed (Task 1), locktime (Task 3), P2SH signing subscript (Task 3/4), Q recipients/change (Task 3), and v3 migration (Task 1) each have an explicit test.
- **Proportion:** The plan names signatures and test assertions; implementation bodies are left to the engineer except for the atomic export pattern and the exact scriptSig shape, which the spec fixes.
