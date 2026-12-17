# Per-Session Incentive Payment Failures Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Persist and surface incentive payment failure reasons per torrent session, map ledger failures to sessions, and add a session-scoped Retry payment action.

**Architecture:** Add bounded failure metadata to `PeerBandwidthAccount` and aggregate it in `IncentiveSummary`, with worker/ledger recording in desktop and daemon settlement paths. Merge live account failures with ledger debt failures by info hash in RPC/Tauri session lists, expose a deduplicated retry queue consumed by both settlement workers, and render notices/retry/CSV in the desktop UI.

**Tech Stack:** Rust (edition 2021), serde/serde_json, tokio mpsc workers, axum RPC, Tauri 2 commands, React/TypeScript/Tailwind, Vitest.

**Spec:** [2026-12-17-incentive-payment-failures-design.md](../specs/2026-12-17-incentive-payment-failures-design.md)

## Global Constraints

- Work only on `feat/incentive-failure-mapping`; keep v2.0.0 frozen; do not push or merge without the user's choice.
- No new external dependencies; workspace/path deps only. Do not change consensus, wallet/signing, torrent wire, settlement cadence/caps/budgets, or chat.
- Failure reasons are local, bounded, sanitized display text: trim, collapse whitespace/control characters, max 256 UTF-8 bytes on a character boundary, fallback `"incentive payment failed"`. Never include secrets; logs keep existing safe warning behavior.
- Session response merge rule per info hash: `failed_payment_peers = max(live_count, ledger_failed_count)`, `last_payment_error = live newest error or ledger newest error`, `next_payment_retry_at = min positive of live/ledger retry times`. Malformed/unreadable ledger data is ignored safely; ledger keys parse as `<40-hex info_hash>:<peer>:<epoch>`.
- Retry action is session-scoped and authenticated (Tauri command + protected RPC route), deduplicated/bounded, resolves info hash from existing session ID only, and never clears unpaid/pending/in-flight payments or bypasses wallet unlock, budget, cap, holding, pending-transaction, or removal rules.
- Journal/ledger writes remain atomic and preserve existing state-version/idempotency rules; retry clears failure backoff/error only.
- No breaking changes to existing persisted state: new account/ledger fields use serde defaults; existing v1 journal and v1/v2 ledger payloads remain readable.
- Use `TMPDIR="$PWD/target/test-tmp" TMP="$PWD/target/test-tmp" TEMP="$PWD/target/test-tmp"` for cargo tests (mkdir -p first; `/tmp` nearly full). Format/clippy clean; comments minimal/public doc comments only.
- Preserve existing API/test behavior; update all session/response fixtures/types for the new optional/defaulted fields.

## Review Focus

1. **Failure text safety/bounds** (control characters, newlines, oversized UTF-8, empty/None error): sanitized before storage/display, never logs secrets, UI renders escaped text; tests in Tasks 1, 4, 5.
2. **Live vs ledger failure mapping** (same session with live and ledger failures, restored ledger-only debt, multiple peers, malformed/unreadable ledger, nonmatching info hash): merge uses max count/live-preferred error/min positive retry; no false failure on healthy sessions; tests in Tasks 3, 4.
3. **Retry semantics/access safety** (unknown session, duplicate clicks, locked wallet/insufficient funds, matching vs nonmatching accounts/debts, pending/in-flight/unpaid preservation, budget/cap/removal): only matching info hash resets backoff/error; worker retries on next pass; failures re-record reason/backoff; no payment bypass; tests in Tasks 2, 3, 4.
4. **Durability/format compatibility** (old account/journal/ledger JSON without new fields, state_version increments, desktop vs daemon ledger field differences, atomic save failures): old data deserializes cleanly; fields persist/round-trip; failed writes don't claim reset; tests in Tasks 1, 2, 3, 4.
5. **API/UI contract & regression** (Torrent/Earnings/CSV fields, escaping, retry button disabled/error feedback, existing tests/types): all existing flows remain green; optional/default fields don't break older responses or CSV callers; tests in Tasks 4, 5.

---

