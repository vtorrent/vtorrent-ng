# Separate-Client BTC Funding Handoff Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Let a maker node record and verify a separate taker's BTC funding details so `btc-claim` works in the independent-client public-testnet swap journey.

**Architecture:** Add an authenticated `POST /api/v1/swap/import-btc-funding` RPC and matching Tauri/UI flow. The taker copies public order/funding terms (display-order txid, refund address, amount, expiry) from swap status; the maker re-derives the exact BTC HTLC from its order terms, verifies the confirmed on-chain funding transaction with existing SPV logic, and durably records the terms before `btc-claim`.

**Tech Stack:** Rust (edition 2021), axum, serde, bitcoin crate, Tauri 2, React/TypeScript/Tailwind, Vitest.

**Spec:** [docs/superpowers/specs/2026-12-18-separate-btc-funding-import-design.md](../specs/2026-12-18-separate-btc-funding-import-design.md)

## Global Constraints

- Work only on `fix/btc-funding-import`; do not push or merge without user choice. Keep v2.0.0 frozen.
- No new dependencies; no consensus, wallet-format, HTLC-script, SPV-verification, or P2P-wire changes.
- All JSON txids (`btc_funding_txid`, `BtcFundingInfo.txid`, status `btc_funding.txid`, copy JSON) use Bitcoin display order; parse with `bitcoin::Txid::from_str` and store `to_byte_array()`, format with `bitcoin::Txid::from_byte_array(txid).to_string()`.
- Exact models: `ImportBtcFundingRequest { order_id, btc_funding_txid, btc_refund_address, btc_expiry: u32, passphrase, otp_code }`; `BtcFundingInfo { txid, refund_address, amount_satoshis, expiry }`; `ImportBtcFundingResponse { order_id, btc_funding, status }`.
- Expiry validation: `btc_expiry > now + MIN_BTC_SWAP_WINDOW` and `btc_expiry + SWAP_CLAIM_SAFETY_MARGIN <= order.expiry`, plus exact funding-script verification; do not recompute a different expiry from import time. Use constants from `vtorrent_wallet_service::swap_policy`.
- Maker auth: protected route; `verify_wallet_auth` (passphrase + optional TOTP) and local wallet derived address must equal `order.maker_address`; require `order.preimage.is_some()`, `target_asset == "BTC"`, `target_amount > 0`, `hash_lock`, `funding_txid`, `maker_btc_address`, and existing local `SwapState`. Reject taker-imported/no-preimage orders and wrong-wallet calls.
- Idempotency: identical existing txid/refund address/amount/expiry returns success; any conflict returns 400 without mutation.
- Durability: verify outside the swap lock; under `state.swaps.write()`, build candidate and re-check conflicts, persist via `swap_recovery::persist_for_wallet(..., Some(wif))` while holding the lock, then assign candidate to memory. Persistence failure returns error and leaves memory unchanged.
- `btc-claim` remains unchanged and re-verifies freshly. No private key/passphrase/preimage in copy JSON, logs, or responses; `BtcFundingInfo` contains only public chain data.
- Use `TMPDIR="$PWD/target/test-tmp" TMP="$PWD/target/test-tmp" TEMP="$PWD/target/test-tmp"` for cargo/frontend commands (mkdir `target/test-tmp`; from `vtorrent-ui` use `$PWD/../target/test-tmp`). Clean tree required for release gate; final gate is `RUN_DESKTOP_E2E=1 scripts/release-check.sh`.

## Review Focus

1. **Untrusted import validation:** wrong txid/refund address/expiry/amount/script/network, unconfirmed/spent/absent funding, wrong wallet/passphrase/locked wallet, taker-imported or unknown order must reject without changing `SwapState` or journal; tests in Task 1/2.
2. **Long-order expiry correctness:** taker funds BTC at T (possible 48h cap), maker imports later; supplied expiry must pass policy bounds and match the exact funded HTLC script; valid imported-later funding succeeds, invalid expiry fails; tests in Task 1 and live Task 4.
3. **Txid byte order:** display-order copy JSON imported then returned in response/status and consumed by `btc-claim` without reinterpretation; tests in Task 1/2/3.
4. **Durability/concurrency/idempotency:** repeated identical import is idempotent, conflicting concurrent/repeated import rejects, persistence failure leaves memory unchanged, claim cannot see non-durable terms; tests in Task 1.
5. **UI state/copy safety:** taker copy JSON has only public order/funding fields and copy works; maker parse/error/success transitions to Claim BTC when `btcFunding` exists; mainnet/single-node/taker flows unchanged; tests in Task 3.

