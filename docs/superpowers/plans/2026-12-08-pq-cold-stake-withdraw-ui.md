# Desktop PQ Cold-Stake Withdrawal Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Let a desktop user withdraw from a P2PQCS cold-stake contract against the running local node, with a reviewed quote and the encrypted cold-spending key.

**Architecture:** Two Tauri commands: a quote that selects one contract UTXO and stores the exact terms for five minutes, and a spend that rechecks the outpoint, signs with `build_p2pqcs_spend`, admits to the mempool, and relays. A `PqWithdrawPanel` on the Staking page drives the quote/review/sign flow. No daemon or RPC change.

**Tech Stack:** Rust, Tauri 2, `vtorrent-wallet`/`vtorrent-wallet-service`, React + TypeScript + Vitest.

**Spec:** `docs/superpowers/specs/2026-12-08-pq-cold-stake-withdraw-ui-design.md`

## Global Constraints

- Desktop-only; web mode reports that the desktop app is required.
- The local node must be running for both quote and spend.
- The spending seed never crosses IPC; the backend loads the encrypted file and returns only the txid.
- One contract output per withdrawal; the largest unspent output is selected.
- Desktop contracts are raw P2PQCS. P2SH-wrapped withdrawal stays CLI-only.
- Quote TTL is 300 seconds; the map is cleared when the wallet is created, opened, locked, or restored.
- Fee must be at least 1,000 sat and at most 10% of the selected output.
- Change below 546 sat is refused; an exact amount plus fee creates no change output.
- Transaction locktime is the contract's P2PQCS locktime.
- No wallet passphrase or 2FA is required; the cold spending-key file is the authority.
- No daemon, RPC, consensus, or script change.

## Review Focus

- A UTXO spent between the quote and the confirm must be refused, not double-spent. Test: quote, spend the outpoint by another route, then confirm and expect an "unspent" error.
- A wallet switch, lock, or restore between quote and confirm must not reuse a quote. Test: the quote map is empty after `lock_wallet`/`open_wallet`.
- Amount plus fee exactly equals the output, and change just below dust. Test: exact-sum quote has zero change; a sub-dust change is refused.
- A wrong spending-key file or passphrase must fail before mempool admission. Test: mismatched key file is refused and nothing enters the mempool.
- A non-zero contract locktime must be carried into the transaction. Test: quote returns the contract locktime and the signed transaction's `lock_time` equals it.

---

### Task 1: Quote command and quote state

**Files:**
- Modify: `vtorrent-tauri/src/state.rs` — `PreparedPqSpend`, `prepared_pq_spends`, init.
- Modify: `vtorrent-tauri/src/commands/wallet.rs` — quote response/command, clear the map with `prepared_sends`.
- Modify: `vtorrent-tauri/src/main.rs` — register `quote_pq_cold_stake_spend`.
- Test: `vtorrent-tauri/src/commands/wallet/tests.rs`.

**Interfaces:**
- Produces: `PreparedPqSpend`, `AppState::prepared_pq_spends`, `PqColdStakeSpendQuote`, `quote_pq_cold_stake_spend(...) -> Result<PqColdStakeSpendQuote>`.
- Test helper: `setup_funded_pq_contract(state, tag, locktime) -> (PathBuf, PqColdStakeKeys, Transaction, u32, ChainArc)`.

- [ ] **Step 1: Add the test helper and the failing quote test**

In `vtorrent-tauri/src/commands/wallet/tests.rs`, add a helper that copies the setup from `pq_cold_stake_funding_can_be_spent_on_chain` through the funding confirmation block and returns the directory, `PqColdStakeKeys`, funding transaction, P2PQCS vout, and chain `Arc`. Use the same Q-UTXO genesis block and the same coinbase-plus-funding confirmation block. The helper must leave the node handle in `state`.

Add:

```rust
#[tokio::test]
async fn pq_cold_stake_quote_reports_available_fee_and_change() {
    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let (dir, keys, funding, vout, _chain) =
        setup_funded_pq_contract(state.clone(), "pq-quote", 0).await;

    let quote = quote_pq_cold_stake_spend(
        state.clone(),
        keys.script_pubkey.clone(),
        "VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k".into(),
        99_990_000,
        10_000,
        Some("VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k".into()),
    )
    .await
    .unwrap();

    assert_eq!(quote.available_satoshis, 100_000_000);
    assert_eq!(quote.utxo_txid, hex::encode(funding.txid()));
    assert_eq!(quote.utxo_vout, vout);
    assert_eq!(quote.change_satoshis, 0);
    assert_eq!(quote.amount_satoshis, 99_990_000);
    assert_eq!(quote.fee_satoshis, 10_000);
    assert_eq!(quote.lock_time, 0);
    assert_eq!(state.prepared_pq_spends.lock().unwrap().len(), 1);
    let _ = std::fs::remove_dir_all(dir);
}
```

The test uses `99,990,000 + 10,000 = 100,000,000`, so change is exactly zero.

- [ ] **Step 2: Run the test to verify it fails**

Run: `cargo test -p vtorrent-tauri --features test-util pq_cold_stake_quote_reports_available_fee_and_change`
Expected: FAIL, `quote_pq_cold_stake_spend` and `prepared_pq_spends` not found.

- [ ] **Step 3: Add state and the quote command**

In `vtorrent-tauri/src/state.rs`:

```rust
pub struct PreparedPqSpend {
    pub input: vtorrent_wallet::tx_builder::P2pqcsSpendInput,
    pub to_address: String,
    pub amount_satoshis: u64,
    pub fee_satoshis: u64,
    pub change_address: Option<String>,
    pub lock_time: u32,
    pub created_at: std::time::Instant,
}
```

Add `pub prepared_pq_spends: Mutex<HashMap<String, PreparedPqSpend>>` to `AppState` and initialize it in `AppState::new`.

In `commands/wallet.rs`, add:

```rust
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PqColdStakeSpendQuote {
    pub quote_id: String,
    pub utxo_txid: String,
    pub utxo_vout: u32,
    pub available_satoshis: u64,
    pub amount_satoshis: u64,
    pub fee_satoshis: u64,
    pub change_satoshis: u64,
    pub change_address: Option<String>,
    pub lock_time: u32,
    pub network: String,
}

#[tauri::command]
pub async fn quote_pq_cold_stake_spend(
    state: tauri::State<'_, AppState>,
    script_pubkey: String,
    to_address: String,
    amount_satoshis: u64,
    fee_satoshis: u64,
    change_address: Option<String>,
) -> Result<PqColdStakeSpendQuote>
```

Implementation:

- Decode and classify the script; accept only `P2PQCS { locktime, .. }`.
- Validate `output_script_for_address(&to_address)` and the optional change address.
- Require `state.node.lock().await.as_ref()`.
- Lock chain then mempool. Collect `chain.get_utxos_for_script(&script)`, drop outpoints with `mempool.is_outpoint_spent`, and select the maximum by `value`.
- Reject no output, `amount_satoshis == 0`, `fee_satoshis < 1_000`, `fee_satoshis > available / 10`, `amount + fee > available`, or `0 < change < 546`.
- `change = available - amount - fee`; `lock_time = locktime`.
- Generate `quote_id` with two `rand::random::<u64>()` values as 32 hex characters.
- Store `PreparedPqSpend` with the `P2pqcsSpendInput { txid: utxo.txid, vout: utxo.vout, value_satoshis: utxo.value, script_pubkey: utxo.script_pubkey.clone(), redeem_script: None }` and terms. Retain only entries younger than 300 seconds.
- Return the quote with `network: handle.network.clone()`.

Add `state.prepared_pq_spends.lock().unwrap().clear();` next to every `prepared_sends` clear in `wallet.rs`.

Register the command in `vtorrent-tauri/src/main.rs` (`quote_pq_cold_stake_spend,`).

- [ ] **Step 4: Run the test to verify it passes**

Run: `cargo test -p vtorrent-tauri --features test-util pq_cold_stake_quote_reports_available_fee_and_change`
Expected: PASS.

- [ ] **Step 5: Add quote error tests**

Add a no-node test (fresh `AppState`, call the quote, expect `Node not running`) and an over-budget test on a funded contract (`amount = 100_000_000`, fee 10_000, expect an error naming the amount/fee limit). Also assert `prepared_pq_spends` is empty after the over-budget failure.