### Task 1: Account failure metadata and summary aggregation

**Files:**
- Modify: `vtorrent-torrent/src/incentive.rs`
- Test: inline `vtorrent-torrent/src/incentive.rs` tests

**Interfaces:**
- Consumes: existing `PeerBandwidthAccount`, `IncentiveSummary`, `aggregate_summary`, `payment_retry_backoff`, `now_secs`.
- Produces:
```rust
pub const MAX_PAYMENT_ERROR_BYTES: usize = 256;
pub fn sanitize_payment_error(error: Option<&str>) -> String;

impl PeerBandwidthAccount {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_payment_error: Option<String>;
    #[serde(default)]
    pub last_payment_failed_at: u64;

    pub fn payment_failed_with_error_at(&mut self, error: Option<&str>, now: u64);
    pub fn retry_payment_now(&mut self);
}
pub struct IncentiveSummary {
    // existing fields unchanged plus:
    pub failed_payment_peers: usize,
    pub last_payment_error: Option<String>,
    pub next_payment_retry_at: u64,
}
```
- `payment_failed_with_error_at`: performs existing `failures += 1`, `next_attempt = now + payment_retry_backoff(failures)`, `payment_in_flight=false`; sets `last_payment_error = Some(sanitize_payment_error(error))` and `last_payment_failed_at=now`; increments `state_version` once. Existing `payment_failed`/`payment_failed_at` delegate with `None` (generic reason).
- `record_payment_broadcast`, `mark_paid`, `payment_confirmed` clear `last_payment_error=None`/`last_payment_failed_at=0` in addition to existing success bookkeeping.
- `retry_payment_now`: if `failures>0 || next_attempt>0 || last_payment_error.is_some() || last_payment_failed_at>0`, set `failures=0`, `next_attempt=0`, clear error/timestamp, increment `state_version`; keep unpaid/pending/in-flight fields unchanged.
- `aggregate_summary`: failed account = `failures>0 || last_payment_error.is_some()`; `failed_payment_peers` count; `last_payment_error` from failed account with greatest `(last_payment_failed_at, last_settlement)` (tie deterministic by peer address/iteration key not required beyond stable); `next_payment_retry_at` minimum positive `next_attempt` among failed accounts else 0.
- Preserve old account journal serde compatibility with `#[serde(default)]`.

- [ ] **Step 1: Write failing incentive tests**
```rust
sanitize_payment_error_trims_bounds_and_removes_controls:
  // Some("  insufficient\n\tfunds  ") => "insufficient funds"; None/empty/control-only => "incentive payment failed";
  // >256-byte UTF-8 input truncated <=256 bytes on char boundary; no control chars.
payment_failed_records_reason_backoff_and_clears_on_success:
  // payment_failed_with_error_at(Some("insufficient funds"),1000) => failures=1,next_attempt=1005,
  // last_payment_error Some(...), last_payment_failed_at=1000, state_version incremented;
  // record_payment_broadcast/mark_paid/payment_confirmed clear error+timestamp; existing backoff tests stay green.
retry_payment_now_clears_failure_state_without_touching_debt:
  // account with unpaid_satoshis/pending_payment/failure fields; retry clears failures/next/error/failed_at,
  // increments state_version, preserves unpaid/pending/in-flight; no-op/idempotent when already clean.
aggregate_summary_maps_failed_peers_latest_error_and_earliest_retry:
  // accounts: healthy, two failed with errors at t=100/200 and next_attempt 300/150, one failure counter legacy no error;
  // summary.failed_payment_peers == expected, last_payment_error newest, next_payment_retry_at == 150.
old_account_json_defaults_failure_fields:
  // JSON without last_payment_error/last_payment_failed_at deserializes; round-trip includes fields when set.
```
- [ ] **Step 2: Run tests to verify failure**

Run: `TMPDIR="$PWD/target/test-tmp" TMP="$PWD/target/test-tmp" TEMP="$PWD/target/test-tmp" cargo test -p vtorrent-torrent incentive::tests`
Expected: FAIL because fields/methods/sanitizer do not exist.

