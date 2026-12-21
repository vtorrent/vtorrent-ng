# Torrent receipt accounting implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Settle verified transfers once per peer across partial pieces, late address announcements, and account recreation.

**Architecture:** Each seeder connection owns its anonymous byte count. Each account distinguishes incomplete and discarded data from verified downloads. The two receipt paths share a bounded acknowledgment history and the existing RPC worker settles each direction independently.

**Tech Stack:** Rust 2021, Tokio, `tokio_util::task::TaskTracker`, Serde, `fs2`, and existing vTorrent crates.

**Spec:** [Torrent receipts and verified transfer accounting](../specs/2026-12-21-torrent-receipt-accounting-design.md)

## Global Constraints

- Use `fix/torrent-receipt-accounting` from `e8fb1351`. Keep changes local. Leave the catalog, UI, release, and previous branches alone.
- Preserve 0.5 VTR per GiB, integer rounding, 5% agreement, the 10,000-unit payment minimum, the existing settlement cadence, and six confirmations. Preserve payment ownership, recovery, limits, and removal guards.
- Preserve signature validation, the receipt and peer wire formats, assembler and account limits, the 25-second verification interval and 30-second seeder send interval. No new dependencies or changes to consensus or wallet formats.
- Use synthetic state, offline locked Cargo, and loopback without a default route. From the repository root set `TMPDIR`, `TMP`, and `TEMP` to the absolute `$PWD/target/test-tmp`. Use a fresh target directory. Run test commands inside the isolated namespace.
- Record test failures and successes privately. Never print credentials, file contents from a live profile, or signed payment data. Reserve the release check for a new clean final candidate.

## Review Focus

1. Two connections using the same peer ID must never share anonymous uploads.
2. Completing a piece after another connection resets the counter must preserve progress and retire old credit.
3. Dropping a task during an asynchronous write must retire its buffered bytes once.
4. An acknowledgment that exceeds current uploads must never support future uploads or revive an old payment.
5. Cancellation between a durable write and account update must never credit a replacement session or allow a second writer.

---

### Task 1: Attribute early uploads on the original connection

**Files:** Modify `vtorrent-torrent/src/seed.rs` and `vtorrent-torrent/src/session.rs`. Put the loopback tests beside `reconnecting_receives_cumulative_signed_uploads_in_the_same_epoch`.

**Interfaces:** Keep `TorrentSession::record_upload(&mut self, peer_address: &str, bytes: u64)`. Extract `pub(crate) fn attribute_upload(&mut self, peer_address: &str, bytes: u64) -> bool` for bytes already counted in the session. Use `send_bandwidth_receipt` unchanged.

- [ ] Add `late_address_signs_only_this_connections_uploads` and `address_after_last_block_schedules_a_receipt`. Send two distinct 64-byte requests before and after identification. Repeat with both requests before identification. Check `assert_eq!(receipt.uploaded_by_me, 128)`, `assert_eq!(session.bytes_uploaded, 128)`, `assert!(signed.verify().unwrap())`, and the recipient and info hash. Leave an anonymous connection with the same peer ID and check that its bytes appear only in the session total.
- [ ] Run `cargo test --offline --locked -p vtorrent-torrent --lib seed::tests`. Confirm the 64-byte shortfall and missing last receipt.
- [ ] In `serve_connection`, count successful anonymous sends in the session and one connection-local `u64`. On the first valid address on `OUR_UT_VTR_ID`, attribute that counter once, clear it, and schedule the next one-second tick. Preserve the remote receipt extension ID and interval. On a full table, keep transfer totals and forgo unavailable account credit.
- [ ] Test invalid, wrong-extension, repeated and changed addresses, duplicate requests, ratio enforcement, cancellation, and table saturation. Rerun the seed suite plus `cargo test --offline --locked -p vtorrent-torrent --lib session::tests`. Require all controls, including reconnect and anonymous close, to pass.
- [ ] Commit only the tested seeder and session changes locally.

### Task 2: Compare signed uploads with payable pieces

