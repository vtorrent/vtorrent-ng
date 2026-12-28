# Desktop CPFP eligibility polling implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Reduce work per Activity eligibility lookup with identical results.

**Architecture:** Measure a real desktop command and the shared Rust calculation. Defer the supplemental coin search until a mixed range is possible, then skip contiguous genesis outputs in the ordered UTXO map. Reuse the search only within that lookup.

**Tech Stack:** Rust, Cargo, Tokio, Tauri's mock runtime, and signed regtest fixtures.

**Spec:** [Desktop CPFP eligibility polling](../specs/2026-12-28-cpfp-eligibility-polling-design.md)

## Global Constraints

- Base `82db7b78`. Keep the immediate lookup, 15-second refresh, lock order, and all existing public interfaces. Use locked offline Cargo with isolated temporary and TOTP state.
- No change to quotes, authentication, wallet state, automatic fees, signing, coin selection, admission, or consensus. No live wallet, network submission, or persisted test keys.
- Check correctness and work counts in tests. Compare elapsed times separately in release builds.

## Review Focus

- A valid parent with no owned output requires no UTXO search.
- The last feasible mixed fee must remain available. One sat above that boundary must not trigger a search.
- A genesis skip must preserve ordinary coins on both sides of the distribution transaction.
- Multiple owned outputs must retain their original indices, script-specific ranges, and one shared search.
- A new mempool spend and its removal must affect the very next lookup at the same chain tip.

---

### Task 1: Measure the current desktop command

**Files:** `vtorrent-tauri/Cargo.toml` and `vtorrent-tauri/benches/cpfp_eligibility.rs`.

**Interfaces:** `cargo bench --offline --locked -p vtorrent-tauri --bench cpfp_eligibility`, with an optional `-- --dense` adding 10,240 ordinary outputs. No new dependency.

- [ ] Use `Chain::new_regtest_fast`, signed parents, in-memory wallet keys and `cpfp_outputs` on managed test state. Verify `assert_eq!(response, reference)` for every sample. Pin the split result to vouts 0, 2, 3 and mixed maxima 108,000, 20,454, 9,000 sats.
- [ ] Inject a wrong maximum, run the bench and require an assertion failure. Restore it and run both fixture sizes. Require six valid cases, including large, small, foreign, unused-address, split and missing parents.
- [ ] Record p50, p95 and p99 for 100 calls after eight warmups per case for the helper and command with JSON. Save a baseline executable for alternating trials. Commit the benchmark.

### Task 2: Limit the supplemental coin search

**Files:** `vtorrent-rpc/src/cpfp.rs` and `vtorrent-rpc/src/server/server_tests/cpfp.rs`.

**Interfaces:** Retain `eligible_outputs(&Chain, &Mempool, &[String], &str) -> Vec<EligibleOutput>`. Use a test-only thread-local count of map entries examined by this function.

- [ ] Add `cpfp_poll_skips_unneeded_searches` and `cpfp_poll_fee_cap_boundary`. Require `assert_eq!(visits, 0)` for foreign and large payments. For a pending 2,630,545 sats, require a one-point mixed range at 2,630,000 sats. A pending 2,630,546 sats must retain only the single range.
- [ ] Add `cpfp_poll_tracks_reservations` on a split parent. Verify the live mixed maximum changes from 20,454 to 9,000 and back after a competing spend and its removal. Require at most one visit per non-genesis coin plus one per genesis transaction. Verify both sides of the ordered distribution keys.
- [ ] Run `cargo test --offline --locked -p vtorrent-rpc --lib cpfp_poll`. Require failures on the old visit counts with correct fee results.
- [ ] Seek past genesis transactions using the exclusive `(txid, u32::MAX)` bound. Defer the single search until the two-input `fee_range` can be nonempty. Reuse `available` and the existing rate calculation.
- [ ] Run `cargo test --offline --locked -p vtorrent-rpc --lib cpfp` and the desktop CPFP regression. Check response equality and alternating release measurements on both fixtures. Commit after both gates pass.

## Publication

- [ ] Obtain independent final review. Verify the exact commit with workspace tests, strict Clippy, formatting, diff checks, frontend tests, lint, build, and Chromium.
- [ ] Check protected refs, chain the evidence to `82db7b78`, publish and verify both remotes, then separately review, seal and publish the docs. No merge, release tag or deployment.
