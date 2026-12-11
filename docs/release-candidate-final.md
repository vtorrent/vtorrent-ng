# Final release candidate — v2.0.0

Status: **candidate `edca530` is built; the final release gate, WebDriver
E2E, image verification, desktop package, public-testnet upgrade, and
multi-peer/catalog workload passed, and the 168-hour soak is running.**

## Source and toolchain

| Item | Value |
|---|---|
| Shipping daemon source | `edca530` (`edca530bd017e1a76dc157ebd62f98d986d40325`) |
| Desktop/tooling source | `0908bc1` (edca530 features + dialog-config startup fix) |
| Tests/docs tree | current `main` tip (test/docs-only after the desktop source) |
| Toolchain | Rust 1.92.0 (`rust-toolchain.toml`) |
| Workspace lock | tracked at `release/Cargo.lock` |
| Docker bases | pinned by digest in `docker/Dockerfile` |

The P2P/storage/BTC fixes include `42814bd`, `36b9772`, `922833b`, `727c979`,
`3671a77`, `fcebc1f`, `38ff4c4`, `5a0faec`, `cdec5a9`, `dd5cdad`, `d19ab32`
(header-batch reuse), `c3227f2` (store barrier + 500-header batches),
`efe8a63` (unconditional tip polling), `5219dea` (dynamic peer heights),
`612cf5d` (pre-decode duplicate guard + daily log), `ccb0104` (Bitcoin
`relay=false` + parallel compact-filter peer discovery), `aa52b27`
(`serde_json` 1.0.157 for RUSTSEC-2026-0649/-0650/-0659), `aa97dec`
(torrent pause/resume, DHT announce, desktop seeder, force-remove UI),
`bf197c6` (creator/tracker UI, settlement budget/cap), `1837664` (structured
faucet rejections), and `edca530` (torrent session/settings persistence,
automatic adoption, on-chain catalog, tracker token/rate-limit hardening,
adopt/native-picker/catalog desktop UI, one-step packaging). The shipping
source carries `6d1c68b`, which writes the engine resume bitfield when
existing data is adopted.

## Artifact

- Image: `vtorrent/node:release-edca530`
- Image digest:
  `sha256:72314975ef25c378e52b9c54914c83bad2b201b211ed90a89dfd0dfef7ee4d41`
- Daemon:
  `b7ae2aec28ddaa95ff90850db6a99e269a58017674a17bee97391c40e9fb017a`
- `btc-state-stage`:
  `523668ac93c1f8d4bab8fdb4f456ce802365f332604656fe6782b0bcb267dd36`
- Linux package: `target/release/bundle/deb/vTorrent_2.0.0_amd64.deb`
  (18.76 MiB, SHA-256
  `aad67c1e46765a858b2701c3c1daebdbc747bd95bce6bb7650976362ce99b85e`),
  built from `0908bc1` with the live `testnet.json` and the staged
  `vtorrent-create-torrent`, `vtorrent-adopt-torrent`, and `vtorrent-tracker`
  resources (all executable inside the package). `scripts/package-desktop.sh`
  built the frontend, checked `dist`, staged the tools, and verified the
  package. The prior `581d720b…` (dialog config), `776b7665…`, `f40aeb66…`, and `05477127…` desktop
  packages and the `ea7f922c…`, `659e5707…`, and `d3637d7a…` packages are
  retired.
- Archived image: `target/release-edca530-image.tar` (122 MiB, SHA-256
  `aaf9d292c9588ccf639400a201a4c8507c862bee87c8d8267ba723af589bb1d2`).
  The archive is a durability copy; the content contract above remains the
  release identity.

The retired `bf197c6` image (`sha256:4039b2ad…`, daemon `9564f350…`) and the
`aa97dec` image (`sha256:25d5ebae…`, daemon `985e19b7…`) remain archived as
historical evidence. The `aa52b27` and `ccb0104` images likewise.

## 168-hour soak