Run: `cargo test -p vtorrent-tauri --features test-util pq_cold_stake_quote`
Expected: PASS.

- [ ] **Step 6: Commit**

```bash
git add vtorrent-tauri/src/state.rs vtorrent-tauri/src/commands/wallet.rs vtorrent-tauri/src/main.rs vtorrent-tauri/src/commands/wallet/tests.rs
git commit -m "feat(tauri): quote PQ cold-stake withdrawals"
```

---

### Task 2: Spend command

**Files:**
- Modify: `vtorrent-tauri/src/commands/wallet.rs` — spend command, map clearing (already added in Task 1).
- Modify: `vtorrent-tauri/src/main.rs` — register `spend_pq_cold_stake`.
- Test: `vtorrent-tauri/src/commands/wallet/tests.rs`.

**Interfaces:**
- Consumes: `PreparedPqSpend`, `AppState::prepared_pq_spends`, `PqColdStakeSpendQuote`.
- Produces: `spend_pq_cold_stake(quote_id, spending_key_path, spending_key_passphrase) -> Result<String>`.

- [ ] **Step 1: Write the failing happy-path test**

```rust
#[tokio::test]
async fn pq_cold_stake_quote_then_spend_broadcasts_and_spends_on_chain() {
    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(AppState::new());
    let state = app.state::<AppState>();
    let (dir, keys, funding, vout, chain) =
        setup_funded_pq_contract(state.clone(), "pq-spend", 0).await;

    let quote = quote_pq_cold_stake_spend(
        state.clone(),
        keys.script_pubkey.clone(),
        "VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k".into(),
        99_990_000,
        10_000,
        None,
    )
    .await
    .unwrap();

    let txid = spend_pq_cold_stake(
        state.clone(),
        quote.quote_id,
        keys.spending_key_file.clone().unwrap(),
        "spending-pass".into(),
    )
    .await
    .unwrap();
    assert_eq!(txid.len(), 64);

    let txid_bytes: [u8; 32] = hex::decode(&txid).unwrap().try_into().unwrap();
    let spend = {
        let node = state.node.lock().await;
        let mempool = node.as_ref().unwrap().rpc_state.mempool.lock().await;
        mempool.get_transaction(&txid_bytes).expect("spend in mempool").clone()
    };
    // Build a block containing the spend exactly as the existing
    // `pq_cold_stake_funding_can_be_spent_on_chain` test does, then:
    assert!(chain.lock().await.get_utxo(&funding.txid(), vout).is_none());
    let _ = std::fs::remove_dir_all(dir);
}
```

- [ ] **Step 2: Run the test to verify it fails**

Run: `cargo test -p vtorrent-tauri --features test-util pq_cold_stake_quote_then_spend`
Expected: FAIL, `spend_pq_cold_stake` not found.

- [ ] **Step 3: Implement the spend command**

```rust
#[tauri::command]
pub async fn spend_pq_cold_stake(
    state: tauri::State<'_, AppState>,
    quote_id: String,
    spending_key_path: String,
    spending_key_passphrase: String,
) -> Result<String>
```

Implementation:

- Remove the quote from `prepared_pq_spends`; reject if missing or `created_at.elapsed() >= 300s`.
- Require the node.
- Lock chain then mempool; reject if `chain.get_utxo(&input.txid, input.vout).is_none()` or `mempool.is_outpoint_spent(...)`.
- Load `load_pq_spending_key(Path::new(&spending_key_path), &passphrase)`; zeroize the passphrase afterward.
- Decode `export.seed` to `[u8; vtorrent_pq::SEED_LEN]`, build `PqKeypair::from_seed`.
- Verify `key.address().encode() == export.spending_address` before building, with an actionable error.
- `build_p2pqcs_spend(&input, &key, &to_address, amount, fee, change_address.as_deref(), lock_time)`.
- `mempool.admit_with_chain_fee(&chain, tx.clone())`.
- Drop the locks; if `tx_submit` is present, `try_send(tx)`; a full channel logs and still returns the txid because the mempool holds it.
- Return `hex::encode(tx.txid())`.

Register the command in `main.rs`.

- [ ] **Step 4: Run the test to verify it passes**

