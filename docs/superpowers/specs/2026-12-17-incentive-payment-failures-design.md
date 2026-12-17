# Per-session incentive payment failures and retry

Status: proposed for approval. Small P1 earnings-explainability change. No consensus, wallet, torrent wire, or chat behavior changes.

## Intent

Make incentive payment failures visible against the torrent session they belong to, show the latest failure reason and next retry, and let a user request an immediate retry without restarting the node. Today the worker logs failure reasons and the desktop settings banner shows the latest ledger error, but live `PeerBandwidthAccount`s discard the reason and session responses/UI cannot say which torrent needs attention.

## Scope

In scope:

- Persist a bounded, sanitized failure reason and failure timestamp on `PeerBandwidthAccount` (and in the durable journal through existing serialization).
- Aggregate per-session failure count, latest reason, and earliest next-retry time in `IncentiveSummary`.
- Record real payment error reasons in both desktop and daemon settlement workers; clear them on successful broadcast/confirmation.
- Map durable ledger debt failures (including debts restored from a previous process) to the matching live session by info hash in session-list responses.
- Add session-level failure fields to RPC/Tauri session responses, Torrent page notices, Earnings page failure count, and CSV export.
- Add an explicit **Retry payment** action (Tauri command + authenticated RPC route) that resets failure backoff/error for that session's live accounts and matching ledger debts; the existing settlement loop then retries on its next pass.
- Update the audit/docs to mark the P1 item complete.

Not in scope:

- Automatic/manual write-off of disputed debt, changing settlement cadence/caps/budgets, or changing wallet selection/signing.
- New notification systems or OS alerts.
- Editing or deleting ledger debts, changing payment identity/intent formats, or making retries bypass holding/unlock checks.
- Changing the existing global settlement settings banner behavior except using sanitized failure text.

## Approach

### Account failure metadata

Add serde-defaulted fields to `vtorrent_torrent::incentive::PeerBandwidthAccount`:

- `last_payment_error: Option<String>`
- `last_payment_failed_at: u64`

Add:

```rust
pub fn payment_failed_with_error_at(&mut self, error: Option<&str>, now: u64);
pub fn retry_payment_now(&mut self); // failures=0, next_attempt=0, clear error/failure time
```

`payment_failed_with_error_at` performs existing failure/backoff bookkeeping and stores a sanitized reason (trim, collapse whitespace/control characters, cap to 256 UTF-8 bytes; fallback `"incentive payment failed"` when no usable reason). Existing `payment_failed`/`payment_failed_at` delegate with a generic reason so all failures are explainable. Successful `record_payment_broadcast`, `mark_paid`, and `payment_confirmed` clear the error/failure timestamp; `retry_payment_now` clears backoff and the error so the next settlement pass can retry.

Extend `IncentiveSummary` with:

- `failed_payment_peers: usize` — accounts with `failures > 0` or `last_payment_error.is_some()`.
- `last_payment_error: Option<String>` — error from the failed account with the greatest `last_payment_failed_at` (or `last_settlement`/first error tie-break).
- `next_payment_retry_at: u64` — minimum positive `next_attempt` among failed accounts, else 0.

`aggregate_summary` computes these from the account map; `TorrentSession::incentive_summary` uses it unchanged.

### Worker behavior

Both desktop (`vtorrent-tauri/src/incentive/worker.rs`) and daemon (`vtorrent-daemon/src/main.rs`) settlement paths call `payment_failed_with_error_at(result.error.as_deref(), now)` for a failed live-session payment result instead of discarding `result.error`. Successful broadcasts continue to use existing methods, which clear the error. The desktop ledger path and daemon ledger path store a sanitized `last_error` on failed ledger debts (add the missing `last_error` field to daemon `IncentiveDebt`; desktop already has it), and clear it on successful broadcast/confirmation.

### Mapping ledger failures to sessions

Session-list responses combine the live account summary with any durable ledger debts for the same torrent info hash:

- Add `incentive_ledger_path: Option<PathBuf>` to `RpcAppState`; daemon sets it to `<data-dir>/incentive-ledger.json`, desktop sets it to `<app-data-dir>/incentive-ledger.json`.
- A shared read-only helper in `vtorrent-rpc` parses the small ledger JSON (fields `key`, `last_error`, `failures`/`next_attempt`/`next_attempt_at`) into per-info-hash failure aggregates. It tolerates missing fields and unreadable files by returning no ledger failures.
- Merge rule per session: `failed_payment_peers = max(live_count, ledger_failed_count)` (avoid double-counting a debt mirrored from the live account), `last_payment_error = live newest error or ledger newest error`, `next_payment_retry_at = min positive of live and ledger retry times`. Ledger keys are parsed as `<40-hex info_hash>:<peer>:<epoch>`; malformed keys are ignored.
- This maps restored/ledger-only failures to the matching live session even when the live session has no peer accounts yet.

