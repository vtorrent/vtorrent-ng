# PQ stage 4 adversarial review

**Date:** 2026-12-08
**Branch:** `pq-stage4-consensus` (base `main` at 8956345)
**Spec:** `docs/superpowers/specs/2026-12-07-pq-stage4-consensus-design.md`
**Plan:** `docs/superpowers/plans/2026-12-07-pq-stage4-consensus.md`

Two independent read-only reviews were run against the whole branch: one on
consensus/P2P/DoS and one on vectors, auth-witness correctness, tests, and
documentation. Both reviewed `git diff main...HEAD` plus the surrounding code.
Findings are grouped by severity after re-grading by effect.

## Critical

### C1. Per-connection egress budget allowed per-IP amplification through reconnect churn

`vtorrent-node/src/node/handler.rs` keyed `peer_served_bytes` on the full
`SocketAddr`, so a peer could reconnect with a new source port and receive a
fresh 256 MB budget. With 64 inbound slots, one IP could consume 16 GB/h, and
each request was charged only after cloning and serializing blocks.

**Fixed.** `egress_budget_key` uses the connection address for loopback peers
(local regtest fleet) and the IP with port 0 for public peers. Disconnect now
removes the budget entry in `peering.rs`. Tests:
`getdata_budget_is_tracked_per_peer_connection`,
`getdata_budget_is_shared_by_public_peers_on_one_ip`.

## Important

### I1. Dropped sends were charged against the egress budget

`PeerManager::send_to` dropped messages when a peer queue was full, but
`handle_getdata` charged the bytes before knowing whether the send happened. An
honest follower could be throttled after its queue filled, and the 2 MB
catch-up test did not exist.

**Fixed.** `send_to` returns `bool`; `handle_getdata` charges only on a
successful send and stops the batch when a send is dropped. Added
`getdata_does_not_charge_a_dropped_send` and an assertion that the hourly
budget covers a full 2 MB-block chain.

### I2. Output scripts had no size bound, allowing permanent unspendable UTXO growth

`validate_transaction` accepted any output script length. The relay test
proved a 1.5 MB output was valid; `Script::from_bytes` rejects scripts over
10 KB, so the UTXO was permanently unspendable. At 2 MB blocks this doubled the
state-growth rate.

**Fixed.** `validate_transaction` rejects an output script over
`vtorrent_script::script::MAX_SCRIPT_SIZE`. Added the at/over-limit test and
rebuilt the >1 MB relay fixture from 150 × 10 KB outputs.

### I3. RPC broadcast still capped raw transactions at 1 MB

A valid 200-input P2PQH consolidation is ~1.06 MB, but
`MAX_RAW_TX_BYTES` was 1 MB and Axum's default body limit could not receive a
2 MB transaction's 4 MB hex body.

**Fixed.** The cap is `MAX_BLOCK_SIZE`, the hex length is checked before
`hex::decode`, and the broadcast route has a 4 MB+ body limit. Test:
`broadcast_rejects_an_oversized_raw_tx_before_hex_decode`.

### I4. Fuzz target could not reach ML-DSA verification and lost generic coverage

The target used the same bytes for the public key and signature, so no input
could satisfy both length checks; the expected hash was unrelated to the key;
the index and witness count were fixed. It also replaced the previous generic
script-engine target.

**Fixed.** The target keeps the generic script path for even inputs and builds a
real ML-DSA key for the PQ path, with a valid or mutated signature, varying
index, and zero/one/two witnesses. `cargo-fuzz` was installed and both targets
ran clean for 10 minutes:

- `fuzz_script_engine`: 481,627 runs, exit 0.
- `fuzz_tx_deser`: 389,445,564 runs, exit 0.

### I5. Repeated `OP_CHECKSIG_PQ` in a prevout script was uncharged at spend time

A bare non-P2SH prevout could execute many PQ checks in one input, while the
spending block paid no sigops for the prevout script. The spec's "~380
verifications per block" claim was therefore false.

