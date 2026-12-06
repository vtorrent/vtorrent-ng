# PQ VTR swap legs and RPC hot-wallet keys implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Make the VTR side of atomic swaps ML-DSA authorised and add a PQ authorisation key to the daemon/RPC hot wallet, while keeping swap value and change on V… outputs.

**Architecture:** Add a `PqHtlc` script with a SHA-256 claim branch and CLTV refund branch, both using `OP_CHECKSIG_PQ`. `Htlc` keeps V… payout addresses and gains Q… claim/refund hashes. `HotWalletData` v2 stores a PQ seed derived from the WIF; the RPC state exposes a PQ key for swap signing. Swap orders carry authenticated `maker_pq_address`/`taker_pq_address` terms.

**Tech Stack:** Rust 2021, `vtorrent-script`, `vtorrent-node::atomic_swap`, `vtorrent-wallet-service`, `vtorrent-rpc`, Tauri 2, React + Vitest.

**Spec:** `docs/superpowers/specs/2026-12-06-pq-vtr-swap-design.md`

## Global Constraints

- Q keys authorise the HTLC only. Funding change, claim payout, and refund payout stay on V… addresses.
- The RPC hot wallet does not gain Q UTXO selection, send, balance, or Q change in this slice.
- Claim scriptSig: `<auth_index> <preimage> OP_TRUE`; refund: `<auth_index> OP_FALSE`.
- The VTR HTLC script pins the preimage length to 32 bytes.
- The refund branch keeps the existing CLTV and non-final sequence rules.
- `maker_pq_address`/`taker_pq_address` are authenticated order terms; order IDs and wire format change pre-launch.
- One active hot-wallet Q key. Every signing handler checks it matches the order’s recorded Q address; mismatch fails closed.
- `VTR_PQ_HTLC_FEE_SATOSHIS = 100_000`; BTC fee constants are unchanged.
- Existing BTC HTLC tests and the `VTRV2`/ECDSA helpers stay green if retained.
- Run Rust tests with `TMPDIR=/tmp/opencode`; UI with `pnpm test`/`pnpm lint` in `vtorrent-ui`.

## Review Focus

- A hot-key or ECDSA witness must never satisfy the PQ HTLC claim/refund branch.
- Claim/refund payouts must remain V… and spendable by the existing hot-wallet path.
- A taker Q address not owned by the signing wallet must fail before broadcast.
- The maker/taker PQ addresses must be part of the authenticated order terms and recovery guard.
- Fee bumps must preserve the PQ `auth` witness or fail closed.
- The v1 hot wallet must upgrade to v2 without losing the WIF or 2FA state.

---

### Task 1: RPC hot wallet v2 PQ authorisation key

**Files:**
- Modify: `vtorrent-rpc/src/handlers/mod.rs`
- Modify: `vtorrent-rpc/src/handlers/wallet.rs`
- Modify: `vtorrent-rpc/src/state.rs`
- Modify: `vtorrent-rpc/src/models.rs`
- Modify: `vtorrent-tauri/src/state.rs` / `commands/wallet.rs` (desktop sync)
- Test: `vtorrent-rpc/src/handlers/wallet.rs` tests / `mod.rs` tests

**Interfaces:**
- `HotWalletData { version: 2, wif, pq_seed: Option<Zeroizing<String>>, otp_secret, last_totp_step }`.
- `AppState` gains `wallet_pq_key: Arc<RwLock<Option<PqKeypair>>>`, `wallet_pq_address: Arc<RwLock<Option<String>>>`.
- `verify_wallet_auth` keeps returning `Zeroizing<String>` but sets both fields.
- `ImportWalletResponse` adds `pq_address: String`.

- [ ] **Step 1: Write failing hot-wallet tests**

Add tests:
- import derives a Q address and reports it; the seed is not in the response;
- a v1 `HotWalletData` unlocks, sets the deterministic Q key, and the persisted payload is v2;
- `lock_wallet` clears both PQ fields; unlock restores them;
- 2FA replay still works after the v2 upgrade.

- [ ] **Step 2: Run tests to verify they fail**

Run: `TMPDIR=/tmp/opencode cargo test -p vtorrent-rpc --lib wallet`
Expected: compile errors / missing fields.

- [ ] **Step 3: Implement the hot-wallet PQ key**

