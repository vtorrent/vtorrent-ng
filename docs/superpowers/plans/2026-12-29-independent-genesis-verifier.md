# Independent genesis verification implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Make the standalone genesis check reproduce the current node and detect future disagreements in CI.

**Architecture:** Python reconstructs both transactions from the snapshot and retains its own expected commitments. A Linux Rust unit test compares the command's five reported digests to a freshly built genesis block.

**Tech Stack:** Rust 1.92, bincode 1.x, Python 3 standard library.

**Spec:** [Independent genesis verification](../specs/2026-12-29-independent-genesis-verifier-design.md)

## Global Constraints

- Base `e74f9060`. Use locked offline Cargo with isolated temporary and TOTP state. Keep production Rust, the snapshot, consensus, wallet behavior, and CI unchanged.
- Preserve the standalone command, output labels, snapshot checks, failure exits, and Rust `GENESIS_HASH` test. Keep Python independent of Rust source and build products.

## Review Focus

- An old encoding with matching old pins still exits successfully.
- An omitted or repeated digest makes the output ambiguous.
- A wrong intermediate digest can accompany a correct final hash.
- A wrong UTXO root pin must fail even with a correct block hash pin.
- A wrong block hash pin must fail after the UTXO root passes.

---

### Task 1: Compare the real verifier and correct the encoding

**Files:** `vtorrent-node/src/genesis.rs` in the test module only, and `scripts/verify-genesis.py`.

**Interfaces:** Use `create_genesis_block() -> Block` and `python3 -I -S -B scripts/verify-genesis.py`. Keep `bincode_tx(...) -> bytes` and `main() -> int`.

- [ ] Add `independent_genesis_verifier_matches_node` on Linux. Run the script by absolute path with a clean environment and `PATH`. Require `assert!(output.status.success())`. For each label, require `assert_eq!(values, [hex::encode(expected)], "{label}")` after trimming the field. Compare `coinbase txid`, `legacy txid`, `merkle root`, `utxo root`, and `genesis hash` with the node.
- [ ] Run `cargo test --offline --locked -p vtorrent-node --lib independent_genesis_verifier_matches_node`. Require a coinbase mismatch (`83f3d48d…` versus `2c540b2b…`) despite Python's zero exit. Commit the failing test.
- [ ] Append `bincode_vec([])` for `auth` after `claim_signature`. Pin `EXPECTED_UTXO_ROOT` to `f0ad69a9b506de11c1e3922c0201b7d1c43b78efec50295331b32ce50b58838b` and `EXPECTED_GENESIS_HASH` to `6dd3b9daba14b55ee4c1e57c99a6d013f24600330cf2fca98e193255dc51ec35`.
- [ ] Run `python3 scripts/verify-genesis.py` and `cargo test --offline --locked -p vtorrent-node --lib genesis::tests::`. Require the two pinned commitments, exit zero, and 12 passing tests.
- [ ] In private copies, omit, duplicate and change a digest. Require comparison failures even with exit zero. Corrupt each expected commitment separately. Require exit 1 and the corresponding error, then verify the unmodified command and commit the fix.

## Publication

- [ ] Independently review the final diff. Check the exact commit with formatting, strict Clippy, all-feature workspace tests, frontend build, lint and tests. Compare named results to the previous run. Verify protected refs, seal private evidence, and verify both remote branches after publication.
- [ ] Update `docs/consensus-parameters.md` and `docs/mainnet-readiness.md` separately. Verify a clean checkout, RPC field descriptions, commands and historical records. Independently review, seal, publish and verify both documentation refs. No merge, tag, deployment, seed or soak activity, live wallets, or broadcasts.