- [ ] **Step 3: Implement account failure metadata and summary aggregation.**

Add sanitizer/methods/fields/summary aggregation; update all `PeerBandwidthAccount`/`IncentiveSummary` literal constructors/tests in workspace (compile ripple) with defaults. Keep `payment_retry_backoff` behavior unchanged.

- [ ] **Step 4: Run tests to verify pass**

Run command from Step 2 and `cargo test -p vtorrent-torrent` with TMP env. Expected PASS.

- [ ] **Step 5: Commit**

```bash
git add vtorrent-torrent/src/incentive.rs
git commit -m "feat(torrent): record per-peer incentive payment failures"
```

---

### Task 2: Shared RPC retry/ledger state and desktop worker behavior

**Files:**
- Modify: `vtorrent-rpc/src/state.rs` (new shared state fields + both constructors)
- Modify: `vtorrent-tauri/src/commands/node.rs` (set `rpc_state.incentive_ledger_path`)
- Modify: `vtorrent-tauri/src/incentive/worker.rs` (record error, sanitize ledger errors, drain retry queue/reset matching state)
- Modify: `vtorrent-tauri/src/incentive/ledger.rs` (retry/error helper/clearing if needed)
- Test: inline `vtorrent-rpc/src/state.rs`, `vtorrent-tauri/src/incentive/worker.rs`, `ledger.rs` tests

**Interfaces:**
- Consumes: Task 1 `sanitize_payment_error`, `payment_failed_with_error_at`, `retry_payment_now`.
- Produces:
```rust
// vtorrent-rpc/src/state.rs AppState fields
pub incentive_ledger_path: Option<std::path::PathBuf>,
pub incentive_retry_requests: Arc<std::sync::Mutex<Vec<[u8; 20]>>>;
// initialized None / Vec::new() in both new_with_shared and new.
```
- Tauri node start sets `rpc_state.incentive_ledger_path = Some(data_dir.join("incentive-ledger.json"))` beside `torrent_state_path`.
- Tauri worker:
  - Capture `incentive_retry_requests` Arc before moving into task.
  - At start of each 5s settlement pass (before payment due selection), drain queue under mutex (`std::mem::take`): for each info hash, reset matching live session accounts via `retry_payment_now`, increment state_version/journal-upsert updates; reset matching desktop ledger debts: `last_error=None`, `next_attempt_at=0` (keep unpaid/pending/in-flight, `last_attempt_at` may stay), mark ledger changed and save; then proceed with normal due-payment selection in same pass.
  - Failed live session payment result: call `account.payment_failed_with_error_at(result.error.as_deref(), now)` instead of `payment_failed()`.
  - Failed ledger result: `debt.last_error = Some(sanitize_payment_error(result.error.as_deref()))` (success clears `last_error`/`next_attempt_at` already); preserve existing 300s retry/next behavior unless already backoff; sanitize.
- Retry queue must not grow unbounded; preserve order/dedup later in Task 4 producer (worker can also dedup drain).
- Tests:
```rust
desktop_worker_records_payment_failure_reason_and_clears_on_broadcast:
  // failed PaymentResult error "insufficient funds" applied to session account => reason/failures/next_attempt set,
  // journal account carries fields; successful broadcast clears reason/timestamp.
desktop_retry_request_resets_only_matching_session_and_ledger_debt:
  // retry queue with info_hash A; sessions A/B accounts, ledger debts A/B;
  // after worker drain: A account failures/next/error cleared with state_version bump and journal update,
  // A debt last_error/next_attempt_at cleared, B untouched, unpaid/pending/in_flight preserved, ledger saved;
  // due payment emitted for A in same pass if budget/unlock permit; locked/insufficient failure re-records reason.
desktop_ledger_failure_error_is_sanitized:
  // ledger failure with control/long/None error stores bounded safe reason; success clears; old ledger JSON serde defaults.
```
- [ ] **Step 1: Write failing state/worker tests** (assertions above; use existing worker ledger/session fixtures; no long sleeps).
- [ ] **Step 2: Run focused tests to verify failure**

