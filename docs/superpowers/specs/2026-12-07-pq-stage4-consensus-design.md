# PQ stage 4: consensus parameters, vectors, and adversarial review

**Status: approved 2026-12-07.** Scope: raise the block capacity for ML-DSA
transactions, align producer and validator accounting, correct the PQ sigop
cost, harden the decode bounds, add regression vectors, and run the adversarial
review that stage 4 requires. No activation machinery; v2.0.0 starts on these
rules.

## Intent

The PQ migration is functionally complete: P2PQH spending, PQ staking, PQ
governance, P2PQCS cold staking, and the PQ VTR swap legs all authorise value
with ML-DSA-65. The consensus parameters were sized for secp256k1 and have not
been re-derived:

- `MAX_BLOCK_SIZE = 1_000_000` holds roughly **190 PQ inputs** because an
  ML-DSA-65 auth witness is about 5.3 KB.
- `MAX_BLOCK_SIGOPS = 20_000` is derived from `MAX_BLOCK_SIZE / 50`, and
  `OP_CHECKSIG_PQ` currently costs **1 sigop**, the same as ECDSA, although
  verification is about 2x the CPU.
- The staking producer carries its own `const MAX_BLOCK_SIZE = 1_000_000` and
  does not enforce the sigop limit at all, so producer and validator can
  disagree.
- The `bincode` `with_limit` calls on the decode paths are a no-op for slice
  entry points in bincode 1.3, so the advertised deserialization bound is not
  real.
- There are no checked-in ML-DSA or PQ-consensus test vectors. The suite tests
  behaviour, not fixed bytes.

This stage fixes those gaps before the release is soaked. It is a consensus
change and therefore gets its own adversarial review.

## Goals

- Raise `MAX_BLOCK_SIZE` to **2,000,000 bytes** and keep block accounting on
  the exact bincode serialized size, including `Transaction.auth`.
- Keep `MAX_BLOCK_SIGOPS = MAX_BLOCK_SIZE / 50` (**40,000**).
- Charge **2 sigops per `OP_CHECKSIG_PQ`**; keep ECDSA `OP_CHECKSIG` /
  `OP_CHECKSIGVERIFY` at 1 and `OP_CHECKMULTISIG` on its existing rule.
- Allow at most one executed `OP_CHECKSIG_PQ` per input, so a prevout script
  cannot multiply ML-DSA verification inside a single spend.
- Reject output scripts over `MAX_SCRIPT_SIZE` (10 KB) so a 2 MB block cannot
  add permanent, unspendable UTXO data.
- Make the staking producer use the consensus size constant **and** enforce the
  same sigop budget as validation.
- Make the decode limits real with explicit length checks before `bincode`
  deserialization.
- Scale the per-peer `getdata` byte budget to the new block rate.
- Bump the live P2P protocol version so mixed images do not peer.
- Add deterministic, checked-in test vectors for ML-DSA-65 and the PQ consensus
  formats, and run them from normal unit tests.
- Extend the fuzz targets where they can reach the new code.
- Run a fresh adversarial review over the whole PQ branch, fix Critical and
  Important findings, and record the review.

## Non-goals

- A weight/vbytes model. This stage keeps the flat serialized-size limit.
- An activation height or mixed-version fleet. Mainnet starts on these rules;
  existing soak/test chains must be reset or fully upgraded.
- Changing the fee rate, the relay fee floor, or the fixed HTLC fees. The
  mempool already charges sat/byte over the serialized transaction, so PQ
  witness bytes are priced.
- Implementing compact-block (`cmpctblock`/`blocktxn`) serving. Full-block
  relay is the supported path. The compact handler must fall back to a full
  block rather than silently dropping it; bincode `blocktxn` serving is a
  follow-up.
- Q… spending in the RPC hot wallet, the BTC swap leg, overlay ML-KEM, legacy
  claims, or any wallet/UI work outside the constants and docs.
- Stage 5 soak execution; this stage produces the image and the handoff.

## Constraints

- Block size remains the exact bincode `Block` size, not a sum of transaction
  estimates. `BLOCK_FRAMING_BYTES` stays part of template accounting.
- The genesis block is **exempt** from `MAX_BLOCK_SIZE`: it is about 3.09 MB
  because it embeds 59,375 snapshot claims, and it is inserted unvalidated by
  `Chain::new`. `MAX_BLOCK_SIZE` applies to blocks after genesis. Record the
  exemption in a comment and a test so a future "largest block" fixture cannot
  trip on it.
- `MAX_PAYLOAD_SIZE` stays **4 MB**. A 2 MB post-genesis block must fit with
  framing and bincode overhead. `MAX_BLOCKTXN_BYTES` stays 4 MB.
