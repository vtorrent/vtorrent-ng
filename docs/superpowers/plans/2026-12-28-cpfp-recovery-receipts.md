# Mixed-input CPFP recovery and receipts implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Prove recovery of signed mixed-input children and disclosure on CLI confirmation.

**Architecture:** Exercise the real mempool file, block journal and reorg handler. Run the compiled CLI on Linux with a private terminal and a loopback HTTP fixture. Keep the portable preview test.

**Tech Stack:** Rust, Cargo, Linux PTY and Python 3 standard library.

**Spec:** [Recovery and receipt design](../specs/2026-12-28-cpfp-recovery-receipts-design.md)

## Global Constraints

- Base `d9eb89ab`. Locked offline tests with private temporary and TOTP state. No live wallets or broadcasts.
- Add coverage for existing behavior. Demonstrate red with temporary local regressions, restore the original code before green, and commit no production edits unless a real defect is reproduced.
- Preserve authentication, wallet formats, fee selection, admission and consensus. Leave polling changes to the next increment.

## Review Focus

- A child-first file must restore the parent first even when the pending input is second.
- The pool must recompute both fees and reserve both child inputs after restart.
- A parent-only block must leave the child funded and its extra coin reserved.
- Rolling that block back must restore one pair that can be mined and release both reservations on inclusion.
- CLI confirmation must submit exactly once and disclose the actual receipt for either relay result without exposing prompt input.

---

### Task 1: Exercise persisted reload and parent disconnection

**Files:** `vtorrent-node/src/mempool/cpfp_tests.rs`.

**Interfaces:** Use `Mempool::save_to`, `load_saved`, `readmit`, `handle_confirmed_block`, `chain_reorg::rollback_one_block` and `handle_reorg`. No public API changes.

- [ ] Extend the existing signed fixture for `mixed_persisted_reload` and `mixed_parent_rollback` in both input orders. Round-trip `save_to`, then load child-first JSON with incorrect saved fees. Assert `assert_eq!(ids(&pool), [parent.txid(), child.txid()])`, fees of 1,000 and 19,000 sats, and exact spender IDs.
- [ ] Mine the parent with a separate pool, apply confirmation, then disconnect using the journal. Check the restored tip, fees, reservations and final block order. Assert `assert_eq!(chain.get_utxo(&child.txid(), 0).unwrap().value, 180_000)` and absence of spent coins and stale reservations.
- [ ] Run `cargo test --offline --locked -p vtorrent-node --lib mixed_` with first-input-only reload ordering and omitted reorg retry as temporary negative controls. Expect both new tests to fail.
- [ ] Restore production sources. Run `cargo test --offline --locked -p vtorrent-node --lib cpfp`. Expect all cases to pass. Commit the node tests.

### Task 2: Drive confirmation through the compiled CLI

**Files:** `vtorrent-cli/tests/cpfp.rs`, `vtorrent-cli/tests/support/cpfp_receipt.py`.

**Interfaces:** Cargo supplies `CARGO_BIN_EXE_vtorrent-cli`. The Linux helper accepts the binary path, uses only loopback and a private terminal and exits nonzero on failure.

- [ ] Add `cpfp_cli_confirmation_receipts` for both relay states. Use generated prompt inputs, an isolated environment, a deadline and guaranteed cleanup. Reject any second POST and check the exact parent, index, quote ID, consent, 9,000-sat fee, authentication fields and confirmation flag. Keep raw requests and transcripts private even on failure.
- [ ] Require the 1,000-sat pending amount, 8,546-sat supplemental outpoint, 9,546-sat total, 546-sat return and address, child ID, signed size, actual combined rate and `Relay queued: true` or `false`. Reject preview text.
- [ ] Run `cargo test --offline --locked -p vtorrent-cli --test cpfp` with a temporary incorrect relay result. Expect the receipt test to fail while preview passes. Restore the CLI, require both to pass and commit the fixture and test.

## Publication

- [ ] Obtain independent whole-branch review, resolve blockers, and validate the exact commit with workspace tests, strict Clippy, formatting, diff checks, frontend tests, lint and build.
- [ ] Verify protected refs, chain private SHA-256 evidence to `d9eb89ab`, publish and verify both remote heads. Separately review, seal and publish the documentation sync. No merge, tag or deployment.