**Running on `release-edca530`.** Window start `2026-12-11T07:40:15Z`,
window end `2026-12-18T07:40:15Z` (epoch `1796974815`). Fleet
`release-edca530` (RPC base `25950`, torrent listener enabled), evidence at
`target/release-edca530` (persistent), Prometheus at
`http://127.0.0.1:23973`. The first observation at `2026-12-11T07:50:23Z`
showed tip agreement at height 12, Prometheus targets `3/3`, per-series
samples `2/2` with no gaps or down samples, **all three nodes BTC-synced at
979,657**, zero restarts, and RSS ~155–163 MiB.

The `release-bf197c6` window was retired when session/settings persistence,
automatic adoption, the on-chain catalog, tracker hardening, and the desktop
adoption/catalog work changed the daemon and desktop sources. Its evidence is
kept at `target/release-bf197c6` with `RETIRED.md` and does not count. The
earlier aborted `bf197c6` start at `01:22:53Z` remains archived at
`target/release-bf197c6-aborted-0122`; the counted successor window used the
observer's 3-second tip settle and passed. The `release-aa97dec` window was
retired at `00:30Z` when the adopted-data resume fix changed
`vtorrent-torrent`. The `release-aa52b27` and `release-ccb0104` windows are
described in `docs/soak-log.md`; none count.

No shipping-daemon change may land after this start.

Sign off at or after `2026-12-18T07:40:15Z` with the exact window environment:

```bash
SOAK_NAME=release-edca530 \
SOAK_RPC_BASE=25950 \
SOAK_API_KEY_FILE=$PWD/target/release-edca530-secrets/api-key \
SOAK_EVIDENCE=$PWD/target/release-edca530 \
SOAK_WINDOW_START=1796974815 \
SOAK_IMAGE=vtorrent/node:release-edca530 \
EXPECTED_DAEMON_SHA256=b7ae2aec28ddaa95ff90850db6a99e269a58017674a17bee97391c40e9fb017a \
EXPECTED_BTC_STAGE_SHA256=523668ac93c1f8d4bab8fdb4f456ce802365f332604656fe6782b0bcb267dd36 \
SOAK_NTFY_URL=https://ntfy.sh/VTRSoakStatus \
scripts/soak-finalize.sh
```

The finalizer writes `target/release-edca530/signoff.md`, verifies the image
content, checks every observation for findings and gaps, and runs a final
observation. Only after that file passes should the fleet be torn down with
`docker rm -f release-edca530-1 release-edca530-2 release-edca530-3 &&
docker network rm release-edca530`. The archived image tar and the evidence
directory stay.

## Multi-peer torrent workload

The fleet runs the real engine in addition to the chain workload:

- Node2 holds an existing 4 MiB, 16-piece torrent (`b69545d2…`). Adding it
  triggered the automatic adoption path, which verified every piece and wrote
  an all-have resume bitfield (`ff ff`); the session reached `Seeding` at 100%
  without re-downloading.
- Node3 joined with no data. Its first add raced the seeder's 60-second
  announce scan and exhausted the engine retry window; after node2's seeder
  announced, remove/re-add completed and node3 reached `Seeding` at 100%. Its
  file SHA-256 is
  `e0178edaa3b49f67bc2f16a3ee8352ffba6d330d839a940d387672e766965229`, matching
  the source; node2 uploaded the full 4 MiB.
- Node1 announced the same torrent on-chain in transaction
  `0cc39bee1850b21c333197be36b993d141685bc563b3cb0f1034cdfc2b95ceb5`.
  Block 12 was indexed and the entry was returned by all three nodes.
- Both torrent sessions stay registered for the window. This is the first soak
  fleet to carry a real two-node transfer, automatic adoption, and an indexed
  catalog announcement alongside the three-node chain. The 60-second seeder
  announce scan is a 2.0.1 latency item.

## Desktop journey

The WebDriver E2E (`scripts/desktop-e2e.sh`) passed both journeys on the final
tree. The paid claim on the candidate build was:

```
Claimed 100 VTR · txid 788babd9… · block 39417
```