**Files:** Modify `vtorrent-torrent/src/{engine,incentive,session}.rs`. Create `vtorrent-torrent/src/incentive/pieces.rs` for piece ownership and accounting tests. Test recovery in `vtorrent-rpc/src/incentive/ledger/tests.rs`.

**Interfaces:** `PieceAssembler` owns a unique `Arc<()>` per piece attempt. `PeerBandwidthAccount` owns `PieceAccounting`. Its `accept(&mut self, owner: &Arc<()>, bytes: u64)`, `snapshot(&mut self)`, `complete(&mut self, owner: &Arc<()>) -> u64`, and `supported(&self, signed: u64, verified: u64) -> u64` cover the lifecycle. Keep `agreed_owed(&self) -> Option<AgreedOwed>` as the single payment check.

- [ ] Add `buffered_bytes_cannot_dispute_the_verified_mebibyte` using 0, 32 and 128 KiB buffered, with and without 2 MiB previous traffic. Check `assert_eq!(agreement.bytes, 1 << 20)` and `assert_eq!(agreement.satoshis, 48_828)`. Add `discarded_bytes_precede_verified_credit` with an established counter, a 128 KiB discard and a 1 MiB increase. The remaining 896 KiB fails the 5% check. Assert `assert_eq!(account.agreed_owed(), None)`, then supply the missing 128 KiB and require full agreement.
- [ ] Run `cargo test --offline --locked -p vtorrent-torrent --lib incentive::`. Confirm failure for the large buffer. Keep the existing mid-piece recheck and lagging receipt tests.
- [ ] Use weak ownership for live contributions. Store cumulative unverified bytes in this epoch and their amount at the last receipt. Snapshot the active portion of each contribution. Dropped owners leave discarded traffic. Successful completion subtracts the owner's contribution from both totals. Bound tracking by existing live pieces and prune dead owners. Persist aggregates with Serde defaults and omit live handles. On reload all remaining incomplete data is discarded.
- [ ] Record only accepted blocks. After a successful exclusive write, credit the full piece to progress and the signed download total. Add only the current epoch's contribution to eligible downloads. On the first receipt preserve active owners. On subsequent epoch changes settle the previous agreement once and clear the old contributions. Keep the assembler data.
- [ ] Deduct discarded bytes first from the cumulative increase, then subtract at most the still-buffered excess above verified bytes. Apply the existing tolerance and minimum. Advance settled counters only by the agreed bytes. Recompute when the worker runs. Keep the signed counters unchanged and invalidate stale journal snapshots by version.
- [ ] Test `completion_after_epoch_change_splits_credit` with a 256 KiB piece in two 128 KiB halves. Assert `assert_eq!(progress, 256 * 1024)` and `assert_eq!(payable, 128 * 1024)`. Cover same and different owners, task abort during write, hash and disk errors, lost leases, duplicate claims, both settlement orders, later unrelated blocks, exact tolerance, disagreement and a recovered account. Check that the second peer can earn only its own full verified piece.
- [ ] Run `cargo test --offline --locked --lib -p vtorrent-torrent -p vtorrent-rpc --all-features`. Require both libraries to pass. Commit these changes separately.

### Task 3: Settle the two directions independently

**Files:** Modify `vtorrent-torrent/src/{engine,seed,session,incentive,lib}.rs` and `vtorrent-rpc/src/incentive/worker.rs`. Create `vtorrent-torrent/src/acknowledgments.rs`. Test the shared worker in `vtorrent-rpc/src/incentive/worker/tests.rs`.

**Interfaces:** `SessionManager` shares `Arc<ReceiptHistory>`. After envelope verification both transports call `record_verified_receipt(sessions: &RwLock<SessionManager>, session_id: &str, receipt: BandwidthReceipt, source: ReceiptSource)` asynchronously. `ReceiptSource` distinguishes seeding and downloading. `PeerBandwidthAccount::settle_uploads(&mut self) -> u64` consumes supported increases once.

