# vTorrent On-Call Runbook

Operational procedures for the seed fleet and soak environment. Pair this with
the monitoring setup in `deploy/seeds-monitoring/`. Public communication
follows `docs/incident-comms.md`.

## Fleet Map

| Node | IP | Role | Access |
|---|---|---|---|
| `vtr-seed1` | 91.98.80.38 | Mainnet seed + monitoring stack | SSH root |
| `vtr-seed2` | 2.29.8.113 | Mainnet seed | SSH root |
| `vtr-seed3` | 5.161.90.55 | Mainnet seed (Ashburn, US) | SSH root |
| dev workstation | localhost | 7-day soak (docker compose) | local |

- Daemon binary: `/usr/local/bin/vtorrent-daemon`, systemd unit `vtorrent.service`,
  user `vtorrent`, data dir `/var/lib/vtorrent` (`chain.db`, `overlay.key`,
  `peers.dat`).
- P2P `22526/tcp` and overlay `22526/udp` public; RPC `127.0.0.1:22525` localhost-only.
  Hosts behind 1:1 NAT or container port mapping can pin the advertised overlay
  endpoint with `--overlay-addr IP:PORT`, which skips STUN discovery.
- Monitoring: Grafana http://91.98.80.38:3000 (admin), Prometheus/Alertmanager
  localhost on seed1; push alerts via ntfy topic `vtorrent-seeds-4254e0588837`.
- Bootstrap surfaces: DNS seeds `seed1/seed2/seed3.vtorrent.org` (IONOS),
  `BOOTSTRAP_PEERS` in `vtorrent-p2p/src/peer_manager.rs`,
  `bootstrap/peers.txt` on GitHub (+ jsdelivr/statically mirrors).

## Daily Health Check

```bash
scripts/soak-status.sh                      # running soak fleet
scripts/soak-observe.sh <window_start_epoch> # evidence block for docs/soak-log.md
```

Both discover the fleet from docker (`review-rc23-1..3` by default; override with
`SOAK_PREFIX`) and read the RPC key from the mounted secrets file. A wrong key
returns 401 with an empty body, which looks like "endpoint missing", so the
scripts fail loudly instead of reporting unavailable data.

```bash
ssh root@91.98.80.38 'systemctl is-active vtorrent; curl -s localhost:22525/api/v1/info'
ssh root@2.29.8.113 'systemctl is-active vtorrent; curl -s localhost:22525/api/v1/info'
ssh root@5.161.90.55 'systemctl is-active vtorrent; curl -s localhost:22525/api/v1/info'
```

For a liveness probe that needs no API key, use `/health`:

```bash
curl -s -o /dev/null -w '%{http_code}\n' localhost:22525/health   # 200 = serving
```

Healthy = service active, `/health` returns 200, height equal across seeds,
connections ≥ 1 per node, disk < 85%, no crash-looping units.

## Alert Triage

| Alert | Likely cause | Action |
|---|---|---|
| `DaemonDown` (>2m) | process crash / OOM / host reboot | `systemctl status vtorrent -l`; check `journalctl -u vtorrent -n 100`. Restart: `systemctl restart vtorrent`. If OOM-killed repeatedly, check memory trend in Grafana before restarting. |
| `PeerCountZero` (>5m) | peer lost connectivity, or remote seed down | From each side: `curl -s -H "X-API-Key: $(cat /etc/vtorrent/rpc-api-key)" localhost:22525/api/v1/peers`. Test cross-connectivity: from seed1 `nc -zv 2.29.8.113 22526`. If ufw dropped rules after a host reboot: re-apply `ufw allow 22526/tcp` and `ufw allow 22526/udp`. If the other seed is the dead one, see *Seed failover*. |
| `HeightStalled` | staking stopped fleet-wide, mempool poisoning, or the only stake coin is committed to a pending incentive payment | Check latest block age vs Grafana. If the node is the only staker, confirm it has a spendable coin that is not the pending payment's input. Verify a staker is alive: `curl -s -H "X-API-Key: $(cat /etc/vtorrent/rpc-api-key)" localhost:22525/api/v1/staking/status`. Inspect recent daemon log for "Rejected block" lines — if one node rejects all blocks, capture its log and restart it last. |
| `StakingStopped` | wallet locked / UTXO spent / passphrase cleared | `POST /api/v1/staking/start` with address+passphrase after unlocking. |
| `HostDiskFull` (<15%) | chain.db growth or journald bloat | `du -sh /var/lib/vtorrent/*`; `journalctl --vacuum-size=200M`. Do NOT delete chain.db (see *Chain-state recovery*). |
| `HostOutOfMemory` | leak or co-tenant | `systemctl status vtorrent` for oom score; consider restarting the daemon during a quiet window. |
| `BtcSpvNeverSynced` (>2h) | headers have not synced; possible causes include peer or network failures | Check `/api/v1/btc/status`, daemon logs, peer connectivity, and outbound TCP port 8333. A TCP connection alone does not establish why requests failed. |
| `BtcWalletHistoryUnavailable` | the wallet needs history older than retained headers | Preserve wallet state and follow *BTC wallet recovery*. Do not delete the UTXO file. |
| `BtcSpvScanStuck` / `BtcSpvScanStale` | a scan has made no progress for 30 min, or no successful scan in 10 min | Check `vtorrent_btc_last_scanned_height`, peer connectivity, and logs. A long initial scan that keeps completing batches does not alert. Preserve logs before any restart. |
| `ProcessRssHigh` (>256 MiB, 10 min) | allocator retention or BTC scan peak | Confirm the container has `MALLOC_ARENA_MAX=2`, `MALLOC_MMAP_THRESHOLD_=131072`, `MALLOC_TRIM_THRESHOLD_=131072`; without them a BTC fleet peaks ~280 MiB. `scripts/soak-status.sh` warns when they are missing. |


