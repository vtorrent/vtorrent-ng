# PQ cold-stake Tauri/UI implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Make ML-DSA cold staking usable from the desktop app: create, import, list, fund, delegate, and start an existing P2PQCS contract, with PQ as the default scheme and P2CS as a legacy toggle.

**Architecture:** Add parallel PQ Tauri commands beside the P2CS ones, a shared internal funder, an optional `staking_pq_seed` on `start_staking`, a wallet resolver that checks `pq_keys` then `pq_cold_stake`, and a scheme-aware Staking page. Existing P2CS commands, DTOs, and tests keep their behavior.

**Tech Stack:** Rust 2021, Tauri 2, `vtorrent-wallet`, `vtorrent-wallet-service`, React 18 + TypeScript + Vitest.

**Spec:** `docs/superpowers/specs/2026-12-06-pq-cold-stake-ui-design.md`

## Global Constraints

- PQ cold-stake actions are Tauri-only. Web mode returns “PQ cold staking requires the desktop app.”
- The spending seed never appears in a Tauri DTO. Only `spending_key_file` does.
- `staking_seed` is `Option<Zeroizing<String>>`: `Some` only for a record that can stake, `None` for a spend-only import.
- P2PQCS funding is the raw script, not a P2SH label. P2SH-wrapped P2PQCS is spendable but not stakeable.
- Existing P2CS commands, DTO fields, package kind, and UI tests must keep passing.
- Funding reuses the P2CS passphrase, 2FA, replay, ownership, mempool, and activity-journal rules.
- `start_staking` Q path: `staking_wif` absent; `staking_pq_seed` takes precedence over the wallet resolver; a supplied seed must reproduce the requested `Q…` address.
- `get_staking_status` counts a wallet-resolved `Q…` address as owned; only a pasted key sets `staking_key_imported`.
- `open_wallet` continues to stop staking. Only the `start_node` resume hook changes.
- Run backend tests with `TMPDIR=/tmp/opencode`. Run UI tests with `pnpm test` and `pnpm lint` in `vtorrent-ui`.
- No comments unless they explain a non-obvious decision; `///` docs on public items.

## Review Focus

- A `Q…` owner start must not regress to `owned=false` on the next status poll.
- A pasted PQ seed that does not reproduce the address must be rejected before the producer starts.
- An imported spending-key file must remain spend-only and must not expose or store a hot seed.
- Existing P2CS creation, funding, and start must behave exactly as before.
- A scheme toggle must reset scheme-specific form state so a PQ contract is never funded with ECDSA fields or vice versa.
- Funding from a `Q…` UTXO must produce a valid PQ-authored transaction and a correct change output.

---

### Task 1: Wallet resolver, label-aware restore, and PQ script payment

**Files:**
- Modify: `vtorrent-wallet/src/wallet.rs`
- Modify: `vtorrent-wallet-service/src/lib.rs`
- Test: both files’ `#[cfg(test)]` modules

**Interfaces:**
- Produces:
  ```rust
  impl Wallet {
      pub fn pq_staking_keypair_for_address(&self, address: &str) -> Option<PqKeypair>;
      pub fn restore_pq_cold_stake_from_export(
          &mut self,
          export: &crate::pq_cold_stake_export::PqSpendingKeyExport,
          label: Option<&str>,
      ) -> Result<()>;
  }

  pub fn build_payment_to_script_with_keys_and_pq(
      utxos: &[vtorrent_node::chain::Utxo],
      script_pubkey: Vec<u8>,
      change_address: &str,
      amount_satoshis: u64,
      fee_rate: u64,
      wifs: &[&str],
      pq_keys: Vec<PqKeypair>,
  ) -> Result<vtorrent_node::block::Transaction, vtorrent_wallet::error::WalletError>;
  ```

- [ ] **Step 1: Write the failing wallet tests**

Append to `vtorrent-wallet/src/wallet.rs` tests:

```rust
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
```

Update the existing `export_load_and_restore_produces_a_spend_only_record` call to pass `None` as the second argument.

- [ ] **Step 2: Write the failing service test**

Append to `vtorrent-wallet-service/src/lib.rs` tests:

```rust
#[test]
fn build_payment_to_script_with_keys_and_pq_spends_a_q_utxo() {
    use vtorrent_pq::PqKeypair;

    let key = PqKeypair::from_seed([0x21; 32]);
    let other = PqKeypair::from_seed([0x22; 32]);
    let change = "VQ2BZDB3MzX5CEKVCoFJpzqw4eisdEMJHh";
    let recipient = vtorrent_script::standard::build_p2pqcs(
        &key.address().hash,
        &other.address().hash,
        0,
    )
    .unwrap();
    let utxo = Utxo {
        txid: [0x31; 32],
        vout: 0,
        value: 10_000_000,
        script_pubkey: vtorrent_script::build_p2pqh(&key.address().hash)
            .unwrap()
            .as_bytes()
            .to_vec(),
        height: 1,
        timestamp: 0,
    };
    let tx = build_payment_to_script_with_keys_and_pq(
        &[utxo],
        recipient.as_bytes().to_vec(),
        change,
        4_000_000,
        10,
        &[],
        vec![key.clone()],
    )
    .unwrap();
    assert_eq!(tx.inputs.len(), 1);
    assert_eq!(tx.auth[0].public_key, key.public_key_bytes());
    assert!(tx
        .outputs
        .iter()
        .any(|output| output.value == 4_000_000
            && output.script_pubkey == recipient.as_bytes()));
}
```