1. Bump `HotWalletData.version` to 2 and add `pq_seed`.
2. In `verify_wallet_auth`, parse v1/v2. For v1, derive
   `SHA256("vtorrent-ng-pq-seed-v1" || wif.as_bytes())`, build
   `PqKeypair::from_seed`, set `wallet_pq_key`/`wallet_pq_address`, and persist
   the v2 payload (re-encrypt with the verified passphrase, preserving
   `last_totp_step`/OTP state). For v2, use the stored seed.
3. `import_wallet` derives and stores the PQ seed; `ImportWalletResponse`
   includes `pq_address`.
4. `lock_wallet` clears `wallet_pq_key`/`wallet_pq_address`.
5. `unlock_with_passphrase` calls `verify_wallet_auth` (which sets the fields)
   and keeps the WIF behavior.
6. `sync_swap_wallet` sets the RPC PQ fields from the desktop wallet’s default
   Q key, refreshing when the default Q address changes even if the WIF is
   unchanged.
7. Add `pq_address` to the address listing (after unlock) and import response.

- [ ] **Step 4: Run tests to verify they pass**

Run: `TMPDIR=/tmp/opencode cargo test -p vtorrent-rpc --lib wallet`
Expected: new tests and existing wallet tests pass.

- [ ] **Step 5: Commit**

```bash
git add vtorrent-rpc/src/handlers/mod.rs vtorrent-rpc/src/handlers/wallet.rs vtorrent-rpc/src/state.rs vtorrent-rpc/src/models.rs vtorrent-tauri/src/state.rs vtorrent-tauri/src/commands/wallet.rs
git commit -m "feat(rpc): add a PQ authorisation key to the hot wallet"
```

---

### Task 2: `PqHtlc` script and classifier

**Files:**
- Modify: `vtorrent-script/src/standard.rs`
- Modify: `vtorrent-script/src/lib.rs`
- Test: `vtorrent-script/src/standard.rs` / `engine/tests.rs`

**Interfaces:**
- `ScriptType::PqHtlc { payment_hash: [u8;32], claim_hash: [u8;20], refund_hash: [u8;20], expiry: u32 }`.
- `pub fn build_pq_htlc(payment_hash, claim_hash, refund_hash, expiry) -> Result<Script>`.

- [ ] **Step 1: Write failing script tests**

- `build_pq_htlc` classifies as `PqHtlc` and is not `Htlc`;
- the script contains `OP_SIZE`, `OP_SHA256`, two `OP_CHECKSIG_PQ` ops, and
  CLTV on the refund branch;
- the claim scriptSig `<0> <preimage> OP_TRUE` executes with a taker PQ witness;
- refund `<0> OP_FALSE` executes with a maker PQ witness after expiry;
- wrong preimage, wrong key, missing auth, and premature refund fail;
- `PqHtlc` is not stakeable.

- [ ] **Step 2: Run tests to verify they fail**

Run: `TMPDIR=/tmp/opencode cargo test -p vtorrent-script --lib pq_htlc`
Expected: missing function / variant.

- [ ] **Step 3: Implement the script**

Build the exact shape:

```text
OP_IF
  OP_SIZE <32> OP_EQUALVERIFY
  OP_SHA256 <payment_hash> OP_EQUALVERIFY
  <claim_hash20> OP_CHECKSIG_PQ
OP_ELSE
  <expiry> OP_CHECKLOCKTIMEVERIFY OP_DROP
  <refund_hash20> OP_CHECKSIG_PQ
OP_ENDIF
```

Add the classifier parser and the `PqHtlc` variant. Update exhaustive
`ScriptType` matches across the workspace: `is_stakeable` excludes `PqHtlc`;
`chain_reorg` P2CS helpers ignore it; `block.rs` treats it as non-coinbase.

- [ ] **Step 4: Run tests to verify they pass**

Run: `TMPDIR=/tmp/opencode cargo test -p vtorrent-script --lib pq_htlc`
Expected: all new and existing script/engine tests pass.

- [ ] **Step 5: Commit**

```bash
git add vtorrent-script/src/standard.rs vtorrent-script/src/lib.rs vtorrent-node/src/consensus.rs vtorrent-node/src/chain.rs
git commit -m "feat(script): add the PqHtlc script type"
```

---

### Task 3: VTR `Htlc` uses the PQ contract

**Files:**
- Modify: `vtorrent-node/src/atomic_swap.rs`
- Test: `vtorrent-node/src/atomic_swap.rs` tests

**Interfaces:**
- `Htlc` gains `claim_pq_address: String`, `refund_pq_address: String`.
- `Htlc::new`/`with_expiry` take the two Q addresses in addition to the V payout
  addresses.
