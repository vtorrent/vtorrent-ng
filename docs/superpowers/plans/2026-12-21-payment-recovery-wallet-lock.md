# Payment recovery and wallet locking implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Recover each payment and its exact budget charge once, and prevent wallet use during desktop shutdown.

**Architecture:** Both hosts call a single settlement worker in `vtorrent-rpc`. The desktop owns the lock transition and the daemon owns RPC shutdown. Settings report the active network's payment policy.

**Tech Stack:** Rust 2021, Tokio, serde, Tauri, React, TypeScript, Vitest.

**Spec:** [Approved design](../specs/2026-12-21-payment-recovery-wallet-lock-design.md)

## Global constraints

- Keep existing dependencies, wallet files, scripts, SPV, consensus, wire formats, and settlement identity. Use temporary synthetic state only.
- Preserve the daemon's enabled default and backoff, the desktop's 300-second ledger retry, the 15-second drain, six confirmations, and the 120-second BTC scan timeout.
- Run Cargo from the root with `TMPDIR`, `TMP`, and `TEMP` set to `$PWD/target/test-tmp`. Use `--offline --locked` for builds and tests. Use isolated loopback for service checks.
- Keep commits local on `fix/payment-recovery-wallet-lock`. No release gate, field actions, integration, public services, deployment, or soak in this correction group.

## Review focus

1. A partial payment and a changed cap must release exactly the original unused amount.
2. A confirmed payment with an undeleted intent must not deduct a second installment.
3. Failed writes and failed relay must never produce a second spend.
4. A slow node or rejected lock must not expose data through navigation or late callbacks.
5. A missing or older daemon response must not show invented limits or successful edits.

## Task 1. Share settlement and protect signed transactions

Files: `vtorrent-rpc/src/lib.rs`, `vtorrent-rpc/src/incentive/{mod,intents,journal,ledger,worker}.rs`, `vtorrent-tauri/src/{lib,state}.rs`, `vtorrent-tauri/src/commands/{node,torrent}.rs`, `vtorrent-daemon/src/main.rs`, and `vtorrent-daemon/tests/torrent_incentive_e2e.rs`. Move the existing host modules and tests into the shared crate.

- [ ] Add `pending_payment_survives_restart` for live and recovered debts. Require `assert_eq!(intents.len(), 1)` through five confirmations. Require the same txid after restarting without a mempool snapshot. At six, check `assert_eq!(unpaid, original - installment)` twice, including interrupted cleanup.
- [ ] Run `cargo test --offline --locked -p vtorrent-tauri --lib pending_payment` and reproduce the early deletion. Force an intent write failure, then reopen the store after another write. The failed mutation must stay absent.
- [ ] Implement `worker::start(state: &AppState, dir: &Path, budget: u64, cap: u64, policy: RetryPolicy) -> Result<IncentiveShutdown>` in the shared crate. Keep both retry policies and compatibility with old fields. Retire the two host implementations. Validate identity and transaction ID before recovery. Persist confirmation before retiring matching intents.
- [ ] Run `cargo test --offline --locked -p vtorrent-rpc --lib incentive` and both host test targets. Check failure, unavailable relay, cross-epoch, stale snapshot, and repeated startup controls. Commit the shared recovery path.

## Task 2. Recover unused reservations

Files: shared `ledger.rs`, `worker.rs`, and their tests.

- [ ] Add `timeout_releases_only_unused_principal` with live and ledger accounts, a changed cap, an unrelated completed charge, and a retained signed intent. Assert `assert_eq!(ledger.emitted_total, completed + signed)` on two restarts. Verify an older unknown charge stays counted and its debt stays on hold after manual retry.
- [ ] Run `cargo test --offline --locked -p vtorrent-rpc --lib timeout_releases` and verify that the prior charge blocks payment eligibility.
- [ ] Save exact reservations in the ledger before dispatch. Persist increases to the ledger first and decreases to the journal first. Reconcile by durable identity, release only proven unused principal, and keep unresolved debts out of selection.
- [ ] Repeat the incentive suite. Test interruptions on either side of the ledger save. Commit the accounting change.

## Task 3. Drain both hosts

Files: `vtorrent-daemon/src/main.rs`, `vtorrent-rpc/src/{server,services}.rs`, shared `worker.rs`, `vtorrent-tauri/src/commands/node.rs`, and shutdown tests.

- [ ] Hold preparation and delay seeder shutdown. Verify `assert!(pending_result_recorded)` and a final mempool snapshot after producers stop. Hold a session write lock until torrent cancellation and queue a retry. Reproduce the premature return or blocked stop.
- [ ] Use one `worker::shutdown(worker: IncentiveShutdown)` drain. End RPC admission, cancel producers, wait for admitted work and safe writes, join the node and periodic saver, then save the mempool. Signal torrent cancellation before waiting for desktop commands.
- [ ] Run `cargo test --offline --locked -p vtorrent-tauri --lib stop_` and the isolated daemon payment and seeder integrations. Verify shutdown and restart. Commit the shutdown change.

## Task 4. Lock wallet access immediately

Files: `vtorrent-tauri/src/{main,state}.rs`, `vtorrent-tauri/src/commands/{wallet,node}.rs`, `vtorrent-ui/src/hooks/useWallet.tsx`, `vtorrent-ui/src/components/{Layout,BackupRestorePanel}.tsx`, and related tests.

- [ ] Hold a BTC read or startup in Rust and a pending backend call in Vitest. Check `expect(screen.queryByRole('navigation')).toBeNull()` before completion, after errors, and after late results. Check that repeated clicks initiate one lock and that retry never repeats a restore.
- [ ] Reproduce the usable protected page and test new command denial while the backend is locking.
- [ ] Implement the combined lock operation with an admission guard. Cancel unsigned work, clear access, and drain recovery writes. Use one provider transition for lock and post-restore. Render status or a retryable error outside the route tree. Show Welcome only on confirmation.
- [ ] Run the desktop library suite and `pnpm test` in `vtorrent-ui`. Verify the error and restart paths. Commit the lock change.

## Task 5. Report effective limits and review notices

Files: `vtorrent-rpc/src/{state,models,handlers/torrent}.rs`, `vtorrent-daemon/src/main.rs`, `vtorrent-tauri/src/commands/torrent.rs`, `vtorrent-ui/src/{hooks/useNode,components/TorrentSettingsPanel,pages/TorrentPage}.tsx`, RPC docs and related tests.

- [ ] Exercise HTTP settings with nondefault and absent limits. Check `expect(screen.queryByTestId('torrent-incentive-budget')).toBeNull()` in browser mode. Reproduce the misleading edit. Give desktop a different app and node directory and reproduce the wrong notice.
- [ ] Report daemon enablement and actual limits. Render them read-only, handle older responses, and keep desktop edits separate. Read settlement status from `incentive_ledger_path` and distinguish an unreadable ledger and a held debt.
- [ ] Run the affected RPC, desktop, and frontend suites and commit. Run `cargo fmt --all -- --check`, workspace Clippy with warnings denied, workspace tests, `pnpm lint`, `pnpm test`, and `pnpm build`. Check the final diff, protected refs, and evidence. Record any remaining limits before independent review.