---

### Task 1: RPC import handler, models, status exposure, and Rust tests

**Files:**
- Modify: `vtorrent-rpc/src/models.rs`
- Modify: `vtorrent-rpc/src/handlers/swap.rs`
- Modify: `vtorrent-rpc/src/swap_reconciliation.rs`
- Modify: `vtorrent-rpc/src/server.rs`
- Test: `vtorrent-rpc/src/handlers/swap/tests.rs`
- Test: `vtorrent-rpc/src/server/server_tests.rs`

**Interfaces:**
- Consumes: existing `verify_wallet_auth`, `parse_hash32`, `now_secs_mock`, `swap_recovery::persist_for_wallet`, `vtorrent_wallet_service::swap_policy::{verify_vtr_swap_funding, MIN_BTC_SWAP_WINDOW, SWAP_CLAIM_SAFETY_MARGIN}`, `BtcHtlc::build_script`, `resolve_btc_peers`, `BtcWallet::verify_swap_funding`, existing `SwapState`/`SwapStatus` fields.
- Produces:
```rust
// vtorrent-rpc/src/models.rs
pub struct ImportBtcFundingRequest { pub order_id: String, pub btc_funding_txid: String, pub btc_refund_address: String, pub btc_expiry: u32, pub passphrase: Zeroizing<String>, pub otp_code: Option<String> }
pub struct BtcFundingInfo { pub txid: String, pub refund_address: String, pub amount_satoshis: u64, pub expiry: u32 }
pub struct ImportBtcFundingResponse { pub order_id: String, pub btc_funding: BtcFundingInfo, pub status: String }

// vtorrent-rpc/src/handlers/swap.rs
pub async fn import_btc_funding(State(state): State<Arc<AppState>>, Json(req): Json<ImportBtcFundingRequest>) -> RpcResult<Json<ImportBtcFundingResponse>>;
pub async fn import_btc_funding_with_wif(state: &AppState, req: ImportBtcFundingRequest, wif: &str) -> RpcResult<ImportBtcFundingResponse>;
// internal testable helper mirroring claim_btc_with_verification:
async fn import_btc_funding_with_verification(
    state: &AppState,
    req: ImportBtcFundingRequest,
    wif: &str,
    verify: impl AsyncFnOnce(&vtorrent_btc::htlc::BtcHtlc, [u8; 32]) -> RpcResult<()>,
) -> RpcResult<ImportBtcFundingResponse>;

// vtorrent-rpc/src/swap_reconciliation.rs
pub struct SwapStatusResponse { /* existing */ pub btc_funding: Option<crate::models::BtcFundingInfo> }
pub(crate) fn btc_funding_info(swap: &SwapState) -> Option<BtcFundingInfo>;
```
- `import_btc_funding_with_wif`: require wallet unlocked; derive local maker `V…` from WIF (same as `import_match_with_wif`); parse `order_id` via `parse_hash32`; parse `btc_funding_txid` display order via `bitcoin::Txid::from_str` to internal bytes; validate refund address with `bitcoin::Address<NetworkUnchecked>::require_network(*state.btc_network)`; validate order ownership/terms (`order.preimage.is_some()`, `order.maker_address == local_maker`, `target_asset == "BTC"`, `target_amount > 0`, `hash_lock`/`funding_txid`/`maker_btc_address` present); require swap entry exists; idempotent/conflict check; validate `btc_expiry` bounds (using `now = now_secs_mock` and order expiry) and `verify_vtr_swap_funding`; build `BtcHtlc { hash_lock, recipient: maker_btc_address, refund_address, expiry: req.btc_expiry, amount: order.target_amount, network }` and `build_script()`; invoke verification closure. Production closure resolves peers with `resolve_btc_peers` and calls `BtcWallet::verify_swap_funding(&htlc, txid, &peers, now)`.
- After verification, under `state.swaps.write()` re-check conflicts, build `updated = current.clone()`, set `btc_funding_txid`, `maker_btc_address`, `taker_btc_refund_address`, `btc_amount`, `btc_expiry`, `btc_funding_raw = None`, `status = SwapStatus::BtcFunded` (or `refresh_status()`); persist `updated` with `persist_for_wallet(state, &order, Some(&updated), Some(wif))` while holding the lock; only then assign `*current = updated`. Do not alter preimage/claim/refund fields.
- `ImportBtcFundingResponse` uses display txid `bitcoin::Txid::from_byte_array(txid).to_string()`, refund address, amount, expiry, status `"BtcFunded"`.
- `btc_funding_info(swap)`: `Some(BtcFundingInfo { txid: display-order, refund_address, amount_satoshis, expiry })` only when `btc_funding_txid`, `taker_btc_refund_address`, `btc_amount > 0`, and `btc_expiry > 0` are present; `get_swap_status`/`reconcile_swap` populate `btc_funding`, and serialize it omitted when None.
- Route: add `"/api/v1/swap/import-btc-funding"` in the protected router in `vtorrent-rpc/src/server.rs`.