## BTC wallet recovery

If `balance_hidden` is true or `BtcWalletHistoryUnavailable` fires, preserve
the daemon logs, configuration, and all BTC wallet state files. Escalate before
restarting or changing retention. A covered reorg can hide the balance during
recovery; unavailable history may require more header retention and a rescan.
The correct recovery depends on the wallet history and swap state.

Do not delete, rename, or hand-edit either `btc_utxos-<network>.json` or
`btc_utxos-<network>-<id>.json`. These files can contain reservations, swap
contracts, and signed refunds as well as chain-derived state. The daemon does
not automatically migrate the old network-only file to the seed-scoped path.
Do not assume that a rescan restores swap metadata or releases a legacy
reservation. A safe migration and recovery procedure still needs validation.
For a desktop data directory, use `docs/desktop-recovery-runbook.md`; the app
deliberately refuses to restore BTC, swap, or cold-stake records automatically.

## Procedure: Rolling Daemon Upgrade (seeds)

1. Build locally: `cargo build --release -p vtorrent-daemon`.
2. Stage: `scp target/release/vtorrent-daemon root@SEED:/tmp/vtorrent-daemon.new`.
3. On the seed:
   ```bash
   systemctl stop vtorrent
   install -m 0755 /tmp/vtorrent-daemon.new /usr/local/bin/vtorrent-daemon
   systemctl start vtorrent && sleep 5 && systemctl is-active vtorrent
   curl -s localhost:22525/api/v1/info   # verify version + resumed height
   ```
4. Repeat on the other seed. Never upgrade both simultaneously — keep one
   healthy seed serving DNS/bootstrap at all times.
5. Chain state must resume from disk ("Resuming from persisted chain" in the
   log). If it starts from genesis instead, STOP and see *Chain-state recovery*.

## Procedure: Ban-List Inspection

Bans live in memory (`BanManager`) — they do not survive a restart.

```bash
journalctl -u vtorrent | grep -iE 'ban|mischaviour|misbehaviour' | tail -50
```

Each `record_misbehaviour` line names the offence (invalid block, malformed
message) and IP. Bans auto-expire after the configured duration; there is no
RPC to clear them early. To clear: `systemctl restart vtorrent` (acceptable on
a seed — resync is fast).

If a legit peer is being banned repeatedly, capture the triggering message
from the log before restarting, then file an issue with the log excerpt.

## Procedure: Derived UTXO Recovery After an Older Reorg

Use this when block history still replays but the old rollback bug left missing
or incorrect persisted UTXOs.

1. Stop one affected daemon and preserve a copy of its `chain.db` before upgrading.
   Keep another healthy seed running.
2. Start the updated daemon with the existing database and the same network mode.
   Do not remove the database to trigger this repair.
3. Startup validates the canonical history, then repairs UTXO differences in one
   atomic transaction. Look for `Repaired persisted UTXOs from validated chain
   history` with the repaired/removed counts. Healthy tables need no repair.
4. Verify the resumed height and best block hash against the healthy peer.
   This repair does not reset the tip, rewrite blocks, or touch wallet files.
5. If the database cannot be opened or block replay fails, preserve the error log
   and follow the store-corruption procedure below; derived-state repair is not
   a substitute for recovering damaged block history.

## Procedure: Chain-State Recovery (store corruption)

Symptom: daemon fails to start, redb errors like "database corrupted", or the
node resumes from genesis unexpectedly.

1. Stop the daemon: `systemctl stop vtorrent`.
2. Preserve evidence: `cp -a /var/lib/vtorrent/chain.db /root/chain.db.bad.$(date +%s)`.
3. Recovery options, least destructive first:
   - **Resync from the other seed** (preferred): move the bad store aside,
     start the daemon with `--seed OTHER_SEED_IP:22526`, let IBD rebuild.
     ```bash
     mv /var/lib/vtorrent/chain.db /var/lib/vtorrent/chain.db.quarantine
     systemctl start vtorrent
     ```
   - **redb recovery**: redb performs its own journal recovery on open; if it
     refuses, the quarantine copy above is your forensic artifact — do not
     delete it until the incident is closed.
4. After resync: verify `block_height` matches the healthy seed and
   `best_block_hash` values are identical across nodes.
5. Post-incident: check disk fullness and RAM before declaring the cause.

## Procedure: RPC Key Rotation