### Session API, UI, and CSV

Extend `TorrentSessionResponse` (shared by RPC and Tauri via `list_torrent_sessions_data`) with:

- `vtr_failed_payment_peers: usize`
- `vtr_last_payment_error: Option<String>`
- `vtr_next_payment_retry_at: u64`

Frontend `TorrentSession` mirrors these camel-cased fields. On the Torrent page, a session with failures shows an amber notice in the row: failed peer count (when >1), sanitized reason, and next retry time when present. A **Retry payment** button calls the retry API and shows inline success/error feedback; it is disabled while the request is in flight. The CSV export adds `vtr_failed_payment_peers`, `vtr_last_payment_error`, and `vtr_next_payment_retry_at` columns.

`GET /api/v1/earnings/summary` adds `torrents.failed_sessions` (count of sessions with failed payment peers/errors, including ledger mapping). The Earnings page shows a concise “N session(s) need payment attention” note linking/explanatory text when nonzero; per-session details remain on the Torrents page.

### Retry action

Add `RpcAppState.incentive_retry_requests: Arc<std::sync::Mutex<Vec<[u8; 20]>>>` (bounded/deduplicated). Add shared helper `request_incentive_retry(state, session_id) -> RpcResult<()>` in `vtorrent-rpc`:

- Verify the session exists and read its info hash; reject unknown session with existing not-found error.
- Push the info hash to the retry queue if not already present; return success (the operation is asynchronous).

Expose:

- `POST /api/v1/torrent/:id/retry-payment` in the protected RPC router.
- Tauri command `retry_torrent_incentive_payment(state, torrent_id)` using the same helper through `NodeHandle.rpc_state`.

Both desktop and daemon settlement workers drain the retry queue at the start of each 5-second loop pass (before payment due checks):

1. For matching live sessions/accounts, call `retry_payment_now`, bump `state_version`, journal-upsert updated accounts, and persist the journal.
2. For matching ledger debts (prefix info hash), clear `last_error`/`payment_in_flight`? Do not clear in-flight; clear `last_error`, reset failures/next_attempt (`next_attempt_at=0`/`next_attempt=0`), preserve unpaid/pending payment fields, save ledger.
3. Then run normal due-payment selection, so retries are emitted in that same pass if the wallet/budget allows.

The retry action never bypasses wallet unlock, budget, cap, holding, pending-transaction, or removal rules; it only clears failure backoff/error. If the wallet is locked/insufficient, the next attempt fails and records a fresh reason/backoff.

## Security and errors

- Failure reasons are local, bounded, sanitized display text; control characters/newlines removed, max 256 UTF-8 bytes, and no secrets are intentionally included. Logs keep existing safe warning behavior.
- API/UI escapes failure text as plain text; no HTML injection.
- Retry requests are authenticated (existing RPC API-key/loopback rules and Tauri command access), session-scoped, and deduplicated; no arbitrary info hash or debt ID from the UI is trusted—it is resolved from the existing session ID.
- Ledger/journal writes remain atomic and preserve existing state-version/idempotency rules; retry never deletes debt or marks paid.

## Testing

- Torrent incentive unit tests: failure error sanitization/UTF-8 bound; `payment_failed_with_error_at` sets failures/next/error/time; generic wrapper; clear on `record_payment_broadcast`/`payment_confirmed`/`mark_paid`; `retry_payment_now` resets failure state; `aggregate_summary` counts failed peers, picks latest error, earliest retry; JSON/journal round-trip preserves fields and old accounts serde-default to no failure.
- Desktop and daemon worker tests: failed `PaymentResult` records reason on live account and journal; ledger failure records sanitized `last_error`; retry queue clears backoff/error on matching live accounts and ledger debts, saves journal/ledger, and emits a payment on the next pass; nonmatching info hash untouched; locked wallet/insufficient funds failure re-records error.
- RPC/Tauri tests: session response fields include live failures; ledger-only failure maps to session by info hash; malformed/unreadable ledger ignored; retry route/command validates session, pushes deduped request; retry response/unknown session errors; Earnings summary `failed_sessions`; settings banner still reads ledger error.
- Frontend tests: Torrent row shows failed count/reason/retry time; Retry payment calls correct API once, disabled while pending, shows success/error; CSV includes new columns and escapes quotes; Earnings page shows failed-session note when nonzero and nothing when zero; existing tests/types updated.
- Docs/audit update and full release gate.

## Delivery

1. Account error metadata, summary aggregation, sanitization, unit tests.
2. Desktop/daemon workers record error and drain retry queue; ledger `last_error` parity.
3. RPC/Tauri session response merge, retry command/route, Earnings count.
4. Torrent/Earnings UI notices, retry action, CSV, frontend tests.
5. Docs/audit updates and full release gate.