- `MAX_BLOCK_SIZE` also bounds transaction deserialization; the new explicit
  length check must reject a larger byte slice before decoding.
- Producer and validator must use the same size and sigop constants in the same
  commit.
- No new runtime dependency for vectors beyond `serde_json` in test targets.
- The existing 20% refund-bump cap and fixed `VTR_PQ_HTLC_FEE_SATOSHIS` stay as
  they are. Their small-order limitation is documented, not changed here.

## Approaches considered

1. **Flat 2 MB block (chosen).** Double `MAX_BLOCK_SIZE`, keep the bincode
   size rule, scale sigops with the existing `/50` formula, and charge PQ
   checks 2 sigops. It fits the current 4 MB P2P payload, needs one consensus
   constant plus producer alignment, and gives ~380 PQ inputs per block at
   ~33 KB/s worst-case. A later soft fork can raise it again.
2. **Flat 4 MB block.** ~760 PQ inputs, but a 4 MB post-genesis block does not
   fit the current 4 MB P2P frame, so `MAX_PAYLOAD_SIZE` and per-peer memory
   bounds must rise too. More headroom than the launch needs.
3. **Weight model (4M weight, base ×4 + auth ×1).** Keeps legacy 1 MB base
   capacity while allowing more PQ witness data, but touches block validation,
   templates, reorgs, store limits, and every size test. Too much consensus
   surface for a pre-launch first cut.
4. **Keep 1 MB and only add fees/vectors/review.** Lowest risk, but leaves PQ
   throughput at ~190 inputs/block and does not resolve the stage-4 capacity
   question.

Option 1 was selected: enough capacity now, no weight-model refactor, and room
to grow later.

## Consensus changes

### Block size and sigops

- `vtorrent-node/src/consensus.rs`:
  - `MAX_BLOCK_SIZE: usize = 2_000_000`.
  - `MAX_BLOCK_SIGOPS: usize = MAX_BLOCK_SIZE / 50` (40,000), expressed as a
    derived constant rather than a second literal so the rule cannot drift.
- `vtorrent-script/src/standard.rs` `count_sigops_raw`:
  - `0xac | 0xad => count += 1` (ECDSA checks).
  - `0xb3 => count += 2` (`OP_CHECKSIG_PQ`; ML-DSA verify is about 2x).
  - Multisig and P2SH rules unchanged.
- `vtorrent-script/src/engine.rs`: `OP_CHECKSIG_PQ` increments a per-input
  counter; a second executed check returns `ScriptError::PqCheckLimit`.
- `vtorrent-node/src/consensus.rs` `validate_transaction`: reject an output
  script over `vtorrent_script::script::MAX_SCRIPT_SIZE` (10 KB).
- `vtorrent-node/src/staking.rs` `assemble_block`: delete the local
  `const MAX_BLOCK_SIZE = 1_000_000`; use `crate::consensus::MAX_BLOCK_SIZE`
  and enforce `MAX_BLOCK_SIGOPS` while selecting pending transactions. Reuse
  the same accounting as the `chain_reorg` template builder where possible,
  including P2SH redeem-script sigops and `BLOCK_FRAMING_BYTES`. The producer
  must not assemble a block the validator will reject, and
  `build_from_kernel_with_proof` re-checks the assembled block's size and
  sigops before returning it.
- `vtorrent-p2p/src/message.rs`: update the `MAX_PAYLOAD_SIZE` comment to say
  post-genesis blocks are capped at 2 MB; the value stays 4 MB.

Sigop accounting note: the 2-sigop charge is a **script-level CPU cost** for
`OP_CHECKSIG_PQ`. To bound the spend-time cost of the checks in a prevout
script, the engine allows **at most one executed `OP_CHECKSIG_PQ` per input**;
standard P2PQH, P2PQCS, and PqHtlc scripts execute one branch check. With that
cap and the 5.3 KB witness, the 2 MB block size bounds verification to about
~380 checks. The engine rejects a second executed check with `PqCheckLimit`.

### Decode bounds

In bincode 1.3, `bincode::options().with_limit(n).deserialize(&slice)` replaces
the limit with `Infinite`, so the current calls are not bounds. Add explicit
`bytes.len() > limit` checks before decoding in:

- `vtorrent-node/src/node/chain.rs` `deserialize_block` and `deserialize_tx`;
- `vtorrent-p2p/src/message.rs` `decode_v2` (the codec already checks the frame,
  but the helper must be safe on its own);
- `vtorrent-node/src/node/handler.rs` stake-proof decoding.

The checks use `MAX_BLOCK_SIZE`, `MAX_PAYLOAD_SIZE`, or the proof size bound as
appropriate. Add reject tests with one byte over each bound. Keep the existing
bincode options for compatibility, but do not rely on `with_limit` for safety.

