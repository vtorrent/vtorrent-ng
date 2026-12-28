# Mixed-input CPFP implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Allow explicit acceleration with one supplemental confirmed coin from the same address.

**Architecture:** The mempool resolves a single pending prevout in either position. Shared Rust quotes bind the confirmed coin, and CLI and desktop show the full cost before signing.

**Tech Stack:** Rust, Tokio, Axum, Tauri, React, TypeScript, Vitest.

**Spec:** [Approved design](../specs/2026-12-28-mixed-input-cpfp-design.md)

## Global Constraints

- Base `0bed977c`. Native TDD, offline locked Cargo, private temporary and TOTP state.
- One pending P2PKH output and at most one confirmed coin with the same script. No consensus or automatic fee changes. Chain lock before pool lock.
- Preserve single-input requests, 546 sat minimum return, 1,000 sat minimum fee, 10,000 sat/byte cap, five-minute single-use quotes and authentication. No live funds.

## Review Focus

- A mixed replacement must never evict an unrelated supplemental spender.
- Either input order must survive revalidation and block assembly.
- A changed coin or changed consent must invalidate the quote.
- An unaffordable single input must not hide a valid mixed option or permit a fee between ranges.
- A late preview or dismissed submission must never authorize a different spend or hide a successful admission.

---

### Task 1: Validate mixed children

**Files:** `vtorrent-node/src/mempool.rs`, `vtorrent-node/src/mempool/cpfp_tests.rs` and package helpers as needed.

**Interfaces:** Preserve `Mempool::admit_with_chain_fee(&mut self, chain: &Chain, tx: Transaction) -> Result<u64>`. Resolve a pending input by outpoint, then verify the optional confirmed input.

- [ ] Add signed `mixed_` tests for both input orders, invalid signatures, wrong script, duplicate or pending extra, locked coins, overflow, conflicting replacement, exact fees, package ordering, eviction, restart, and reorg. Assert `assert_eq!(ids(&pool), before)` after failed replacement.
- [ ] Run `cargo test --offline --locked -p vtorrent-node --lib mixed_`. Expect rejected valid children.
- [ ] Check both input values, script equality, vote locks, and supplemental conflicts before existing admission. Preserve ancestor limits, CPFP history exclusion and reservations.
- [ ] Run `cargo test --offline --locked -p vtorrent-node --lib cpfp` and require green results. Commit.

### Task 2: Bind funding to wallet quotes

**Files:** `vtorrent-rpc/src/cpfp.rs`, `vtorrent-rpc/src/server/server_tests/cpfp.rs`, `vtorrent-cli/src/main.rs`, `vtorrent-tauri/src/commands/{wallet/cpfp,node/tests}.rs`.

**Interfaces:** `Selection.allow_confirmed_input: bool` defaults false. Add `confirmed_input` with `txid`, `vout`, `value_sats`, plus `total_input_sats`. Expose separate mixed fee bounds via `EligibleOutput.mixed`. Keep shared preview and admission entry points.

- [ ] Test opt-in, exact 546 return, smallest sufficient coin and ties, single-input preference, insufficient funds, stale selection, changed consent, authentication, replay, signed rates and relay failure. Assert `assert_eq!(receipt["return_sats"],546)` and exact wallet debit. Test `--allow-confirmed-input` and native desktop quotes.
- [ ] Run `cargo test --offline --locked -p vtorrent-rpc -p vtorrent-cli -p vtorrent-tauri cpfp`. Expect unsupported mixed preview and CLI flag.
- [ ] Select eligible coins in value and outpoint order. Bind terms, validate both size bounds per input and sign the ordered prevouts. Require matching opt-in at confirmation. Show CLI preview and receipt details.
- [ ] Repeat the CPFP tests and commit when green.

### Task 3: Show mixed funding in Activity

**Files:** `vtorrent-ui/src/pages/Acceleration.tsx`, `Acceleration.test.tsx` and the Activity receipt renderer.

**Interfaces:** Consume Task 2 eligibility, quote and receipt data. Forward the boolean on preview and confirmation.

- [ ] Test unchecked default, a mixed-only output, disjoint ranges, quote invalidation, stale responses and retained receipts. Assert that preview stays disabled in the gap and confirmation shows both inputs.
- [ ] Run `pnpm exec vitest run src/pages/Acceleration.test.tsx` in `vtorrent-ui`. Expect missing option.
- [ ] Add explicit opt-in and validate quote arithmetic before displaying credentials. Preserve session guards and show extra outpoint, value, total, fee, change and relay status.
- [ ] Repeat Vitest, lint, build and check narrow screens with synthetic IPC. Commit.

## Publication

- [ ] Independently review the complete branch, reproduce findings and fix blockers.
- [ ] Validate the exact committed candidate with workspace tests, Clippy, formatting, diff checks and frontend checks. Chain private evidence to `0bed977c`, publish and verify both remotes.
- [ ] Separately review, seal, publish and verify fee policy, RPC, roadmap and validation documentation.