Run: `TMPDIR="$PWD/target/test-tmp" TMP="$PWD/target/test-tmp" TEMP="$PWD/target/test-tmp" cargo test -p vtorrent-rpc state::tests && TMPDIR="$PWD/target/test-tmp" TMP="$PWD/target/test-tmp" TEMP="$PWD/target/test-tmp" cargo test -p vtorrent-tauri incentive::`
Expected: FAIL because fields/helpers/behavior absent.

- [ ] **Step 3: Implement shared state fields and desktop worker retry/error behavior.**

Add fields to both RpcAppState constructors; set path in Tauri node; update worker loop/helpers and ledger handling. Keep all existing worker recovery/settlement/removal tests green; update any session/settings fixtures.

- [ ] **Step 4: Run tests to verify pass**

Run command from Step 2 and `cargo test -p vtorrent-tauri` (or focused + full if feasible) with TMP env. Expected PASS.
- [ ] **Step 5: Commit**

```bash
git add vtorrent-rpc/src/state.rs vtorrent-tauri/src/commands/node.rs vtorrent-tauri/src/incentive/worker.rs vtorrent-tauri/src/incentive/ledger.rs
git commit -m "feat(incentive): record desktop payment failures and process retries"
```

---

### Task 3: Daemon worker/ledger parity

**Files:**
- Modify: `vtorrent-daemon/src/incentive_ledger.rs` (add last_error + methods/tests; preserve failures/next_attempt fields)
- Modify: `vtorrent-daemon/src/main.rs` (set `rpc_state.incentive_ledger_path`; capture retry queue; record errors; drain retries/reset matching accounts/debts)
- Test: inline `incentive_ledger.rs` and daemon tests (`#[cfg(test)]` modules in main.rs or helper module)

**Interfaces:**
- Consumes: Task 1 account methods/sanitizer; Task 2 `RpcAppState.incentive_ledger_path`/`incentive_retry_requests`.
- Produces:
  - Daemon `IncentiveDebt` adds `#[serde(default)] pub last_error: Option<String>`; `confirm_payment` clears `last_error` along with failures/next_attempt; add `pub fn payment_failed_with_error(&mut self, now: u64, error: Option<&str>)` setting sanitized `last_error` + existing failure/backoff; keep `payment_failed(now)` delegating generic.
  - Daemon `main.rs` sets `rpc_state.incentive_ledger_path = Some(incentive_ledger_path.clone())` once ledger path known (before worker/server consumers; can set near torrent state path using `data_dir.join("incentive-ledger.json")`).
  - Daemon settlement worker captures retry queue and mirrors Task 2 behavior: drain at pass start, reset matching live accounts with `retry_payment_now` and matching ledger debts (`last_error=None`, `failures=0`, `next_attempt=0`) under existing locking/save rules, preserve unpaid/pending/in-flight, then normal due selection. Session failure calls `payment_failed_with_error_at(result.error.as_deref(), now)`; ledger failure calls `payment_failed_with_error(now, result.error.as_deref())`; successful ledger broadcast clears `last_error`.
- Tests:
```rust
daemon_ledger_failure_records_sanitized_error_and_clears_on_success:
  // payment_failed_with_error stores bounded safe error + backoff; confirm_payment clears; old ledger JSON defaults missing last_error;
  // retry_ready/outstanding/removal behavior unchanged.
daemon_retry_request_resets_only_matching_session_and_ledger_debt:
  // mirrors desktop test: info_hash A reset, B untouched, unpaid/pending/in-flight preserved, journal+ledger saved;
  // due payment emitted same pass when wallet/budget permit; failed retry re-records reason.
daemon_records_session_payment_failure_reason:
  // failed PaymentResult stores reason on live account/journal; success clears.
```
- [ ] **Step 1: Write failing daemon tests.**
- [ ] **Step 2: Run focused tests to verify failure**

Run: `TMPDIR="$PWD/target/test-tmp" TMP="$PWD/target/test-tmp" TEMP="$PWD/target/test-tmp" cargo test -p vtorrent-daemon --bin vtorrent-daemon`
Expected: FAIL because last_error/retry/error methods absent.