- [ ] **Step 1: Write failing handler/status/route tests**

Add tests in `handlers/swap/tests.rs` using existing `recovery_fixture`/`fixture` patterns and the injectable verification helper (no real BTC network needed for handler tests):
```rust
import_btc_funding_records_verified_terms_and_journals:
  // maker order with VTR HTLC funded 6 confs and local SwapState; display txid, refund address, valid expiry;
  // verify closure asserts htlc hash_lock/recipient/refund/expiry/amount/network; response fields;
  // state.swaps[order_id] has internal txid bytes, refund, amount, expiry, BtcFunded; journal persists on restart;
  // claim_btc_with_verification can proceed past the old missing-expiry window guard.
import_btc_funding_roundtrips_display_order_txid:
  // request uses bitcoin::Txid::from_byte_array(txid).to_string(); response/status txid equals that exact string;
  // stored swap.btc_funding_txid == internal bytes.
import_btc_funding_is_idempotent_and_rejects_conflicts:
  // same request returns success/no state change; different txid or refund address returns BadRequest and unchanged state.
import_btc_funding_rejects_unauthorized_or_wrong_order:
  // locked wallet/locked auth, wrong WIF/wrong maker address, unknown order, no swap state,
  // taker-imported/no-preimage order, missing hash_lock/funding_txid/maker_btc_address reject; no state/journal changes.
import_btc_funding_validates_expiry_and_funding_verification:
  // expiry <= now + MIN_BTC_SWAP_WINDOW or expiry + SWAP_CLAIM_SAFETY_MARGIN > order.expiry rejects;
  // invalid/malformed txid, wrong-network refund address, verify closure error rejects with no state/journal changes;
  // valid long-order expiry funded earlier and imported later is accepted when script-verified.
import_btc_funding_persistence_failure_leaves_memory_unchanged:
  // force swap recovery persistence failure (follow existing persistence-failure test pattern);
  // returns error and swap in memory does not have imported funding fields.
swap_status_exposes_recorded_btc_funding:
  // get_swap_status/reconcile_swap include btc_funding with display txid/refund/amount/expiry; absent -> omitted/null.
```
Add to `server_tests.rs` protected route/auth coverage:
```rust
swap_import_btc_funding_route_requires_api_key_when_configured:
  // with API-key state, POST /api/v1/swap/import-btc-funding without key is 401/403 (follow existing auth tests);
  // with key reaches handler (missing order -> 400, not auth failure).
```
- [ ] **Step 2: Run focused tests to verify failure**

Run from repo root:
`mkdir -p target/test-tmp && TMPDIR="$PWD/target/test-tmp" TMP="$PWD/target/test-tmp" TEMP="$PWD/target/test-tmp" cargo test -p vtorrent-rpc handlers::swap::tests::import_btc_funding`
and the status/server tests (`cargo test -p vtorrent-rpc swap_status_exposes_recorded_btc_funding` / `swap_import_btc_funding_route_requires_api_key_when_configured`). Expected: FAIL (missing models/handler/route).

- [ ] **Step 3: Implement models, handler, status field/helper, route**

Follow the exact validation/order/persistence rules above; keep error strings clear/bounded, no secret/passphrase logging. Update existing `SwapStatusResponse` constructors/tests for the new optional field.

