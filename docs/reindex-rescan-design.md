# Offline reindex and wallet rescan

At `981c4df7`, the CLI can rebuild derived chain state offline or request a
read-only wallet report from a running daemon. Consensus rules are unchanged.

## Recover from a local checkpoint

Stop the daemon and desktop node. Back up `chain.db` separately before each
operation. For a custom data directory, add `--data-dir DIR`. Use the same
mode each time: default, `--regtest`, or `--regtest-fast-stake`.

1. While the block history is healthy, run `vtorrent-cli reindex --create-checkpoint`.
   The CLI validates the chain from genesis and saves one checkpoint at the tip.
   Record the printed height and hash. Creating another checkpoint replaces it.
2. To repair the UTXO and claimed-address tables later, run
   `vtorrent-cli reindex --from-height H`. Replace `H` with the recorded height.
   The CLI verifies the stored history through H, restores the state after H,
   and validates subsequent blocks through the current tip. If H is still the
   tip, the CLI reports zero blocks replayed and still replaces both tables.
3. Check the final height, hash and replay count. If verification fails, check
   the directory, mode and height before retrying. A changed prefix invalidates
   the checkpoint. Restore a trusted backup if block history is damaged.

Both checkpoint operations require exclusive database access and commit their
changes atomically. An interruption before commit leaves the old tables in
place. A retry starts over. The CLI never switches to a full rebuild on its own.

**Full rebuild warning:** Plain `vtorrent-cli reindex` runs the existing full
rebuild from genesis. Its startup loader can truncate damaged history. Keep a
backup before using this fallback.

## What recovery verifies

The CLI reads every indexed block and checks its hash, ancestry, height and
transaction Merkle root. It compares the checkpoint checksum against the
stored block bytes through H and the saved state. It recomputes the UTXO root
at H and at the tip. Genesis and proof-of-stake blocks carry commitments.
Regtest faucet blocks lack that check. The store verifies the replacement
rows before commit. The block bodies, height index and tip metadata stay intact.

Recovery keeps replay state in memory. The checksum detects accidental
corruption. It cannot authenticate a database someone else can rewrite.
Losing `chain.db` also loses the checkpoint. This local snapshot has no effect
on fork choice, daemon startup or the event bridge's lag recovery.

See the [checkpoint design](superpowers/specs/2026-12-28-offline-checkpoint-reindex-design.md)
and `vtorrent-store/src/store/checkpoint.rs` for the storage and replay rules.

## Rescan an unlocked wallet

With the daemon running, use `vtorrent-cli rescan [--from-height H]` to call
the protected [wallet rescan RPC](rpc-api.md#post-apiv1adminrescan). This
height selects the first block to scan. No saved checkpoint is required.
The daemon reports wallet receipts and spends without writing wallet state.

The handler snapshots the unlocked wallet's addresses and scripts under the
wallet locks. A blocking worker checks the starting tip hash under the chain
lock for each block. New blocks can extend the chain during a scan. If a reorg
replaces the starting tip, the worker rejects the report. It logs progress
and holds the admin lock until it finishes, even if the client disconnects.

## Pending administrative controls

Rescan uses the shared RPC key when configured. Separate admin credentials
and `POST /api/v1/admin/reindex` remain pending. The proposed policy requires
admin authorization, explicit confirmation, progress reporting and refusal
during sync or concurrent recovery. Offline reindex does not need wallet keys.
