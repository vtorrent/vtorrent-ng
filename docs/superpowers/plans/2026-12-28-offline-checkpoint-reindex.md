# Offline checkpoint reindex implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Repair derived rows in an offline `chain.db` by restoring one verified local checkpoint and replaying subsequent blocks.

**Architecture:** The node owns a forward-only replay object. The store checks history, saves a versioned checkpoint and atomically replaces derived rows. The CLI selects the operation and reports progress.

**Tech Stack:** Rust 2021, redb 3, serde, SHA-256, clap, native Cargo tests.

**Spec:** [Offline checkpoint reindex](../specs/2026-12-28-offline-checkpoint-reindex-design.md)

## Global constraints

- Base `2203694a`. Keep plain reindex and daemon behavior intact. No wallet, RPC, consensus or release changes.
- Require an existing locked store, protocol `3`, compiled genesis and exact height. Never open through startup repair or fall back automatically.
- Use the workspace dependencies and offline locked validation. Isolate temporary files and TOTP replay state under `target/test-tmp`.
- Check logical rows after failures, since redb can change physical pages on open or abort.

## Review focus

- A restored vote lock and effective parameters must govern the next spend.
- A changed transaction body can retain its block header hash. Verify Merkle roots independently.
- A failed checkpoint replacement must preserve the prior checkpoint.
- Genesis outputs belong to chain state but the store rebuild starts with empty derived tables.
- A busy or missing database must remain untouched by both CLI actions.

---

### Task 1: Restore forward replay state

**Files:** `vtorrent-node/src/chain.rs`, new `vtorrent-node/src/chain/replay.rs`, `vtorrent-node/src/chain/governance_tests.rs`, `vtorrent-node/src/consensus.rs`.

**Interfaces:** In `chain::replay`, define `ReplayMode::{Normal, Regtest, FastRegtest}` and `Replay::new(mode: ReplayMode) -> Result<Self>`. Provide `index_prefix(&mut self, block: Block) -> Result<()>`, `snapshot(&mut self) -> Result<ReplayState>`, `restore(&mut self, state: ReplayState) -> Result<()>`, and `extend(&mut self, block: Block) -> Result<BlockAcceptance>`. Keep the inner `Chain` private.

- [ ] Add `checkpoint_governance_continuation` using `voted_fixture()` and the same test activation on both chains. Compare `assert_eq!(restored.governance, original.governance)` inside node tests. Check identical rejection of a locked spend and identical state after a valid extension. Round-trip nondefault parameters, claims and totals. Test wrong ancestry, duplicate state keys, wrong root and extension before restore.
- [ ] Run `cargo test --offline --locked -p vtorrent-node --lib checkpoint_`. Expect missing replay API.
- [ ] Implement deterministic serializable `ReplayState` with height, hash, root, ordered UTXOs, sorted claims, supply, stake, parameters, proposals and locks. Rebuild ancestry, work, headers, body cache and transaction indexes from prefix blocks without applying them. Enforce phase transitions. Verify applicable commitments at snapshot and restore. Require direct extension and normal main-chain acceptance.
- [ ] Repeat the command. Require all checkpoint tests to pass.
- [ ] Commit the node API and tests.

### Task 2: Create and verify one local checkpoint

**Files:** `vtorrent-store/Cargo.toml`, `vtorrent-store/src/store.rs`, new `vtorrent-store/src/store/checkpoint.rs` and `vtorrent-store/src/store/checkpoint/tests.rs`. Use workspace `sha2` and `serde`. Sync reviewed lock metadata if dependencies change.

**Interfaces:** Consume Task 1. Expose `store::checkpoint::run(path: &Path, mode: ReplayMode, action: Action, progress: impl FnMut(&str, u32)) -> Result<Report>`. Start with `Action::Create`. Report `height: u32`, `hash: [u8; 32]` and `replayed: u32`.

