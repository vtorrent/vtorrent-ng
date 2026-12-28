# Historical fee estimation implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Report observed VTR confirmation performance for advisory fee targets.

**Architecture:** The mempool owns observations and cached estimates. The daemon saves snapshots. HTTP clients get evidence alongside each target.

**Tech Stack:** Rust, serde JSON, Tokio, Axum.

**Spec:** [Approved design](../specs/2026-12-28-historical-fee-estimation-design.md)

## Global Constraints

- Base `695d6336`. Native TDD with locked offline Cargo and isolated TOTP state.
- Advisory only. Preserve automatic fees, admission, consensus, mining, and `mempool.json`.
- Keep chain then mempool lock order. No file access on estimates. Never expose IDs over RPC.

## Review Focus

- A late confirmation, replacement or eviction must not erase a missed deadline.
- CPFP, duplicate admission and startup replay must not manufacture evidence.
- Empty blocks must age history. A tip discontinuity must invalidate it.
- Corrupt and stale snapshots must not affect admission or block startup.
- A slower target must never cost more than a faster one. Report evidence only for directly selected historical rates.

---

### Task 1: Track canonical observations and estimate rates

**Files:** `vtorrent-node/src/mempool.rs`, `mempool/history.rs`, `mempool/history/tests.rs`, `mempool/cpfp_tests.rs`, `node/{handler,staking_loop}.rs`, `testnet.rs` under `vtorrent-node/src`, and any direct faucet block producers.

**Interfaces:** `Mempool::advisory_fees(&self) -> Vec<FeeEstimate>`, `observe_block(&mut self, block: &Block, syncing: bool)`, `History::advance(&mut self, height: u32, hash: [u8;32], parent: [u8;32], confirmed: &[[u8;32]])`.

- [ ] Add `history_deadlines` with 18 of 20 timely outcomes over three heights. Assert `assert_eq!(rates, [8,8,4,4])` for a three-block rate of 4 and one-block rate of 8. Test 17 successes, two heights, monotonic correction, an increased floor and unchanged automatic fees.
- [ ] Add `history_lifecycle` and signed payment tests for 256 samples, six-block maturity, 144-block expiry, duplicates, misses, replacements, CPFP, sync, gap and reorg reset.
- [ ] Run `cargo test --offline --locked -p vtorrent-node --lib history_`. Expect missing history API.
- [ ] Implement bounded observations and cached winners. Record verified live admissions only. Advance before removal on each canonical block. Suppress reorg and startup imports.
- [ ] Run `cargo test --offline --locked -p vtorrent-node --lib mempool` and require green tests. Commit node and producer changes.

### Task 2: Persist daemon history

**Files:** `vtorrent-node/src/mempool/history/{snapshot,tests}.rs`, `vtorrent-daemon/src/main.rs`, `vtorrent-daemon/tests/fee_history.rs`, `vtorrent-tauri/src/commands/node.rs`.

**Interfaces:** `Mempool::history_snapshot(&self) -> HistorySnapshot`, `HistorySnapshot::save(&self,path:&Path,profile:&str) -> std::io::Result<()>`, `Mempool::restore_history(&mut self,path:&Path,profile:&str,chain:&Chain)`.

- [ ] Add `history_restart` with completed and pending samples and `assert_eq!(restored.advisory_fees(), original.advisory_fees())`. Test private permissions, corrupt counts and IDs, size limit, wrong profile and tip, stale entries and write failure. Test compiled daemon shutdown and reload.
- [ ] Run `cargo test --offline --locked -p vtorrent-node --lib history_restart` and expect missing persistence methods.
- [ ] Save versioned snapshots by atomic rename outside the mempool lock. Serialize periodic and final writes. Restore only after normal revalidation. Discard inconsistent data and leave admission unchanged.
- [ ] Repeat the node tests and run `cargo test --offline --locked -p vtorrent-daemon --test fee_history`. Require green results. Commit persistence and tests.

### Task 3: Expose advisory evidence

**Files:** `vtorrent-rpc/src/{models,handlers/blockchain,server/server_tests}.rs`.

**Interfaces:** Consume `advisory_fees`. Extend `FeeTarget` with optional source and confidence. Preserve old deserialization.

- [ ] Add `history_fee_rpc` covering the real HTTP route, `assert_eq!(target["source"],"mempool")`, null confidence, historical counts, legacy responses and unchanged recommendation.
- [ ] Run `cargo test --offline --locked -p vtorrent-rpc --lib history_fee_rpc`. Expect missing source.
- [ ] Map estimates to the public response and check that no transaction identifiers appear.
- [ ] Repeat the RPC tests and commit when green.

## Publication

- [ ] Independently review the full diff. Reproduce and fix blockers before validation.
- [ ] Validate the committed candidate with all-feature workspace tests, strict Clippy, formatting, diff checks and frontend tests, lint and build. Verify protected refs and the prior seal.
- [ ] Seal evidence and verify both remote branches. Update fee guidance, RPC reference, roadmap and validation totals on a separately reviewed, sealed and published docs branch.