- `build_script` uses `build_pq_htlc`.
- `build_funding_tx` keeps V change; claim/refund unsigned outputs keep V
  payouts.
- `VTR_PQ_HTLC_FEE_SATOSHIS: u64 = 100_000`.

- [ ] **Step 1: Write failing `Htlc` tests**

- the VTR HTLC script is `PqHtlc` with the expected hashes/expiry;
- funding pays the PQ script and V change;
- claim/refund unsigned txs pay the V recipient/refund addresses and set the
  right locktime/sequence;
- a Q address in the V payout field (or vice versa) is rejected.

- [ ] **Step 2: Run tests to verify they fail**

Run: `TMPDIR=/tmp/opencode cargo test -p vtorrent-node --lib atomic_swap`
Expected: compile errors / old script shape.

- [ ] **Step 3: Implement the VTR HTLC changes**

Update `Htlc::new`/`with_expiry` and validation to accept the V payout addresses
and Q claim/refund addresses. Build the PQ script from the Q hashes. Keep
`p2pkh_script` for V payouts. Add the new fee constant. Keep the old
`build_htlc` ECDSA builder available for historical tests; the VTR `Htlc` no
longer uses it.

- [ ] **Step 4: Run tests to verify they pass**

Run: `TMPDIR=/tmp/opencode cargo test -p vtorrent-node --lib atomic_swap`
Expected: all HTLC tests pass.

- [ ] **Step 5: Commit**

```bash
git add vtorrent-node/src/atomic_swap.rs
git commit -m "feat(swap): lock VTR HTLCs to PQ authorisation keys"
```

---

### Task 4: Authenticated PQ order terms

**Files:**
- Modify: `vtorrent-node/src/atomic_swap.rs`
- Test: `vtorrent-node/src/atomic_swap.rs` tests

**Interfaces:**
- `SwapOrder` gains `maker_pq_address: Option<String>`, `taker_pq_address: Option<String>`.
- `OrderAnnouncement` gains both; `from_order`, `signing_message`,
  `compute_order_id`, and `to_order` include them.
- `SwapState` stores both for recovery.

- [ ] **Step 1: Write failing order-term tests**

- changing `maker_pq_address` changes the order ID;
- a signed announcement covers the PQ addresses;
- `to_order`/recovery round-trips both fields;
- the recovery guard rejects a changed PQ refund/claim address.

- [ ] **Step 2: Run tests to verify they fail**

Run: `TMPDIR=/tmp/opencode cargo test -p vtorrent-node --lib order`
Expected: missing fields / order ID mismatch.

- [ ] **Step 3: Implement the order-term changes**

Add the fields, include them in the signing message and order ID, update
`from_order`/`to_order`, and add them to `SwapState::new`/persistence. The order
announcement signature stays the existing maker signature; the PQ fields are
signed terms. Record in the docs that order authenticity remains ECDSA, not
value-bearing.

- [ ] **Step 4: Run tests to verify they pass**

Run: `TMPDIR=/tmp/opencode cargo test -p vtorrent-node --lib order`
Expected: all order/announcement tests pass.

- [ ] **Step 5: Commit**

```bash
git add vtorrent-node/src/atomic_swap.rs
git commit -m "feat(swap): authenticate PQ claim and refund terms"
```

---

### Task 5: Wallet-service PQ claim/refund builders

**Files:**
- Modify: `vtorrent-wallet-service/src/lib.rs`
- Test: `vtorrent-wallet-service/src/lib.rs` tests

**Interfaces:**
- `VtrClaimParams` replaces `taker_wif` with `taker_pq_key: &PqKeypair`.
- `VtrRefundParams` replaces `maker_wif` with `maker_pq_key: &PqKeypair`.
- `build_vtr_htlc_claim`/refund build `AuthWitness` and the new scriptSig.

- [ ] **Step 1: Write failing claim/refund tests**

- claim with the taker PQ key verifies through the engine and pays the V
  recipient;
- refund with the maker PQ key verifies after expiry and pays the V refund
  address;
- wrong key/premature refund fail;
- fee covers the serialized PQ witness and the relay floor.

- [ ] **Step 2: Run tests to verify they fail**

Run: `TMPDIR=/tmp/opencode cargo test -p vtorrent-wallet-service --lib vtr_htlc`
Expected: signature/type errors.

- [ ] **Step 3: Implement the builders**

