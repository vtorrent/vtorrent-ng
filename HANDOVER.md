# vTorrent 2.0.0 — session handover

Last updated: 2026-12-13 01:26 UTC
Working tree at handover: clean (`git log -1` is the docs tip)
Current counted candidate: `f516e240`
Image: `vtorrent/node:release-f516e240`

Read this first, then `docs/release-candidate-final.md`. Do **not** change the
shipping daemon while the counted window is running.

## TL;DR

The catalog reorg defect is fixed and the replacement candidate is built,
gated, and running a fresh 168-hour soak on `release-f516e240`. The window ends
**2026-12-20T00:35:14Z**. The previous `release-c9e62745` window was retired
because its daemon changed. Cron now points at the new fleet; the first
evidence block and the early finalizer dry run passed.

## Release identity

| Item | Value |
|---|---|
| Daemon source | `f516e240` |
| Monitoring | `e092d594`, `2143b5dd`, `fd0a106b`, `e5a0a1dc`, `f7b39f79` |
| Docs | `0565953a` |
| Image | `vtorrent/node:release-f516e240` |
| Image ID | `sha256:1ad63766a83d88ba5980943d35e30bf1a51731e6566c1c737de48d2860092643` |
| Daemon SHA-256 | `8951274f7423c9296f9c24bbebf23129accef22e9d7aa0fe0e68c8e4fce82eb9` |
| `btc-state-stage` SHA-256 | `1b881212433a99c32666fa521434fc4b98308d81e26944445ba6991c6e8d1478` |
| Desktop package | `target/release/bundle/deb/vTorrent_2.0.0_amd64.deb` |
| Package SHA-256 | `b07c95386df1de7e7454c2b9247b06495c9161320af7f1ff46a8ec17d1f734e9` (19.94 MiB) |
| Image archive | `target/release-f516e240-image.tar` |
| Archive SHA-256 | `12c24e00558fb4905e84032ba435f31b282676ab99aef75632ecb77d66ec8ba6` |
| Unsigned assets | `target/release-f516e240-assets/` with `SHA256SUMS` |

Both archives are staged and `scripts/verify-release.sh` passes (unsigned).
`release/Cargo.lock` is tracked and is what Docker/CI use.

## What changed in `f516e240`

- Catalog keeps a bounded undo history of replaced and evicted rows and replays
  it on rollback, so a reorg that replaces the newer of two announcements
  restores the older one instead of dropping the torrent.
- Startup compares the saved cursor hash with the canonical chain and rescans
  the configured history window when they disagree; an unavailable block is a
  hard load error rather than a silent skip.
- A connected hostname seed suppresses duplicate outbound dials until its peer
  is removed, which removes the one-minute reconnect churn seen on node 1 of
  the previous fleet.
- Soak tooling: raw 30-second scrape coverage, BTC scan/history/auth health,
  per-node image identity and start checks in the finalizer, a full-interval
  guard before recording evidence, and a time-based stall check that cannot be
  tripped by re-running the observer.
- Docs: catalog undo/recovery behavior in `docs/torrent-status.md`.

## Soak

| Item | Value |
|---|---|
| Fleet | `release-f516e240` |
| Window start | `2026-12-13T00:35:14Z` |
| Window end | `2026-12-20T00:35:14Z` |
| Window epoch | `1797122114` |
| RPC base | `26050` (nodes `26051`–`26053`) |
| Prometheus | `http://127.0.0.1:23974` |
| Evidence | `target/release-f516e240/` |
| API key file | `target/release-f516e240-secrets/api-key` |
| First evidence | `01:23:14Z`, height 49, BTC 979,898, `3/3`, raw samples complete, 0 restarts |
| Early finalizer | **DRY RUN PASS** at `01:24:19Z` |

Cron now points at this window:

- `17 * * * *` observer
- `47 * * * *` watchdog (`SOAK_MAX_AGE_HOURS=3`)
- `7 9 * * *` daily digest

### Finalizer

Run **at or after** `2026-12-20T00:35:14Z`:

```bash
SOAK_NAME=release-f516e240 \
SOAK_RPC_BASE=26050 \
SOAK_API_KEY_FILE=$PWD/target/release-f516e240-secrets/api-key \
SOAK_EVIDENCE=$PWD/target/release-f516e240 \
SOAK_WINDOW_START=1797122114 \
SOAK_IMAGE=vtorrent/node:release-f516e240 \
EXPECTED_DAEMON_SHA256=8951274f7423c9296f9c24bbebf23129accef22e9d7aa0fe0e68c8e4fce82eb9 \
EXPECTED_BTC_STAGE_SHA256=1b881212433a99c32666fa521434fc4b98308d81e26944445ba6991c6e8d1478 \
SOAK_NTFY_URL=https://ntfy.sh/VTRSoakStatus \
scripts/soak-finalize.sh
```

Require `PASS` and `target/release-f516e240/signoff.md`. Only then:

```bash
docker rm -f release-f516e240-1 release-f516e240-2 release-f516e240-3
docker network rm release-f516e240
docker rm -f release-f516e240-prom
```

Do **not** restart the counted nodes or tear them down early; a manual restart
increments `RestartCount` and fails the finalizer.

## Verification evidence (`f516e240`)

- Full gate exited `0` (`target/release-f516e240/gate.log`): workspace tests,
  fmt/clippy, audit, UI 115, Tauri 145, tools 36, tools lockfile audit.
- Image content `result=ok`; all three nodes run the verified image ID.
- Package `b07c9538…` verified; four executables pass the shared-library check.
- Desktop WebDriver E2E **2/2**, paid claim `a0b36821…` at block `58109`.
- Focused regressions: catalog reorg restore, undo across a disk round-trip,
  stale-cursor rejection, hostname redial suppression, soak-script failure
  paths and time-based stall detection.
- Live workload: 16-piece adoption, full 4 MiB download matching
  `9826c029…`, catalog announcement `f8a0146f…` indexed at height 7 by all
  three nodes.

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

- **Torrent engine starts before its seeder is serving**: a partial transfer
  added within the first minute can end in `Error` with a few pieces and no
  automatic retry. The live workload passed after removing and re-adding with
  the seeder ready. This is a follow-up, not part of `f516e240`.
- **Old fleet still running**: `release-c9e62745` is retired (evidence has
  `RETIRED.md`) but its containers were deliberately left up. Remove them once
  the new window is established and no further comparison is needed.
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
- **Secrets**: never log or commit `target/release-f516e240-secrets/api-key`,
  wallet files, or signing keys. The evidence dirs contain no keys.
- **Retired windows**: `release-c9e62745`, `release-49ffbc7b`,
  `release-9a1a24ba`, `release-f4780b5b`, `release-6db444ae`, `release-f47a068`,
  and older dirs have `RETIRED.md` and do not count.

## Fresh-session first steps

```bash
cd /home/pnoch/Development/vtorrent-ng
git status --short
SOAK_PREFIX=release-f516e240 scripts/soak-status.sh
tail -40 target/release-f516e240/observations.md
tail -20 target/release-f516e240/observe.log
tail -20 target/release-f516e240/watchdog.log
```

If before `2026-12-20T00:35:14Z`: only monitor; no daemon changes.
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