- [ ] Add `recreated_account_cannot_reuse_an_acknowledgment`. Credit 8 MiB, recreate the local account and upload 512 KiB. Repeat the 8 MiB total with a newer ID. Check `assert_eq!(earned, 0)` and `assert_eq!(account.bytes_uploaded, 512 * 1024)`. Repeat when the old counter fits inside the new transfer. Then advance by 512 KiB and check `assert_eq!(earned, 24_414)` once.
- [ ] Add `disputed_payment_preserves_signed_earnings` to the RPC worker. Check exact credit and `assert!(due_payments.is_empty())` for a disputed reciprocal claim. Run `cargo test --offline --locked --lib -p vtorrent-torrent -p vtorrent-rpc --all-features` and confirm both defects before changing behavior.
- [ ] Index the latest peer epoch, ID and acknowledged count by the digest of network, local address, info hash and signer. Check the live session, receipt bounds and local epoch. Serialize signed updates across tasks. Reject stale epochs, replayed IDs and decreasing acknowledgments. A new ID with the same total grants zero. Accumulate only increases capped by currently unacknowledged uploads.
- [ ] Keep seed-side rejection of implausible payment claims independent from the acknowledgment. Share the journal update path. At settlement consume each supported increase once even if the other direction is disputed. With payments off, do not create debt on epoch rollover. Preserve existing defaults for pre-upgrade journal records.
- [ ] Exercise overlapping connections, old and new epochs, cumulative increases before the worker runs, surplus credit followed by later uploads, invalid signatures, disabled payments, and both host policies. Rerun both library suites with no failures. Commit the shared accounting change.

### Task 4: Preserve acknowledgment history across restarts

**Files:** Extend `vtorrent-torrent/src/acknowledgments.rs` and create `vtorrent-torrent/src/acknowledgments/store.rs`. Wire `vtorrent-daemon/src/main.rs` and `vtorrent-tauri/src/commands/node.rs`. Update `docs/torrent-seeding.md`.

**Interfaces:** `ReceiptHistory::open(dir: &Path, network: &[u8], writers: TaskTracker) -> Self` loads the selected network's private `torrent-acknowledgments` file, or withholds uncertain credit on failure. Install it with `SessionManager::set_receipt_history(&mut self, history: Arc<ReceiptHistory>)`. Use each host's existing torrent task tracker to drain admitted writes.

- [ ] Extend the account recreation test through two process-equivalent reopens with fresh managers and the same temporary directory. Check `assert_eq!(earned_after_restart, 0)` and zero additional credit on the second restart. Run the focused test against memory-only history and observe duplicate credit.
- [ ] Add a versioned, bounded file with 65,536 entries, private Unix mode `0600`, exclusive ownership, and a durable replacement in the same directory. Persist incomplete-history status when upgrading an existing profile. Never silently reset corrupt, unsupported or oversized data. Withhold new credit for unknown keys at capacity. No passwords, addresses, receipts or peer IDs in logs.
- [ ] Serialize and sync advances before credit. Use tracked blocking I/O outside session locks. Revalidate the original session and local account epoch before applying a result. Install history before session restoration or seeder startup on both hosts, independent of the payment worker. Join all admitted writes at shutdown.
- [ ] Test fresh and legacy profiles, a missing file, invalid data, concurrent opens, capacity, independent wallets and networks, interrupted writes, removal during a write and cancellation after persistence. Check `assert_eq!(replacement.total_earned_satoshis, 0)` and verify a second writer cannot overwrite history. Document the retention, loss and capacity rules.
- [ ] Run `cargo test --offline --locked --lib --all-features -p vtorrent-torrent -p vtorrent-rpc -p vtorrent-tauri` and `cargo test --offline --locked -p vtorrent-daemon --bins`. Require zero failures. Commit the storage and host changes.
- [ ] Run `cargo fmt --all -- --check`, `cargo clippy --offline --locked --workspace --all-targets --all-features -- -D warnings`, and `cargo test --offline --locked --workspace --all-features --no-fail-fast`. Compare every baseline case and ignore reason with `e8fb1351`. Verify the clean local branch, protected refs, both locks, and saved evidence. Report coverage limits and independent review outcomes.
