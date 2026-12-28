# Admin reindex in maintenance mode

Operators need authenticated recovery with progress reporting. The normal
daemon owns `chain.db`. Its event bridge appends blocks, rolls back forks and
reconciles missed events. Recovery must never race those writes.

## Approaches

The operator chose a dedicated maintenance process. This requires downtime
but keeps the database stable and allows the existing offline replay checks
to run. Live recovery would need a consistent snapshot and coordination with
all writers at commit. A moving tip could repeatedly invalidate that work.

## Proposed operator workflow

Stop the normal daemon and desktop node. Make an independent backup. Start
`vtorrent-daemon --maintenance --data-dir DIR --admin-key-file FILE` with
the same network profile as the store. Use `--rpc-addr` for the listener,
default `127.0.0.1:22525`. Only numeric loopback addresses are valid.

Dispatch before normal secret loading, initialization or startup repair.
Require an explicit data directory. Open its existing `chain.db` exclusively
before serving. Keep that handle through idle time, jobs and shutdown.
Reject missing or busy databases and invalid network combinations. Derive
the replay mode from the daemon profile. Reject unsupported test activation
overrides. No P2P, staking, wallet, chat, torrent, BTC, normal RPC, event
bridge or synchronization tasks run. Normal startup rejects maintenance-only
credentials and exposes neither maintenance route.

The operator selects the profile. Existing stores have no network identifier,
and several profiles share genesis and replay rules. Report the selected
profile and effective replay mode in every status response. Checkpoint
recovery verifies the saved replay mode. Full replay validates under the
selected rules but cannot establish which network originally wrote the store.
Do not infer a profile from genesis or add a database migration.

## Authentication

Use a dedicated admin key file containing 32 random bytes encoded as 64 hex
digits with an optional final newline. Require a bounded regular file, owner
access only on Unix, and reject symlinks. Document equivalent private ACLs on
other systems. Never accept the key through command arguments, URLs or the
ordinary RPC key setting. Keep the decoded credential in zeroizing storage.

Require exactly one `X-Admin-Key` header with the hex key on both routes.
Check it in constant time before parsing the body. Missing, duplicate or
invalid credentials return 401. Disable CORS and request body logging. Keep
errors free of credentials, file paths and raw database contents. Limit JSON
to 4 KiB and bound concurrent requests. The ordinary RPC key alone grants
no maintenance access. Existing rescan authentication stays unchanged.

## Job contract

- `GET /api/v1/admin/reindex` returns the current or most recent job, or
  `idle`. Include the stored tip height and hash when idle. A job reports its
  process-local ID, mode, phase, current height, target height, and state.
- `POST /api/v1/admin/reindex` requires `confirm: true`, the expected tip
  hash from GET, and exactly one operation: `{"mode":"full"}` or
  `{"mode":"checkpoint","from_height":H}`. Reject extra fields, missing
  confirmation, invalid hashes and ambiguous requests. Use 400 for invalid
  input, 409 for a stale tip or busy worker and 202 for an accepted job.
  No client-supplied database path, network, shell command or checkpoint file.
- Reserve the single job slot before responding. A blocking worker owns it
  until verification and commit finish, even if the client disconnects.
  Status reads stay responsive. Return `running`, `succeeded` or `failed`.
  Include the final height, hash and replay count on success. Report a safe
  failure category and last known phase and height on failure. Handle worker
  panics without leaving a permanent busy state. Keep only the latest job in
  memory. Poll after a lost response before deciding whether to retry.

## Persistence and shutdown

Share the checked store path in `vtorrent-store/src/store/checkpoint.rs`.
Full mode validates from genesis and atomically replaces only `utxos` and
`claimed_addrs`. Preserve any existing offline checkpoint. Checkpoint mode
requires the exact saved height, verifies the prefix and replays the suffix.
Neither action may use the startup loader, truncate history, create a
checkpoint or fall back to another operation. Check tip metadata before
acceptance and verify it against canonical history before commit.

Expose verify, restore where applicable, replay and staging progress. Mark
success only after redb commits. On graceful shutdown stop admitting work,
wait for any accepted job, then release the database. Restart normal service
explicitly. After a crash inspect the store before retrying. Job history is
ephemeral. A backup remains necessary. No consensus changes, live repair,
cancel endpoint, desktop controls or deployment in this increment.

## Acceptance

Use temporary stores and loopback tests. Verify secret handling, default
route isolation, invalid binds, exclusive ownership while idle and running,
strict inputs, stale tips, simultaneous submissions, progress during blocked
work, disconnects, worker failures and shutdown. Compare both modes with
offline replay including a nonempty suffix. Check corrupt history, invalid
checkpoints and aborted writes preserve all logical tables. Verify a compiled
maintenance process exposes only the two methods, never opens wallet files,
and releases its lock on exit. Keep existing CLI and rescan tests green.

The builder chooses internal module boundaries, status synchronization and
test fixtures. Use native TDD, independent branch review, locked validation,
sealed evidence and separate code and documentation publication.
