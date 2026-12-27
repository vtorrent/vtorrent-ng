# CPFP node policy implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Prioritize a standard pending payment when a signed child raises its combined fee rate.

**Architecture:** Resolve a single pending P2PKH output during admission. Derive parent and child relationships from mempool entries for scheduling and cleanup. Keep chain validation independent.

**Tech Stack:** Rust 2021, `vtorrent-node`, `vtorrent-script`, Cargo.

**Spec:** [Approved node policy](../specs/2026-12-27-cpfp-node-policy-design.md)

## Global constraints

One standard parent with confirmed inputs and one single-input standard child. Both pay `MIN_RELAY_FEE` (1,000 sats). Preserve RBF checks, block validity, wallet behavior, and wire formats. No package relay.

## Review focus

- A forged child cannot reserve an output.
- A child cannot evict its parent to make room for itself.
- A failed replacement leaves the old pair intact.
- Confirming the parent alone leaves the child spendable.
- A child-first snapshot or rollback must recover a valid pair.

## Task 1: Signed admission

Files: `vtorrent-node/src/mempool.rs`, `vtorrent-node/src/mempool/cpfp_tests.rs`, `vtorrent-node/src/chain.rs`.

- [ ] Use the signed regtest pattern in `vtorrent-node/src/testnet.rs`. In `cpfp_signed_admission`, assert `assert_eq!(pool.admit_with_chain_fee(&chain, child).unwrap(), 9_000)` after a 1,000 sat parent. Reject forged signatures, 999 sat fees, missing or nonstandard outputs, siblings, mixed inputs, and grandchildren before insertion.
- [ ] Run `cargo test --offline --locked -p vtorrent-node cpfp` and observe rejection of the valid child.
- [ ] Add `Mempool::pending_output(&self, tx: &Transaction) -> Option<&TxOutput>` for the bounded fallback. Use checked fee subtraction and the existing script engine against the exact output. Keep `Chain::verify_tx_scripts` restricted to confirmed inputs. Preserve all shared policy checks.
- [ ] Rerun the focused tests and commit passing admission changes.

## Task 2: Priority and lifecycle

Files: `vtorrent-node/src/mempool.rs` and `vtorrent-node/src/mempool/cpfp_tests.rs`.

- [ ] In `cpfp_priority`, assert `assert_eq!(pool.get_transactions(), vec![parent, child, other])` for similar sizes and fees of 1,000, 9,000, and 3,000 sats. Confirm the order in a testnet block. Check exact ties and a lower-rate child.
- [ ] In `cpfp_capacity`, assert `assert_eq!(pool.get_transactions(), before)` after rejected byte-budget replacement and one-slot child admission. Check pair eviction under both limits.
- [ ] In `cpfp_cleanup`, assert `assert_eq!(pool.size(), 0)` after parent expiry, removal, or conflicting confirmation. Check child-only expiry, valid RBF, and parent-only confirmation separately.
- [ ] Run `cargo test --offline --locked -p vtorrent-node cpfp` and confirm the priority and cleanup failures.
- [ ] Update `Mempool::get_transactions(&self) -> Vec<Transaction>` and capacity decisions using exact `u128` cross products with txid ties. Plan conflict and capacity removals before mutation. Separate descendant removal from confirmed entry removal.
- [ ] Rerun the focused suite and commit passing scheduling and cleanup changes.

## Task 3: Recovery and publication

Files: `vtorrent-node/src/mempool.rs` and `vtorrent-node/src/mempool/cpfp_tests.rs`. Check `vtorrent-daemon/src/main.rs` and `vtorrent-tauri/src/commands/node.rs` for reload behavior.

- [ ] In `cpfp_recovery`, restore child-first records with incorrect saved fees and replay a parent rollback. Assert `assert_eq!(pool.total_fees(), 10_000)` and verify invalid parents leave no child.
- [ ] Run `cargo test --offline --locked -p vtorrent-node cpfp` to reproduce recovery loss.
- [ ] Order `Mempool::load_saved(path: &Path) -> Vec<(Transaction, u64)>` and `handle_reorg` candidates parent-first. Revalidate affected transactions through `admit_with_chain_fee`. Preserve timestamps for surviving entries.
- [ ] Rerun the focused tests and commit recovery changes.
- [ ] Run offline locked workspace tests, strict Clippy, formatting, diff checks, frontend tests, lint, and build. Require independent review and sealed evidence before pushing to both remotes. Repeat review and sealing for the docs sync.
