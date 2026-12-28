# Offline checkpoint reindex

Operators who have a healthy block history can prepare a checkpoint before
they need to repair derived state. Recovery validates only the blocks after
the checkpoint under consensus rules. It still reads the prefix to detect
damage. This design makes no claim about elapsed time.

## Approaches

The operator chose one local checkpoint in `chain.db`. A redb transaction
can replace the checkpoint atomically. A separate file would allow independent
archival but would require secure file handling and a separately pinned digest.
Losing `chain.db` loses the checkpoint. Keep an independent backup.

## Proposed commands

Stop the daemon and back up `chain.db` before either operation. Use the existing
data directory and network options. The following CLI choices are proposals:

- `vtorrent-cli reindex --create-checkpoint` validates through the current tip
  and replaces the single checkpoint. Print its height H and block hash.
- `vtorrent-cli reindex --from-height H` requires that exact checkpoint.
  Restore state after H and replay H+1 through the current tip. H equal to
  the tip repairs the derived tables with zero additional blocks. Allow H=0
  only for a checkpoint created at genesis. Reject conflicting actions.
- Plain `vtorrent-cli reindex` remains the explicit full rebuild from genesis.
  Never invoke it automatically. Warn that the existing full rebuild can
  truncate a damaged history. Restore a backup if block data is damaged.

Report progress by phase and height. On failure return a nonzero status with
the failed check and height where known. A retry starts from the saved checkpoint.

## Verification and storage

Use a dedicated offline store entry point. Acquire the exclusive database lock
on an existing file. Avoid normal initialization, genesis backfill, metadata
repair and the startup loader's truncation path. Reject inconsistent protocol,
genesis, tip metadata, gaps, extra indexed heights and missing bodies. Check
each indexed block's hash, parent, height and transaction Merkle root against
the canonical sequence. Use the compiled genesis as the reference for height 0.

Create the checkpoint with a fresh `Chain` for the selected mode, including
fast regtest where requested. Start at height 1. Require normal main-chain
acceptance at each step. Ignore existing derived rows. Record the post-tip
state in dedicated versioned redb storage. Bind the format and replay rules,
protocol, mode, genesis, height, hash, ordered prefix block contents and
snapshot contents with a deterministic SHA-256 checksum. Use bounded records
and reject unknown versions, duplicate entries and incomplete snapshots.
Check the checkpoint before committing it. Leave the previous one on failure.

On recovery verify the checksum against the current prefix and stored state.
A reorg above H is acceptable. A changed prefix, wrong mode, missing checkpoint
or H above the tip fails closed. The checksum detects accidental damage.
Anyone able to rewrite the database can also replace the checksum. Only use
trusted local stores. This checkpoint has no effect on fork choice.

## Replay and atomic replacement

Keep restoration inside a forward-only node replay API. Rebuild header ancestry,
work, transaction and script indexes from the checked prefix without applying
prefix transactions again. Restore the full UTXO set including genesis, claims,
supply, stake totals, governance records, vote locks and effective parameters.
Preserve every input needed for normal extension. Keep the temporary chain
private to replay so callers cannot use incomplete rollback history for a live
node. Validate the suffix with normal `Chain::add_block` checks. Reject forks,
duplicates and trusted replay shortcuts.

Recompute the UTXO root at H and the final tip. Compare it with the checkpoint
root at H and with each applicable header commitment. Test producer blocks
without a commitment rely on prefix integrity and normal suffix validation.
Check the final height and hash against the locked store.

Match the existing full rebuild's persistent rows. Its starting tables are
empty at genesis. Apply the same additions, removals and claims as
`append_block` from height 1, retaining the corresponding table state at H.
Replace only `utxos` and `claimed_addrs` in one transaction after verification.
Validate staged rows before commit. Leave blocks, the height index, metadata
and checkpoint intact. An aborted transaction exposes no partial rebuild.
The builder chooses record encoding, batching and internal module boundaries.

## Acceptance and scope

Compare recovered rows, claims, tip, replay state and commitments against
an independent full replay and full store rebuild. Cover genesis, a nonempty
suffix with a spend across H, a tip checkpoint, replacement, governance,
and supported network modes. Prove only suffix blocks undergo state replay.
Exercise the compiled CLI on temporary databases. Test lock contention,
corrupt records, changed history, wrong height or mode, invalid suffix and
abort before commit. Compare logical tables before and after each failure.

No daemon startup changes, admin RPC, wallet access, consensus changes,
automatic snapshots or release operations. Follow the existing independent
review, validation, sealing and two-remote publication process.
