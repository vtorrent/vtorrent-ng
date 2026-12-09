# Legacy BTC wallet migration

Status: **regtest/testnet only.** Mainnet promotion is hard-disabled in
`btc-state-stage` until the procedure and writer isolation pass independent
review. This document does not approve mainnet migration.

## What this recovers

Older daemons stored BTC wallet state in the data directory as:

- `btc_utxos.json` (unlabelled)
- `btc_utxos-mainnet.json`
- `btc_utxos-testnet.json`
- `btc_utxos-regtest.json`

Current code refuses to open any of these because the file does not record the
seed, network, or history needed to prove ownership. `btc-state-stage` stages
the exact bytes to a seed-scoped destination, archives the original, and
converts the staged copy into wallet format only after explicit confirmations.

The destination is:

```
<data-dir>/btc_utxos-<network>-<wallet-id>.json
```

`wallet-id` is the first 8 bytes of
`SHA256("vtorrent-btc-wallet-id-v1" || seed)`, hex-encoded. The tool derives it
from the 0600 seed file and rejects a destination that does not match.

## Preconditions

Stop the daemon and the desktop app. Do not run this against an active wallet,
soak node, or backup job. Confirm:

1. Every process that can write the data directory is stopped. `lsof +D <data-dir>`
   must show no wallet files.
2. The BTC seed is known and its network matches the legacy file. Record the
   seed file's path; never put the seed in argv or logs.
3. Outstanding swaps, pending sends, reservations, and expected UTXOs have been
   reviewed against independent records. The tool cannot verify these.
4. The whole data directory has a verified backup on separate media.
5. The original legacy file and its `.initialized` record (if present) are in
   that backup.

The two `--confirm-*` flags are operator assertions. A successful command does
not prove that the file belongs to the seed, that every swap is accounted for,
or that no non-cooperating writer exists.

## Seed file

Create a 0600 file containing exactly 128 hex characters (64 bytes), with an
optional trailing newline. Keep it outside the data directory and delete it
after the migration when practical.

## Running from the release image

The release image now ships `btc-state-stage`. Override the daemon entrypoint
and mount the data directory and the seed file read-only:

```bash
docker run --rm --entrypoint btc-state-stage --user 0:0 \
  -v "$DATA:/data" \
  -v "$(dirname "$SEED"):/seed:ro" \
  vtorrent/node:<tag> stage \
  --data-dir /data \
  --source /data/btc_utxos-regtest.json \
  --output /data/btc_utxos-regtest-<wallet-id>.json \
  --seed-file "/seed/$(basename "$SEED")" \
  --network regtest \
  --confirm-isolated --confirm-owner
```

Use the same mounts for `archive` and `promote`. The container runs as root
here only because the data volume is root-owned; the seed mount stays read-only.

## Procedure (regtest/testnet)

Set the paths once:

```bash
DATA=<data-dir>
SEED=<0600 seed-file>
NETWORK=regtest
SOURCE="$DATA/btc_utxos-$NETWORK.json"   # or btc_utxos.json with --network
OUTPUT="$DATA/btc_utxos-$NETWORK-<wallet-id>.json"
ARCHIVE="$DATA/legacy-btc-state-$(date -u +%Y%m%dT%H%M%SZ).json"
```

### 1. Stage exact bytes

```bash
btc-state-stage stage \
  --data-dir "$DATA" \
  --source "$SOURCE" \
  --output "$OUTPUT" \
  --seed-file "$SEED" \
  --network "$NETWORK" \
  --confirm-isolated --confirm-owner
```

The original remains in place. The command writes `$OUTPUT` and a provenance
sidecar, then leaves a `.recovery-stage` only on failure. If the stage file
already exists, stop and inspect it; retry refuses to overwrite.

### 2. Archive the legacy copy

```bash
btc-state-stage archive \
  --data-dir "$DATA" \
  --source "$SOURCE" \
  --archive "$ARCHIVE" \
  --output "$OUTPUT" \
  --seed-file "$SEED" \
  --network "$NETWORK" \
  --confirm-isolated --confirm-owner
```

`archive` requires the staged output to match the legacy bytes, verifies the
new archive copy, writes provenance, and only then removes the active legacy
filename. The original bytes remain in both the archive and the staged output.
If an `.archive-stage` exists, stop and inspect it; retry refuses to overwrite.

### 3. Record the archive digest

```bash
sha256sum "$ARCHIVE"
```

Compare it with the `source_sha256` in `$ARCHIVE.json.provenance` and with the
copy in the reviewed backup.

### 4. Promote (regtest only today)

```bash
btc-state-stage promote \
  --data-dir "$DATA" \
  --archive "$ARCHIVE" \
  --output "$OUTPUT" \
  --seed-file "$SEED" \
  --network regtest \
  --confirm-isolated --confirm-owner \
  --confirm-recovery-preconditions \
  --confirm-archive-sha256 <digest-from-step-3>
```

`promote` re-reads the archive, verifies the digest, converts the exact staged
bytes to wallet format, writes through an exclusive temporary, and reopens the
result through the wallet guard. The archive is never modified. It refuses
mainnet, already-promoted files, and a wrong digest.

### 5. Start and verify

Start the daemon or desktop and check:

- the expected BTC address and balance after the rescan;
- `/api/v1/btc/status`;
- `/api/v1/btc/pending-sends` is empty or matches the reviewed list;
- every expected swap order is present;
- the legacy filename is gone and the archive is untouched.

If any check fails, stop and restore the data directory from the step-4 backup.

## Crash and retry states

| File | Meaning |
|---|---|
| `*.json.recovery-stage` | Stage was interrupted before or after publication; output may or may not exist |
| `*.json.archive-stage` | Archive was interrupted before publication |
| `*.json.provenance` | Binds the staged/archived file to network, wallet id, and digest |
| `*.lock` | OS lock sidecar; a live process may hold it |

The tool never resumes automatically. Inspect the source, output, archive,
stage, provenance, and lock before deleting anything. A `.lock` file by itself
is not a held lock; the OS releases the lock when the process exits.

## What is not approved

- Mainnet promotion. The binary refuses it until the procedure and writer
  isolation are independently reviewed.
- Migration while any writer may still be active.
- Deleting or rewriting the archive.
- Treating a successful load or empty balance as proof of complete recovery.

Record the operator, reviewer, candidate version, file hashes, exact commands,
and verification output in the incident record.