Run: `cargo test -p vtorrent-tauri --features test-util pq_cold_stake_quote_then_spend`
Expected: PASS.

- [ ] **Step 5: Add the refusal tests**

Add tests for:

- Wrong spending key file: export a different PQ key and pass it; expect a "does not match" error and an empty mempool.
- Expired quote: set the stored `created_at` to `Instant::now() - 301s`, then confirm; expect an "expired" error.
- Spent between quote and confirm: create a quote, build and mine a competing spend of the same outpoint with the cold key, then confirm the quote; expect an "unspent" error.
- Non-zero locktime: call the helper with `locktime = 1`, quote and spend it, fetch the signed transaction from the mempool, and assert `spend.lock_time == 1`. The height-3 chain already satisfies the locktime, so this isolates the carry-through without relying on a future timestamp.

Run: `cargo test -p vtorrent-tauri --features test-util pq_cold_stake_spend`
Expected: PASS.

- [ ] **Step 6: Commit**

```bash
git add vtorrent-tauri/src/commands/wallet.rs vtorrent-tauri/src/main.rs vtorrent-tauri/src/commands/wallet/tests.rs
git commit -m "feat(tauri): sign and broadcast PQ cold-stake withdrawals"
```

---

### Task 3: UI hook and withdraw panel

**Files:**
- Modify: `vtorrent-ui/src/hooks/useNode.tsx` — quote type and two functions.
- Create: `vtorrent-ui/src/components/PqWithdrawPanel.tsx`.
- Modify: `vtorrent-ui/src/pages/StakingPage.tsx` — Withdraw action and panel.
- Test: `vtorrent-ui/src/pages/StakingPage.test.tsx`.

**Interfaces:**
- Consumes: the Tauri commands from Tasks 1–2.
- Produces: `PqColdStakeSpendQuote`, `quotePqColdStakeSpend(...)`, `spendPqColdStake(...)`, `<PqWithdrawPanel contract defaultAddress onDone />`.

- [ ] **Step 1: Write the failing UI test**

Extend the hoisted backend in `StakingPage.test.tsx`:

```ts
quotePq: vi.fn<() => Promise<PqColdStakeSpendQuote>>(),
spendPq: vi.fn<() => Promise<string>>(),
```

Add them to the `vi.mock('../hooks/useNode', ...)` module and set `useWallet` to return `defaultAddress: 'VDefaultAddress'`.

Add a test:

```tsx
it('reviews and broadcasts a PQ cold-stake withdrawal', async () => {
  backend.desktop.mockReturnValue(true)
  backend.contracts.mockResolvedValue([pqKeys])
  backend.quotePq.mockResolvedValue({
    quoteId: 'quote-1', utxoTxid: 'ab'.repeat(32), utxoVout: 0,
    availableSatoshis: 100_000_000, amountSatoshis: 99_990_000,
    feeSatoshis: 10_000, changeSatoshis: 0, changeAddress: null,
    lockTime: 0, network: 'vtorrent-regtest',
  })
  backend.spendPq.mockResolvedValue('spend-txid')

  render(<StakingPage />)
  await screen.findByTestId(`pq-withdraw-${pqKeys.scriptHash}`)
  fireEvent.click(screen.getByTestId(`pq-withdraw-${pqKeys.scriptHash}`))
  fireEvent.change(screen.getByTestId('pq-withdraw-amount'), { target: { value: '99990000' } })
  fireEvent.click(screen.getByTestId('pq-withdraw-review'))
  await screen.findByTestId('pq-withdraw-quote')
  fireEvent.change(screen.getByTestId('pq-withdraw-key-path'), { target: { value: '/tmp/key' } })
  fireEvent.change(screen.getByTestId('pq-withdraw-key-passphrase'), { target: { value: 'pass' } })
  fireEvent.click(screen.getByTestId('pq-withdraw-confirm'))
  await screen.findByTestId('pq-withdraw-txid')
  expect(backend.spendPq).toHaveBeenCalledWith('quote-1', '/tmp/key', 'pass')
})
```

- [ ] **Step 2: Run the test to verify it fails**

Run: `cd vtorrent-ui && pnpm test -- StakingPage.test.tsx`
Expected: FAIL, the withdraw button/test ids do not exist.