- [ ] Add `checkpoint_create_and_replace` and `checkpoint_bad_history`. Seed bogus derived rows. Assert `assert_eq!(report.height, tip)` and compare all noncheckpoint tables before and after. Change a transaction under its original header, remove an indexed body, introduce gaps, extra heights, wrong genesis, protocol or stale metadata. Require errors and `assert_eq!(tables_after, tables_before)` including the previous checkpoint.
- [ ] Run `cargo test --offline --locked -p vtorrent-store --lib checkpoint_`. Expect missing module.
- [ ] Open the existing database exclusively with redb. Check canonical rows from height 0 through the locked tip, including Merkle roots and parent links. Replay from height 1. Build persistent rows separately from acceptance deltas, applying additions before removals and tracking claims.
- [ ] Store a versioned manifest and numbered bounded chunks in a dedicated table. Hash length-delimited format and rules versions, protocol, mode, genesis, height, hash, ordered prefix bodies and serialized snapshot including persistent rows. Bound reads by actual table contents. Reject gaps, duplicates, excess data and unknown versions. Decode and verify staged records before committing once.
- [ ] Repeat the store tests. Require success for genesis and replacement, and unchanged logical tables on failure.
- [ ] Commit checkpoint creation and tests.

### Task 3: Recover derived rows atomically

**Files:** `vtorrent-store/src/store/checkpoint.rs` and `vtorrent-store/src/store/checkpoint/tests.rs`.

**Interfaces:** Extend Task 2 with `Action::Recover(u32)`. Return the final tip and actual suffix replay count. Use Task 1 for indexed prefix restoration and normal suffix validation.

- [ ] Add `checkpoint_matches_full_rebuild` with a signed spend across H. Compare every derived row, claims, tip and final snapshot against independent full rebuild and replay. Assert `assert_eq!(report.replayed, tip - h)` and trace extension heights. Include genesis, H at tip, fast regtest, normal mode at genesis, a changed suffix and a changed prefix.
- [ ] Add `checkpoint_recovery_failure_is_atomic`. Reject absent, damaged, mismatched or unsupported checkpoints, wrong mode, wrong H and invalid suffix. Inject an error after staging both tables. Assert `assert_eq!(tables_after, tables_before)` after reopening without repair.
- [ ] Run the Task 2 test command. Expect missing `Recover`.
- [ ] Verify prefix and checksum, restore H, replay only later blocks and compare final root where committed, height and hash. Replace only `UTXOS` and `CLAIMED_ADDRS` in one write transaction. Read back and compare all staged rows before commit. Test abort through a private precommit seam.
- [ ] Rerun the store command and require all cases to pass.
- [ ] Commit recovery and tests.

### Task 4: Expose offline CLI operations

**Files:** `vtorrent-cli/src/main.rs` and new `vtorrent-cli/tests/checkpoint_reindex.rs`.

**Interfaces:** Dispatch `--create-checkpoint` and `--from-height H` to Task 2 and 3 before the existing full rebuild path. Preserve `--data-dir`, `--regtest` and `--regtest-fast-stake`.

- [ ] Run the compiled binary in `checkpoint_cli_round_trip` and `checkpoint_cli_refuses_unsafe_input` using temporary stores. Assert `assert!(output.status.success())` for create, exact restore and plain full reindex. Check height, hash and replay count. Require nonzero status for conflicting actions, missing file, held lock and wrong checkpoint. Verify no file creation or automatic fallback.
- [ ] Run `cargo test --offline --locked -p vtorrent-cli --test checkpoint_reindex`. Expect unrecognized flags.
- [ ] Add mutually exclusive clap options, stop and backup guidance, phase and height progress, final report and contextual errors. Warn about truncation before plain full rebuild.
- [ ] Repeat the compiled tests. Require both to pass.
- [ ] Commit CLI and tests.

## Publication checks

- [ ] Obtain independent review of the full branch. Reproduce and resolve blockers with tests. Review the corrected candidate.
- [ ] Run offline locked workspace tests with all features, strict all-target Clippy, formatting, diff checks, frontend tests, lint and build. Capture the exact diff and results in a private evidence directory.
- [ ] Verify the previous `2203694a` seal, protected refs and clean tree. Seal evidence with SHA-256, directory mode 0700 and file mode 0400. Publish and verify both remote heads.
- [ ] Branch from the code head for recovery guidance, roadmap and validation totals. Independently review, seal, publish and verify the documentation on both remotes.
