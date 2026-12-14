# vTorrent testnet handover

**2026-12-14:** Follow the [eight-part testnet vision](docs/testnet-vision.md).
The maintainer retired `release-bf0c6800` early. Its evidence is historical.
Do not finalize that window or use the instructions below to tag a release.
Start a fresh 168-hour soak after the testnet features are complete.

## Historical v2.0.0 handover

Last updated: 2026-12-13 02:56 UTC
Working tree at handover: clean (`git log -1` is the docs tip)
Branch: `main` (the release branch was merged; tag from `main` after the soak)
Current counted candidate: `bf0c6800`
Image: `vtorrent/node:release-bf0c6800`

Read this first, then `docs/release-candidate-final.md`. Do **not** change the
shipping daemon while the counted window is running.

## TL;DR

The catalog reorg, torrent retry, DHT policy, completion-tail and self-peer
issues are fixed in one candidate. `bf0c6800` passed the full gate and the
desktop E2E, and runs a fresh 168-hour soak that ends **2026-12-20T02:19:42Z**.
Cron points at the new fleet; the first evidence block and the finalizer dry
run passed. All older fleets were removed; their evidence is kept.

## Release identity

| Item | Value |
|---|---|
| Daemon and desktop source | `bf0c6800` |
| Catalog/recovery source | `f516e240` |
| Monitoring | `e092d594`, `2143b5dd`, `fd0a106b`, `e5a0a1dc`, `f7b39f79`, `13edb4c2` |
| Torrent follow-ups | `fb6eef58`, `65da548a`, `bf0c6800` |
| Image | `vtorrent/node:release-bf0c6800` |
| Image ID | `sha256:c72f658659e38939e03a396850a0a79533527a6ea6a07acf811a32f264e89210` |
| Daemon SHA-256 | `b608aef536addf700fda2460c9412da2b1d751e4647f08c3291c3b41c9a5601d` |
| `btc-state-stage` SHA-256 | `1b881212433a99c32666fa521434fc4b98308d81e26944445ba6991c6e8d1478` |
| Desktop package | `target/release/bundle/deb/vTorrent_2.0.0_amd64.deb` |
| Package SHA-256 | `cbe67630a629c515b413efc71fe20bd8f43c7b90054ff7858ab53a8be11e6c68` (19.94 MiB) |
| Image archive | `target/release-bf0c6800-image.tar` |
| Archive SHA-256 | `706dcd537725ce1bddbd2afc3d56ed18c4322ff16486fde612e10e7b54b977c4` |
| Unsigned assets | `target/release-bf0c6800-assets/` with `SHA256SUMS` |

Both archives are staged and `scripts/verify-release.sh` passes (unsigned).
`release/Cargo.lock` is tracked and is what Docker/CI use.

## What changed

`f516e240`:

- Catalog rollback restores a displaced announcement from bounded undo history;
  startup rejects a stale cursor hash and rescans the configured window.
- A connected hostname seed suppresses duplicate outbound dials.

`bf0c6800`:

- Partial torrent sessions retry with jittered backoff (10 attempts, budget
  reset on progress) instead of failing at the first stop. The terminal error
  names the byte count.
- A session in backoff is `Queued`, so pause works.
- The torrent engine and seeder honour `--no-dht`/`--isolated`.
- Peer tasks stop 45 s after the last piece, bounding the completion tail.
- The leecher announces the node's torrent listen port; the tracker omits the
  requester's endpoint, so a node that also seeds does not dial itself.

## Soak

| Item | Value |
|---|---|
| Fleet | `release-bf0c6800` |
| Window start | `2026-12-13T02:19:42Z` |
| Window end | `2026-12-20T02:19:42Z` |
| Window epoch | `1797128382` |
| RPC base | `26180` (nodes `26181`–`26183`) |
| Prometheus | `http://127.0.0.1:23977` |
| Evidence | `target/release-bf0c6800/` |
| API key file | `target/release-bf0c6800-secrets/api-key` |
| First evidence | `02:49:17Z`, height 31, BTC 979,912, `3/3`, raw samples complete, 0 restarts |
| Early finalizer | **DRY RUN PASS** (`PROM_URL=23977`, `2026-12-14T00:34Z`) |

Cron points at this window:

- `17 * * * *` observer
- `47 * * * *` watchdog (`SOAK_MAX_AGE_HOURS=3`)
- `7 9 * * *` daily digest

### Finalizer

Run **at or after** `2026-12-20T02:19:42Z`:

```bash
SOAK_NAME=release-bf0c6800 \
SOAK_RPC_BASE=26180 \
SOAK_API_KEY_FILE=$PWD/target/release-bf0c6800-secrets/api-key \
SOAK_EVIDENCE=$PWD/target/release-bf0c6800 \
SOAK_WINDOW_START=1797128382 \
SOAK_IMAGE=vtorrent/node:release-bf0c6800 \
EXPECTED_DAEMON_SHA256=b608aef536addf700fda2460c9412da2b1d751e4647f08c3291c3b41c9a5601d \
EXPECTED_BTC_STAGE_SHA256=1b881212433a99c32666fa521434fc4b98308d81e26944445ba6991c6e8d1478 \
PROM_URL=http://127.0.0.1:23977 \
SOAK_NTFY_URL=https://ntfy.sh/VTRSoakStatus \
scripts/soak-finalize.sh
```

Require `PASS` and `target/release-bf0c6800/signoff.md`. Only then:

```bash
docker rm -f release-bf0c6800-1 release-bf0c6800-2 release-bf0c6800-3
docker network rm release-bf0c6800
docker rm -f release-bf0c6800-prom
```

Do **not** restart the counted nodes or tear them down early; a manual restart
increments `RestartCount` and fails the finalizer.

## Verification evidence (`bf0c6800`)

- Full gate exited `0` (`target/release-bf0c6800/gate.log`): workspace tests,
  fmt/clippy, audit, UI 115, Tauri 145, tools 36, tools lockfile audit; 80 test
  binaries reported `ok`, none failed.
- Image content `result=ok`; all three nodes run the verified image ID.
- Package `cbe67630…` verified; all four executables pass the shared-library
  check.
- Desktop WebDriver E2E **2/2**, paid claim `8f63ff38…` at block `59358`.
- Focused regressions: catalog reorg restore and undo across a disk
  round-trip, stale-cursor rejection, duplicate seed dial suppression,
  partial-session retry and budget/jitter, tracker self-exclusion, soak-script
  failure paths, and the 36-test torrent-tools suite.
- Live checks: pause during backoff succeeded; a late seeder completed a 4 MiB
  transfer matching `9826c029…`; completion to `Seeding` took **35.2 s**; the
  session listed **1** peer, not itself.

## Current docs

| Doc | Purpose |
|---|---|
| `docs/release-candidate-final.md` | Authoritative identity, gate, window, finalizer |
| `docs/soak-log.md` | Window history and observations |
| `docs/release-notes-v2.0.0.md` | Release notes |
| `docs/torrent-status.md` | Torrent behavior and limits |
| `docs/mainnet-readiness.md` | Launch checklist |
| `docs/public-testnet.md` | Producer/seeds/faucet operations |
| `docs/desktop-e2e.md` | E2E and deterministic fixture |
| `docs/rpc-api.md` | RPC reference (including adopt/catalog) |

## Remaining release gates

1. Complete the soak and finalizer PASS.
2. Minisign `SHA256SUMS` with the release key (no key exists yet;
   `release/minisign.pub` is not committed). Generating one needs operator
   authorization.
3. Apple Developer ID/notarization and Windows Authenticode.
4. Installed macOS/Windows journeys (hosts/keys required).
5. Freeze the tree, re-run the full gate (`RUN_DESKTOP_E2E=1 IMAGE=...`), tag,
   publish.

## Known issues / cautions

- **Incentive payment retry loop**: a debt that cannot be paid (for example,
  a wallet whose only coin is the staking coin) is retried every 5 s with no
  backoff, logging each failure. On this fleet it ran ~1,234 times in 1.7 h
  until a non-stake coin was funded; it then settled. Add a cooldown and a
  rate-limited warning in 2.0.1. `docs/torrent-status.md` documents the
  funding workaround.
- **Public faucet per-IP cap**: a later desktop E2E run may hit the cap; the
  spec accepts rate limits or availability as a non-claim.
- **Catalog single-coin staker**: an announcement from a wallet whose only
  UTXO is the staking coin fails with
  `payment would spend the last staking-eligible coin`; fund a separate
  non-stake coin. The cooldown is not consumed by that failure.
- **Public seeds still run `release-f47a068`** (heights around 45.6k, faucet
  `200`). The producer preflight runs every 10 minutes and the watchdog has a
  30-minute replay grace. Never run two producers.
- **No daemon changes after a counted window starts.** A daemon change
  requires a new candidate and reset. Tools/UI/test-only changes do not change
  the daemon image, but a package rebuild requires re-verification.
- **Secrets**: never log or commit `target/release-bf0c6800-secrets/api-key`,
  wallet files, or signing keys. The evidence dirs contain no keys.
- **Retired windows**: `release-f516e240`, `release-c9e62745`,
  `release-49ffbc7b`, `release-9a1a24ba`, `release-f4780b5b`,
  `release-6db444ae`, `release-f47a068`, and older dirs do not count.
  `release-fb6eef58` was superseded before counting; the intermediate
  port-fix build is kept as `release-e5c65ea6`. All old fleets were removed;
  only `release-bf0c6800` runs.

## Fresh-session first steps

```bash
cd /home/pnoch/Development/vtorrent-ng
git status --short
SOAK_PREFIX=release-bf0c6800 scripts/soak-status.sh
tail -40 target/release-bf0c6800/observations.md
tail -20 target/release-bf0c6800/observe.log
tail -20 target/release-bf0c6800/watchdog.log
```

If before `2026-12-20T02:19:42Z`: only monitor; no daemon changes.
If after: run the finalizer above and require PASS.
If the soak failed: inspect the failure, do not sign, and start a new
candidate/window (all earlier windows are retired).

Public producer checks:

```bash
ssh root@5.161.90.55 \
  'for c in vtr-testnet-seed1 vtr-testnet-seed2 vtr-testnet-seed3; do
     echo -n "$c "; docker exec $c sh -c \
       "curl -sf -H \"X-Api-Key: \$(cat /run/vtorrent/rpc-api-key)\" \
        http://127.0.0.1:22525/api/v1/info" 2>/dev/null | \
       sed -n "s/.*\"block_height\":\([0-9]*\).*/\1/p"
   done; tail -3 /var/log/vtr-testnet-preflight.log'
```

Expected: seeds agree (within a block or two), preflight `OK`, and
`https://seed3.vtorrent.org/api/v1/testnet/faucet` returns `200`.