- [ ] **Step 3: Implement daemon ledger/worker parity.**
- [ ] **Step 4: Run tests to verify pass**

Run command from Step 2 with TMP env. Expected PASS; existing daemon tests green.
- [ ] **Step 5: Commit**

```bash
git add vtorrent-daemon/src/incentive_ledger.rs vtorrent-daemon/src/main.rs
git commit -m "feat(incentive): record daemon payment failures and process retries"
```

---

### Task 4: RPC/Tauri session failure mapping, retry endpoints, Earnings count

**Files:**
- Create: `vtorrent-rpc/src/incentive_failures.rs` (ledger parsing/merge helpers + tests)
- Modify: `vtorrent-rpc/src/lib.rs` (`pub mod incentive_failures;`)
- Modify: `vtorrent-rpc/src/models.rs` (`TorrentSessionResponse` fields)
- Modify: `vtorrent-rpc/src/handlers/torrent.rs` (`list_torrent_sessions_data` mapping; retry helper/route handler)
- Modify: `vtorrent-rpc/src/handlers/earnings.rs` (`TorrentEarnings.failed_sessions`)
- Modify: `vtorrent-rpc/src/server.rs` (protected retry route)
- Modify: `vtorrent-tauri/src/commands/torrent.rs` (Tauri retry command; response fixtures)
- Modify: `vtorrent-tauri/src/main.rs` (register command)
- Modify: tests/fixtures in `vtorrent-rpc/src/server/server_tests.rs`/handlers tests and Tauri commands tests

**Interfaces:**
- Consumes: Task 1 `sanitize_payment_error`, `IncentiveSummary`; Task 2/3 RpcAppState fields and worker behavior.
- Produces:
```rust
// models.rs TorrentSessionResponse additions
pub vtr_failed_payment_peers: usize,
pub vtr_last_payment_error: Option<String>,
pub vtr_next_payment_retry_at: u64;

// handlers/earnings.rs
pub struct TorrentEarnings { /* existing */ pub failed_sessions: u64 }

// incentive_failures.rs
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionPaymentFailure {
    pub failed_peers: usize,
    pub last_error: Option<String>,
    pub next_retry_at: u64,
}
pub fn load_ledger_failures(path: Option<&std::path::Path>) -> std::collections::HashMap<[u8; 20], SessionPaymentFailure>;
pub fn merge_session_payment_failure(
    live: &vtorrent_torrent::incentive::IncentiveSummary,
    ledger: Option<&SessionPaymentFailure>,
) -> SessionPaymentFailure;
pub async fn request_incentive_retry(
    state: &crate::state::AppState,
    session_id: &str,
) -> crate::error::RpcResult<()>;
```
- Ledger parser: read JSON file if present; parse `debts` with flexible fields (`key:String`, `last_error:Option<String>`, `failures:u32` default 0, `next_attempt_at:u64` default 0, `next_attempt:u64` default 0). Failed debt if `last_error.is_some() || failures>0`. Parse info hash from key before first `:` (exact 40 hex -> 20 bytes); ignore malformed. Per-info-hash aggregate: count failed debts, latest error by `last_error` (if multiple choose deterministic last/newest; preserve sanitized text), `next_retry_at` = min positive `next_attempt_at` or `next_attempt`. Unreadable/malformed file/JSON returns empty map.
- Merge: `failed_peers=max(live.failed_payment_peers, ledger.failed_peers)`, `last_error=live.last_payment_error.clone().or(ledger.last_error.clone())`, `next_retry_at=min positive live.next_payment_retry_at/ledger.next_retry_at`.
- `list_torrent_sessions_data`: load ledger failures once; for each session compute merged failure and fill new response fields. `get_earnings_summary`: compute `failed_sessions` as count of sessions with merged `failed_peers>0` or `last_error.is_some()`.
- `request_incentive_retry`: find live session by id (`list_sessions`/session accessor); unknown -> `RpcError::NotFound("torrent session not found")`; push info_hash into `state.incentive_retry_requests` if not already present; cap queue e.g. 1,024 (reject/drop safely if full? return BadRequest "retry queue is full"), return Ok. Route `POST /api/v1/torrent/:id/retry-payment` protected, returns `Json(json!({"success": true, "message": "payment retry requested"}))`.
- Tauri command `retry_torrent_incentive_payment(state, torrent_id: String) -> Result<Value>`: get node handle rpc_state clone, call `request_incentive_retry`, map RpcError -> TauriError; register in `main.rs`. Add `use serde_json::Value` as needed.
- Tauri `settlement_status` still reads ledger last_error; new worker stores sanitized error; tests update if needed.
- Tests:
```rust
ledger_failure_parser_handles_desktop_and_daemon_fields_and_malformed_data:
  // desktop last_error/next_attempt_at, daemon failures/next_attempt (no last_error) -> failed count/retry;
  // malformed key/nonmatching info hash ignored; missing/unreadable/invalid JSON -> empty map.
session_list_merges_live_and_ledger_failures:
  // live failed 1 error "insufficient funds" retry 200, ledger same hash failed 2 error "mempool rejected" retry 150
  // => failed_peers 2, last_error "insufficient funds", next_retry_at 150;
  // live no error + ledger error => ledger error used; no failure => zeros/None.
earnings_summary_counts_sessions_with_failed_payments:
  // one session failed live/ledger, one healthy => torrents.failed_sessions=1.
retry_route_queues_only_existing_session_once_and_is_protected:
  // POST with session id queues its info hash once across duplicate requests; unknown 404; missing API key 401 when key set;
  // queue bounded/dedup; no payment/unlock side effect in handler.
tauri_retry_command_delegates_and_maps_errors:
  // command with node handle calls request_incentive_retry; unknown session error mapped; node not running/offline error.
session_response_serializes_new_failure_fields:
  // TorrentSessionResponse JSON/round-trip includes new fields and existing fields unchanged.
```
- [ ] **Step 1: Write failing RPC/helper/model/route/Tauri tests.**
- [ ] **Step 2: Run focused tests to verify failure**