- [ ] **Step 3: Add the hook functions and the panel**

In `useNode.tsx`:

```ts
export interface PqColdStakeSpendQuote {
  quoteId: string
  utxoTxid: string
  utxoVout: number
  availableSatoshis: number
  amountSatoshis: number
  feeSatoshis: number
  changeSatoshis: number
  changeAddress: string | null
  lockTime: number
  network: string
}
```

`quotePqColdStakeSpend(scriptPubkey, toAddress, amountSatoshis, feeSatoshis, changeAddress?)` calls `tauriInvoke('quote_pq_cold_stake_spend', { scriptPubkey, toAddress, amountSatoshis, feeSatoshis, changeAddress: changeAddress || null })`.

`spendPqColdStake(quoteId, spendingKeyPath, spendingKeyPassphrase)` calls `tauriInvoke('spend_pq_cold_stake', { quoteId, spendingKeyPath, spendingKeyPassphrase })`.

Both throw `new Error('PQ cold-stake withdrawal requires the desktop app')` outside Tauri.

`PqWithdrawPanel` owns the form state:

- `to` defaults to `defaultAddress`; `amount` empty; `fee` defaults to `10000`; `change` defaults to `defaultAddress`; `quote`, `keyPath`, `keyPass`, `busy`, `error`, `txid`.
- Review calls the quote and stores the result; any form edit clears the quote and txid.
- After the quote, render a `data-testid="pq-withdraw-quote"` summary with available/amount/fee/change using `formatVTR`, plus the key path/passphrase fields and the confirm button.
- Confirm calls the spend, sets `txid`, and calls `onDone` so the parent can refresh the contract list.
- Render errors in a `data-testid="pq-withdraw-error"` element.

In `StakingPage.tsx`, import the panel and hooks; in the PQ contract row add:

```tsx
<button data-testid={`pq-withdraw-${contract.scriptHash}`} onClick={() => setWithdrawContract(contract)}>
  Withdraw
</button>
```

Render `<PqWithdrawPanel contract={withdrawContract} defaultAddress={defaultAddress} onDone={refreshContracts} onClose={() => setWithdrawContract(null)} />`. `ColdStakePanel` calls `useWallet()` for `defaultAddress`.

- [ ] **Step 4: Run the test to verify it passes**

Run: `cd vtorrent-ui && pnpm test -- StakingPage.test.tsx`
Expected: PASS.

- [ ] **Step 5: Run UI lint and types**

Run: `cd vtorrent-ui && pnpm lint && pnpm exec tsc --noEmit`
Expected: clean.

- [ ] **Step 6: Commit**

```bash
git add vtorrent-ui/src/hooks/useNode.tsx vtorrent-ui/src/components/PqWithdrawPanel.tsx vtorrent-ui/src/pages/StakingPage.tsx vtorrent-ui/src/pages/StakingPage.test.tsx
git commit -m "feat(ui): add the PQ cold-stake withdraw panel"
```

---

### Task 4: Docs and full verification

**Files:**
- Modify: `docs/superpowers/specs/2026-12-06-pq-cold-stake-ui-design.md` — status and withdrawal scope.
- Modify: `docs/superpowers/specs/2026-12-08-pq-cold-stake-withdraw-ui-design.md` — status implemented.
- Modify: `docs/mainnet-readiness.md` — PQ withdrawal item includes the desktop path.
- Modify: `docs/release-notes-v2.0.0.md` — remove the "CLI-only" limitation.

- [ ] **Step 1: Update the docs**

State that the desktop Withdraw action is available for raw P2PQCS contracts, the CLI remains the offline/P2SH path, and the two-step quote covers the spend review. Update the readiness item to mention the Tauri commands and UI test.

- [ ] **Step 2: Run the full affected gates**

```bash
cargo test -p vtorrent-tauri --features test-util
cargo clippy -p vtorrent-tauri --features test-util --all-targets -- -D warnings
cargo fmt --all -- --check
cd vtorrent-ui && pnpm test && pnpm lint && pnpm exec tsc --noEmit
```

Expected: all pass.

- [ ] **Step 3: Commit**

```bash
git add docs
git commit -m "docs: record the desktop PQ withdrawal path"
```
