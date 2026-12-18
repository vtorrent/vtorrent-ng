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

`docker/testnet/public/` packages the three-seed topology plus the shared Bitcoin
regtest environment:

- `seed1` (faucet + producer), `seed2`, `seed3` followers.
- `btc` (Bitcoin Core 26 regtest) and `btc-faucet` (Python standard-library
  faucet/miner sidecar) on the dedicated `vtr-testnet-btc` network
  (`172.29.0.0/24`).
- `caddy` exposes only `/api/v1/testnet/faucet` and
  `/api/v1/testnet/btc-faucet`; seed RPC and bitcoind RPC stay on the compose
  networks and are never published. The bundled Caddyfile listens on `:80`;
  replace it with the public domain for automatic TLS and publish 80/443.
- P2P is published on `SEED1/2/3_P2P_PORT` (22526/22527/22528 by default). Bitcoin
  P2P is published on `${BTC_P2P_BIND:-0.0.0.0}:${BTC_P2P_PORT:-18448}:18444/tcp`.

```bash
cd docker/testnet/public
cp .env.example .env
# set TESTNET_IMAGE, PUBLIC_IP, PUBLIC_HOST, PRODUCER_ADDRESS, ports, binds
mkdir -p secrets
head -c 32 /dev/urandom | od -An -tx1 | tr -d ' \n' > secrets/rpc-api-key
chmod 600 secrets/rpc-api-key
head -c 32 /dev/urandom | od -An -tx1 | tr -d ' \n' > secrets/btc-rpc-password
chmod 600 secrets/btc-rpc-password
docker compose --env-file .env up -d --build
```

The `btc` entrypoint reads `secrets/btc-rpc-password` and writes an internal
`bitcoin.conf` with mode `0600` before starting `bitcoind`; the password is not
placed in the compose environment, command line, or logs. Keep the host secret
owned by the compose user with mode `0600` and never commit it.

For a public TLS deployment, copy `Caddyfile.tls.example` to `Caddyfile`, set
`PUBLIC_HOST` to the real domain, and add `-f docker-compose.tls.yml` to the
compose command. That overlay publishes `443` so Caddy can complete ACME. The
TLS Caddyfile allowlists both faucet routes:

```caddy
seed.example.org {
    @faucet path /api/v1/testnet/faucet
    handle @faucet {
        reverse_proxy seed1:22525
    }
    @btc_faucet path /api/v1/testnet/btc-faucet
    handle @btc_faucet {
        reverse_proxy btc-faucet:8080
    }
    respond 404
}
```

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

## Shared Bitcoin regtest environment

The public testnet desktop profile runs the Bitcoin SPV wallet in regtest mode.
The compose bundle ships one shared regtest node and faucet so independent testers
can claim worthless test BTC and complete VTR/BTC swaps without running Bitcoin
Core or risking real BTC.

### Services and ports

- `btc` runs Bitcoin Core 26 in regtest mode with internal RPC on `18443`
  (`rpcallowip=172.29.0.0/24`, never published) and internal P2P on `18444`.
  Only P2P is published: `${BTC_P2P_BIND:-0.0.0.0}:${BTC_P2P_PORT:-18448}:18444/tcp`.
- `btc-faucet` is built locally from `docker/testnet/public/btc-faucet` and listens
  on `8080` only on the internal `vtr-testnet-btc` network. It talks to `btc` over
  internal JSON-RPC using the same `secrets/btc-rpc-password`.
- `caddy` joins `vtr-testnet-btc` and allows only `/api/v1/testnet/faucet` and
  `/api/v1/testnet/btc-faucet`; every other path returns `404`. Keep `18443` and
  `8080` closed externally.
- Open TCP `18448` (or the configured `BTC_P2P_PORT`) on the public seed host
  firewall for Bitcoin P2P.

### Faucet behavior and limits

- Drip: `0.1 BTC` (`10,000,000` satoshis) per valid regtest `bcrt1...` address.
- Per-address cooldown: `3600` seconds (1 hour).
- Per-IP limit: `5` claims per `86400` seconds (24 hours); Caddy sets
  `X-Forwarded-For` and `btc-faucet` runs with `BTC_FAUCET_TRUST_PROXY=1`.
- Global cap: `500` claims per rolling 24 hours.
- Cooldown/limit maps are in memory and reset when `btc-faucet` restarts.
- Background mining advances one block every `10` seconds while the mempool is
  non-empty or within `90` seconds of activity, and every `60` seconds when idle.
  Each accepted claim also mines one block immediately so the response includes a
  block height.
- Startup ensures the `testnet-faucet` wallet exists and is loaded. If its
  spendable balance is below one drip, it mines 101 blocks once to mature a
  coinbase; a funded restart does not re-mine. If bitcoind or the wallet stays
  unavailable/unfunded after bounded retries, status and claim return HTTP `503`
  with `{"error":"..."}` instead of advertising a healthy faucet. A claim that
  cannot be funded returns `503` without consuming cooldown.