Use `build_pq_htlc`/`Htlc::build_script`, set `auth = [AuthWitness { public_key,
signature: [] }]`, compute `sighash(0, &htlc_script)`, sign with the PQ key, and
set scriptSig `<0> <preimage> OP_TRUE` or `<0> OP_FALSE`. Use
`VTR_PQ_HTLC_FEE_SATOSHIS` for the VTR legs.

- [ ] **Step 4: Run tests to verify they pass**

Run: `TMPDIR=/tmp/opencode cargo test -p vtorrent-wallet-service --lib vtr_htlc`
Expected: all claim/refund tests pass; BTC tests unchanged.

- [ ] **Step 5: Commit**

```bash
git add vtorrent-wallet-service/src/lib.rs
git commit -m "feat(swap): sign VTR HTLC claims and refunds with ML-DSA"
```

---

### Task 6: RPC swap models and handlers

**Files:**
- Modify: `vtorrent-rpc/src/models.rs`
- Modify: `vtorrent-rpc/src/handlers/swap.rs`
- Modify: `vtorrent-rpc/src/handlers/dex.rs`
- Modify: `vtorrent-rpc/src/refund_bump.rs`
- Modify: `vtorrent-rpc/src/refund_lineage.rs`
- Modify: `vtorrent-rpc/src/swap_recovery.rs`
- Test: handler unit tests

**Interfaces:**
- `PlaceOrderRequest`/`MatchOrderRequest`/`ImportMatchRequest`/
  `ExternalVtrClaimRequest` add PQ address fields.
- Handlers use `state.wallet_pq_key`; require it to match the order’s recorded
  Q address.
- `vtr_claim_external`/regtest replace `taker_wif` with `taker_pq_seed` (or the
  local Q key).
- Fee bumps thread the PQ key and copy/verify `auth` in the lineage check.

- [ ] **Step 1: Write failing handler tests**

- order/match/import reject a missing or wrong Q address;
- funding builds the PQ HTLC and V change;
- claim/refund with the matching wallet Q key succeeds and pays V;
- claim with a non-owned taker Q address fails before broadcast;
- external/regtest claim works with a PQ seed and rejects a mismatched seed;
- refund bump preserves auth or fails closed;
- existing BTC tests unchanged.

- [ ] **Step 2: Run tests to verify they fail**

Run: `TMPDIR=/tmp/opencode cargo test -p vtorrent-rpc --lib swap`
Expected: compile errors / old WIF parameters.

- [ ] **Step 3: Implement the model and handler changes**

Add PQ fields to the request/response/order/recovery structs. Build `Htlc` with
the V payouts and Q auth keys. Read the active PQ key from state; compare its
address with the order’s `maker_pq_address`/`taker_pq_address`; error otherwise.
Update `build_vtr_htlc_claim`/refund calls. Make refund/claim bumps copy/auth-
check the witness before replacing.

- [ ] **Step 4: Run tests to verify they pass**

Run: `TMPDIR=/tmp/opencode cargo test -p vtorrent-rpc --lib swap`
Expected: all new and existing swap tests pass.

- [ ] **Step 5: Commit**

```bash
git add vtorrent-rpc/src/models.rs vtorrent-rpc/src/handlers/swap.rs vtorrent-rpc/src/handlers/dex.rs vtorrent-rpc/src/refund_bump.rs vtorrent-rpc/src/refund_lineage.rs vtorrent-rpc/src/swap_recovery.rs
git commit -m "feat(swap): carry PQ authorisation keys through the RPC flow"
```

---

### Task 7: Desktop sync and swap UI

**Files:**
- Modify: `vtorrent-tauri/src/state.rs`
- Modify: `vtorrent-tauri/src/commands/wallet.rs`
- Modify: `vtorrent-tauri/src/commands/dex.rs`
- Modify: `vtorrent-ui/src/hooks/useNode.tsx`
- Modify: `vtorrent-ui/src/pages/DexPage.tsx` / swap forms
- Test: UI page tests

**Interfaces:**
- `sync_swap_wallet` writes the desktop default Q key/address into RPC state,
  refreshing on a default-Q change even with the same WIF.
- Order/match/import forms send `maker_pq_address`/`taker_pq_address`.
- Claim/refund use the active Q key; missing/mismatched key errors are shown.

- [ ] **Step 1: Write failing UI/sync tests**