### Protocol version and egress budget

- `vtorrent-p2p/src/message.rs`: `PROTOCOL_VERSION = 5`. Live handshakes accept
  exactly the current version, so rc23/v2.0.0 nodes do not peer and then reject
  each other's blocks. Update the handshake tests and
  `docs/consensus-parameters.md` (which currently says 3).
- `vtorrent-node/src/node/handler.rs` `GETDATA_BYTE_BUDGET`: scale the budget
  from 64 MB/h to **256 MB/h** and key it per peer connection rather than per
  IP where the call site allows it. At 2 MB per 60 s, one follower needs
  ~120 MB/h; a per-IP key lets a localhost fleet exhaust the budget for every
  peer. Add a test that a 2 MB-block follower can catch up.
- Compact-block handling: if `cmpctblock` is received, request the full block
  by `getdata` instead of relying on the JSON `blocktxn` path, which cannot
  carry a 2 MB PQ block under the 4 MB payload cap. Remove the blocktxn size
  test claim; bincode `blocktxn` serving is a follow-up.

### Fee model

No consensus fee change. The mempool already computes
`fee_sats / tx.serialized_size()` over the full transaction, including
`auth`, so a 5.3 KB PQ spend pays about 5,300 sat at the 1 sat/byte floor.
`MIN_RELAY_FEE = 1,000` remains the absolute floor. The fixed
`VTR_PQ_HTLC_FEE_SATOSHIS = 100_000` remains a deliberate safety fee; the
stage-4 note records that it is 19x the 1 sat/byte byte cost and is revisited
after measured usage.

### Rollout

There is no activation height. `v2.0.0` genesis and all nodes use 2 MB /
40,000 sigops and protocol version 5 from the first block. A pre-existing 1 MB
soak chain cannot be mixed with the new rules; the stage-5 soak starts from a
fresh chain/image and the old `review-rc23` window remains ECDSA-baseline
evidence only.

## Test vectors

Add vectors as checked-in JSON with a small Rust loader, so a dependency or
script change that alters bytes fails a normal test.

- `vtorrent-pq/tests/vectors/ml_dsa_65_kat.json` and
  `vtorrent-pq/tests/kat.rs`:
  - deterministic seed → public key and signature over a fixed digest;
  - verification accepts the pinned signature;
  - rejects a changed digest, a tampered signature, and wrong key/signature
    lengths.
  - The values are generated once from the pinned `ml-dsa = 0.1.2` build and
    checked in. They are regression vectors, not independent proof; the
    document says so. NIST ACVP cross-checking is a follow-up, not a CI
    dependency.
- `vtorrent-node/tests/vectors/pq_consensus.json` and a test module in
  `vtorrent-node/tests/pq_consensus_vectors.rs`:
  - a version-2 transaction with one P2PQH auth witness: serialized hex, txid,
    and sighash;
  - valid and invalid `OP_CHECKSIG_PQ` cases: out-of-range index, hash
    mismatch, wrong signature length, wrong input sighash, witness reuse;
  - P2PQH, P2PQCS, and PqHtlc script bytes, classification, claim scriptSig,
    and refund scriptSig;
  - the 32-byte preimage/`OP_SIZE` rule and CLTV boundary cases.
- Keep the vectors in one canonical JSON file per domain; tests use
  `include_str!` and `serde_json`, with no generated files.

## Boundary and multi-node tests

- Block size: exactly 2,000,000 bytes accepted, 2,000,001 rejected, in both
  `validate_block_inner` and the reorg path. The genesis block is exempt and
  has its own test.
- Producer/validator: a template assembled by `staking.rs` stays within the
  same size and sigop constants, including the coinstake and framing; a
  transaction that would cross either bound is not selected.
- Decode bounds: one byte over `MAX_BLOCK_SIZE` / `MAX_PAYLOAD_SIZE` is
  rejected before bincode parsing.
- P2P: a post-genesis block at the 2 MB limit serializes into a payload below
  the 4 MB `MAX_PAYLOAD_SIZE`.
- Sigops: 40,000 accepted, 40,001 rejected; a PQ check contributes 2 and a
  script with repeated `OP_CHECKSIG_PQ` crosses at the expected count.
- Egress: a peer catching up on 2 MB blocks does not exhaust its byte budget.
- Regtest: two nodes produce, relay, and reorg a block larger than 1 MB. The
  test proves the new size is actually exercised end to end, not only in unit
  validation. Compact-block receipt falls back to a full block.

## Fuzzing

Extend the existing `fuzz` workspace:

- `fuzz_script_engine`: arbitrary `Transaction.auth` vectors with
  `OP_CHECKSIG_PQ`, including out-of-range indices and oversized witness
  counts.
- `fuzz_tx_deser`: version-2 transactions with auth witnesses. If the bounded
  decode helper is not reachable from the fuzz crate, keep the bound covered by
  unit tests and record the gap; do not add a `vtorrent-node` dependency only
  to exercise it.
- Add an auth-witness corpus seed from the consensus vectors.

Run each reachable target for a bounded window in the review (at least 10
minutes each) and record the command and result. Fuzz crashes are Critical.

## Adversarial review

A fresh reviewer (or two independent reviewers) gets the whole PQ branch, not
just this diff, with this checklist:

1. **Consensus divergence:** producer vs validator (size and sigops), reorg,
   mempool admission, block template selection, blocktxn/getdata limits, SPV
   mirrors.
2. **Auth-witness safety:** sighash coverage, index bounds, witness reuse,
   version-2 enforcement, key/signature length checks.
3. **DoS:** real block/transaction/proof deserialization bounds, P2P payload
   limits, mempool byte budget, sigop accounting, ML-DSA verification cost.
4. **State paths:** staking, governance, cold stake, swaps, recovery, RPC/Tauri
   sync.
5. **Vectors:** do the pinned bytes actually exercise the boundary cases, and
   does a changed dependency fail them?
6. **Docs:** `docs/consensus-parameters.md`, `docs/post-quantum-migration.md`,
   `docs/mainnet-readiness.md`, and the fee caveats match the code.

Deliverable: `docs/2026-12-XX_pq-stage4-adversarial-review.md` with
Critical/Important/Minor findings, file:line references, and fixes. All
Critical and Important findings are fixed before merge; Minors are either fixed
or explicitly deferred with a reason.

## Risks

- **Block propagation:** a 2 MB block is 33 KB/s at the target block time.
  Mitigation: keep the P2P payload at 4 MB, test the exact frame, scale the
  egress budget, and measure propagation in the regtest multi-node test.
- **Validation CPU:** ~380 ML-DSA verifies per full block at ~101 µs each, or
  ~38 ms single-threaded. Mitigation: the 2 MB size bound; the 2-sigop charge
  is a script-level CPU cost, not the verification bound.
- **Producer/validator drift:** the duplicate staking constants and the missing
  sigop budget are the known traps. Mitigation: shared constants, shared
  accounting, and boundary tests.
- **Decode memory:** bincode's `with_limit` is ineffective on slices.
  Mitigation: explicit length checks and tests.
- **Mixed-version chain:** no activation height means old nodes reject new
  blocks. Mitigation: protocol version 5 and a fresh mainnet/soak chain.
- **Vector independence:** self-generated KATs prove regression, not
  correctness. Mitigation: state this, keep the FIPS 204 crate tests, and
  track an ACVP cross-check as a follow-up.
- **Compact-block relay:** the JSON `blocktxn` path cannot carry a 2 MB PQ
  block. Mitigation: full-block fallback; bincode compact serving is a
  follow-up.

## Acceptance criteria

- `MAX_BLOCK_SIZE = 2_000_000`, `MAX_BLOCK_SIGOPS = 40_000`, and the producer
  uses the consensus constants for both size and sigops.
- `OP_CHECKSIG_PQ` counts as 2 sigops, with exact-boundary tests.
- A second executed `OP_CHECKSIG_PQ` in one input is rejected with
  `PqCheckLimit`.
- Output scripts over 10 KB are rejected; a script at the limit is accepted.
- The egress budget is per-IP for public peers and per-connection for loopback,
  and dropped sends do not consume it.
- The block-body cache default is 1,024 bodies.
- Decode bounds reject one byte over the limit; the genesis exemption is
  documented and tested.
- `PROTOCOL_VERSION = 5` and the handshake/docs are updated.
- `GETDATA_BYTE_BUDGET` supports a 2 MB-block catch-up.
- Compact-block receipt falls back to a full block.
- ML-DSA and PQ-consensus vectors are checked in and fail on byte changes.
- Fuzz targets run clean for the recorded windows.
- Adversarial review is written and Critical/Important findings are fixed.
- `cargo fmt --check`, clippy `-D warnings`, full workspace tests, UI tests,
  lint, and tsc pass.
- `docs/consensus-parameters.md` and the migration/readiness docs record the
  new values and the no-activation rollout.
- A fresh soak image/digest is recorded for stage 5.

## What is left to the builder

- Exact test constructions for the 2 MB and 40,000-sigop boundaries.
- The vector-generation command and JSON schema.
- The multi-node regtest setup and fuzz run durations.
- The reviewer prompt and report layout.
- Any additional boundary cases found during the review.