### Status and claim examples

```bash
# Read-only status (does not send BTC or consume limits)
curl -sS https://seed3.vtorrent.org/api/v1/testnet/btc-faucet

# Claim 0.1 regtest BTC to a bcrt1 address
curl -sS -X POST https://seed3.vtorrent.org/api/v1/testnet/btc-faucet \
  -H 'content-type: application/json' \
  -d '{"address":"bcrt1qexample"}'
```

A successful claim returns `address`, `amount_satoshis` (`10000000`), a 64-hex
`txid`, `block_height`, and `cooldown_secs` (`3600`). Invalid or non-`bcrt1`
addresses, duplicate claims inside cooldown, exhausted per-IP/global limits, and
oversized bodies are rejected with JSON `{"error":"..."}`.

### Desktop and daemon configuration

`vtorrent-ui/public/testnet.json` includes optional fields:

```json
{
  "chain_epoch": "2026-12-09T00:00:00Z",
  "reset_at": "2027-01-08T00:00:00Z",
  "seeds": ["seed3.vtorrent.org:23526", "seed3.vtorrent.org:23527", "seed3.vtorrent.org:23528"],
  "faucet_url": "https://seed3.vtorrent.org/api/v1/testnet/faucet",
  "btc_peer": "seed3.vtorrent.org:18448",
  "btc_faucet_url": "https://seed3.vtorrent.org/api/v1/testnet/btc-faucet"
}
```

On testnet startup the desktop applies `btc_peer` as the BTC SPV peer before the
BTC sync loop starts. A non-empty `VTORRENT_BTC_PEER` environment override wins
over the configured peer; invalid configured peers fail startup. Missing or empty
fields preserve the manual Settings flow. Mainnet behavior is unchanged.

When `btc_faucet_url` is configured, the **Public testnet (VTRP)** card shows the
BTC faucet status and a **Get test BTC** button that claims to the current regtest
BTC address. The button is disabled while claiming, when the URL is missing, or
when no BTC address is available (`BTC wallet not ready`); unavailable/error
responses are shown inline. The manual Settings BTC peer override still applies
to the running session. The desktop does not rotate BTC addresses; one 0.1 BTC
drip is intended to cover many swaps.

Testers running the daemon instead of the desktop pass:

```bash
vtorrent-daemon --public-testnet --btc-regtest \
  --btc-peer seed3.vtorrent.org:18448 \
  --btc-seed-file /path/to/btc-seed ...
```

Use the normal BTC seed flags (`--btc-seed-file`, or `VTORRENT_BTC_SEED` /
`--btc-attest-new-seed` for a new seed state) and the normal public-testnet seed
flags.

### Reset procedure

Resetting regtest BTC invalidates every existing regtest BTC balance/UTXO and any
open regtest BTC swap state; it does not reset the VTR chain or VTR faucet.

1. From `docker/testnet/public`, stop the BTC services:
   `docker compose --env-file .env stop btc btc-faucet`.
2. Remove the regtest chain data: `rm -rf ./data/btc` (or the configured data
   mount).
3. Restart: `docker compose --env-file .env up -d btc btc-faucet` (or `up -d`
   for the full bundle). `btc-faucet` recreates the wallet and mines 101 blocks on
   an unfunded chain; status is `503` until funding completes.
4. Announce the reset. Testers should treat old regtest BTC and swaps as dead and
   obtain a fresh BTC address before claiming again.

### Operator checklist for `seed3.vtorrent.org`

- [ ] Confirm DNS points `seed3.vtorrent.org` at the host and firewall allows TCP
      `18448` (Bitcoin P2P) and the VTR seed ports; keep `18443` and `8080` closed.
- [ ] Set `.env` (`TESTNET_IMAGE`, `PUBLIC_IP`, `PUBLIC_HOST`, `PRODUCER_ADDRESS`,
      `BTC_P2P_BIND=0.0.0.0`, `BTC_P2P_PORT=18448`, TLS/faucet settings).
- [ ] Create `secrets/rpc-api-key` and `secrets/btc-rpc-password` with the commands
      above, both mode `0600`; never commit or log them.
- [ ] For public TLS, copy `Caddyfile.tls.example` to `Caddyfile`, set the real
      domain, and run compose with `-f docker-compose.tls.yml` so Caddy serves
      both faucet routes over HTTPS.
- [ ] Deploy with `docker compose --env-file .env up -d --build` and confirm
      `btc` and `btc-faucet` are healthy. Confirm `docker compose port btc 18443`
      and `docker compose port btc-faucet 8080` are empty.
- [ ] Verify status and a claim through the public URL, and confirm
      `https://seed3.vtorrent.org/api/v1/info` still returns `404`.
