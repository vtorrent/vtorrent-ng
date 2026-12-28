# Desktop CPFP implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Accelerate an eligible V payment in Activity and display its net cost.

**Architecture:** Resolve pending inputs in node activity. Share RPC transaction logic with Tauri while keeping wallet authentication and quote stores separate. Mount a transaction-specific editor in Activity details.

**Tech Stack:** Rust, Tauri 2, React, TypeScript, Vitest.

**Spec:** [Desktop CPFP](../specs/2026-12-28-desktop-cpfp-design.md)

## Global constraints

64 single-use quotes per session, five minutes each. Exact fee, 546 sats minimum return, 10,000 sat/byte maximum, strict improvement and both relay floors. No secret logging, real payments or consensus changes.

## Review focus

- Pending returns must show the net fee debit before and after parent confirmation.
- No eligible fee means no offer.
- Reopening a wallet at the same path or restarting the node invalidates quotes.
- A late response cannot authorize a changed selection.
- An ambiguous result requires fresh eligibility and preview. Queue failure still means admission.

### Task 1: Activity accounting

Files: `vtorrent-node/src/activity.rs`, `vtorrent-node/src/mempool/cpfp_tests.rs`.

- [ ] Add `cpfp_activity` using `pair` and a parent-only miner. Assert `assert_eq!((row.amount_satoshis, row.fee_satoshis), (9000, 9000))` and `send` twice.
- [ ] Run `cargo test --offline --locked -p vtorrent-node --lib cpfp_activity` and observe false income.
- [ ] Resolve input value and ownership through chain then pool in `wallet_activity_with_scripts`. Keep missing fee fallback.
- [ ] Rerun the test to green and commit.

### Task 2: Shared Rust policy and native commands

Files: `vtorrent-rpc/src/{lib,cpfp}.rs`, `vtorrent-tauri/src/{state,main,commands/wallet,commands/wallet/cpfp,commands/node/tests}.rs`.

- [ ] Test `cpfp_outputs`, `quote_cpfp` and `confirm_cpfp` on a signed split parent. Assert `assert_eq!(outputs.len(), 2)`, exclude dust and foreign outputs, check exact return, stale sessions, auth, TOTP, siblings, replay and queue failure.
- [ ] Run `cargo test --offline --locked -p vtorrent-tauri cpfp` and observe missing commands.
- [ ] Expose shared `eligible_outputs`, `preview` and `admit` in RPC. Return `Vec<EligibleOutput>`, `Quote` and `Receipt` via Tauri. Authenticate a matching selection using native wallet credentials. Recheck the session after awaiting chain and pool. Serialize admission with revocation.
- [ ] Run focused Tauri and RPC CPFP tests, require green and commit.

### Task 3: Activity editor

Files: `vtorrent-ui/src/pages/{ActivityPage,Acceleration,Acceleration.test}.tsx`.

- [ ] Test pending and broadcast details, explicit multiple selection, integer fees, quote expiry, edits, stale lookups, retry, double submit and receipt. Assert `expect(screen.getByText(/admitted locally/i)).toBeInTheDocument()` on unavailable relay.
- [ ] Run `pnpm exec vitest run Acceleration` in `vtorrent-ui` and observe missing UI.
- [ ] Add `Acceleration` with txid and receipt callback, typed IPC, request invalidation, hidden credential inputs and fresh lookup after errors. Keep receipts in Activity.
- [ ] Rerun tests, verify fixtures in a browser and commit. Review independently, validate, seal and push. Review and publish documentation separately.
