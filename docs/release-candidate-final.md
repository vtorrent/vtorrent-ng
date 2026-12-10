# Final release candidate — v2.0.0

Status: **candidate `aa52b27` is built; the full workspace gate passed, the
`serde_json` advisories are fixed, and the 168-hour soak is running.**

## Source and toolchain

| Item | Value |
|---|---|
| Shipping source commit | `aa52b27` (`aa52b272c738fa3e0e970ddbb98af65ab4854bf3`) |
| Toolchain | Rust 1.92.0 (`rust-toolchain.toml`) |
| Workspace lock | tracked at `release/Cargo.lock` |
| Docker bases | pinned by digest in `docker/Dockerfile` |

The P2P/storage/BTC fixes include `42814bd`, `36b9772`, `922833b`, `727c979`,
`3671a77`, `fcebc1f`, `38ff4c4`, `5a0faec`, `cdec5a9`, `dd5cdad`, `d19ab32`
(header-batch reuse), `c3227f2` (store barrier + 500-header batches),
`efe8a63` (unconditional tip polling), `5219dea` (dynamic peer heights),
`612cf5d` (pre-decode duplicate guard + daily log), `ccb0104` (Bitcoin
`relay=false` + parallel compact-filter peer discovery), and `aa52b27`
(`serde_json` 1.0.157 for RUSTSEC-2026-0649/-0650/-0659).

## Artifact

- Image: `vtorrent/node:release-aa52b27`
- Image digest:
  `sha256:d893c4d36a65629e8c807d73c11b1fa9f51f79d178ddb4e68ef306c758815c09`
- Daemon:
  `c10a1c740e0fc37563067aea098cf9f63a048739a7e5815e7fd33cf9156a4124`
- `btc-state-stage`:
  `523668ac93c1f8d4bab8fdb4f456ce802365f332604656fe6782b0bcb267dd36`
- Linux package: `target/release/bundle/deb/vTorrent_2.0.0_amd64.deb`
  (14.63 MiB, SHA-256
  `659e57074f5b301ee220aafb03f5e6b73e5bf8cd57613182f112c3f924c2879b`),
  built from `aa52b27` with the live `testnet.json`. The `ccb0104` package
  (`d3637d7a…`) is retired with the vulnerable dependency graph.
- Archived image: `target/release-aa52b27-image.tar` (121 MiB, SHA-256
  `f41c63d4043fe7dfe4f80ade4bde5b12484117530061f1acc3521457d550b9a1`).
  The archive is a durability copy; the content contract above remains the
  release identity.

The retired `ccb0104` image (`sha256:37e1d3ba…`, daemon `53481690…`) remains
archived only as historical evidence.

## 168-hour soak

**Running on `release-aa52b27`.** Window start `2026-12-10T12:44:20Z`,
window end `2026-12-17T12:44:20Z`. Fleet `release-aa52b27` (RPC base
`25950`), evidence at `target/release-aa52b27` (persistent), Prometheus at
`http://127.0.0.1:23973`. The first observation at `2026-12-10T12:50:32Z`
showed tip agreement at height 8, Prometheus targets `3/3`, **all three
nodes BTC-synced at 979,547**, no missing samples, zero restarts, and RSS
~128–133 MiB.

The `release-ccb0104` window ran from `08:32:22Z` and was retired at `11:50Z`
after `cargo audit` found RUSTSEC-2026-0649, -0650, and -0659 in
`serde_json` 1.0.154. Its evidence and `target/release-ccb0104/RETIRED.md`
are retained. `aa52b27` pins `serde_json` 1.0.157; `scripts/audit-deps.sh`
passes with no vulnerabilities.

The earlier `release-612cf5d` window was retired at `02:17Z` after the BTC
handshake failure. `ccb0104` sets the SPV version `relay=false` and
parallelizes compact-filter discovery. The `release-5219dea`,
`release-efe8a63`, `release-c3227f2`, `release-d19ab32`, `release-3671a77`,
`release-fcebc1f`, `release-1bf9b3b`, and `release-42814bd` windows were
retired as the corresponding fixes landed; none count.

No shipping-daemon change may land after this start.

Sign off at or after `2026-12-17T12:44:20Z` with the exact window environment:

```bash
SOAK_NAME=release-aa52b27 \
SOAK_RPC_BASE=25950 \
SOAK_API_KEY_FILE=$PWD/target/release-aa52b27-secrets/api-key \
SOAK_EVIDENCE=$PWD/target/release-aa52b27 \
SOAK_WINDOW_START=1796906660 \
SOAK_IMAGE=vtorrent/node:release-aa52b27 \
EXPECTED_DAEMON_SHA256=c10a1c740e0fc37563067aea098cf9f63a048739a7e5815e7fd33cf9156a4124 \
EXPECTED_BTC_STAGE_SHA256=523668ac93c1f8d4bab8fdb4f456ce802365f332604656fe6782b0bcb267dd36 \
SOAK_NTFY_URL=https://ntfy.sh/VTRSoakStatus \
scripts/soak-finalize.sh
```

The finalizer writes `target/release-aa52b27/signoff.md`, verifies the image
content, checks every observation for findings and gaps, and runs a final
observation. Only after that file passes should the fleet be torn down with
`docker rm -f release-aa52b27-1 release-aa52b27-2 release-aa52b27-3 &&
docker network rm release-aa52b27`. The archived image tar and the evidence
directory stay.

## Desktop journey

The WebDriver E2E (`scripts/desktop-e2e.sh`) passed both journeys on the final
build:

```
Claimed 100 VTR · txid e6ab157c… · block 26833
```