Run: `TMPDIR="$PWD/target/test-tmp" TMP="$PWD/target/test-tmp" TEMP="$PWD/target/test-tmp" cargo test -p vtorrent-rpc incentive_failures::tests handlers::torrent::tests handlers::earnings::tests && TMPDIR="$PWD/target/test-tmp" TMP="$PWD/target/test-tmp" TEMP="$PWD/target/test-tmp" cargo test -p vtorrent-tauri commands::torrent::tests`
Expected: FAIL because new fields/helpers/routes/command absent.

- [ ] **Step 3: Implement ledger parser/merge, session fields, Earnings count, retry helper/route/command.**
- [ ] **Step 4: Run tests to verify pass**

Run Step 2 commands and `cargo test -p vtorrent-rpc` / `cargo test -p vtorrent-tauri` (or focused + full if feasible) with TMP env. Expected PASS, existing server route/auth tests green.
- [ ] **Step 5: Commit**

```bash
git add vtorrent-rpc/src/incentive_failures.rs vtorrent-rpc/src/lib.rs vtorrent-rpc/src/models.rs vtorrent-rpc/src/handlers/torrent.rs vtorrent-rpc/src/handlers/earnings.rs vtorrent-rpc/src/server.rs vtorrent-tauri/src/commands/torrent.rs vtorrent-tauri/src/main.rs
git commit -m "feat(earnings): expose per-session payment failures and retry"
```

---

### Task 5: Desktop Torrent/Earnings UI, retry button, and CSV