- [ ] **Step 4: Run focused and crate tests, fmt/clippy**

```bash
TMPDIR="$PWD/target/test-tmp" TMP="$PWD/target/test-tmp" TEMP="$PWD/target/test-tmp" cargo test -p vtorrent-rpc handlers::swap
TMPDIR="$PWD/target/test-tmp" TMP="$PWD/target/test-tmp" TEMP="$PWD/target/test-tmp" cargo test -p vtorrent-rpc
cargo fmt --all -- --check
TMPDIR="$PWD/target/test-tmp" TMP="$PWD/target/test-tmp" TEMP="$PWD/target/test-tmp" cargo clippy --workspace --all-targets --all-features -- -D warnings
```
Expected: PASS, fmt/clippy clean.

- [ ] **Step 5: Commit**

```bash
git add vtorrent-rpc/src/models.rs vtorrent-rpc/src/handlers/swap.rs vtorrent-rpc/src/swap_reconciliation.rs vtorrent-rpc/src/server.rs vtorrent-rpc/src/handlers/swap/tests.rs vtorrent-rpc/src/server/server_tests.rs
git commit -m "feat(swap): import verified taker BTC funding on maker"
```

---

### Task 2: Tauri command and frontend API/types

**Files:**
- Modify: `vtorrent-tauri/src/commands/dex.rs`
- Modify: `vtorrent-tauri/src/main.rs`
- Modify: `vtorrent-tauri/src/commands/dex.rs` tests or add inline `#[cfg(test)]` module as existing pattern
- Modify: `vtorrent-ui/src/hooks/useNode.tsx`
- Create: `vtorrent-ui/src/hooks/useNode.btcFunding.test.ts` (follow `useNode.retry.test.ts` patterns)

**Interfaces:**
- Consumes: Task 1 `ImportBtcFundingRequest`, `BtcFundingInfo`, `ImportBtcFundingResponse`, `import_btc_funding_with_wif`.
- Produces:
```rust
// vtorrent-tauri/src/commands/dex.rs
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportSwapBtcFundingArgs {
    pub order_id: String,
    pub btc_funding_txid: String,
    pub btc_refund_address: String,
    pub btc_expiry: u32,
    pub passphrase: String,
    pub otp_code: Option<String>,
}
#[tauri::command]
pub async fn import_swap_btc_funding(
    state: tauri::State<'_, AppState>,
    args: ImportSwapBtcFundingArgs,
) -> Result<vtorrent_rpc::models::ImportBtcFundingResponse>;
```
  Modeled on `import_swap_match`: node handle required (`TauriError::NodeError("Node not running")`), `authorize_wallet`, `sync_swap_wallet`, clone `wallet_wif` (or locked error), call `import_btc_funding_with_wif`, map `RpcError` via existing `TauriError::from`. Register command in `main.rs`.
```ts
// vtorrent-ui/src/hooks/useNode.tsx
export interface BtcFundingInfo { txid: string; refundAddress: string; amountSatoshis: number; expiry: number }
export interface ImportSwapBtcFundingRequest { orderId: string; btcFundingTxid: string; btcRefundAddress: string; btcExpiry: number; passphrase: string; otpCode?: string }
export interface ImportSwapBtcFundingResult { orderId: string; btcFunding: BtcFundingInfo; status: string }
export async function importSwapBtcFunding(req: ImportSwapBtcFundingRequest): Promise<ImportSwapBtcFundingResult>;
// SwapChainStatus adds: btcFunding?: BtcFundingInfo | null
```
- Tauri invoke path: `tauriInvoke<ImportSwapBtcFundingResult>('import_swap_btc_funding', { args: req })`, camel-case result; browser path: `rpcPost('/api/v1/swap/import-btc-funding', { order_id: req.orderId, btc_funding_txid: req.btcFundingTxid, btc_refund_address: req.btcRefundAddress, btc_expiry: req.btcExpiry, passphrase: req.passphrase, otp_code: req.otpCode ?? null })` camel-casing result, matching existing `importSwapMatch`. `getSwapStatus` camel mapping already maps `btc_funding` -> `btcFunding`; ensure types/fixtures compile.