- order creation sends the wallet’s Q address;
- match sends the taker Q address; missing Q is a clear error;
- import-match sends both PQ addresses;
- claim/refund with a mismatched active Q key shows the error;
- default-Q change refreshes the synced key.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cd vtorrent-ui && pnpm test -- DexPage.test.tsx` and
`TMPDIR=/tmp/opencode cargo test -p vtorrent-tauri pq`
Expected: missing fields / no sync.

- [ ] **Step 3: Implement the sync and UI fields**

Sync the default Q keypair/address into the RPC state. Add the Q fields to the
hooks and forms; display them in order/match summaries. Keep V payout labels
distinct from Q authorisation labels.

- [ ] **Step 4: Run tests to verify they pass**

Run the UI tests and the relevant Tauri tests.
Expected: all pass.

- [ ] **Step 5: Commit**

```bash
git add vtorrent-tauri/src/state.rs vtorrent-tauri/src/commands/wallet.rs vtorrent-tauri/src/commands/dex.rs vtorrent-ui/src/hooks/useNode.tsx vtorrent-ui/src/pages/DexPage.tsx vtorrent-ui/src/pages/DexPage.test.tsx
git commit -m "feat(ui): carry PQ swap keys through the desktop flow"
```

---

### Task 8: Documentation and full verification

**Files:**
- Modify: `docs/atomic-swap-protocol.md`
- Modify: `docs/post-quantum-migration.md`
- Modify: `docs/mainnet-readiness.md`
- Modify: `docs/pq-wallet-design.md`

- [ ] **Step 1: Update the swap protocol doc**

Document the PQ HTLC shape, Q claim/refund keys, V payouts/change, the
`VTR_PQ_HTLC_FEE_SATOSHIS` provisional fee, order-term authentication, and the
external/regtest PQ seed path. Note that the BTC leg remains ECDSA and order
signing remains ECDSA (non-value-bearing).

- [ ] **Step 2: Update the migration/readiness docs**

Mark VTR swap legs and the RPC hot-wallet PQ authorisation key done; keep the
swap protocol’s real-value approval/recovery caveat. Update the effort table.

- [ ] **Step 3: Format and lint**

```bash
cargo fmt --all
cargo fmt --all -- --check
cargo clippy -p vtorrent-script -p vtorrent-node -p vtorrent-wallet-service -p vtorrent-rpc -p vtorrent-tauri --all-targets -- -D warnings
```

- [ ] **Step 4: Run backend and UI tests**

```bash
TMPDIR=/tmp/opencode cargo test -p vtorrent-script -p vtorrent-node -p vtorrent-wallet-service -p vtorrent-rpc -p vtorrent-tauri
cd vtorrent-ui && pnpm test && pnpm lint && pnpm exec tsc --noEmit
```

- [ ] **Step 5: Run workspace gates**

```bash
TMPDIR=/tmp/opencode cargo test --workspace --all-features --lib
TMPDIR=/tmp/opencode cargo test --workspace --all-features
```
Expected: both exit 0; serialized `--test-threads=1` if the known
`vtorrent-btc` repair-lock flake appears.

- [ ] **Step 6: Commit**

```bash
git add docs/atomic-swap-protocol.md docs/post-quantum-migration.md docs/mainnet-readiness.md docs/pq-wallet-design.md
git commit -m "docs(pq): record the PQ VTR swap legs"
```

- [ ] **Step 7: Confirm no secret artifacts were added**

Run: `git status --short`
Expected: clean.

---

## Self-Review

- **Spec coverage:** Task 1 covers RPC hot-wallet PQ key storage/lifecycle. Task 2 covers the PQ HTLC script. Task 3 covers the VTR `Htlc` contract and V payouts. Task 4 authenticates PQ order terms. Task 5 covers wallet-service claim/refund. Task 6 covers swap models/handlers/recovery/bumps. Task 7 covers desktop sync/UI. Task 8 covers docs and gates.
- **Step scan:** Each task starts with a failing test, then implementation, then a passing run and commit. The handler task names the key ownership and fee-bump cases.
- **Type consistency:** `PqHtlc`, `build_pq_htlc`, `Htlc.claim_pq_address/refund_pq_address`, `wallet_pq_key`, `VTR_PQ_HTLC_FEE_SATOSHIS`, and the request/response PQ fields are defined once and reused.
- **Review Focus:** hot-key rejection, V payouts, taker Q ownership, authenticated order terms, auth-aware fee bumps, and v1→v2 hot-wallet migration each have tests.
- **Proportion:** The plan pins signatures, script shape, fee, and test assertions; implementation bodies are left to the engineer except where the spec fixes the wire/script shape.