**Fixed.** The engine allows at most one executed `OP_CHECKSIG_PQ` per input and
returns `ScriptError::PqCheckLimit` on a second. Standard P2PQH, P2PQCS, and
PqHtlc scripts execute one branch check. Added
`op_checksig_pq_is_limited_to_one_per_input` and corrected the spec.

### I6. Block-body cache was count-bounded and doubled in memory

`DEFAULT_BLOCK_BODY_CACHE` was 4,096 bodies; at 2 MB the worst case was ~8 GB.

**Mitigated.** The default is now 1,024, the event-bridge minimum. A
byte-bounded cache is recorded as a follow-up; the 168-hour soak observes the
real working set.

### I7. No-activation rollout was missing from the docs

Operators could read "stage 4 done" and assume the old 1 MB soak chain remained
usable.

**Fixed.** `docs/consensus-parameters.md`, `docs/post-quantum-migration.md`, and
`docs/mainnet-readiness.md` now state there is no activation height; v2.0.0
starts on 2 MB / 40,000 / protocol 5, and the stage-5 soak needs a fresh image
and chain.

### I8. Preimage boundary test did not isolate `OP_SIZE`

The 31/33-byte claim cases also failed the hash check, so deleting `OP_SIZE`
would not have failed the test.

**Fixed.** Added
`claim_rejects_a_31_byte_preimage_even_when_its_hash_matches`, whose 31-byte
preimage hashes to the pinned hash lock. Without `OP_SIZE` it would pass; with
`OP_SIZE` it fails.

## Minor / deferred

- Producer size-bound selection has a sigop test but no dedicated >2 MB
  selection test. The size branch is straightforward and the producer has a
  final `check_block_size`/`check_block_sigops` guard.
- No exact 40,000-kept / 40,002-dropped assertion; the block boundary and
  one-PQ-output tests cover the accounting.
- No repeated-`OP_CHECKSIG_PQ` 40,000 boundary test; the one-per-input cap makes
  the script-level count non-binding.
- The declared-length DoS test is not a regression for the new guard; the
  explicit payload-length tests are.
- The P2PQH vector is a PqHtlc claim transaction; the P2PQH script is pinned as
  bytes. Relabeling or adding a P2PQH spend vector is a follow-up.
- Invalid `OP_CHECKSIG_PQ` cases live in `vtorrent-script/src/engine/tests.rs`
  rather than the node vector file.
- Compact-block machinery (`pending_compact_blocks`, `handle_blocktxn`) is now
  mostly dead; full-block fallback is the live path. Removal is a cleanup
  follow-up.
- A byte-bounded body cache is a follow-up to the 1,024-body default.
- Historical protocol 3→4 wording remains in the stage-1 section of
  `docs/post-quantum-migration.md`.

## Verification

- `TMPDIR=/tmp/opencode cargo test --workspace --all-features` → exit 0.
- UI `pnpm test` → 83 passed; `pnpm lint` and `tsc --noEmit` → exit 0.
- `cargo fmt --all -- --check` and workspace clippy `-D warnings` → exit 0.
- `fuzz_script_engine`: 481,627 runs in 601 s, exit 0.
- `fuzz_tx_deser`: 389,445,564 runs in 601 s, exit 0.
- The tracked `release/Cargo.lock` was refreshed for the PQ daemon (the root
  lockfile is gitignored), so the Dockerfile's `--locked` build resolves.
- Stage-4 image: `vtorrent/node:pq-stage4`,
  `sha256:3adbbebbe3f8cc0e9b4052456499bee90dc23c394511107b5d5fa150970e5e1f`;
  daemon `11f191b9f04c7da844c82bbc470eb328fd58b42330dff74170b48faf982f8c23`
  from commit `86bf566`. The soak is not started; it requires a fresh chain.

## Verdict

**Safe to merge pre-launch after this fix pass.** The consensus change itself
(2 MB / 40,000 / PQ = 2 / producer alignment / decode bounds / protocol 5 /
full-block compact fallback) is internally consistent, and the review's
Critical and Important findings now have regression tests. The stage-5 soak
must start from a fresh image and fresh chain; this review does not cover a
168-hour run.
