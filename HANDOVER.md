# vTorrent 2.0.0 — session handover

Last updated: 2026-12-12 07:47 UTC
Working tree at handover: `f993c21b` (clean; this handover commit follows)
Current counted candidate: `c9e62745`

Read this first, then `docs/release-candidate-final.md`. Do **not** change the
shipping daemon while the counted window is running.

## TL;DR

The release candidate is built and verified. The 168-hour soak is running on
`release-c9e62745`; the first observation and early finalizer dry run passed.
No further daemon change should land. The release is waiting for the window to
end at **2026-12-19T07:25:11Z**, then signing/notarization and installed
macOS/Windows journeys.

## Release identity

| Item | Value |
|---|---|
| Daemon source | `c9e62745` |
| Image | `vtorrent/node:release-c9e62745` |
| Image digest | `sha256:281bb0ac6c44b216a3aef100fe24a45d60ef3ece10118f2091131730fa8742d8` |
| Daemon SHA-256 | `29877c993bb053537b9a5ce24f06cdabb0c656947ca7e41a8a9645c5fc5eb21c` |
| `btc-state-stage` SHA-256 | `fe091a6f4bb891fa534ab031de9714abdfb244f9328fa55c9780bb4535fe463b` |
| Desktop package | `target/release/bundle/deb/vTorrent_2.0.0_amd64.deb` |
| Package SHA-256 | `6fea6e785952defd25a2950b1eb3436ff96cd48e5c190ea6dc811fa06701cd4b` (19.91 MiB) |
| Image archive | `target/release-c9e62745-image.tar` |
| Archive SHA-256 | `0820d7c0edb90b23e5b197c74523db345daea43a04e97b386d19508a79920396` (123 MiB) |
| Unsigned assets | `target/release-c9e62745-assets/` with `SHA256SUMS` |

The image was built from `c9e62745`; the desktop package was rebuilt from the
final tree and includes the tracker/UI/test-only changes. The root
`Cargo.lock` and `tools/torrent-tools/Cargo.lock` are gitignored;
`release/Cargo.lock` is tracked and is what Docker/CI use.

## Soak

| Item | Value |
|---|---|
| Fleet | `release-c9e62745` |
| Window start | `2026-12-12T07:25:11Z` |
| Window end | `2026-12-19T07:25:11Z` |
| Window epoch | `1797060311` |
| RPC base | `25950` (nodes `25951`–`25953`) |
| Prometheus | `http://127.0.0.1:23973` |
| Evidence | `target/release-c9e62745/` |
| API key file | `target/release-c9e62745-secrets/api-key` |
| First observation | `07:31:03Z`, height 8, BTC 979,780 synced, `3/3`, `1/1`, 0 restarts |
| Early finalizer | **DRY RUN PASS** |

The first valid observation is in `target/release-c9e62745/observations.md`.
An earlier 19-second-early observation was discarded; do not re-add it.

Cron is installed:

- `17 * * * *` observer
- `47 * * * *` watchdog (`SOAK_MAX_AGE_HOURS=3`)
- `7 9 * * *` daily digest

All point at `target/release-c9e62745`.

### Finalizer

Run **at or after** `2026-12-19T07:25:11Z`:

```bash
SOAK_NAME=release-c9e62745 \
SOAK_RPC_BASE=25950 \
SOAK_API_KEY_FILE=$PWD/target/release-c9e62745-secrets/api-key \
SOAK_EVIDENCE=$PWD/target/release-c9e62745 \
SOAK_WINDOW_START=1797060311 \
SOAK_IMAGE=vtorrent/node:release-c9e62745 \
EXPECTED_DAEMON_SHA256=29877c993bb053537b9a5ce24f06cdabb0c656947ca7e41a8a9645c5fc5eb21c \
EXPECTED_BTC_STAGE_SHA256=fe091a6f4bb891fa534ab031de9714abdfb244f9328fa55c9780bb4535fe463b \
SOAK_NTFY_URL=https://ntfy.sh/VTRSoakStatus \
scripts/soak-finalize.sh
```

Require `PASS` and `target/release-c9e62745/signoff.md`. Only then:

```bash
docker rm -f release-c9e62745-1 release-c9e62745-2 release-c9e62745-3
docker network rm release-c9e62745
```

Do **not** restart the counted nodes or tear them down early; a manual restart
increments `RestartCount` and fails the finalizer.

## Verification evidence