- [ ] **Step 1: Write failing tests**
  - Tauri: add command tests with mock app/state (follow existing command tests): offline node returns `NodeError("Node not running")` before wallet work; handler error maps to TauriError; valid args validate/pass through (if full app fixture heavy, test command using a minimal NodeHandle fixture consistent with existing `commands/torrent.rs` retry tests).
  - Frontend `useNode.btcFunding.test.ts`: mock `../api` (isTauri/tauriInvoke/rpcPost) as in `useNode.retry.test.ts`; test Tauri path invokes `import_swap_btc_funding` with `{args: req}` and camel-cases `{order_id, btc_funding:{txid,refund_address,amount_satoshis,expiry},status}` to `{orderId, btcFunding:{txid,refundAddress,amountSatoshis,expiry},status}`; browser path POSTs snake_case body to `/api/v1/swap/import-btc-funding`; errors propagate; status camel mapping of `btc_funding` covered via `getSwapStatus` or type/fixture test.

Run from repo root / vtorrent-ui:
```bash
TMPDIR="$PWD/target/test-tmp" TMP="$PWD/target/test-tmp" TEMP="$PWD/target/test-tmp" cargo test -p vtorrent-tauri commands::dex
cd vtorrent-ui && TMPDIR="$PWD/../target/test-tmp" TMP="$PWD/../target/test-tmp" TEMP="$PWD/../target/test-tmp" pnpm test -- src/hooks/useNode.btcFunding.test.ts
```
Expected: FAIL (command/types/function absent).

- [ ] **Step 2: Implement command, registration, frontend types/API**

Update `main.rs` invoke handler; add tests and frontend test mocks. Update any existing `SwapChainStatus` fixtures/types if required (field optional; no forced updates unless TS complains).

- [ ] **Step 3: Run focused and crate/frontend checks**

```bash
TMPDIR="$PWD/target/test-tmp" TMP="$PWD/target/test-tmp" TEMP="$PWD/target/test-tmp" cargo test -p vtorrent-tauri commands::dex
TMPDIR="$PWD/target/test-tmp" TMP="$PWD/target/test-tmp" TEMP="$PWD/target/test-tmp" cargo test -p vtorrent-tauri
cargo fmt --all -- --check
cd vtorrent-ui && TMPDIR="$PWD/../target/test-tmp" TMP="$PWD/../target/test-tmp" TEMP="$PWD/../target/test-tmp" pnpm test -- src/hooks/useNode.btcFunding.test.ts && TMPDIR="$PWD/../target/test-tmp" TMP="$PWD/../target/test-tmp" TEMP="$PWD/../target/test-tmp" pnpm lint && pnpm exec tsc --noEmit
```
Expected: PASS.

- [ ] **Step 4: Commit**

```bash
git add vtorrent-tauri/src/commands/dex.rs vtorrent-tauri/src/main.rs vtorrent-ui/src/hooks/useNode.tsx vtorrent-ui/src/hooks/useNode.btcFunding.test.ts
git commit -m "feat(swap): add Tauri and frontend BTC funding import API"
```

---

### Task 3: SwapWorkspace copy/import UI and tests

**Files:**
- Modify: `vtorrent-ui/src/components/SwapWorkspace.tsx`
- Modify: `vtorrent-ui/src/components/SwapWorkspace.test.tsx`

**Interfaces:**
- Consumes: Task 2 `importSwapBtcFunding`, `BtcFundingInfo`, `SwapChainStatus.btcFunding`.
- Produces: copy block `data-testid="btc-funding-details"` with exact JSON keys `order_id`, `btc_funding_txid`, `btc_refund_address`, `btc_expiry`; maker import textarea/button `data-testid="import-btc-funding"`; existing workspace actions unchanged except `btcFunded` includes recorded `status.btcFunding`.

- [ ] **Step 1: Write failing component tests**

