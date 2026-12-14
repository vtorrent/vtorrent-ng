# Public testnet

**Status:** launch kit implemented 2026-12-08. The testnet is the regtest
fast-stake chain over the distinct `VTRP` magic. **Coins are worthless.**

## Chain profile

- P2P magic `VTRP`; mainnet `VTRX` and legacy testnet `VTRT` cannot peer with it.
- Regtest fast-stake consensus with the deterministic regtest genesis.
- P2P is unisolated but explicit-seed only: DHT, GitHub bootstrap, DNS seeds, and
  the overlay are disabled.
- One seed exposes the faucet and runs the 5-second block producer; the other
  seeds are followers. A single producer prevents competing mints.

## Seed deployment

Build the daemon on each host:

```bash
cargo build --release -p vtorrent-daemon
```

Then start the faucet/producer seed:

```bash
FAUCET=1 \
TRUST_PROXY=1 \
PRODUCER_ADDRESS=VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k \
RPC_API_KEY_FILE=/etc/vtorrent/testnet-rpc-key \
LISTEN=0.0.0.0:22526 \
RPC_ADDR=127.0.0.1:22525 \
DATA_DIR=/var/lib/vtorrent-testnet \
scripts/start-public-testnet.sh
```

Start the followers:

```bash
SEEDS=seed1.example.org:22526 \
LISTEN=0.0.0.0:22526 \
RPC_ADDR=127.0.0.1:22525 \
DATA_DIR=/var/lib/vtorrent-testnet \
scripts/start-public-testnet.sh
```

Open P2P `22526/tcp` and `22526/udp`. Do **not** expose the RPC port; the faucet
is published through a reverse proxy that allows only the faucet path.

## Torrent holding policy

The daemon and the public-testnet desktop require a confirmed VTR holding of
**100 VTR** to add or resume a torrent download. The faucet sends 150 VTR, enough
to qualify. The check counts spendable, staking-address, and registered
cold-stake VTR; unconfirmed funds do not count. Qualifying outputs must be at
least **1 hour** old on public testnet and **24 hours** old on mainnet. The engine
rechecks every 60 seconds and pauses with the shortfall if the balance falls.

Infrastructure that must add a torrent without holding VTR can pass
`--vtr-min-holding-vtr 0` to the daemon, or fund the wallet. Keep the default for
user-facing nodes. Local desktop regtest defaults to 0; set
`VTR_MIN_HOLDING_VTR` and `VTR_MIN_HOLDING_AGE_SECS` to override it.

The retired soak fleet is not reused.

## Docker bundle

`docker/testnet/public/` packages the three-seed topology:

- `seed1` (faucet + producer), `seed2`, `seed3` followers.
- `caddy` exposes only `/api/v1/testnet/faucet`; seed RPC stays on the compose
  network and is API-key gated. The bundled Caddyfile listens on `:80`; replace
  it with the public domain for automatic TLS and publish 80/443.
- P2P is published on `SEED1/2/3_P2P_PORT` (22526/22527/22528 by default).

```bash
cd docker/testnet/public
cp .env.example .env
# set TESTNET_IMAGE, PUBLIC_IP, PUBLIC_HOST, PRODUCER_ADDRESS, ports, binds
mkdir -p secrets
head -c 32 /dev/urandom | od -An -tx1 | tr -d ' \n' > secrets/rpc-api-key
chmod 600 secrets/rpc-api-key
docker compose --env-file .env up -d
```

For a public TLS deployment, copy `Caddyfile.tls.example` to `Caddyfile`, set
`PUBLIC_HOST` to the real domain, and add `-f docker-compose.tls.yml` to the
compose command. That overlay publishes `443` so Caddy can complete ACME.

Build the image from the release commit first:

```bash
git archive HEAD | docker build -f docker/Dockerfile -t vtorrent/node:testnet-41516db -
```

The tested bundle image is
`vtorrent/node:testnet-41516db` (`sha256:8e02accab5ecc4c783a5edb4a4e4cbb665471184432092ac5f6fd2fe48826731`),
built from commit `41516db`, daemon
`6329d6b5749c2652d9416aa86fd89a9e322801e7a4387448312ee967f51816ec`. Both
`scripts/smoke/public-testnet.sh` and `public-testnet-compose.sh` pass on it,
including a `V…` and `Q…` faucet claim and a mixed 150 VTR send.

`vtorrent-ui/public/testnet.json` is filled for the live deployment. For a
different deployment, copy `testnet.json.example` and replace the seed
host/ports, faucet URL, epoch, and reset date, then rebuild the desktop app.
The compose smoke runs a throwaway copy of the bundle:

```bash
bash scripts/smoke/public-testnet-compose.sh
```