**Files:**
- Modify: `vtorrent-ui/src/hooks/useNode.tsx` (`TorrentSession` fields; `EarningsSummary.torrents.failedSessions`; retry API)
- Create: `vtorrent-ui/src/components/TorrentPaymentFailureNotice.tsx`
- Create: `vtorrent-ui/src/components/TorrentPaymentFailureNotice.test.tsx`
- Modify: `vtorrent-ui/src/pages/TorrentPage.tsx` (render notice/retry for each session row)
- Modify: `vtorrent-ui/src/pages/TorrentPage.test.tsx` (fixture fields + integration test)
- Modify: `vtorrent-ui/src/pages/EarningsPage.tsx` (failed-session note)
- Create: `vtorrent-ui/src/pages/EarningsPage.test.tsx` (if no existing test; mock hook and wallet)
- Modify: `vtorrent-ui/src/utils/torrentEarnings.ts` + `torrentEarnings.test.ts` (CSV columns)
- Modify other frontend test fixtures as needed for new `TorrentSession`/`EarningsSummary` fields

**Interfaces:**
- Consumes: Task 4 `TorrentSessionResponse` fields and retry route/command; existing `addTorrent`/`useWallet`/`describeError`.
- Produces:
```ts
// useNode.tsx
export interface TorrentSession {
  // existing fields plus
  vtrFailedPaymentPeers: number
  vtrLastPaymentError: string | null
  vtrNextPaymentRetryAt: number
}
export interface EarningsSummary {
  torrents: { /* existing */ failedSessions: number }
}
export async function retryTorrentIncentivePayment(
  torrentId: string,
): Promise<{ success: boolean; message: string }>; // Tauri invoke retry_torrent_incentive_payment {torrentId} or RPC POST /api/v1/torrent/:id/retry-payment

// TorrentPaymentFailureNotice.tsx
interface Props {
  torrent: Pick<TorrentSession, 'id'|'name'|'vtrFailedPaymentPeers'|'vtrLastPaymentError'|'vtrNextPaymentRetryAt'>
  onRetried?: () => void
}
```
- `TorrentPaymentFailureNotice`: render nothing unless `vtrFailedPaymentPeers>0 || vtrLastPaymentError`; show amber notice with failed peer count when >1/1, sanitized reason as plain text, and next retry formatted when `vtrNextPaymentRetryAt>0`; `Retry payment` button calls `retryTorrentIncentivePayment(torrent.id)` once, disabled while pending; success shows generic “Retry requested; the next settlement pass will retry.” and calls `onRetried`; rejection shows inline error via `describeError`; data-testids `torrent-payment-failure-${id}`, `torrent-retry-payment-${id}`.
- TorrentPage renders component inside each session row (pass `onRetried={refresh}`), no layout regression.
- `torrentEarnings.ts` CSV header/columns add `'vtr_failed_payment_peers','vtr_last_payment_error','vtr_next_payment_retry_at'` using existing `csvField` escaping/null handling; ensure all fixture objects have new fields.
- EarningsPage: when `data.torrents.failedSessions > 0`, show `data-testid="earnings-payment-failures"` text `${n} session(s) need payment attention — check Torrents for details.` (singular/plural correct); no note when zero.
- Tests:
```tsx
// TorrentPaymentFailureNotice.test.tsx (mock ../hooks/useNode retryTorrentIncentivePayment)
renders_nothing_for_healthy_or_shows_claimed_failure_details:
  // healthy fields => no notice; failed peers 2, error "insufficient funds", retry 1700000000 =>
  // notice shows 2 peers, reason, formatted retry time.
retry_button_calls_once_disables_and_handles_success_error:
  // click calls retryTorrentIncentivePayment(id) once; disabled while pending; success notice + onRetried;
  // rejected "wallet locked" shows inline error and re-enables.
// TorrentPage.test.tsx
torrent row renders payment failure and retry action:
  // fixture failed fields => notice visible; click retry -> API called with torrent id and refresh called.
// EarningsPage.test.tsx
shows failed session attention note only when failedSessions > 0.
// torrentEarnings.test.ts
CSV includes new failure columns and escapes newlines/quotes; existing yield/summary tests updated.
```
- [ ] **Step 1: Write failing frontend tests** (update existing fixtures/types first for compile).
- [ ] **Step 2: Run focused tests to verify failure**