Update `SwapWorkspace.test.tsx` backend mock with `importBtcFunding: vi.fn()` mapped to `importSwapBtcFunding`; add fixtures/tests:
```tsx
taker_sees_copyable_btc_funding_details:
  // status has btcFunding {txid,refundAddress,amountSatoshis,expiry}; matched taker;
  // testid btc-funding-details text contains exact JSON fields/expiry/display txid; copy button calls clipboard.
maker_imports_btc_funding_and_transitions_to_claim:
  // matched maker order (makerAddress VMe), status fundedVtr without btcFunding;
  // textarea paste JSON {order_id, btc_funding_txid, btc_refund_address, btc_expiry}, passphrase, click Import BTC funding;
  // backend.importBtcFunding called with {orderId, btcFundingTxid, btcRefundAddress, btcExpiry, passphrase};
  // status refresh returns fundedVtr + btcFunding; Claim BTC button/action appears; onRefresh called.
maker_import_validation_error_is_inline:
  // malformed JSON/missing fields or backend rejection shows error text, does not call API for invalid JSON;
  // existing taker single-node flow and copy/import match tests remain green.
```
Run from `vtorrent-ui`: `TMPDIR="$PWD/../target/test-tmp" TMP="$PWD/../target/test-tmp" TEMP="$PWD/../target/test-tmp" pnpm test -- src/components/SwapWorkspace.test.tsx`
Expected: FAIL (UI/testids/handler absent).

- [ ] **Step 2: Implement workspace UI**

- Import `importSwapBtcFunding`.
- Define `btcFunding = status?.btcFunding ?? null`, `btcFunded = Boolean(btc?.funding || btcFunding)`.
- Render copy block when `btcFunding` exists (JSON string from `order_id: selected.id`, `btc_funding_txid: btcFunding.txid`, `btc_refund_address: btcFunding.refundAddress`, `btc_expiry: btcFunding.expiry`), with copy button and escaped plain text; no secrets.
- Maker waiting-for-BTC-funding branch: add JSON textarea (placeholder e.g. `Paste the taker's BTC funding JSON`), passphrase input with unique placeholder (`Maker wallet passphrase`), optional 2FA input, **Import BTC funding** button (`data-testid="import-btc-funding"`), inline error/success state. Parse JSON client-side; require string order_id/btc_funding_txid/btc_refund_address and number btc_expiry; use selected order id for API request; call `importSwapBtcFunding`, handle error, on success set message, `loadStatus(selected.id)`, `onRefresh()`. Loading/disabled states prevent double-submit.
- Ensure maker transitions to **Claim BTC** when `status.btcFunding` appears, and taker after funding still reaches existing claim flow. Keep existing VTR/single-node behavior and test selectors working.

- [ ] **Step 3: Run focused and full frontend checks**

```bash
cd vtorrent-ui
TMPDIR="$PWD/../target/test-tmp" TMP="$PWD/../target/test-tmp" TEMP="$PWD/../target/test-tmp" pnpm test -- src/components/SwapWorkspace.test.tsx
TMPDIR="$PWD/../target/test-tmp" TMP="$PWD/../target/test-tmp" TEMP="$PWD/../target/test-tmp" pnpm test && TMPDIR="$PWD/../target/test-tmp" TMP="$PWD/../target/test-tmp" TEMP="$PWD/../target/test-tmp" pnpm lint && pnpm exec tsc --noEmit
```
Expected: PASS.

- [ ] **Step 4: Commit**

```bash
git add vtorrent-ui/src/components/SwapWorkspace.tsx vtorrent-ui/src/components/SwapWorkspace.test.tsx
git commit -m "feat(ui): copy and import separate-client BTC funding details"
```

---

### Task 4: Docs, two-client live field journey, evidence update, and release gate

**Files:**
- Modify: `docs/rpc-api.md`
- Modify: `docs/atomic-swap-protocol.md`
- Modify: `docs/public-testnet.md`
- Modify: `docs/torrent-testnet-audit-2026-12-14.md`
- Modify: `docs/testnet-vision.md`

**Interfaces:**
- Consumes: Tasks 1-3 implementation + release binaries; live `seed3.vtorrent.org` public testnet and shared BTC faucet/peer.
- Produces: documented import flow; honest live independent-client swap evidence (txids/heights/statuses); final release gate evidence on clean tree.

- [ ] **Step 1: Update API/protocol docs**

- `docs/rpc-api.md`: document protected `POST /api/v1/swap/import-btc-funding` request/response fields (display-order txid, expiry, auth/maker-only rules, idempotency/conflict errors, six-confirmation verification, journal durability), and optional `btc_funding` field in `GET /api/v1/swap/:id/status` / reconcile responses; note `btc-claim` still fresh-verifies.
- `docs/atomic-swap-protocol.md`: update "A taker on a separate node" with the funding handoff step: taker copies `{order_id, btc_funding_txid, btc_refund_address, btc_expiry}` from status/UI; maker imports via RPC/UI; maker verifies exact HTLC/funding then claims BTC; taker observes claim/preimage and claims VTR; mention six confirmations and txid display order.