## Live deployment (2026-12-09)

- Host: `vtr-seed3` (`seed3.vtorrent.org`, `5.161.90.55`). The mainnet seed
  service on `22526` is untouched.
- Compose project `vtorrent-public-testnet` under
  `/opt/vtorrent-public-testnet`, upgraded 2026-12-11 to
  `vtorrent/node:release-f47a068` (daemon `8c0f1f59…`). The desktop app joins
  and syncs. The producer's stale local store was replaced from seed2's
  40,148-block chain and the seeds are replaying the new image; the
  progress-aware watchdog leaves a progressing replay alone. The replay
  completed on 2026-12-12; seed1 reached the follower tip, the producer
  preflight passed, the watchdog was re-enabled, and the faucet returned
  `200`. A `f4780b5b` desktop E2E then claimed 100 VTR in
  `14dc44e19…` at block `40165`, confirmed by the producer.
- Seeds: `seed3.vtorrent.org:23526` (faucet/producer), `:23527` and `:23528`
  (followers). P2P is TCP+UDP; RPC stays internal.
- Faucet: `https://seed3.vtorrent.org/api/v1/testnet/faucet` (Caddy TLS,
  only this route). Prometheus: `127.0.0.1:19090`.
- Desktop `testnet.json`: epoch `2026-12-09T00:00:00Z`, reset
  `2027-01-08T00:00:00Z`.
- Watchdog: `/etc/cron.d/vtr-testnet-watchdog` runs the producer watchdog every
  minute. The startup grace is 30 minutes (`STARTUP_GRACE_SECS=1800`), and a
  long replay is additionally protected by a recent-block-progress check
  (`REPLAY_PROGRESS_SECS=300`): if the RPC is not up yet but the container has
  accepted a block in the last five minutes, the watchdog leaves it alone.
  This prevents the mid-replay restarts seen during the 2026-12-10 and
  2026-12-11 upgrades.
- Verified at launch: all three tips agree, `V…` and `Q…` claims mint, and a
  follower import/send of 150 VTR is confirmed by the producer.

## Monitoring and producer watchdog

The compose bundle includes Prometheus on `127.0.0.1:19090` (override with
`PROM_BIND`/`PROM_PORT`). It scrapes the three seed `/metrics` endpoints and
loads `alerts.yml`:

- `TestnetSeedDown` — a seed has been unreachable for 2 minutes.
- `TestnetHeightStalled` — height has not advanced for 10 minutes.
- `TestnetNoPeers` — a seed has no peers for 5 minutes.
- `TestnetFaucetIpRejections` — per-IP rejections are spiking.
- `TestnetFaucetGlobalLow` — fewer than 10 daily faucet claims remain.

Point Grafana or Alertmanager at this Prometheus as needed. Do not publish the
Prometheus port.

The producer/faucet seed is a single point of failure. Run the watchdog from
cron on the seed host:

```cron
* * * * * /opt/vtorrent-public-testnet/watchdog.sh >> /var/log/vtr-testnet-watchdog.log 2>&1
```

After the startup grace, it restarts `vtr-testnet-seed1` when its height has
not advanced for three minutes or its RPC is unreachable. The data volume
persists and the producer resumes. For a planned image upgrade that forces a
store replay, disable `/etc/cron.d/vtr-testnet-watchdog` for the replay and
restore it once the producer is back at the tip.

### Replay recovery

A producer store that replays from block 1 after a restore can take longer
than the watchdog's 20-minute startup grace. When the log shows steady
`Block accepted` progress but the RPC is still down, disable the watchdog for
the replay instead of letting it restart the container and start over:

```bash
mv /etc/cron.d/vtr-testnet-watchdog /etc/cron.d/vtr-testnet-watchdog.disabled-replay
# wait until the producer RPC answers and the preflight below passes
mv /etc/cron.d/vtr-testnet-watchdog.disabled-replay /etc/cron.d/vtr-testnet-watchdog
```

Keep the disabled file in place only for the replay; re-enable it as soon as
the producer is at the follower tip. Never start a second producer while the
first may still be running.

### Producer upgrade preflight

A progressing replay is not proof that the producer's store is current: on
2026-12-11 seed1 started on a stale 6.9k-volume while the followers were at
40,148 blocks. Run the preflight after starting the producer and before
declaring the faucet ready:

```bash
scripts/testnet-producer-preflight.sh
```

It reads the producer and `vtr-testnet-seed2` through `docker exec` (override
with `PRODUCER_RPC`/`FOLLOWER_RPC` for a host-local check), compares the block
heights, and exits non-zero when the producer is more than `MAX_GAP` blocks
behind (default 100) or the tips disagree at the same height. On a stale
result, stop seed1 and restore its chain store from the follower; do not let
the faucet serve the fork.

