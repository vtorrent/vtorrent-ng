# Child-pays-for-parent policy for standard payments

The node can prioritize a pending payment when a second transaction spends
its output and raises the combined fee rate. This changes local mempool
policy only. Block validity, wallet signing, RPC, and wire formats stay unchanged.

## Approaches

The selected approach admits one `TxType::Standard` child with exactly one
input spending a standard V-address (P2PKH) output of a `TxType::Standard`
parent already in the mempool. The parent must spend confirmed outputs.
Each transaction must independently pay `MIN_RELAY_FEE`. The node rejects
siblings and grandchildren while the pair is pending.

Mixed inputs and other scripts would support more payments but require
additional ownership and script checks. Defer those cases, package relay,
and wallet acceleration controls.

## Proposed policy

- Resolve the exact parent output without modifying chain state. Verify the
  child's signature and fee against that output. Keep existing transaction,
  conflict, and resource checks. Reject missing parents and invalid indices.
- Compare the sum of both fees divided by the sum of both serialized sizes
  against standalone rates. Use exact integer comparisons and deterministic
  ties. Give the pair a priority boost only when the child raises the rate.
  Emit the parent first. Block assembly still enforces all existing limits.
- Rank pairs together for capacity eviction. Reject admission if it would
  evict the required parent. Failed admission must leave the pool intact.
  Parent removal, expiry, replacement, or a conflicting confirmation removes
  dependent children. Parent confirmation alone preserves a valid child.
  Child expiry leaves its parent eligible. Keep existing RBF requirements.
- Restore and revalidate parents before children after restart or reorg.
  Recompute fees and verify signatures. Never retain an orphan.

## Verification

Use signed payments through production admission. Show that the pair beats
an intermediate-rate standalone transaction and confirms in dependency order.
Test invalid signatures, unsupported shapes, relay floors, conflicts, capacity,
expiry, replacement, parent-only confirmation, restart, and reorg. Run full
workspace and frontend checks and obtain independent review before publication.