The claim is confirmed on-chain. The dialog-config-fixed package passed both
journeys; the restart journey also opened Torrent Tools and asserted the adopt
and catalog panels. The card now shows structured faucet rejections instead of
`[object Object]`. The E2E requires the embedded node to advance past **height
100**, so the old "stuck at height 1" report is covered. The desktop settlement worker starts with the node; the app-exit path
cancels torrent engines, flushes the incentive journal/ledger, and stops the
node. A second session unlocked the persisted wallet, synced, and reached the
dashboard. The restart journey's first pointer click can be dropped while the
webview is mapped under Xvfb; the spec now falls back to a DOM click. Ten
isolated restart runs and the full two-journey suite pass with that fallback.
The app writes a daily rotated `<app-data>/vtorrent.log.YYYY-MM-DD`. See
`docs/desktop-e2e.md`.

## Cross-host verification

- **Bitcoin SPV:** four compact-filter peers found in seconds; the probe
  synced 979,522 headers in ~7 minutes, and the final fleet synced to
  979,623 with `synced=true` on all three nodes.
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
  `vtorrent/node:release-edca530` (daemon `b7ae2aec…`). All three seeds were
  at height 39,417 when the final E2E claim landed.
- Seeds: `seed3.vtorrent.org:23526-23528`; faucet:
  `https://seed3.vtorrent.org/api/v1/testnet/faucet`.
- The mainnet seed service on `22526` is untouched.
- The faucet mints on the producer seed; a true split needs a producer-side
  submit RPC or a pre-funded faucet wallet. The public route is behind the
  dedicated Caddy container and the watchdog.

## Verification evidence

- Final release gate:
  `RUN_DESKTOP_E2E=1 IMAGE=vtorrent/node:release-edca530 scripts/release-check.sh`
  passed on `1b8f7a6`: workspace tests, fmt/clippy, dependency audit, UI 112,
  torrent tools 28, E2E 2/2, image content `result=ok`, and the final `.deb`
  `aad67c1e…` with all three tools executable. The E2E claimed 100 VTR on the
  public testnet (`788babd9…`, block 39,417) and reached Torrent Tools.
- Full workspace gate on `edca530` passed: all workspace tests, then
  `cargo fmt --all -- --check` and workspace clippy with `-D warnings` after a
  formatting-only follow-up.
- `scripts/audit-deps.sh` passed after the lockfile bump: no unignored
  vulnerabilities, 9 allowed warnings.
- BTC library: 242 tests, 1 ignored; the relay/chatter and discovery paths
  are covered.
- UI: **112 Vitest tests**, lint, TypeScript, and build clean.
- Desktop settlement and tools: **140 Tauri tests**, including the
  journal/ledger/intents/worker, startup reconciliation, the removal guard,
  the stop/app-exit flush, persisted settlement limits, creator/tracker/adopt
  validation, and stale tracker cleanup.
- Desktop WebDriver E2E: 2 passing; paid claim `788babd9…` at block 39,417,
  embedded node past height 100, persisted-wallet restart, and Torrent Tools
  (adopt + catalog panels). Repeat runs can hit the public faucet per-IP cap
  or a producer replay; the UI renders those structured messages instead of
  `[object Object]`, and the spec treats only those environment conditions as
  a non-claim.
- Torrent live swarm: `cargo test -p vtorrent-torrent --test live_swarm`
  passes — real seeder listener, local HTTP tracker, real engine over TCP,
  50,000-byte payload downloaded and SHA-verified, including DHT announce.
  Pause/resume is covered by the RPC token/state test. The standalone
  creator/tracker/adopt tools have **28 tests**, including tracker
  token/rate-limit security and a real 2-seeder/1-leecher swarm. Desktop torrent scope is recorded in `docs/torrent-status.md`.
- Existing-data adoption: `cargo test -p vtorrent-torrent --lib engine_disk`
  passes 9 adoption tests, including the all-have resume assertion. A live
  debug daemon added a 4 MiB torrent, verified/adopted the existing payload,
  seeded at 100%, restarted with the wallet locked (`Paused`), and resumed to
  `Seeding` on unlock.
- On-chain catalog: RPC unit tests cover the codec, script parsing, indexing,
  and reorg rollback. A live debug daemon announced a 4 MiB torrent
  (`b69545d2…`), mined the transaction, returned the entry at block 3, and
  restored the index after restart.