The claim is confirmed on-chain. The E2E now also requires the embedded node
to advance past **height 100** (reached in 15.6 s), so the old "stuck at
height 1" report is covered. A second session unlocked the persisted wallet,
synced, and reached the dashboard. The app writes a daily rotated
`<app-data>/vtorrent.log.YYYY-MM-DD`. See `docs/desktop-e2e.md`.

## Cross-host verification

- **Bitcoin SPV:** four compact-filter peers found in seconds; the probe
  synced 979,522 headers in ~7 minutes, and the final fleet synced to
  979,547 with `synced=true` on all three nodes.
- **Dynamic peer heights:** a fresh Linux `5219dea` client synced to 16,520
  with three peers, zero bans/exceeded/orphans; peer heights ratcheted
  forward.
- **Store barrier:** a fast-syncing Linux client reached 6,932, stopped
  gracefully, and restarted with `Resuming from persisted chain at height
  6933`.
- **256 kbit client:** 9,014 blocks in 600 s, zero bans/drops.
- **macOS Docker:** `efe8a63` nodes caught the tip (13,639 vs 13,640); the
  later images are extra public-testnet peers and replay the store on the Mac
  VM (the known 2.0.1 checkpoint follow-up).

## Public testnet

- Host: `vtr-seed3` (`seed3.vtorrent.org`, `5.161.90.55`); image
  `vtorrent/node:release-aa52b27` (daemon `c10a1c74…`), all three seeds
  agreeing at height 25,109 with five peers after the upgrade.
- Seeds: `seed3.vtorrent.org:23526-23528`; faucet:
  `https://seed3.vtorrent.org/api/v1/testnet/faucet`.
- The mainnet seed service on `22526` is untouched.
- The faucet mints on the producer seed; a true split needs a producer-side
  submit RPC or a pre-funded faucet wallet. The public route is behind the
  dedicated Caddy container and the watchdog.

## Verification evidence

- Full workspace gate on `aa52b27` passed: tests, `cargo fmt --check`, and
  workspace clippy with `-D warnings`.
- `scripts/audit-deps.sh` passed after the lockfile bump: no unignored
  vulnerabilities, 9 allowed warnings.
- BTC library: 242 tests, 1 ignored; the relay/chatter and discovery paths
  are covered.
- UI: 95 Vitest tests, lint, TypeScript, and build clean.
- Desktop WebDriver E2E: 2 passing; claim `e6ab157c…` at block 26,833,
  embedded node past height 100, and persisted-wallet restart.
- Torrent live swarm: `cargo test -p vtorrent-torrent --test live_swarm`
  passes — real seeder listener, local HTTP tracker, real engine over TCP,
  50,000-byte payload downloaded and SHA-verified. Desktop torrent scope is
  recorded in `docs/torrent-status.md`.
- Release tooling: `scripts/verify-release-image.sh`,
  `scripts/soak-finalize.sh` (dry-run validated), `scripts/release-check.sh`.
- Soak gates now catch the ways a window could pass silently: the observer
  fails when a node's BTC header tip or VTR chain height is unchanged for
  three consecutive observations; the finalizer fails if **any** hourly block
  recorded a failure finding, not just the final one; and it rejects a gap
  between observations longer than two hours (`SOAK_MAX_GAP_HOURS`).
- `scripts/verify-release-image.sh` with both expected digests returned
  `result=ok` (`target/release-aa52b27/image-verification.txt`).
- `scripts/soak-status.sh` reports BTC height/sync and the observation age and
  failure count, so a dead cron is visible in a manual check.
- Alerting: hourly observation failures and a `:47` stale watchdog publish to
  the public ntfy topic `https://ntfy.sh/VTRSoakStatus`; a `09:07` local daily
  digest posts an OK/ATTENTION summary; the finalizer posts PASS/FAIL/DRY RUN.
  Messages carry no host paths, keys, or wallet data.

## Artifact identity

**Decision: the release identity is the daemon and `btc-state-stage` SHA-256
plus platform and entrypoint; Docker image IDs are informational.**
`scripts/verify-release-image.sh` enforces the content contract.

## Remaining gates

- Complete the 168-hour soak; sign off with `scripts/soak-finalize.sh`.
- Run the installed-app journeys on Intel macOS and Windows if hosts are
  available.
- Record the mainnet BTC-migration review if a funded legacy wallet will be
  migrated; otherwise keep the review flag unused for v2.0.0.
- Minisign `SHA256SUMS` with the release key; Apple Developer ID/notarization
  and Windows Authenticode certificates.
- Freeze the tree, re-run the full workspace gate, tag, and publish.

## Release-day order

1. After the window, run the finalizer command above and require `PASS`.
2. Re-run the local gate with `RUN_DESKTOP_E2E=1
   IMAGE=vtorrent/node:release-aa52b27 scripts/release-check.sh`.
3. Tag the shipping source, attach the `.deb` and any macOS/Windows assets
   produced for that tag, and publish `SHA256SUMS` plus its minisign
   signature.
4. Verify the published assets with `scripts/verify-release.sh`, and record
   the workflow run ID and the daemon/`btc-state-stage` content hashes.

## Release-scope decision

The remaining 2.0.1 items are operational or performance improvements
(restart checkpoints, true faucet separation, sub-1 mbit body pipelining,
barrier failure as a health error). None changes consensus, wallet safety, or
the security posture enough to justify resetting the 168-hour window. No
further daemon change lands before sign-off; they ship in 2.0.1.

## 2.0.1 follow-ups

- Fast restart checkpoints (the macOS replay remains slow).
- True faucet separation (pre-funded wallet or producer submit RPC).
- Sub-1 mbit body pipelining.
- Barrier failure as a health error.
- Desktop torrent seeder and incentive-settlement worker, pause/resume,
  force-remove UI, discovery/creator/tracker server, and a multi-peer swarm
  soak (see `docs/torrent-status.md`).
