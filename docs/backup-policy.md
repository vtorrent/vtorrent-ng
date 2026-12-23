# Backup Policy

**Status:** 2026-08-26 — applies to all mainnet seed nodes and operator wallets.

## Seed Node Data Directories

Each seed's `/var/lib/vtorrent/` (see `docs/dns-seeds.md`) is snapshotted daily:

```bash
# /etc/cron.daily/vtorrent-backup (on each seed)
#!/bin/sh
set -eu
umask 077
STAMP=$(date -u +%Y%m%d)
DEST="/backups/vtorrent-$STAMP.tar.gz"
PART="$DEST.partial"
STAGE=$(mktemp -d /backups/.vtorrent-stage.XXXXXX)
restart() { systemctl start vtorrent >/dev/null 2>&1 || true; }
trap 'restart; rm -rf "$STAGE"' EXIT

# cron.daily fires at the same minute on every seed. Stagger this host so the
# fleet never stops all nodes together.
sleep $((RANDOM % 3600))

# Stop writers so redb is not copied mid-transaction. The seed rejoins after
# the copy; keep this window short.
systemctl stop vtorrent || true
for file in chain.db wallet.json staking.json incentive-journal.jsonl incentive-payment-intents.json incentive-ledger.json; do
  if [ -f "/var/lib/vtorrent/$file" ]; then
    cp -a "/var/lib/vtorrent/$file" "$STAGE/"
  fi
done
restart
trap 'rm -rf "$STAGE"' EXIT

tar -czf "$PART" -C "$STAGE" .
tar -tzf "$PART" >/dev/null
DIGEST=$(sha256sum "$PART" | awk '{print $1}')
printf '%s  %s\n' "$DIGEST" "$(basename "$DEST")" > "$DEST.sha256"
mv "$PART" "$DEST"
find /backups -name 'vtorrent-*.tar.gz' -mtime +14 -delete
find /backups -name 'vtorrent-*.tar.gz.partial' -mtime +1 -delete
```

The archive is created with `umask 077` because it may contain `wallet.json`.
`incentive-journal.jsonl`, `incentive-payment-intents.json`, and
`incentive-ledger.json` contain peer addresses, unpaid amounts, and signed
payment transactions; treat them as private operator data.
Restore drills must extract a recent archive and open the wallet on a staging
host; an untested archive is not a backup.

- `chain.db` is the only irreplaceable file pre-launch; post-launch it can be
  rebuilt by resyncing from peers, but a daily snapshot makes recovery instant.
- Backups are local-only until an off-site target is chosen (launch-week item).

## Genesis & Snapshot Binaries

The following artifacts must exist in **≥2 independent locations** with
checksums published in this file:

| Artifact | Location 1 | Location 2 |
|---|---|---|
| `genesis_snapshot.bin` (2.4 MB) | repo `vtorrent-node/src/` | GitHub Release asset (`v2.0.0`) |
| Legacy snapshot extraction tooling | repo `vtorrent-snapshot/` | GitHub Release source tarball |

Checksums (SHA-256) are printed at release time and appended here:

```
# To be filled at v2.0.0 tag:
# genesis_snapshot.bin  sha256: <pending>
```

## Wallets

Wallet backups are the user's responsibility by design. The encrypted wallet
file (Argon2id + ChaCha20-Poly1305) plus the passphrase is the recovery path;
the desktop app creates and verifies encrypted `.vtrbackup` files containing
only the encrypted wallet. BTC state, swap recovery records, cold-stake
registries and keys, and activity history are preserved separately. Restoring
over an existing wallet requires overwrite confirmation and, for 2FA, locked,
or mismatched active wallet paths, the current wallet credentials. A successful
restore keeps a private rollback copy of the previous wallet. Seed operators
follow the cron policy above.