Schedule the check every ten minutes with the alert wrapper. It pages only on
a stale/fork result; an unavailable RPC during a planned replay is logged
without an alert:

```cron
*/10 * * * * root /opt/vtorrent-public-testnet/preflight-alert.sh
```

The wrapper and the preflight itself are staged as
`/opt/vtorrent-public-testnet/preflight-alert.sh` and `preflight.sh`. The
wrapper appends to `/var/log/vtr-testnet-preflight.log` and posts to the
`VTRSoakStatus` ntfy topic on failure. For a manual standby, stop seed1 first, then recreate a synced
follower with `FAUCET=1 TRUST_PROXY=1 PRODUCER_ADDRESS=...` and point Caddy at
it. Never run two producers; they will fork the chain.

Decision for v2.0.0: there is **no automatic hot standby**. Failover cannot
distinguish a dead primary from a partitioned one, and two live producers fork
the chain, so promotion stays manual. Revisit only with a lease/fencing
mechanism on the producer role.

## Reverse proxy allowlist

The seed RPC stays on loopback. Caddy example for
`https://seed1.example.org/api/v1/testnet/faucet`:

```caddy
seed1.example.org {
    @faucet path /api/v1/testnet/faucet
    handle @faucet {
        reverse_proxy 127.0.0.1:22525
    }
    respond 404
}
```

Caddy adds `X-Forwarded-For`; the seed must run with
`TRUST_PROXY=1` (`--testnet-faucet-trust-proxy`) for the per-IP cap to see the
real client.

nginx equivalent:

```nginx
location = /api/v1/testnet/faucet {
    proxy_pass http://127.0.0.1:22525;
    proxy_set_header Host $host;
    proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
}
location / { return 404; }
```

The seed enforces the per-IP claim limit (3 per 24 hours) when
`TRUST_PROXY=1`, the per-address 6-hour cooldown, and the global
200-claims-per-24-hours cap. Without the trust flag the proxy address is used,
so all clients share one IP bucket; the runbook's proxy sample is expected to
run with `TRUST_PROXY=1`.

## Faucet

- `GET /api/v1/testnet/faucet` returns the drip and remaining global claims
  without minting.
- `POST /api/v1/testnet/faucet` with `{"address":"V…"}` or
  `{"address":"Q…"}` mints 100 VTR.
- Per-address cooldown 6 hours; global cap 200 claims/24 hours; proxy per-IP
  limit 3/24 hours.
- The drip pays `V…` P2PKH or `Q…` P2PQH addresses. The desktop card offers
  **Get test VTR** and **Get test PQ VTR**.
- `POST /api/v1/wallet/send` spends both `V…` and `Q…` UTXOs; a `Q…` recipient
  receives `Q…` change.
- Cooldown maps are in memory; restarting the faucet seed resets them.

## Desktop configuration

The desktop bundles `vtorrent-ui/public/testnet.json`:

```json
{
  "chain_epoch": "2026-12-15T00:00:00Z",
  "reset_at": "2026-12-15T00:00:00Z",
  "seeds": ["seed1.example.org:22526"],
  "faucet_url": "https://seed1.example.org/api/v1/testnet/faucet"
}
```

Replace it before packaging. The desktop fetches `/testnet.json`, joins the
seeds, and shows the **Public testnet (VTRP)** card with **Get test VTR** (V…)
and **Get test PQ VTR** (Q…). The custom-seed field remains an override.

The app stores testnet state under `<data-dir>/testnet`. On start it compares
`chain_epoch` with `<data-dir>/testnet/chain-epoch`. A missing marker (the old
soak chain) or a changed epoch archives the directory to
`testnet-backup-<timestamp>` and starts a fresh chain. The old data is preserved.

## Reset

1. Bump `chain_epoch` and `reset_at` in `testnet.json`.
2. Stop the seeds, wipe their testnet data directories, and restart.
3. Publish the updated desktop resource.
4. Announce the reset. Desktop clients archive their stale chain automatically
   on the next testnet start.

A reset invalidates balances and open contracts; users start a new wallet or
rescan.

## Smoke

```bash
cargo build -p vtorrent-daemon
bash scripts/smoke/public-testnet.sh
```

The smoke starts a faucet/producer seed and a follower, claims a V… drip and a
Q… drip, syncs them to the follower, imports the funded test wallet, sends
150 VTR (forcing a mixed V…/Q… spend), and waits for the producer to confirm the
send.

## Limitations

- One producer/faucet seed is a single point of failure.
- No block explorer.
- Cooldown state is in memory and resets on restart.
- The testnet is worthless and must never be presented as mainnet.
