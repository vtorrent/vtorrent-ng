# CPFP benchmark response checks implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Reject a shared response error before timing the affected case.

**Architecture:** Store each published length and SHA-256 with its benchmark case. Verify the initial helper response once, then keep the byte comparisons on every helper and desktop call.

**Tech Stack:** Rust 1.92.0, `serde_json`, `sha2`, `hex`, Tokio and the existing Tauri mock runtime.

**Spec:** [CPFP benchmark response checks](../specs/2026-12-29-cpfp-benchmark-digests-design.md)

## Global Constraints

- Start at `4c1ea50b`. Use locked offline Cargo, separate private replay state for each command and only the in-memory regtest fixtures.
- Preserve production code, dependencies, CI, the release lock, output fields, timer boundaries, eight warmups and 100 samples per path. Make no performance claim.

## Review Focus

- A one-satoshi error shared by both paths must fail even when the byte count matches.
- A wrong length alone must fail with the case and both values.
- A wrong digest in a later case must stop that case before it prints results.
- The two empty cases must each produce the verified bytes for `[]` on both chains.
- Warmup and sample comparisons must remain active without adding hashing to either timer.

---

### Task 1: Check the initial response against the published baseline

**Files:** Modify only `vtorrent-tauri/benches/cpfp_eligibility.rs`. Use a disposable clone for negative controls.

**Interfaces:** `cargo bench --offline --locked -p vtorrent-tauri --bench cpfp_eligibility` with optional `-- --dense`. Keep the six JSON records in their current order.

- [ ] In the clone, alter only the returned `EligibleOutput.value_sats` for `large` from `9_999_000` to `9_999_001`. Require the old benchmark to exit successfully with 144 bytes and a different digest. A check requiring rejection must fail.
- [ ] Add an expected `(usize, &str)` to each case using the [published table](../../cpfp-eligibility-benchmark.md#check-the-response-bytes). Share the `[]` pair. After the existing field checks, compute the actual digest once. Use `assert_eq!((reference.len(), digest.as_str()), expected_response, "{case}: actual vs expected (bytes, sha256)")` before both loops. Print the measured values.
- [ ] Apply the benchmark change to the same clone. Require the one-satoshi error to fail on `large` before any record. Restore the helper. Separately change only the expected length for `large` and only the expected digest for `split`. Require failures with the case and both pairs, with zero and four records respectively. Remove each mutation.
- [ ] Run both benchmark commands against the unchanged helper. Check all six sizes and digests, including both empty records, four wallet keys, 59,385 or 69,626 UTXOs, and 100 samples per path. Compare the timer and per-call assertion code with the parent.
- [ ] Run `cargo test --offline --locked -p vtorrent-rpc --lib cpfp_poll`, formatting and strict benchmark Clippy. Require four passes and no lint errors. Commit the benchmark change.

## Delivery

- [ ] Independently review the range and verify both release fixtures at the exact commit. Check workspace tests, clean default builds, named outcomes, strict Clippy, formatting and frontend. Seal the evidence and verify `test/cpfp-benchmark-digests` on both remotes.
- [ ] Separately update `docs/cpfp-eligibility-benchmark.md` with the current commands and failure behavior. Preserve the historical figures and table. Verify the example in a clean checkout, obtain independent review, seal, publish and verify both documentation heads. No merge, tag, deployment, seed, soak or field activity.