Run from `vtorrent-ui`: `TMPDIR="$PWD/../target/test-tmp" TMP="$PWD/../target/test-tmp" TEMP="$PWD/../target/test-tmp" pnpm test -- src/components/TorrentPaymentFailureNotice.test.tsx src/pages/TorrentPage.test.tsx src/pages/EarningsPage.test.tsx src/utils/torrentEarnings.test.ts`
Expected: FAIL because component/fields/API/CSV columns absent.

- [ ] **Step 3: Implement frontend types/API/component/page/CSV/note.**
- [ ] **Step 4: Run tests to verify pass**

Run Step 2 command and full `TMPDIR="$PWD/../target/test-tmp" TMP="$PWD/../target/test-tmp" TEMP="$PWD/../target/test-tmp" pnpm test && TMPDIR="$PWD/../target/test-tmp" TMP="$PWD/../target/test-tmp" TEMP="$PWD/../target/test-tmp" pnpm lint && pnpm exec tsc --noEmit` from vtorrent-ui. Expected PASS.
- [ ] **Step 5: Commit**

```bash
git add vtorrent-ui/src/hooks/useNode.tsx vtorrent-ui/src/components/TorrentPaymentFailureNotice.tsx vtorrent-ui/src/components/TorrentPaymentFailureNotice.test.tsx vtorrent-ui/src/pages/TorrentPage.tsx vtorrent-ui/src/pages/TorrentPage.test.tsx vtorrent-ui/src/pages/EarningsPage.tsx vtorrent-ui/src/pages/EarningsPage.test.tsx vtorrent-ui/src/utils/torrentEarnings.ts vtorrent-ui/src/utils/torrentEarnings.test.ts
git commit -m "feat(ui): show per-session payment failures and retry"
```

---

### Task 6: Documentation and full release gate

**Files:**
- Modify: `docs/torrent-testnet-audit-2026-12-14.md`
- Modify: `docs/rpc-api.md`
- Modify: `docs/earnings-view-design.md` only if session failure fields/retry route should be referenced (keep concise)
- Modify: `docs/superpowers/specs/2026-12-17-incentive-payment-failures-design.md` only if implementation details need final alignment (no history rewrite)

- [ ] **Step 1: Update docs**
  - `docs/torrent-testnet-audit-2026-12-14.md`: mark Earnings/Payment failure explanation/per-session mapping implemented; remove the P1 per-session payment failure mapping item (and update remaining P1 list to state none beyond Phase 2B-3 already landed / release work), update section 3 summary that per-session failures and retry are mapped; mention desktop/daemon retry action and ledger join.
  - `docs/rpc-api.md`: document new `TorrentSessionResponse` fields (`vtr_failed_payment_peers`, `vtr_last_payment_error`, `vtr_next_payment_retry_at`), `POST /api/v1/torrent/:id/retry-payment` protected route/request/response and asynchronous semantics, and `torrents.failed_sessions` in earnings summary; note sanitized bounded failure text and no bypass of wallet/budget/caps/removal.
  - Do not claim unimplemented behavior; no secrets/examples with sensitive data.
- [ ] **Step 2: Commit docs**

```bash
git add docs/torrent-testnet-audit-2026-12-14.md docs/rpc-api.md docs/earnings-view-design.md
git commit -m "docs(earnings): document per-session payment failures and retry"
```
- [ ] **Step 3: Run full release gate on clean tree**

```bash
mkdir -p target/test-tmp
TMPDIR="$PWD/target/test-tmp" TMP="$PWD/target/test-tmp" TEMP="$PWD/target/test-tmp" RUN_DESKTOP_E2E=1 scripts/release-check.sh
```
Rebuild frontend dist first if stale (`TMPDIR=... pnpm --dir vtorrent-ui build`). Expected: `result=ok`, fmt/clippy clean, audit consumer `x25519-dalek v2` only, workspace tests, frontend 206+, torrent-tools, desktop E2E 2/2, `.deb` verified. Record exact commit/size/SHA-256/limitations honestly; if code failure, report BLOCKED for fix routing.
- [ ] **Step 4: Final review handoff**

Run whole-branch review against spec+plan; fix load-bearing findings in one wave + scoped re-review; re-run full gate if code changes. Do not push/merge without user choice.
