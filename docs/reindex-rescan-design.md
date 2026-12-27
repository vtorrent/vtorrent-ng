# Reindex / Rescan — Design

Status: Partially implemented at `2b2b555c`. No consensus change.
Scope: `vtorrent-store`, `vtorrent-cli`, `vtorrent-rpc`, `vtorrent-daemon`.

Operators can rebuild derived chain state offline or check wallet history
against the running node. The two operations have different safety requirements.

## 1. What exists

- `clear_derived_state` (`store.rs:787`) — drop derived tables.
- `truncate_above(keep)` (`:768`) — roll the store back to a height.
- `rebuild_from_blocks` (`:608`) — replay a block list to rebuild state.
- The daemon's event-bridge reconciliation rebuilds a lagging store.
- `vtorrent-cli reindex` rebuilds the full store offline. Stop the daemon and
  back up the store first. Height bounds and checkpoint replay remain pending.
- `vtorrent-cli rescan [--from-height H]` calls the protected
  [wallet rescan RPC](rpc-api.md#post-apiv1adminrescan). The daemon derives
  wallet history on demand. Rescan reports totals without writing wallet state.
  It uses the shared RPC key when configured. Separate admin tokens and
  `POST /api/v1/admin/reindex` remain pending.

## 2. Design

### 2.1 Proposed bounded reindex

- `vtorrent-cli reindex [--from-height H] [--to-height H]`: replay the stored
  blocks and rebuild the derived state (UTXO set, tx index, headers, commitment).
- **Bounded**: `--from-height` limits the work; default rebuilds from a recent
  checkpoint (not genesis) unless `--full` is given.
- **Safe**: stop the daemon (or take the store lock) first; the operation is
  idempotent and verifies the resulting tip/UTXO root.

### 2.2 Rescan (wallet)

The handler snapshots the unlocked wallet's addresses and scripts under the
wallet locks. A blocking worker checks the starting tip hash under the chain
lock for each block. New blocks can extend the chain during a scan. If a reorg
replaces the starting tip, the worker rejects the report. It logs progress
and holds the admin lock until it finishes, even if the client disconnects.

### 2.3 Target RPC policy

- `POST /api/v1/admin/reindex` and `/admin/rescan` — **admin-scoped** (not the
  read token), require the wallet unlocked + explicit confirmation, and run
  **off the request thread** with progress reporting.
- Refuse while the node is syncing or if another reindex is running.

### 2.4 Safety

- **Backup first**: recommend/require a store backup before a full reindex.
- **Progress + resumability**: report progress; a reindex interrupted mid-way
  leaves the store in a known (truncated) state that can be resumed.
- **Verify after**: recompute the UTXO root and compare to the tip header; fail
  loudly on mismatch.

## 3. Adversarial review

- **R1 — reindex is destructive to derived state.** It drops and rebuilds; a bug
  can corrupt the store. Require a backup, run on a stopped/locked store, and
  verify the result. Never run concurrently with the daemon writing.
- **R2 — full reindex is expensive.** Replaying from genesis is slow; default to
  a recent checkpoint and make `--full` explicit (same cost class as
  `load_into_chain`).
- **R3 — rescan ≠ reindex.** Keep them distinct; a rescan must not touch chain
  state, and a reindex must not touch wallet keys.
- **R4 — admin auth.** Reindex/rescan are privileged; require the admin scope +
  confirmation, not the read token (`docs/mobile-companion-design.md` scopes).
- **R5 — concurrency.** Refuse if the node is syncing or another operation is
  running; take the store lock.
- **R6 — no consensus change.** Store/CLI/RPC only; the chain rules are unchanged.

## 4. Test plan

- Reindex from a checkpoint rebuilds the UTXO set + tx index; the tip and
  `utxo_root` match the pre-reindex values.
- Full reindex from genesis reproduces the tip.
- Rescan reports wallet receipts and spends without changing chain or wallet state.
- Interrupted reindex leaves a resumable state; resuming completes correctly.
- Refuses while syncing or if another reindex runs; requires admin auth.
- No consensus/chain change.

## 5. Non-goals

- Not a general database migration tool.
- Not automatic (operator-initiated).
- Not part of the current soak window.

## 6. References

- `vtorrent-store/src/store.rs:608,768,787` rebuild/truncate/clear.
- `vtorrent-cli/src/main.rs` (command surface).
- `vtorrent-daemon/src/main.rs` (reconciliation).
- `docs/node-diagnostics-design.md` (detect the need), `docs/hd-discovery-design.md`
  (rescan), `docs/mobile-companion-design.md` (scopes).