- [ ] **Step 2: Rebuild release clients and repeat the live two-client swap**

Run `cargo build --release -p vtorrent-daemon` (and desktop build if needed for UI evidence). Repeat the two-client public-testnet swap against `seed3.vtorrent.org`:
- Obtain a consistent chain snapshot: briefly stop `vtr-testnet-seed3` follower, copy `data/seed3/chain.db` to `/root/` with timestamp, immediately restart `seed3`, verify healthy; transfer snapshot locally (use direct `ssh ... cat` if rsync stalls; previous ~58s), verify it loads.
- Start independent maker/taker release daemons from copied chain, separate data dirs/ports/wallets/BTC seeds pointing at `seed3.vtorrent.org:18448`; import maker/taker WIFs (`WKDp3…` / `WHor…`), unlock; confirm BTC SPV sync and wallets.
- Claim live BTC faucet to taker BTC address; wait 6 confirmations; restart taker (or wait sync) so taker observes taker BTC balance.
- Maker places/matches order (10 VTR / 50,000 sats BTC, 86400s expiry); wait VTR funding 6 confirmations.
- Taker `import-match`, `btc-fund`; wait BTC funding 6 confirmations (shared auto-miner); taker `btc-reconcile` reports funded (capture txid/height).
- Taker reads `GET /api/v1/swap/{id}/status` to get `btc_funding`; construct exact copy JSON with `order_id`, display `btc_funding.txid`, `btc_refund_address`, `btc_expiry`.
- Maker calls `POST /api/v1/swap/import-btc-funding` with passphrase; verify response/status `btc_funding` and journal state; maker `btc-claim` succeeds and broadcasts claim txid.
- Wait BTC claim 6 confirmations; taker `btc-reconcile` observes claim/preimage (or auto claim), taker `vtr-claim` with passphrase/empty preimage; wait VTR claim 6 confirmations; verify maker/taker statuses show VTR/BTC `claimed`, record all txids/heights.
- Clean up local daemons/temp dirs and remove host snapshot file; verify `seed3` BTC/faucet/seed services healthy. Record exact results and any limitations (e.g., if desktop GUI not manually clicked, say so).

- [ ] **Step 3: Update evidence docs and commit**

Update `docs/public-testnet.md` (live field journey evidence), `docs/torrent-testnet-audit-2026-12-14.md` (shared BTC environment/exchange rows: independent-client swap field journey verified if completed, with txids/limitations; remaining Linux/Windows smoke/soak), and `docs/testnet-vision.md` (field journey status). Do not claim desktop GUI **Get test BTC** click unless actually run. Commit docs:
```bash
git add docs/rpc-api.md docs/atomic-swap-protocol.md docs/public-testnet.md docs/torrent-testnet-audit-2026-12-14.md docs/testnet-vision.md
git commit -m "docs(swap): document and verify separate-client BTC funding handoff"
```

- [ ] **Step 4: Run full release gate on clean tree**

Rebuild frontend dist if present/stale (`mkdir -p target/test-tmp && TMPDIR="$PWD/target/test-tmp" TMP="$PWD/target/test-tmp" TEMP="$PWD/target/test-tmp" pnpm --dir vtorrent-ui build`), ensure clean `git status`, then:
```bash
TMPDIR="$PWD/target/test-tmp" TMP="$PWD/target/test-tmp" TEMP="$PWD/target/test-tmp" RUN_DESKTOP_E2E=1 scripts/release-check.sh
```
Expected: `result=ok`; record exact commit, workspace/frontend/torrent-tools counts, desktop E2E, audit consumer warning, `.deb` size/SHA-256. If code changes are required after field/gate findings, fix in one wave, re-review, and rerun the gate.

- [ ] **Step 5: Whole-branch review handoff**

Run whole-branch review against spec + plan; fix load-bearing findings and scoped re-review; report exact evidence/limitations to user for merge choice. Do not push or merge without user choice.
