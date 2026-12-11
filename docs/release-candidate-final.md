# Final release candidate — v2.0.0

Status: **candidate `aa97dec` is built; the full workspace gate and E2E passed,
and the fresh 168-hour soak is running.**

## Source and toolchain

| Item | Value |
|---|---|
| Shipping source commit | `aa97dec` (`aa97decfdef0f2414563fa188cd66b1b4a131895`) |
| Desktop/tooling commit | `0642770` (desktop settlement, creator/tracker tools) |
| Toolchain | Rust 1.92.0 (`rust-toolchain.toml`) |
| Workspace lock | tracked at `release/Cargo.lock` |
| Docker bases | pinned by digest in `docker/Dockerfile` |

The P2P/storage/BTC fixes include `42814bd`, `36b9772`, `922833b`, `727c979`,
`3671a77`, `fcebc1f`, `38ff4c4`, `5a0faec`, `cdec5a9`, `dd5cdad`, `d19ab32`
(header-batch reuse), `c3227f2` (store barrier + 500-header batches),
`efe8a63` (unconditional tip polling), `5219dea` (dynamic peer heights),
`612cf5d` (pre-decode duplicate guard + daily log), `ccb0104` (Bitcoin
`relay=false` + parallel compact-filter peer discovery), `aa52b27`
(`serde_json` 1.0.157 for RUSTSEC-2026-0649/-0650/-0659), and `aa97dec`
(torrent pause/resume, DHT announce, desktop seeder, force-remove UI).

## Artifact

- Image: `vtorrent/node:release-aa97dec`
- Image digest:
  `sha256:25d5ebae980055114bde2d81bcea30093f736621378a2fb55e04aa6ab650e55a`
- Daemon:
  `985e19b7eb7173c505cfb438eac9624ecb11c358e800564829723665c6a8b23e`
- `btc-state-stage`:
  `523668ac93c1f8d4bab8fdb4f456ce802365f332604656fe6782b0bcb267dd36`
- Linux package: `target/release/bundle/deb/vTorrent_2.0.0_amd64.deb`
  (15.01 MiB, SHA-256
  `05477127c865a557eaf1ce17e390fdc135d0bc96e320c0d4beb941946fb2c460`),
  built from `0642770` with the live `testnet.json`. The prior `ea7f922c…`
  and `659e5707…` packages and the `ccb0104` package (`d3637d7a…`) are
  retired.
- Archived image: `target/release-aa97dec-image.tar` (122 MiB, SHA-256
  `f6eeaee0296cc755b22e8cfe6ceddb9a393a321eb52736d554a12f0da8bf6bd3`).
  The archive is a durability copy; the content contract above remains the
  release identity.

The retired `aa52b27` image (`sha256:d893c4d3…`, daemon `c10a1c74…`) and
`ccb0104` image (`sha256:37e1d3ba…`, daemon `53481690…`) remain archived only
as historical evidence.

## 168-hour soak

**Running on `release-aa97dec`.** Window start `2026-12-10T16:20:28Z`,
window end `2026-12-17T16:20:28Z`. Fleet `release-aa97dec` (RPC base
`25950`, torrent listener enabled), evidence at `target/release-aa97dec`
(persistent), Prometheus at `http://127.0.0.1:23973`. The first observation
at `2026-12-10T16:30:31Z` showed tip agreement at height 11, Prometheus targets
`3/3`, **all three nodes BTC-synced at 979,575**, no missing samples, zero
restarts, and RSS ~131–149 MiB.

The `release-aa52b27` window was retired at `15:44Z` when pause/resume, DHT
announce, the desktop seeder, and force-remove changed the daemon binary; it
does not count. The `release-ccb0104` window ran from `08:32:22Z` and was
retired at `11:50Z` after `cargo audit` found RUSTSEC-2026-0649, -0650, and
-0659 in `serde_json` 1.0.154. `aa52b27` pins `serde_json` 1.0.157;
`scripts/audit-deps.sh` passes with no vulnerabilities. Earlier windows are
listed in `docs/soak-log.md`; none count.

No shipping-daemon change may land after this start.

Sign off at or after `2026-12-17T16:20:28Z` with the exact window environment:

```bash
SOAK_NAME=release-aa97dec \
SOAK_RPC_BASE=25950 \
SOAK_API_KEY_FILE=$PWD/target/release-aa97dec-secrets/api-key \
SOAK_EVIDENCE=$PWD/target/release-aa97dec \
SOAK_WINDOW_START=1796919628 \
SOAK_IMAGE=vtorrent/node:release-aa97dec \
EXPECTED_DAEMON_SHA256=985e19b7eb7173c505cfb438eac9624ecb11c358e800564829723665c6a8b23e \
EXPECTED_BTC_STAGE_SHA256=523668ac93c1f8d4bab8fdb4f456ce802365f332604656fe6782b0bcb267dd36 \
SOAK_NTFY_URL=https://ntfy.sh/VTRSoakStatus \
scripts/soak-finalize.sh
```