- Release tooling: `scripts/verify-release-image.sh`,
  `scripts/soak-finalize.sh` (dry-run validated), `scripts/release-check.sh`,
  and `scripts/package-desktop.sh` (one-step frontend + tools + `.deb` build
  with package verification).
- Soak gates now catch the ways a window could pass silently: the observer
  checks every expected `up{job="vtorrent-daemon"}` series separately, so any
  `down` sample or more than 5% missing samples for one instance fails and
  names that instance; it also fails when a node's BTC header tip or VTR chain
  height is unchanged for three consecutive observations. The finalizer fails
  if **any** hourly block recorded a failure finding, not just the final one,
  and it rejects a gap between observations longer than two hours
  (`SOAK_MAX_GAP_HOURS`). The observer settles a one-block tip race for 3
  seconds before recording a disagreement.
- `scripts/verify-release-image.sh` with both expected digests returned
  `result=ok` (`target/release-edca530/image-verification.txt`).
- `scripts/soak-status.sh` reports BTC height/sync and the observation age and
  failure count, so a dead cron is visible in a manual check.
- Alerting: hourly observation failures and a `:47` stale watchdog publish to
  the public ntfy topic `https://ntfy.sh/VTRSoakStatus`; the recommended stale
  threshold is 3 hours (`SOAK_MAX_AGE_HOURS=3`, also the script default), so
  pin the cron entry to it. A `09:07` local daily digest posts an
  OK/ATTENTION summary; the finalizer posts PASS/FAIL/DRY RUN.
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
2. Build the Linux package with `scripts/package-desktop.sh`. It rebuilds the
   frontend, re-runs the dist preflight, restages the torrent tools, builds the
   `.deb`, verifies `vtorrent-create-torrent` and `vtorrent-tracker` are
   executable inside it, and prints the SHA-256 and size. `SKIP_FRONTEND=1`
   and `SKIP_TOOLS=1` reuse already-checked inputs.
3. Re-run the local gate with `RUN_DESKTOP_E2E=1
   IMAGE=vtorrent/node:release-edca530 scripts/release-check.sh`. It refuses a
   dirty tree (modified or untracked) unless `ALLOW_DIRTY=1`, checks
   `vtorrent-ui/dist` when it exists, runs `scripts/audit-deps.sh` by default
   (`RUN_AUDIT=0` only when the advisory database is unreachable), verifies the
   `.deb` tools when a package is present, and includes the torrent tools
   tests.
4. Tag the shipping source `edca530`, attach the `.deb` and any macOS/Windows
   assets produced for that tag, and publish `SHA256SUMS` plus its minisign
   signature.
5. Verify the published assets with `scripts/verify-release.sh`, and record
   the workflow run ID and the daemon/`btc-state-stage` content hashes.

## Release-scope decision

Torrent pause/resume, DHT announce, the desktop seeder, force-remove, the
desktop incentive settlement, the creator/adopt/tracker tools, the settlement
budget/cap, session and settings persistence, automatic existing-data
adoption, prompt seeder announcement, owned-partial resume, the on-chain
catalog, tracker token/rate-limit hardening, the native file pickers, and the
multi-peer soak workload are in this candidate. The remaining torrent work is
catalog metadata/historical scanning, tracker TLS and per-client identity,
automatic migration of unowned legacy partial data, and cross-platform stale
tracker cleanup; it does not change consensus or wallet safety. The other
deferred items are operational or performance improvements (restart
checkpoints, true faucet separation, sub-1 mbit body pipelining, barrier
failure as a health error). No further daemon change lands before sign-off;
all ship in 2.0.1.

## 2.0.1 follow-ups

- Fast restart checkpoints (the macOS replay remains slow).
- True faucet separation (pre-funded wallet or producer submit RPC).
- Sub-1 mbit body pipelining.
- Barrier failure as a health error.
- Catalog tracker metadata/extra fields and a bounded historical scan.
- Built-in tracker TLS and per-client token identity.
- Automatic add-after-adopt and cross-platform stale tracker cleanup.
- Longer catalog retention and a compact/archived index (see
  `docs/torrent-status.md`).