- [ ] **Step 3: Run the tests to verify they fail**

Run: `TMPDIR=/tmp/opencode cargo test -p vtorrent-wallet -p vtorrent-wallet-service pq_staking_keypair build_payment_to_script_with_keys_and_pq`
Expected: compile errors / missing methods.

- [ ] **Step 4: Implement the wallet and service functions**

Wallet:

1. Add `pq_staking_keypair_for_address`:
   ```rust
   self.pq_keypair_for_address(address).or_else(|| {
       self.data
           .pq_cold_stake
           .iter()
           .find(|keys| keys.staking_address == address)
           .and_then(PqColdStakeKeys::staking_keypair)
   })
   ```
2. Change `restore_pq_cold_stake_from_export` to take `label: Option<&str>` and set `label: label.map(str::to_string)` on the reconstructed `PqColdStakeKeys`.

Service: add `build_payment_to_script_with_keys_and_pq` beside `build_payment_to_script_with_keys`, using `.recipient_script(...)`, `.sign_with_wif(...)` for each WIF, and `.sign_with_pq_key(...)` for each PQ key.

- [ ] **Step 5: Run the tests to verify they pass**

Run: `TMPDIR=/tmp/opencode cargo test -p vtorrent-wallet -p vtorrent-wallet-service`
Expected: all wallet and wallet-service tests pass.

- [ ] **Step 6: Commit**

```bash
git add vtorrent-wallet/src/wallet.rs vtorrent-wallet-service/src/lib.rs
git commit -m "feat(wallet): resolve PQ staking keys and fund scripts from Q UTXOs"
```

---

### Task 2: Tauri create/import/list PQ cold-stake commands

**Files:**
- Modify: `vtorrent-tauri/src/commands/wallet.rs`
- Modify: `vtorrent-tauri/src/main.rs`
- Test: `vtorrent-tauri/src/commands/wallet/tests.rs`

**Interfaces:**
- Consumes: Task 1’s `restore_pq_cold_stake_from_export(export, label)`.
- Produces:
  ```rust
  #[derive(Debug, serde::Serialize)]
  pub struct PqColdStakeKeys {
      pub script_pubkey: String,
      pub script_hash: String,
      pub staking_seed: Option<zeroize::Zeroizing<String>>,
      pub spending_key_file: Option<String>,
      pub staking_address: String,
      pub spending_address: String,
      pub locktime: u32,
      pub label: Option<String>,
      pub created_at: u64,
  }

  pub async fn create_pq_cold_stake(...) -> Result<PqColdStakeKeys>;
  pub async fn import_pq_cold_stake(...) -> Result<PqColdStakeKeys>;
  pub async fn get_pq_cold_stake_contracts(...) -> Result<Vec<PqColdStakeKeys>>;
  ```

- [ ] **Step 1: Write the failing command tests**

Append to `vtorrent-tauri/src/commands/wallet/tests.rs`:

```rust
#[tokio::test]
async fn create_pq_cold_stake_exports_and_records_the_script() {
    let app = tauri::test::mock_builder()
        .invoke_handler(tauri::generate_handler![create_pq_cold_stake])
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let dir = unique_wallet_dir("pq-cold-create");
    std::fs::create_dir_all(&dir).unwrap();
    let wallet_path = dir.join("wallet.vtr");
    *state.wallet_path.lock().unwrap() = Some(wallet_path.clone());
    let wallet = Wallet::create("pw").unwrap();
    *state.wallet.lock().unwrap() = Some(wallet);

    let keys = create_pq_cold_stake(
        state.clone(),
        0,
        Some("cold".into()),
        "spending-pass".into(),
        None,
    )
    .await
    .unwrap();

    assert!(keys.staking_address.starts_with('Q'));
    assert!(keys.spending_address.starts_with('Q'));
    assert!(keys.staking_seed.as_ref().is_some_and(|seed| !seed.is_empty()));
    assert!(keys.spending_key_file.is_some());
    let script = hex::decode(&keys.script_pubkey).unwrap();
    let export = vtorrent_wallet::pq_cold_stake_export::load_pq_spending_key(
        std::path::Path::new(keys.spending_key_file.as_ref().unwrap()),
        "spending-pass",
    )
    .unwrap();
    assert_eq!(export.spending_address, keys.spending_address);
    let wallet = state.wallet.lock().unwrap();
    let wallet = wallet.as_ref().unwrap();
    assert!(wallet.has_pq_cold_stake_script(&script));
    assert!(vtorrent_wallet::cold_stake_registry::contains(
        &wallet_path,
        &keys.script_hash
    ));
    assert!(state.cold_stake_scripts.lock().unwrap().contains(&script));
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn import_pq_cold_stake_is_spend_only_and_preserves_the_label() {
    let dir = unique_wallet_dir("pq-cold-import");
    std::fs::create_dir_all(&dir).unwrap();
    let wallet_path = dir.join("wallet.vtr");
    let path = dir.join("spending-key");
    let keys = vtorrent_wallet::wallet::generate_pq_cold_stake_keys(0, None).unwrap();
    vtorrent_wallet::pq_cold_stake_export::export_pq_spending_key(
        &path,
        keys.spending_seed.as_str(),
        &keys.spending_address,
        &keys.staking_address,
        keys.locktime,
        "spending-pass",
    )
    .unwrap();

    let app = tauri::test::mock_builder()
        .invoke_handler(tauri::generate_handler![import_pq_cold_stake])
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    *state.wallet_path.lock().unwrap() = Some(wallet_path.clone());
    *state.wallet.lock().unwrap() = Some(Wallet::create("pw").unwrap());

    let imported = import_pq_cold_stake(
        state.clone(),
        path.display().to_string(),
        "spending-pass".into(),
        Some("Imported".into()),
    )
    .await
    .unwrap();
    assert!(imported.staking_seed.is_none());
    assert_eq!(imported.label.as_deref(), Some("Imported"));
    let wallet = state.wallet.lock().unwrap();
    let wallet = wallet.as_ref().unwrap();
    assert_eq!(wallet.pq_cold_stake_keys().len(), 1);
    assert!(wallet.pq_cold_stake_keys()[0].staking_seed.is_empty());
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn get_pq_cold_stake_contracts_lists_owner_and_spend_only_records() {
    let app = tauri::test::mock_builder()
        .invoke_handler(tauri::generate_handler![get_pq_cold_stake_contracts])
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let mut wallet = Wallet::create("pw").unwrap();
    let owner = wallet.generate_pq_cold_stake_keys(0, Some("owner")).unwrap();
    wallet.record_pq_cold_stake(&owner);
    let mut imported = wallet.generate_pq_cold_stake_keys(0, Some("imported")).unwrap();
    let spending = imported.spending_seed.to_string();
    imported.staking_seed = zeroize::Zeroizing::new(String::new());
    wallet.restore_pq_cold_stake(imported, &spending).unwrap();
    *state.wallet.lock().unwrap() = Some(wallet);

    let contracts = get_pq_cold_stake_contracts(state.clone()).await.unwrap();
    assert_eq!(contracts.len(), 2);
    assert!(contracts.iter().any(|c| c.label.as_deref() == Some("owner")
        && c.staking_seed.as_ref().is_some_and(|seed| !seed.is_empty())));
    assert!(contracts.iter().any(|c| c.label.as_deref() == Some("imported")
        && c.staking_seed.is_none()));
}
```

- [ ] **Step 2: Run the tests to verify they fail**

Run: `TMPDIR=/tmp/opencode cargo test -p vtorrent-tauri pq_cold_stake`
Expected: compile errors / missing commands.

- [ ] **Step 3: Implement the commands and register them**

In `vtorrent-tauri/src/commands/wallet.rs`:

1. Add the `PqColdStakeKeys` DTO. The wallet type is referenced as `vtorrent_wallet::wallet::PqColdStakeKeys`.
2. `create_pq_cold_stake` mirrors `create_cold_stake`:
   - max locktime `2_100_000_000`;
   - generate with `wallet.generate_pq_cold_stake_keys(locktime, label.as_deref())`;
   - default export path `wallet_path.with_extension(format!("{}.pq-spending-key", keys.spending_address))`;
   - export, load, and require `seed`, `spending_address`, `staking_address`, and `locktime` to round-trip; remove the file on failure;
   - script hash = `hex::encode(hash160(&keys.script_pubkey))`;
   - `cold_stake_registry::add`, `wallet.record_pq_cold_stake(&keys)`, `persist_wallet`;
   - insert the script into `state.cold_stake_scripts`;
   - return `staking_seed: Some(keys.staking_seed.clone())`, `spending_key_file: Some(path)`.
3. `import_pq_cold_stake`:
   - load the export;
   - `wallet.restore_pq_cold_stake_from_export(&export, label.as_deref())`;
   - find the stored record by `spending_address`, register its script hash, persist, insert into `cold_stake_scripts`;
   - return `staking_seed` from the stored record (`Some` only if non-empty), `spending_key_file: Some(path)`.
4. `get_pq_cold_stake_contracts` maps `wallet.pq_cold_stake_keys()` to the DTO with `spending_key_file: None`, `staking_seed` `Some` only for a non-empty hot seed.
5. Register all three commands in `vtorrent-tauri/src/main.rs` next to `create_cold_stake`.