- Full gate on `c9e62745`: exit 0 (`target/release-c9e62745/gate.log`) —
  workspace tests, fmt/clippy, audit, UI 115, Tauri 145, tools 36, tools
  lockfile audit.
- Image content: `result=ok`
  (`target/release-c9e62745/image-verification.txt`).
- Package `6fea6e78…`: independent verification
  (`target/release-c9e62745/package-build.log`), tools executable, no missing
  desktop libraries (`package-smoke.txt`).
- Packaged tracker `3155072c…`: HTTPS, token auth, per-label limit, SIGHUP
  reload, state snapshot (`tracker-smoke.txt`).
- Desktop WebDriver E2E: **2/2**, paid claim
  `b28170d48b8b223b004f2b4cba18cbfb08fd10dff97d9022474d964d96a51023` at
  block `45468`; confirmed by the public producer.
- Deterministic fixture E2E: **1/1**
  (`FAUCET_FIXTURE=1 scripts/desktop-e2e.sh`; test-only feature).
- Live torrent workload:
  - 4 MiB `archive-seed.bin` (`85e064fd…`, SHA-256 `9826c029…`): node3
    seeded, node2 adopted two verified unowned partial pieces then downloaded
    the rest and matched, node1 joined by magnet and fetched BEP-9.
  - Headless adopt of `archive-adopt.bin` (`84e22159…`, SHA-256
    `676e7487…`) returned `adopted_pieces: 4`.
  - Catalog: single-staking-coin attempt returned the clear
    `payment would spend the last staking-eligible coin`; after a 0.5 VTR
    non-stake coin was funded, tx `3e6e61ab…` mined at block 7 with its
    tracker. Catalog default archive is 50,000 blocks/entries (max 1,000,000).
- Trusted replay: hash-authenticated block replay with final UTXO commitment
  for PoS tips and full-replay fallback; PoS/non-PoS tests pass. A public
  6.9k-store timing attempt was inconclusive because the backup loaded at
  height 0.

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
2. Minisign `SHA256SUMS` with the release key; verify with
   `scripts/verify-release.sh`.
3. Apple Developer ID/notarization and Windows Authenticode.
4. Installed macOS/Windows journeys (hosts/keys required).
5. Freeze the tree, re-run the full gate (`RUN_DESKTOP_E2E=1 IMAGE=...`),
   tag, publish.

## Known issues / cautions

- **Public faucet per-IP cap**: the final package E2E got a paid claim
  (`b28170d4…`); a later run may hit the cap. The spec accepts rate limits or
  availability as a non-claim. The confirmed claim is on-chain.
- **Catalog single-coin staker**: a catalog announcement from a wallet whose
  only UTXO is the staking coin intentionally fails with
  `payment would spend the last staking-eligible coin`; fund a separate
  non-stake coin. The catalog cooldown is not consumed by that failure.
- **Public seeds still run `release-f47a068`** (heights around 45.6k, faucet
  `200`). The candidate `c9e62745` has not been deployed there. Public
  producer preflight runs every 10 minutes
  (`/opt/vtorrent-public-testnet/preflight-alert.sh`) and the watchdog has a
  30-minute replay grace. A large replay can take ~17 minutes; disable the
  watchdog for a planned replay, then run the preflight before re-enabling.
  Never run two producers.
- **No daemon changes after a counted window starts.** A daemon change
  requires a new candidate and reset. Tools/UI/test-only changes do not change
  the daemon image, but a package rebuild requires re-verification.
- **Do not restart counted soak nodes**, even to test trusted replay. Use a
  throwaway fleet or a copied store.
- **Secrets**: never log or commit `target/release-c9e62745-secrets/api-key`,
  wallet files, or signing keys. The evidence dirs contain no keys.
- **Retired windows**: `release-49ffbc7b`, `release-9a1a24ba`,
  `release-f4780b5b`, `release-6db444ae`, `release-f47a068`, and older dirs
  have `RETIRED.md` and do not count. Do not aggregate their observations.

## Fresh-session first steps

```bash
cd /home/pnoch/Development/vtorrent-ng
git status --short
SOAK_PREFIX=release-c9e62745 scripts/soak-status.sh
tail -40 target/release-c9e62745/observations.md
tail -20 target/release-c9e62745/observe.log
tail -20 target/release-c9e62745/watchdog.log
```

If before `2026-12-19T07:25:11Z`: only monitor; no daemon changes.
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