The finalizer writes `target/release-aa97dec/signoff.md`, verifies the image
content, checks every observation for findings and gaps, and runs a final
observation. Only after that file passes should the fleet be torn down with
`docker rm -f release-aa97dec-1 release-aa97dec-2 release-aa97dec-3 &&
docker network rm release-aa97dec`. The archived image tar and the evidence
directory stay.

## Desktop journey

The WebDriver E2E (`scripts/desktop-e2e.sh`) passed both journeys on the final
build:

```
Claimed 100 VTR · txid b9649177… · block 33127
```

The claim is confirmed on-chain. The E2E requires the embedded node to advance
past **height 100** (reached in 12.4 s), so the old "stuck at height 1" report
is covered. The desktop settlement worker starts with the node; the app-exit
path now cancels torrent engines, flushes the incentive journal/ledger, and
stops the node. A second session unlocked the persisted wallet, synced, and
reached the dashboard. The app writes a daily rotated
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
  `vtorrent/node:release-aa97dec` (daemon `985e19b7…`), all three seeds
  agreeing at height 33,127 with six to seven peers after the upgrade.
- Seeds: `seed3.vtorrent.org:23526-23528`; faucet:
  `https://seed3.vtorrent.org/api/v1/testnet/faucet`.
- The mainnet seed service on `22526` is untouched.
- The faucet mints on the producer seed; a true split needs a producer-side
  submit RPC or a pre-funded faucet wallet. The public route is behind the
  dedicated Caddy container and the watchdog.

## Verification evidence

- Full workspace gate on the final tree (`0642770`; daemon image `aa97dec`)
  passed: tests, `cargo fmt --check`, and workspace clippy with `-D warnings`.
- `scripts/audit-deps.sh` passed after the lockfile bump: no unignored
  vulnerabilities, 9 allowed warnings.
- BTC library: 242 tests, 1 ignored; the relay/chatter and discovery paths
  are covered.
- UI: 96 Vitest tests, lint, TypeScript, and build clean.
- Desktop WebDriver E2E: 2 passing; claim `b9649177…` at block 33,127,
  embedded node past height 100, and persisted-wallet restart. The desktop
  settlement worker is started with the node and flushed on exit.
- Torrent live swarm: `cargo test -p vtorrent-torrent --test live_swarm`
  passes — real seeder listener, local HTTP tracker, real engine over TCP,
  50,000-byte payload downloaded and SHA-verified, including DHT announce.
  Pause/resume is covered by the RPC token/state test. Desktop settlement is
  covered by **114 Tauri tests**; the standalone creator/tracker tools have
  **21 tests**, including a real 2-seeder/1-leecher swarm. Desktop torrent
  scope is recorded in `docs/torrent-status.md`.
- Release tooling: `scripts/verify-release-image.sh`,
  `scripts/soak-finalize.sh` (dry-run validated), `scripts/release-check.sh`.
- Soak gates now catch the ways a window could pass silently: the observer
  fails when a node's BTC header tip or VTR chain height is unchanged for
  three consecutive observations; the finalizer fails if **any** hourly block
  recorded a failure finding, not just the final one; and it rejects a gap
  between observations longer than two hours (`SOAK_MAX_GAP_HOURS`).
- `scripts/verify-release-image.sh` with both expected digests returned
  `result=ok` (`target/release-aa97dec/image-verification.txt`).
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
   IMAGE=vtorrent/node:release-aa97dec scripts/release-check.sh`; it includes
   the torrent tools tests.
3. Tag the shipping source, attach the `.deb` and any macOS/Windows assets
   produced for that tag, and publish `SHA256SUMS` plus its minisign
   signature.
4. Verify the published assets with `scripts/verify-release.sh`, and record
   the workflow run ID and the daemon/`btc-state-stage` content hashes.

## Release-scope decision

Torrent pause/resume, DHT announce, the desktop seeder, force-remove, the
desktop incentive settlement, and the standalone creator/tracker tools are now
in this candidate. The remaining torrent work (on-chain discovery/catalog,
creator/tracker UI, tracker hardening, multi-peer 168-hour workload) does not
change consensus or wallet safety. The other deferred items are operational or
performance improvements (restart checkpoints, true faucet separation,
sub-1 mbit body pipelining, barrier failure as a health error). No further
daemon change lands before sign-off; all ship in 2.0.1.

## 2.0.1 follow-ups

- Fast restart checkpoints (the macOS replay remains slow).
- True faucet separation (pre-funded wallet or producer submit RPC).
- Sub-1 mbit body pipelining.
- Barrier failure as a health error.
- On-chain discovery/catalog, creator/tracker UI, tracker hardening, desktop
  settlement budget/cap setting, and a multi-peer torrent workload in the
  168-hour soak (see `docs/torrent-status.md`).