- [ ] **Step 4: Run the tests to verify they pass**

Run: `TMPDIR=/tmp/opencode cargo test -p vtorrent-tauri pq_cold_stake`
Expected: all `pq_cold_stake*` tests pass.

- [ ] **Step 5: Commit**

```bash
git add vtorrent-tauri/src/commands/wallet.rs vtorrent-tauri/src/commands/wallet/tests.rs vtorrent-tauri/src/main.rs
git commit -m "feat(tauri): add PQ cold-stake create, import, and listing"
```

---

### Task 3: PQ cold-stake funding from V and Q UTXOs

**Files:**
- Modify: `vtorrent-tauri/src/commands/wallet.rs`
- Test: `vtorrent-tauri/src/commands/wallet/tests.rs`

**Interfaces:**
- Consumes: Task 1’s `build_payment_to_script_with_keys_and_pq`, Task 2’s listing/records.
- Produces: `pub async fn fund_pq_cold_stake(...) -> Result<String>`.

- [ ] **Step 1: Write the failing funding test**

Add a test in `vtorrent-tauri/src/commands/wallet/tests.rs` based on `fund_cold_stake_builds_a_p2cs_output`:

```rust
#[tokio::test]
async fn fund_pq_cold_stake_builds_a_p2pqcs_output_from_a_q_utxo() {
    // Same mock app, chain, mempool, and NodeHandle setup as
    // fund_cold_stake_builds_a_p2cs_output, but fund the wallet with a P2PQH
    // output owned by the wallet's first Q key instead of a P2PKH output.
    // Then:
    let keys = create_pq_cold_stake(
        state.clone(),
        0,
        None,
        "spending-pass".into(),
        None,
    )
    .await
    .unwrap();
    let txid = fund_pq_cold_stake(
        state.clone(),
        keys.script_pubkey.clone(),
        COIN,
        "pw".into(),
        None,
    )
    .await
    .unwrap();
    let node = state.node.lock().await;
    let handle = node.as_ref().unwrap();
    let mempool = handle.rpc_state.mempool.lock().await;
    let txid_bytes: [u8; 32] = hex::decode(&txid).unwrap().try_into().unwrap();
    let tx = mempool.get_transaction(&txid_bytes).unwrap().clone();
    let script = hex::decode(&keys.script_pubkey).unwrap();
    assert!(tx.outputs.iter().any(|output| output.value == COIN
        && output.script_pubkey == script));
    assert!(!tx.auth.is_empty(), "the Q input must carry an ML-DSA witness");
}
```

Also add:

```rust
#[tokio::test]
async fn fund_pq_cold_stake_rejects_a_foreign_script() {
    // Build a state with a node handle and a wallet, create a PQ contract in a
    // foreign wallet, and assert fund_pq_cold_stake returns InvalidInput and
    // nothing is submitted.
}

#[tokio::test]
async fn fund_pq_cold_stake_requires_the_wallet_passphrase() {
    // Create a local PQ contract, then assert fund_pq_cold_stake with a wrong
    // passphrase is Unauthorized and the mempool stays empty.
}
```

- [ ] **Step 2: Run the tests to verify they fail**

Run: `TMPDIR=/tmp/opencode cargo test -p vtorrent-tauri fund_pq_cold_stake`
Expected: compile errors / missing command.

- [ ] **Step 3: Implement the shared funder and the PQ command**

In `vtorrent-tauri/src/commands/wallet.rs`:

1. Extract the body of `fund_cold_stake` after script validation into a private
   `async fn fund_script(
       state: &AppState,
       script: Vec<u8>,
       amount_satoshis: u64,
       wifs: Vec<zeroize::Zeroizing<String>>,
       pq_keys: Vec<vtorrent_pq::PqKeypair>,
       addresses: Vec<String>,
       pq_scripts: Vec<Vec<u8>>,
       change_address: String,
   ) -> Result<String>`
   covering node handle lookup, UTXO collection with the mempool-spend filter,
   fee rate, `build_payment_to_script_with_keys_and_pq`, mempool admission,
   `tx_submit`, activity journal, and the returned txid.
2. `fund_cold_stake` keeps its validation and passphrase/2FA block, then calls
   `fund_script` with the existing V-only data and empty `pq_keys`/`pq_scripts`.
3. `fund_pq_cold_stake`:
   - decode and classify the script; require `P2PQCS` and the locktime ceiling;
   - verify passphrase and 2FA with the same rules as `fund_cold_stake`;
   - require the script in `cold_stake_registry`, `state.cold_stake_scripts`, or
     `wallet.has_pq_cold_stake_script`;
   - collect `wallet.addresses()` and `wallet.pq_addresses()` scripts, all WIFs,
     and `wallet.pq_keypairs()`;
   - use `wallet.default_address()` as the change address;
   - call `fund_script`.