Mainnet refuses to start without an RPC API key, even when RPC binds to
loopback: any local process can reach a loopback port. Supply the key through
`--rpc-api-key-file`, not argv or the environment, so it does not appear in the
process list. The file and its directory are owned by the service account with
`0600`/`0700`.

1. Generate: `openssl rand -base64 32`.
2. Write it to `/etc/vtorrent/rpc-api-key` as the service account with mode
   `0600`. The unit's `ExecStart` passes `--rpc-api-key-file
   /etc/vtorrent/rpc-api-key`.
3. `systemctl daemon-reload && systemctl restart vtorrent`.
4. Verify: `curl -s -H "X-API-Key: NEW" localhost:22525/api/v1/wallet/balance`.
   Old key must now return 401.
5. Update any scripts/monitoring that used the old key (Prometheus scrapes
   `/metrics`, which is unauthenticated by design).

## Procedure: Seed Failover

If a seed must leave the pool (host loss, abuse report, migration):

1. Remove its IP from:
   - `bootstrap/peers.txt` (commit + push; CDN mirrors refresh ~10 min)
   - `BOOTSTRAP_PEERS` in `vtorrent-p2p/src/peer_manager.rs`
   - the surviving seed's systemd unit `--seed=` argument (if pointed at it)
2. DNS (IONOS API or panel): delete/update the A record
   (`seedX.vtorrent.org`). Nodes resolve DNS seeds per bootstrap attempt, so
   removal takes effect immediately for fresh boots.
3. If ADDING a replacement: provision per `docs/dns-seeds.md`, add records +
   constants, then confirm inter-seed peering before announcing.

## Reorg Response

A reorg warning in the logs is normal at shallow depth (≤ 2–3 blocks) on a
PoS network. Escalate when:

- depth > 10 (possible long-range attack — preserve logs on ALL nodes)
- reorgs recur within an hour
- balances changed for addresses you did not expect

Capture: `journalctl -u vtorrent | grep -E 'Reorg|reorg' | tail`, plus each
node's current `best_block_hash`. Halt stakers (`staking/stop`) if you suspect
an attack, coordinate on the private channel, then resume once consensus on
the canonical tip is reached.

## Procedure: Stuck Torrent Incentive Payment

**Symptom.** The daemon repeats
`Incentive payment is not in the chain or mempool; keeping it pending to avoid
a double payment` every 5 seconds; the session's `vtr_paid_satoshis` and
`vtr_earned_satoshis` stop advancing; `DELETE /api/v1/torrent/:id` returns
`Session has unpaid or in-flight incentive payments; retry after settlement`.

1. Take the txid from the warning. A 404 from
   `GET /api/v1/blockchain/tx/<txid>` plus no entry in `GET /api/v1/mempool`
   confirms the transaction is not visible.
2. If one of its inputs was spent by a confirmed transaction (for example the
   node's own coinstake), the payment can never be mined. Before `d5e80e1` the
   staking loop could do this to its own payment; `d5e80e1` skips staking
   candidates whose outpoint a mempool transaction already spends, and the
   payment builder refuses to spend the last staking-eligible UTXO. A staking
   node needs a second spendable coin to pay incentives.
3. Preserve `incentive-payment-intents.json`, `incentive-journal.jsonl`,
   `incentive-ledger.json`, and the daemon log. Do not clear or hand-edit the
   pending txid: it is the only guard against paying the same obligation twice.
   Escalate with those files; automatic invalidation of a provably conflicting
   payment is not implemented.

## Soak-Specific Ops

- Stack lives in `docker/testnet/docker-compose.yml` on the workstation.
  Status: `scripts/soak-status.sh`.
- Containers run with `apparmor=unconfined` (snap-docker signal-mediation
  workaround); `docker stop/start` works normally.
- Node1 stakes (500 VTR) and hosts the BTC-regtest SPV wallet; node2/node3
  are followers. Recreating containers preserves chain/wallet data volumes;
  the VTR hot wallet must be re-imported only if `wallet.json` is missing
  (post-fix versions persist it automatically).
- BTC regtest reset (nuclear): `docker compose rm -sf btc && docker volume rm
  vtorrent-testnet_btc-data && docker compose up -d btc`, then re-mine ≥130
  blocks and re-fund via faucet/sendtoaddress.
- **After any host or container restart, staking must be re-enabled.** The
  wallet restores locked, so the staking loop does not auto-resume and the
  chain stalls until an operator unlocks. Verify with
  `GET /api/v1/staking/status` (`enabled: false` means stalled) and restore:

  ```bash
  python3 .ops-backups/node1-image-20260908-nHCswr/wallet-ops.py unlock
  ```

  This happened on 2026-09-18: an external host-level restart left the chain
  stalled at height 9191 for ~46 minutes (see `docs/soak-log.md`). Treat the
  unlock as a mandatory post-restart step, not an optional one.

## Escalation

Anything not covered here, or any action that would take a seed offline during
a live network: stop, capture diagnostics (`systemctl status`, last 200 log
lines, `api/v1/info`, `api/v1/peers`), and escalate on the ops channel before
proceeding.