- [ ] Confirm the bundled `vtorrent-ui/public/testnet.json` points at
      `seed3.vtorrent.org:18448` and the matching `btc_faucet_url`; rebuild the
      desktop app after changing it.
- [x] Verify independent daemon clients can settle a swap and recover both
      refunds after an interruption (2026-12-18).
- [x] Verify **Get test BTC** and the synced wallet balance on Linux.
- [x] Confirm both claims in the Linux desktop swap workspace after restart.

### Verification

Sidecar unit tests use the Python standard library only:

```bash
python3 -m unittest discover -s docker/testnet/public/btc-faucet -p 'test_*.py' -v
```

The compose smoke covers VTR faucet/sync/send plus the BTC faucet, limits,
confirmations, unpublished RPC, and Caddy allowlist. It requires Docker, a built
testnet daemon image (build with `git archive HEAD | docker build -f docker/Dockerfile
-t vtorrent/node:<tag> -` or set `TESTNET_IMAGE` to a compatible image), and a free
`172.29.0.0/24` Docker subnet; a host with an overlapping Docker network such as
`172.29.0.0/16` must clear it or run on a clean host. The smoke runs
`docker compose build btc-faucet`, so the `python:3.12-alpine` base image may need
registry access or a local cache:

```bash
TESTNET_IMAGE=vtorrent/node:<tag> bash scripts/smoke/public-testnet-compose.sh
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
- Shared Bitcoin regtest environment deployed 2026-12-17: `btc`
  (`bitcoin/bitcoin:26`) and `btc-faucet` (`vtorrent/btc-faucet:testnet`) are
  running and healthy alongside the unchanged `release-f47a068` seeds. Caddy
  serves both `/api/v1/testnet/faucet` and
  `/api/v1/testnet/btc-faucet` over HTTPS; `seed3.vtorrent.org:18448` is the
  public Bitcoin P2P endpoint, while bitcoind RPC `18443` and sidecar `8080`
  are not published. Live checks: status returned the 0.1 BTC drip; a fresh
  `bcrt1` claim returned txid `7fa799d4…bdf1` at block `105` and reached six
  confirmations; duplicate and invalid claims returned `400`;
  `/api/v1/info` still returned `404`; and a local daemon synced its BTC SPV
  wallet to the shared peer and received a live 0.1 BTC claim
  (txid `1aa965d6…2acb`, block `114`).
- Independent-client swap field journey completed 2026-12-18 using two separate
  release daemon clients on the live public testnet and shared BTC peer, with
  the new `POST /api/v1/swap/import-btc-funding` handoff:
  - order `9b2f76f1…55f6` (10 VTR for 50,000 sats BTC);
  - VTR HTLC funding `9b153ee9…be1c` at VTR height `147187`;
  - taker BTC funding `0245602e…5b60` at regtest block `551` (6+ confirmations);
  - maker imported the taker's `btc_funding` terms, then claimed BTC in
    `0c1fd494…fe37` at block `562` (13+ confirmations);
  - the separate taker observed the revealed preimage and claimed VTR in
    `4e2d205a…73a9` at VTR height `147280` (6+ confirmations). Both clients
    reported VTR `claimed`. The taker reported BTC `claimed`. The maker's last
    BTC status still read `funded`, despite the confirmed BTC claim.
  - Component tests cover desktop copy and import. Live GUI validation remains open.
- On 2026-12-18, two release daemons at `47e4c1d3` tested crash recovery on
  order `37aaf389…4dc5`. The maker funded 1 test VTR (`753c5b04…ebc6`, height
  `148399`). The taker funded 50,000 regtest sats (`60cd18cc…7323`, block `672`).
  After the maker imported the funding terms, the operator sent `SIGKILL` to
  both clients. Both recovered the original funding IDs and BTC terms after
  restart and wallet unlock, without another import. The maker had no cached
  BTC observation. Explicit `btc-reconcile` returned `funded` on both clients
  with nine confirmations at block `680`. Both early refund requests returned
  HTTP 400 because the contracts had not expired.
  - BTC expired at 07:56:45 UTC. The taker submitted the refund after Bitcoin's
    median time passed the expiry. Bitcoin Core confirmed that transaction
    `d1d83e1ed840995e1783e2ef16c075270f737716c396689c61a99af11511db55`
    spent output 0 of `60cd18cc…7323` and returned 45,000 sats to the taker's
    refund address after a 5,000-sat fee. Both clients observed the same spend
    at block `775` with nine confirmations.
  - The test expected both clients to report `refunded`. The taker did. The
    maker reported `spent_elsewhere` because `btc_reconciliation::observe`
    recognizes a refund by its locally recorded transaction ID. Only the taker
    submitted and recorded this refund on `47e4c1d3`. A separate read-only
    SPV scan with the updated reconciliation code verified the refund witness
    and payment and returned `refunded` with 19 confirmations and no local
    refund ID. The original clients continued running the prior build.
  - VTR expired at 13:56:45 UTC. By then the funding block had left the
    4,096-block memory cache. The original maker reported `funding_prepared`
    and the taker `funding_missing`, although both transaction lookups still
    returned height `148399`. The test stopped before submission. After a
    restart with store-backed reconciliation and the original journals,
    both clients reported VTR `funded` and BTC `refunded`.
  - The maker refunded output 0 of `753c5b04…ebc6` in transaction
    `52a67a529209a421ff20b150ee6ad3ac5544c3603cdb82d077b3e5bceca61427`
    at height `153878`. Seed1 confirmed the payment of 0.999 test VTR to the
    maker after a 0.001 VTR fee. Both clients reported both legs `refunded`.
    Final checks counted 14 VTR confirmations on the maker and 15 on the
    taker, plus 368 BTC confirmations on each. Both test clients then stopped.
- Linux desktop field run, 2026-12-18. WebKitWebDriver drove two isolated
  Tauri release profiles in turn on the public testnet and shared regtest.
  Both started with a copy of the public chain database and a new wallet.
  - **Get test BTC** returned `fd4b71d17493efaa3df6fcdccfc223c772c4cfec38bfce745aa7cb86b9225219`
    at block `1176`. The taker wallet showed 0.1 BTC at height `1187`.
    **Get test VTR** returned `ec25ea6046c2f5fe21f81e9f277eacfd2de62d8a45512cef31c24112411d5d38`
    at height `154364`. The maker wallet showed 100 VTR.
  - The maker placed order `9d2a49d63e3f2b21b38054f22002aeeecd2578819cfe8a4f32b0eb1bd23d34f0`
    for 1 VTR against 50,000 sats and entered the taker's VTR and PQ addresses.
    VTR funding `4bfd715f32ab48214f8eb2599c439edc21feccc73aac4f45e6aadd781e339599`
    confirmed at height `154396`. An unset BTC deadline initially displayed as
    expired. The corrected workspace uses the maker's VTR expiry and ignores
    unset BTC deadlines.
  - The taker imported the match and funded BTC in `309ac4f785cb515fb50544aa389ce6ac8a79af4cc388f1f6e92f10151b9f1023`
    at block `1196`. After restart the maker displayed identical match fields,
    imported the taker's funding JSON and verified both legs as `funded` with
    **Refresh chain state**. The test transferred the displayed JSON between
    profiles. Clipboard access failed under headless WebKit on the maker.
  - The maker claimed BTC in `8fa94153f14c6dc68c03319249b286aa6b5aaecce091ca3177c28e62ea3bb70e`
    at block `1208`. Bitcoin Core verified the 45,000-sat maker payment.
    The guided workspace now hides **Claim BTC** after submission while the
    cached BTC observation still says `funded`.
  - After restart the taker refreshed the chain state and claimed VTR without
    entering a secret. Seed1 verified `323affeb689990db15e6f2754f74107db5f8c6f57802e4fdbc566efa7df84d9a`
    at height `154516`, paying 0.999 VTR to the taker. Both profiles showed
    **Swap complete** and the same two claim IDs. Independent checks counted
    8 VTR and 10 BTC confirmations at taker verification, then 29 VTR and
    11 BTC at maker verification. This run used successive builds as fixes
    landed. It did not exercise desktop refunds, Windows or macOS.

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
real client. The compose bundle's Caddyfile also allowlists
`/api/v1/testnet/btc-faucet` to `btc-faucet:8080`; keep every other RPC path
behind `respond 404`.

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
  "chain_epoch": "2026-12-09T00:00:00Z",
  "reset_at": "2027-01-08T00:00:00Z",
  "seeds": [
    "seed3.vtorrent.org:23526",
    "seed3.vtorrent.org:23527",
    "seed3.vtorrent.org:23528"
  ],
  "faucet_url": "https://seed3.vtorrent.org/api/v1/testnet/faucet",
  "btc_peer": "seed3.vtorrent.org:18448",
  "btc_faucet_url": "https://seed3.vtorrent.org/api/v1/testnet/btc-faucet"
}
```

`btc_peer` and `btc_faucet_url` are optional; missing or empty values leave the
manual BTC peer Settings flow in place. Replace the file before packaging for a
different deployment. The desktop fetches `/testnet.json`, joins the seeds, and
shows the **Public testnet (VTRP)** card with **Get test VTR** (V…),
**Get test PQ VTR** (Q…), BTC faucet status, and **Get test BTC**. The custom-seed
field and manual BTC peer Settings remain overrides.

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
- VTR and BTC faucet cooldown/limit state is in memory and resets on restart.
- Resetting `data/btc` invalidates regtest BTC balances and open BTC swap state.
- The testnet is worthless and must never be presented as mainnet.