4. Register `fund_pq_cold_stake` in `main.rs`.

- [ ] **Step 4: Run the tests to verify they pass**

Run: `TMPDIR=/tmp/opencode cargo test -p vtorrent-tauri fund_cold_stake fund_pq_cold_stake`
Expected: both the existing P2CS funding tests and the new PQ funding tests pass.

- [ ] **Step 5: Commit**

```bash
git add vtorrent-tauri/src/commands/wallet.rs vtorrent-tauri/src/commands/wallet/tests.rs vtorrent-tauri/src/main.rs
git commit -m "feat(tauri): fund PQ cold-stake scripts from V and Q UTXOs"
```

---

### Task 4: Staking seed, owned status, and node-start resume

**Files:**
- Modify: `vtorrent-tauri/src/commands/staking.rs`
- Modify: `vtorrent-tauri/src/commands/node.rs`
- Test: `vtorrent-tauri/src/commands/staking.rs` (new test module)

**Interfaces:**
- Consumes: Task 1’s `Wallet::pq_staking_keypair_for_address`.
- Produces:
  ```rust
  pub async fn start_staking(
      state: State<'_, AppState>,
      address: String,
      staking_wif: Option<String>,
      staking_pq_seed: Option<String>,
  ) -> Result<StakingStatusResult>;
  ```

- [ ] **Step 1: Write the failing staking tests**

Add a test module at the bottom of `vtorrent-tauri/src/commands/staking.rs`:

```rust
#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use vtorrent_node::chain::Chain;
    use vtorrent_node::mempool::Mempool;
    use vtorrent_node::staking::StakingCommand;
    use vtorrent_rpc::state::AppState as RpcAppState;
    use vtorrent_wallet::wallet::Wallet;

    // Each test builds the mock app and the NodeHandle the same way
    // fund_cold_stake_builds_a_p2cs_output does: `Chain::new_regtest()`, an
    // empty `Mempool`, `RpcAppState::new_with_shared`, `wallet_unlock_expiry =
    // Some(0)`, and a `tokio::sync::mpsc` staking control channel. Keep the
    // `App` alive for the duration of the test; call `app.state::<AppState>()`
    // directly instead of returning a `State` with a fabricated lifetime.

    #[tokio::test]
    async fn start_staking_accepts_a_matching_pq_package_seed() {
        // Create a wallet with one cold-stake record. Call start_staking with
        // `Some(record.staking_seed)` and assert the receiver gets
        // StakingCommand::Start with the matching PqKeypair.
    }

    #[tokio::test]
    async fn start_staking_rejects_a_mismatched_pq_package_seed() {
        // Call start_staking with a different 32-byte seed and assert
        // InvalidInput; no command is sent.
    }

    #[tokio::test]
    async fn start_staking_resolves_an_owner_record_from_the_wallet() {
        // Call start_staking with `staking_pq_seed: None` for the record's
        // staking_address and assert the command carries the stored key.
    }

    #[tokio::test]
    async fn get_staking_status_marks_a_wallet_resolved_pq_address_owned() {
        // Set the rpc staking address to the cold-stake hot address, leave
        // wallet_change_address as the default V address, and assert owned=true.
    }
}
```

The test helper must mirror `fund_cold_stake_builds_a_p2cs_output`’s `NodeHandle` setup; it may use `Chain::new_regtest()` and an empty mempool.

- [ ] **Step 2: Run the tests to verify they fail**

Run: `TMPDIR=/tmp/opencode cargo test -p vtorrent-tauri staking`
Expected: compile errors / wrong `start_staking` arity.

- [ ] **Step 3: Implement the staking changes**

In `staking.rs`:

1. Add `staking_pq_seed: Option<String>` to `start_staking`.
2. Make `imported` mutable. In the `Q…` branch:
   - reject `staking_wif`;
   - if `staking_pq_seed` is `Some`, decode with `hex::decode`, require 32
     bytes, build `PqKeypair::from_seed`, require
     `key.address().encode() == address`, set `pq_key = Some(key)`,
     `imported = true`, `selected_owned = true`;
   - otherwise `pq_key = wallet.pq_staking_keypair_for_address(&address)` and
     `selected_owned = pq_key.is_some()`;
   - error text stays “PQ staking address is not owned by this wallet…”.
3. In `get_staking_status`, compute:
   ```rust
   let wallet_owns_pq = staking_address.as_deref().is_some_and(|address| {
       address.starts_with('Q')
           && state
               .wallet
               .lock()
               .ok()
               .and_then(|guard| {
                   guard
                       .as_ref()
                       .and_then(|wallet| wallet.pq_staking_keypair_for_address(address))
               })
               .is_some()
   });
   let owned = wallet_owns_pq
       || staking_address
           .as_deref()
           .is_some_and(|address| wallet_address.as_deref() == Some(address))
       || imported;
   ```
4. In `node.rs::resume_pq_staking`, replace `wallet.pq_keypair_for_address(&address)` with `wallet.pq_staking_keypair_for_address(&address)`.
5. Update the `start_staking` registration/callers for the new argument. The UI hook is Task 5; the backend tests use the new signature.

- [ ] **Step 4: Run the tests to verify they pass**

Run: `TMPDIR=/tmp/opencode cargo test -p vtorrent-tauri staking`
Expected: all staking tests pass.

- [ ] **Step 5: Commit**

```bash
git add vtorrent-tauri/src/commands/staking.rs vtorrent-tauri/src/commands/node.rs
git commit -m "feat(tauri): start and resume staking from PQ cold-stake keys"
```

---

### Task 5: UI hooks and types

**Files:**
- Modify: `vtorrent-ui/src/hooks/useNode.tsx`
- Test: covered by Task 6’s StakingPage tests

**Interfaces:**
- Produces:
  ```ts
  export interface PqColdStakeKeys {
    scriptPubkey: string
    scriptHash: string
    stakingSeed?: string
    spendingKeyFile?: string
    stakingAddress: string
    spendingAddress: string
    locktime: number
    label?: string
    createdAt: number
  }
  export function createPqColdStake(locktime?: number, spendingKeyPassphrase?: string, label?: string, exportPath?: string): Promise<PqColdStakeKeys>
  export function importPqColdStake(spendingKeyPath: string, spendingKeyPassphrase: string, label?: string): Promise<PqColdStakeKeys>
  export function getPqColdStakeContracts(): Promise<PqColdStakeKeys[]>
  export function fundPqColdStake(scriptPubkey: string, amountSatoshis: number, passphrase?: string, otpCode?: string): Promise<string>
  export function startStaking(address: string, stakingWif?: string, stakingPqSeed?: string): Promise<{ owned?: boolean; warning?: string | null } | void>
  ```

- [ ] **Step 1: Add the types and functions**

In `useNode.tsx`:

- Add `PqColdStakeKeys` beside `ColdStakeKeys`.
- `createPqColdStake` calls `tauriInvoke('create_pq_cold_stake', { locktime, spendingKeyPassphrase, label: label ?? null, exportPath: exportPath ?? null })`; if `!isTauri()` throw `new Error('PQ cold staking requires the desktop app')`.
- `importPqColdStake` calls `import_pq_cold_stake` with `spendingKeyPath`, `spendingKeyPassphrase`, `label`.
- `getPqColdStakeContracts` calls `get_pq_cold_stake_contracts`.
- `fundPqColdStake` mirrors `fundColdStake` with `fund_pq_cold_stake`.
- Extend `startStaking(address, stakingWif?, stakingPqSeed?)`:
  - Tauri body includes `stakingPqSeed: stakingPqSeed ?? null`;
  - web mode throws the desktop-only error when `stakingPqSeed` is present; otherwise keeps the existing RPC call.

- [ ] **Step 2: Type-check**

Run: `cd vtorrent-ui && pnpm exec tsc --noEmit`
Expected: no errors.

- [ ] **Step 3: Commit**

```bash
git add vtorrent-ui/src/hooks/useNode.tsx
git commit -m "feat(ui): add PQ cold-stake hooks and staking seed argument"
```

---

### Task 6: Staking page scheme toggle, owner flow, and delegate flow

**Files:**
- Modify: `vtorrent-ui/src/pages/StakingPage.tsx`
- Test: `vtorrent-ui/src/pages/StakingPage.test.tsx`

**Interfaces:**
- Consumes: Task 5’s functions/types.
- Produces: PQ default panel, ECDSA toggle, import form, existing-contracts list, PQ package delegate.

- [ ] **Step 1: Update the test harness and add failing UI tests**

In `StakingPage.test.tsx`:

- Add mocks for `createPqColdStake`, `importPqColdStake`, `getPqColdStakeContracts`, `fundPqColdStake`, and `startStaking`.
- Add `pqKeys` fixture:
  ```ts
  const pqKeys: PqColdStakeKeys = {
    scriptPubkey: '63' + 'ef'.repeat(59),
    scriptHash: '12'.repeat(20),
    stakingSeed: 'ab'.repeat(32),
    spendingKeyFile: '/tmp/wallet.pq-spending-key',
    stakingAddress: 'QStakingAddress',
    spendingAddress: 'QSpendingAddress',
    locktime: 0,
    label: 'Delegated',
    createdAt: 1,
  }
  ```
- Keep the existing P2CS tests but click the legacy toggle before generating:
  ```ts
  fireEvent.click(screen.getByTestId('cold-stake-scheme-ecdsa'))
  ```
- Add:
  ```ts
  it('defaults to post-quantum and shows a package without a spending seed', async () => {
    backend.desktop.mockReturnValue(true)
    render(<StakingPage />)
    fireEvent.change(screen.getByPlaceholderText('Export passphrase for the spending-key file (min 8 characters)'), { target: { value: 'test-passphrase' } })
    fireEvent.click(screen.getByRole('button', { name: 'Generate key pair' }))
    await screen.findByText(pqKeys.scriptPubkey)
    expect(backend.createPq).toHaveBeenCalledWith(0, 'test-passphrase', undefined, undefined)
    expect(screen.getByTestId('cold-stake-pq-package').textContent).toContain(pqKeys.stakingSeed)
    expect(screen.getByTestId('cold-stake-pq-package').textContent).not.toContain('spendingSeed')
  })

  it('funds a PQ contract only after the spending file is acknowledged', async () => {
    backend.desktop.mockReturnValue(true)
    render(<StakingPage />)
    await generatePq()
    fireEvent.change(screen.getByPlaceholderText('Amount (VTR)'), { target: { value: '1' } })
    fireEvent.click(screen.getByRole('button', { name: 'Fund cold stake' }))
    expect(backend.fundPq).not.toHaveBeenCalled()
    fireEvent.click(screen.getByTestId('cold-stake-saved-spending'))
    fireEvent.click(screen.getByRole('button', { name: 'Fund cold stake' }))
    await waitFor(() => expect(backend.fundPq).toHaveBeenCalledWith(pqKeys.scriptPubkey, 100_000_000, '', undefined))
  })

  it('imports a PQ spending-key file', async () => {
    backend.desktop.mockReturnValue(true)
    backend.importPq.mockResolvedValue({ ...pqKeys, stakingSeed: undefined })
    render(<StakingPage />)
    fireEvent.change(screen.getByLabelText('Spending-key file'), { target: { value: '/tmp/key' } })
    fireEvent.change(screen.getByLabelText('File passphrase'), { target: { value: 'file-pass' } })
    fireEvent.click(screen.getByRole('button', { name: 'Import spending key' }))
    await waitFor(() => expect(backend.importPq).toHaveBeenCalledWith('/tmp/key', 'file-pass', undefined))
    expect(await screen.findByText(pqKeys.scriptPubkey)).toBeInTheDocument()
  })

  it('starts staking from a stored PQ contract without a seed', async () => {
    backend.desktop.mockReturnValue(true)
    backend.contracts.mockResolvedValue([pqKeys])
    render(<StakingPage />)
    await screen.findByText(pqKeys.scriptPubkey)
    fireEvent.click(screen.getByRole('button', { name: 'Start staking' }))
    await waitFor(() => expect(backend.start).toHaveBeenCalledWith(pqKeys.stakingAddress))
  })

  it('parses a PQ delegate package and passes the seed', async () => {
    backend.desktop.mockReturnValue(true)
    render(<StakingPage />)
    fireEvent.click(screen.getByRole('button', { name: 'Run a staking node' }))
    fireEvent.change(screen.getByTestId('cold-stake-delegate-package'), {
      target: { value: JSON.stringify({ kind: 'vtorrent-cold-stake-pq-staking', staking_address: pqKeys.stakingAddress, staking_seed: pqKeys.stakingSeed }) },
    })
    fireEvent.click(screen.getByRole('button', { name: 'Start staking with this key' }))
    await waitFor(() => expect(backend.start).toHaveBeenCalledWith(pqKeys.stakingAddress, undefined, pqKeys.stakingSeed))
  })
  ```

- [ ] **Step 2: Run the tests to verify they fail**

Run: `cd vtorrent-ui && pnpm test -- StakingPage.test.tsx`
Expected: missing functions / duplicate test failures.

- [ ] **Step 3: Implement the scheme-aware panel**

In `StakingPage.tsx`:

1. Import the new hook functions/types.
2. Add `const [scheme, setScheme] = useState<'pq' | 'ecdsa'>('pq')` and reset `keys`/`pqKeys`/`txid`/`savedSpending` when the scheme changes.
3. Add scheme toggle buttons with `data-testid="cold-stake-scheme-pq"` and `"cold-stake-scheme-ecdsa"`; PQ is selected by default.
4. `generate` branches on the scheme and calls `createPqColdStake(0, coldStakePassphrase, label?, undefined)` or the existing `createColdStake`.
5. PQ result block:
   - script, hash, hot/cold addresses, export path;
   - `data-testid="cold-stake-pq-package"` containing the JSON package with `kind: "vtorrent-cold-stake-pq-staking"`;
   - the existing saved-offline checkbox and amount/passphrase/OTP inputs;
   - fund calls `fundPqColdStake`.
6. Import form with labels `Spending-key file`, `File passphrase`, and an optional label; calls `importPqColdStake`; renders the returned contract.
7. Existing contracts:
   - `useEffect(() => { getPqColdStakeContracts().then(setContracts) }, [])`;
   - list each contract with its label/address/script;
   - “Start staking” calls `startStaking(contract.stakingAddress)`;
   - “Fund” selects the contract script for the fund form;
   - “Show package” is rendered only when `stakingSeed` is present.
8. Delegate tab branches on `parsed.kind`: the PQ kind uses `startStaking(address, undefined, seed)`; the ECDSA kind keeps `startStaking(address, wif)`.
9. In web mode, show “PQ cold staking requires the desktop app” and disable PQ generate/import/fund/start controls.

- [ ] **Step 4: Run the tests to verify they pass**

Run: `cd vtorrent-ui && pnpm test -- StakingPage.test.tsx`
Expected: all StakingPage tests pass.

- [ ] **Step 5: Commit**

```bash
git add vtorrent-ui/src/pages/StakingPage.tsx vtorrent-ui/src/pages/StakingPage.test.tsx
git commit -m "feat(ui): add the PQ cold-stake owner and delegate flow"
```

---

### Task 7: Documentation and full verification

**Files:**
- Modify: `docs/pq-cold-staking-design.md`
- Modify: `docs/pq-wallet-design.md`
- Modify: `docs/mainnet-readiness.md`
- Modify: `docs/post-quantum-migration.md`

- [ ] **Step 1: Update the PQ cold-stake design status**

In `docs/pq-cold-staking-design.md`:

- Change the status to say the Tauri/UI create/import/list/fund/delegate flow is implemented 2026-12-06; governance ownership and SPV proofs remain.
- Add a short “Desktop flow” section naming the commands and the PQ/legacy toggle.
- Remove the Tauri/UI bullet from “Remaining”; keep governance and SPV.

- [ ] **Step 2: Update wallet, readiness, and migration docs**

- `docs/pq-wallet-design.md`: update the still-ECDSA list so cold-stake Tauri/UI is no longer listed as pending; keep the RPC hot wallet, P2PKH/P2CS staking, HTLC/swap VTR legs, legacy claims, DEX/torrent, and message signing.
- `docs/mainnet-readiness.md`: change “format v3” to “format v4” and replace “cold-stake wallet/UI plus swap legs are still pending” with “swap legs and governance/SPV cold-stake work remain”.
- `docs/post-quantum-migration.md`: update “What is true today” to say the desktop cold-stake create/import/list/fund/delegate flow is implemented; governance ownership and SPV proofs remain.

- [ ] **Step 3: Format and lint**

Run:
```bash
cargo fmt --all
cargo fmt --all -- --check
cargo clippy -p vtorrent-wallet -p vtorrent-wallet-service -p vtorrent-tauri --all-targets -- -D warnings
```
Expected: clean. Fix formatting with `cargo fmt --all`.

- [ ] **Step 4: Run backend tests**

Run: `TMPDIR=/tmp/opencode cargo test -p vtorrent-wallet -p vtorrent-wallet-service -p vtorrent-tauri`
Expected: all pass.

- [ ] **Step 5: Run UI tests and lint**

Run:
```bash
cd vtorrent-ui && pnpm test && pnpm lint
```
Expected: all Vitest suites pass and ESLint is clean.

- [ ] **Step 6: Run the workspace library and full tests**

Run: `TMPDIR=/tmp/opencode cargo test --workspace --all-features --lib`
Expected: all pass. Then run `TMPDIR=/tmp/opencode cargo test --workspace --all-features`; expected: all pass. Capture the exit status, not just the tail.

- [ ] **Step 7: Commit**

```bash
git add docs/pq-cold-staking-design.md docs/pq-wallet-design.md docs/mainnet-readiness.md docs/post-quantum-migration.md
git commit -m "docs(pq): record the cold-stake desktop flow"
```

- [ ] **Step 8: Confirm no secret artifacts were added**

Run: `git status --short`
Expected: clean. Confirm no `*.wallet`, `*.key`, `*.dat`, or spending-key files are staged.

---

## Self-Review

- **Spec coverage:** Task 1 adds the resolver, label-aware restore, and PQ script payment. Task 2 adds create/import/list. Task 3 adds funding from V/Q. Task 4 adds the seed argument, owned status, and node-start resume. Task 5 adds the hooks. Task 6 adds the PQ default panel, import form, existing-contracts list, delegate package, and legacy toggle. Task 7 covers docs and the full gates.
- **Step scan:** Each task starts with failing tests, then implementation, then a passing run and commit. No placeholder steps; the funding test steps name the exact assertions even where they reuse the existing mock chain setup.
- **Type consistency:** `PqColdStakeKeys`, `createPqColdStake`, `importPqColdStake`, `getPqColdStakeContracts`, `fundPqColdStake`, and `startStaking(address, wif, seed)` are defined once and reused. The DTO’s optional fields match the backend `Option` types.
- **Review Focus:** owned status (Task 4), mismatched seed (Task 4), spend-only import (Tasks 1/2), P2CS regression (Tasks 2/3/6), scheme reset (Task 6), and Q UTXO funding (Tasks 1/3) each have tests.
- **Proportion:** The plan pins signatures and test assertions; implementation bodies are left to the engineer except for the exact DTO shape, command sequence, and staking resolver rules.
