# Historical fee estimates for VTR payments

The user chose advisory estimates based on local confirmation delays. A quiet
mempool currently returns the relay floor for every target. Recent observations
can distinguish rates that met a deadline from rates that left payments waiting.
The estimates describe this node's experience. They cannot promise inclusion.

## Approaches

Tracking from admission measures the number of blocks a payment waited. A new
node needs time to collect evidence. Reading recent blocks alone works on first
startup, but those blocks omit arrival heights and payments still waiting.
The selected approach uses a rolling 144-block window, persistent local history,
reorg invalidation, and a mempool fallback with source and confidence reporting.

## Scope

Change the advisory `targets` on `GET /api/v1/fee/estimate`. Preserve the
existing target order of 1, 2, 3, and 6 blocks and integer satoshis per
serialized byte. Keep `recommended_sat_per_byte`, the minimum, the median,
and the transaction count unchanged for the same mempool. Wallet payments,
quotes, consolidation, names, and desktop commands keep their current fees.
No consensus, admission, mining, relay, wallet format, or UI changes. No
Bitcoin estimator changes. No external data collection.

## Observation policy

The following sampling rules and thresholds are proposed implementation choices.

- Record a standard standalone transfer on successful live admission at the
  canonical tip height H. Use the validated fee and existing entry fee rate.
  Exclude unverified inserts, startup readmission, reorg replay, and transfers
  first seen in a block. Exclude both members when a CPFP pair forms during
  observation. Their combined priority can distort standalone fee estimates.
- Confirmation in the next canonical block counts as one block. At H+6,
  finalize one outcome for all four targets. A delay of three succeeds for
  targets 3 and 6. A payment still waiting after six misses all four. Count
  evictions, conflicts, and replacements as misses for the original attempt.
  Track a replacement independently. Never double-count a transaction ID in
  the same six-block observation period. Do not infer a delay from wall time.
- Keep at most 256 distinct observations per admission height. Ignore overflow
  without affecting admission. Retain completed counts for the latest 144
  completion heights, including empty blocks. Discard identifiers at completion.
  Aggregate by exact rate and delay, with one extra outcome for a miss.
  This bounds memory and prevents old successes from persisting in quiet periods.
- Update before confirmed entries disappear, under the existing chain then
  mempool lock order. Cover peer blocks, local staking, and other canonical
  block paths. Ignore rejected blocks, side branches and duplicate tip events.
  On a reorg or gap in parent linkage, clear all samples and start fresh.
  This sacrifices valid older samples to avoid using orphaned observations.
  Suppress sampling during initial sync where the host knows it is catching up.

## Estimate and report

For each target, consider exact rates with at least 20 completed observations
from at least three distinct completion heights in the window. Choose the
lowest qualifying rate at which at least 90% met that target. Use integer
comparisons. These conservative defaults favor fallback on sparse networks.
They describe observed frequency, not a statistical guarantee. Local sampling
can be biased by traffic bursts, replacement behavior, and deliberate activity.

Keep today's mempool percentile estimate as a lower bound for each target.
Use it alone when no rate qualifies. Historical candidates can only raise a
target above that baseline. Starting at six blocks and moving toward one,
raise any faster target below its slower neighbor to the neighbor's rate.
This preserves monotonicity even if no fast rate has enough evidence.
Always honor the current relay floor. Cache completed aggregates or their
estimates so RPC reads never scan the chain or perform file I/O.

Keep `target_blocks` and `sat_per_byte`. Add optional per-target `source`
(`mempool`, `history`, or `monotonic`) and `confidence` fields. New readers
accept old responses. For `history`, confidence reports `samples`, `met_target`,
and `distinct_heights` for the selected rate. Report null confidence for
fallback, ties with the baseline, and adjustments inherited from a slower
target. Never attribute a slower target's success rate to a faster deadline.
Expose no transaction IDs or raw observations through RPC.

## Restart and failure behavior

Keep `mempool.json` compatible. The daemon saves a separate versioned private
`fee-history.json` beside it on the existing periodic and graceful shutdown
schedule. Bind the snapshot to the network profile and canonical tip height
and hash. Include incomplete observations so a clean restart at the same tip
can continue tracking. Revalidate pending entries against the restored pool.
Drop uncertain observations when saved entries disagree. Never trust saved
fees for admission. A missed save can lose samples. Never reconstruct missing
observations from block contents.

Bound reads before decoding. Validate counts, heights, rates, IDs, and version.
Use atomic replacement and owner-only permissions on Unix. Snapshot under the
lock, then serialize and write outside it. Serialize periodic and final saves
so an old write cannot replace a newer snapshot. Missing, invalid, oversized,
stale, or mismatched history means a cold start. A failed save must not prevent
operation or shutdown. Keep warnings free of transaction details. Treat the
data directory as trusted local storage. Other in-memory node hosts can use
the estimator without a new persistence requirement.

## Acceptance

Use deterministic fixtures for deadlines, misses, threshold boundaries,
monotonic adjustments, relay floors, sparse traffic, expiry, sample caps,
replacement, CPFP, duplicate events, and reorg reset. Verify real admission
and canonical confirmation paths. Test a clean restart with both completed
and pending samples, a mismatched tip, corrupt data, and failed writes.
Exercise the HTTP endpoint with legacy and extended responses. Prove identical
automatic fee recommendations for identical pools with different histories.
No production payments, live network experiments, or accuracy claims.

The builder chooses module boundaries, internal data structures, file size
limit consistent with the observation bounds, and fixtures. Follow native TDD,
independent review, locked offline validation, evidence sealing, dual-remote
publication, and a separate documentation update.
