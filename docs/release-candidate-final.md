# Final release candidate — v2.0.0

Status: **Candidate `bf0c6800` is built, gated, and running a fresh
168-hour soak.** It carries the catalog reorg-recovery fix, the torrent retry
and pausing fixes, `--no-dht`/`--isolated` enforcement, a bounded completion
tail, the real announce port, and tracker self-exclusion.

## Source and toolchain

| Item | Value |
|---|---|
| Shipping daemon and desktop source | `bf0c6800` |
| Monitoring | `e092d594` … `13edb4c2` (raw scrapes, BTC health, per-node identity checks) |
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
faucet rejections), and `edca530` (torrent session/settings persistence, automatic adoption,
on-chain catalog, tracker token/rate-limit hardening, adopt/native-picker/
catalog desktop UI, one-step packaging), and `ce0b4f3` (5-second seeder
registration scan, six-attempt leecher retry, owned-partial resume, dialog
config fix), `f47a068` (magnet metadata sidecars, bounded catalog history
and cooldown, cross-platform tracker cleanup, app-instance guard, catalog
unlock retry), `6db444ae` (BEP-9 metadata serving, type-tagged catalog
tracker output, add-after-adopt and guided partial migration, labelled tracker
tokens, built-in tracker TLS, loopback tracker supervision, and a wider swarm
test margin), `f4780b5b` (single-file torrents use the standard
`<download-dir>/<name>` layout; complete single-file adoption is supported),
`9a1a24ba` (single-file partial migration, verified unowned-partial
adoption, headless `torrent/adopt`, a 50,000-block configurable catalog window, and
trusted fast restart replay with final UTXO-commitment verification), and
`30137a9c` (catalog/governance spends preserve the structural staking coin),
`49ffbc7b` (clippy allowance for the witnessed reserve helper), and
`c9e62745` (configurable 50,000-block catalog archive), `f516e240` (catalog
reorg recovery, stale-cursor rejection, duplicate seed dial suppression), and
`bf0c6800` (partial-session retry with jitter and pausing, DHT profile
enforcement, bounded completion tail, real announce port, tracker
self-exclusion). The shipping source carries `6d1c68b`, which writes the
engine resume bitfield when existing data is adopted.

## Artifact

- Image: `vtorrent/node:release-bf0c6800`
- Image digest:
  `sha256:c72f658659e38939e03a396850a0a79533527a6ea6a07acf811a32f264e89210`
- Daemon:
  `b608aef536addf700fda2460c9412da2b1d751e4647f08c3291c3b41c9a5601d`
- `btc-state-stage`:
  `1b881212433a99c32666fa521434fc4b98308d81e26944445ba6991c6e8d1478`
- Linux package: `target/release/bundle/deb/vTorrent_2.0.0_amd64.deb`
  (19.94 MiB, SHA-256
  `cbe67630a629c515b413efc71fe20bd8f43c7b90054ff7858ab53a8be11e6c68`),
  built from the final tree with the live `testnet.json`, tracker hardening,
  and the configurable catalog archive. All three tools are executable.
  Prior packages, including `5966e6a7…`, `6fe5f7da…`, and `26377c4f…`, are
  retired.
- Archived image: `target/release-bf0c6800-image.tar` (SHA-256
  `706dcd537725ce1bddbd2afc3d56ed18c4322ff16486fde612e10e7b54b977c4`).

## 168-hour soak

**Running on `release-bf0c6800`.** Window start `2026-12-13T02:19:42Z`,
window end `2026-12-20T02:19:42Z` (epoch `1797128382`). Fleet
`release-bf0c6800` (RPC base `26180`, torrent listener enabled, seed torrent
enabled), evidence at `target/release-bf0c6800` (persistent), Prometheus at
`http://127.0.0.1:23977`. The first evidence block at `02:49:17Z` showed tip
agreement at height 31, Prometheus targets `3/3`, every raw 30-second scrape
present for all three instances, BTC 979,912 with `synced=true`, zero
restarts, and RSS 125–137 MiB. The early finalizer dry run passed against the
fleet Prometheus at `23977` (with `SOAK_ALLOW_EARLY=1 SOAK_MIN_OBSERVATIONS=0`).

The `release-c9e62745` and `release-f516e240` windows were retired when the
shipping daemon changed; both keep `RETIRED.md`. `release-fb6eef58` and
`release-e5c65ea6` were verified but superseded before a window was declared.
The `release-49ffbc7b` window was retired when `c9e62745` made the catalog
archive configurable; its evidence is kept at `target/release-49ffbc7b` with
`RETIRED.md`. The `release-9a1a24ba` window was retired for the governance
staking-coin spend fix; the `release-f4780b5b` window when the resoak batch
added single-file adoption/headless-adopt/trusted replay; the
`release-6db444ae` window for the single-file layout bug; the
`release-f47a068` window when BEP-9 serving and catalog tracker output changed
the daemon. The older `ce0b4f3`, `edca530`, `bf197c6`, `aa97dec`, `aa52b27`,
and `ccb0104` windows were retired for their own source changes.

No shipping-daemon change may land after this start.

Sign off at or after `2026-12-20T02:19:42Z` with the exact environment:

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

The finalizer writes `target/release-bf0c6800/signoff.md`. Only after it
passes should the fleet be torn down with
`docker rm -f release-bf0c6800-1 release-bf0c6800-2 release-bf0c6800-3 release-bf0c6800-prom &&
docker network rm release-bf0c6800`.

Cron now points at this window: `:17` observer, `:47` watchdog
(`SOAK_MAX_AGE_HOURS=3`), `09:07` local digest. The observer checks raw
30-second Prometheus scrapes after a 300-second grace, BTC scan lag and
history status, per-node image identity and start time, and a chain tip that
must move within three hours. Re-running the observer does not create a false
stall.

## Recovery build verification (`f516e240`)

This build was superseded before counting; the results stay as a record. Its
fleet ran on RPC ports 26051 through 26053 with Prometheus on
`127.0.0.1:23974`. Its image passed verification
against both hashes. The unsigned manifest covers the image archive and Debian
package. All four packaged executables passed the shared-library check.

On this fleet, node 3 adopted all 16 pieces of a 4 MiB torrent. The first
partial transfer on node 2 started before node 3 was serving and ended in
`Error` with two pieces. After removing and re-adding the test sessions with
the seeder ready, node 2 matched SHA-256 `9826c029…`. All three nodes indexed
transaction `f8a0146f…` with the test tracker at height 7. See
`target/release-f516e240/workload-seeder-ready.log`. The test tracker was
temporary. The early-start failure remains a separate follow-up.

The observer reads actual 30-second scrapes after a 300-second grace period.
Allow at least one full scrape period after grace before observing. It records
BTC scan and authentication counters, checks for sustained scan lag and a
blocked wallet history, and allows a fresh wallet 30 minutes to establish its
scan cursor. The finalizer checks all three image IDs and start times.

## Previous candidate's multi-peer torrent workload

The `release-c9e62745` fleet runs the real engine with the configurable
catalog archive:

- Node3 holds a complete 4 MiB, 16-piece single-file torrent
  (`85e064fd57302b546ab07797c10e61027731463f`, payload SHA-256
  `9826c0297c10003be1e497fef49a2544fb37056ce848e321123c57ca17722c87`) and
  reached `Seeding` at 100%.
- Node2 started from an unowned partial copy; the add path logged
  `Adopted verified unowned partial torrent data … verified=2`, downloaded the
  rest from node3, reached `Seeding`, and matched the full SHA-256.
- Node1 joined by magnet only, fetched the raw info dict via BEP-9, persisted
  the sidecar, downloaded the 4 MiB, matched the SHA-256, and reached
  `Seeding` with no nested path.
- Node1 called `POST /api/v1/torrent/adopt` for a separate 1 MiB torrent
  (`84e22159…`, payload SHA-256 `676e7487…`); it returned `adopted_pieces: 4`
  and the session reached `Seeding`.
- **Catalog archive/stake reserve:** with only its staking coin, node2's
  announcement returned the clear
  `payment would spend the last staking-eligible coin` error instead of a
  stuck transaction. After a 0.5 VTR non-stake coin was funded, transaction
  `3e6e61ab0b8858881b50cb15cc4d061a1c9688b47b78070b674f3c7ed0fb6c7e` mined at
  block 7 with `tracker=http://192.168.64.1:6969/announce`. The catalog now
  defaults to a 50,000-block/entry archive, configurable to 1,000,000.
- The prior `49ffbc7b` fleet exposed the catalog/governance spend conflict;
  this fleet validates both the clear refusal and the successful retry.

## Previous candidate's desktop journey

The WebDriver E2E (`scripts/desktop-e2e.sh`) passed both journeys on the earlier
`c9e62745` package (2/2) with a real paid claim:

```
Claimed 100 VTR · txid b28170d48b8b223b004f2b4cba18cbfb08fd10dff97d9022474d964d96a51023 · block 45468
```

The claim is confirmed by the public producer: the transaction is a coinbase
output at block `45468` (`block_hash 286bc083…`). The restart journey also opened Torrent
Tools and asserted the adopt and catalog panels. The card now shows structured faucet rejections instead of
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
  `vtorrent/node:release-f47a068` (daemon `8c0f1f59…`). Seed2/seed3 agree
  at height 40,148 with five peers; the producer’s stale store was replaced
  from seed2’s chain and seed1/seed2 are replaying the new image.
- Seeds: `seed3.vtorrent.org:23526-23528`; faucet:
  `https://seed3.vtorrent.org/api/v1/testnet/faucet`.
- The mainnet seed service on `22526` is untouched.
- The faucet mints on the producer seed; a true split needs a producer-side
  submit RPC or a pre-funded faucet wallet. The public route is behind the
  dedicated Caddy container and the watchdog.

## Previous verification evidence

- Full release gate on `c9e62745`:
  `RUN_AUDIT=1 scripts/release-check.sh` exited `0` with all workspace tests,
  fmt/clippy, dependency audit, UI **115** tests, Tauri **145** tests, the
  torrent tools suite at **36 tests** (TLS, per-label limits, snapshots, and
  the 2-seeder swarm), the tools lockfile audit, and package verification of
  the then-present `.deb`. The gate log is
  `target/release-c9e62745/gate.log`.
- The rebuilt package `6fea6e78…` passed independent verification
  (`target/release-c9e62745/package-build.log`), and the content-based image
  check returned `result=ok` with daemon `29877c99…` and stage `fe091a6f…`
  (`target/release-c9e62745/image-verification.txt`).
- Packaged-payload smoke: all three tools executable, no missing desktop
  libraries (`target/release-c9e62745/package-smoke.txt`). The packaged tracker
  (`3155072c…`) served HTTPS, accepted a SIGHUP reload, wrote a state snapshot,
  and kept the swarm serving: authorized scrape `200`, wrong token `403`,
  post-reload scrape `200` (`target/release-c9e62745/tracker-smoke.txt`).
  `axum-server 0.8` removes the unmaintained `rustls-pemfile`; the tools audit
  now reports only the known `bincode` warning.
- Desktop WebDriver E2E on `c9e62745`: **2/2** with a paid claim,
  `b28170d4…` at block `45468`, confirmed on-chain by the public producer.
- Deterministic faucet fixture: `FAUCET_FIXTURE=1 scripts/desktop-e2e.sh`
  passed **1/1** with the fixed local claim. The feature is test-only and
  absent from the release package.
- `scripts/audit-deps.sh` passed after the lockfile bump: no unignored
  vulnerabilities, 9 allowed warnings.
- BTC library: 242 tests, 1 ignored; the relay/chatter and discovery paths
  are covered.
- UI: **115 Vitest tests**, lint, TypeScript, and build clean (the gate logged 114 before the copy test).
- Desktop settlement and tools: **145 Tauri tests**, including the
  journal/ledger/intents/worker, startup reconciliation, the removal guard,
  the stop/app-exit flush, persisted settlement limits, creator/tracker/adopt
  validation, and stale tracker cleanup.
- The E2E also exercises the embedded node past height 100, persisted-wallet
  restart, and Torrent Tools (adopt + catalog panels).
- Torrent live swarm: `cargo test -p vtorrent-torrent --test live_swarm`
  passes both layouts — a directory-style torrent and a single-file torrent
  through a real seeder listener, local HTTP tracker, and real engine over
  TCP. The single-file test asserts the file lands at the download root and
  no `name/name` path is created. Pause/resume is covered by the RPC
  token/state test. The standalone
  creator/tracker/adopt tools have **36 tests**, including tracker
  token/rate-limit security, duplicate/empty token configuration, and a real
  2-seeder/1-leecher swarm. The gate log recorded 32 before the token-config, per-label rate-limit, and
  snapshot tests were added; the final package tests include 36. Desktop torrent scope is recorded in `docs/torrent-status.md`.
- Existing-data adoption: `cargo test -p vtorrent-torrent --lib engine_disk`
  passes the all-have, owned-partial, single-file, and unowned-partial
  assertions. The `release-49ffbc7b` fleet seeded a complete 4 MiB single-file
  torrent on node3, started node2 from an unowned partial copy (the new path
  logged `verified=2`), downloaded the rest, and matched the full SHA-256; the
  headless adopt RPC returned `adopted_pieces: 4` on a second torrent.
- On-chain catalog: RPC unit tests cover the codec, type-tagged tracker
  output, indexing, cap, cooldown, and reorg rollback. A live `f4780b5b`
  fleet announced a torrent, indexed the entry with its tracker at block 336
  on all three nodes, and enforced the cooldown. On `c9e62745`, the
  single-staking-coin attempt returned the clear `StakeReserved` error; after a
  0.5 VTR non-stake coin was funded, tx `3e6e61ab…` mined at block 7 with the
  tracker and the 50,000-block archive default.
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
  `result=ok` (`target/release-c9e62745/image-verification.txt`).
- Early finalizer dry run on `c9e62745`: **DRY RUN PASS**, image content and
  the first observation verified (`target/release-c9e62745/signoff-dry-run.md`).
- Trusted-replay correctness is covered by the PoS and non-PoS chain tests and
  the store healing suites. A timing run against the public 6.9k backup was
  inconclusive because that backup loads as height 0; the producer timing will
  be measured at deployment.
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

## Verification evidence for `bf0c6800`

- Full gate with `RUN_DESKTOP_E2E=1 SKIP_BUILD=1 IMAGE=...` exited `0` on the
  clean tree: workspace tests, fmt/clippy, dependency audit, UI 115 tests,
  145 Tauri tests, torrent tools 36 tests and lockfile audit.
- Desktop WebDriver E2E **2/2** with a paid claim
  `8f63ff38…` at block `59358`.
- Image content `result=ok` with daemon `b608aef5…` and stage `1b881212…`;
  all three fleet nodes run that image ID and started before the window.
- Package `cbe67630…` (19.94 MiB) verified; all four packaged executables pass
  the shared-library check.
- Focused regressions: catalog reorg restore and undo across a disk round-trip,
  stale-cursor rejection, duplicate seed dial suppression, partial-session
  retry, retry budgeting and jitter, tracker self-exclusion, soak-script
  failure paths, plus the full 36-test torrent-tools suite.
- Live checks: pause during a retry backoff succeeded; a late seeder completed
  a 4 MiB transfer matching `9826c029…`; completion to `Seeding` took 35.2 s;
  the session listed 1 peer, not itself.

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
   IMAGE=vtorrent/node:release-bf0c6800 scripts/release-check.sh`. It refuses a
   dirty tree (modified or untracked) unless `ALLOW_DIRTY=1`, checks
   `vtorrent-ui/dist` when it exists, runs `scripts/audit-deps.sh` by default
   (`RUN_AUDIT=0` only when the advisory database is unreachable), verifies the
   `.deb` tools when a package is present, and includes the torrent tools
   tests.
4. Tag the release commit (the shipping daemon source is `bf0c6800`; the tag
   may be a later docs/ops commit that does not change the daemon), attach the
   `.deb` and any macOS/Windows assets produced for that tag, and publish
   `SHA256SUMS` plus its minisign signature. The unsigned manifest and both
   Linux assets are staged at `target/release-bf0c6800-assets/`; sign
   `SHA256SUMS` with the release key and verify it with
   `scripts/verify-release.sh` before publishing.
5. Verify the published assets with `scripts/verify-release.sh`, and record
   the workflow run ID and the daemon/`btc-state-stage` content hashes.

## Release-scope decision

Torrent pause/resume, DHT announce, the desktop seeder, force-remove, the
desktop incentive settlement, the creator/adopt/tracker tools, the settlement
budget/cap, session and settings persistence, automatic existing-data
adoption, prompt seeder announcement, owned-partial resume, magnet metadata
persistence, the standard single-file torrent layout with complete adoption,
BEP-9 metadata serving from the seeder, the on-chain catalog with type-tagged tracker records, a configurable 50,000-block default archive and cooldowns, labelled tracker
tokens, built-in tracker TLS, per-IP rate limiting, crash supervision of the
desktop tracker, cross-platform tracker cleanup, the app-instance guard,
add-after-adopt, guided and single-file partial migration, verified unowned
partial adoption on add, the headless `POST /api/v1/torrent/adopt` endpoint,
the 50,000-block configurable catalog window, trusted fast restart replay (hash-authenticated
stored blocks with a final UTXO-commitment check and full-replay fallback), the
native file pickers, the fast/full gate split, and the multi-peer soak workload
are in this candidate. The remaining torrent work is a compact historical
index beyond the configurable 1,000,000-block/entry ceiling; it does not
change consensus or wallet safety. The other deferred items are
operational or performance improvements (a persistent chain-state checkpoint
for cold starts beyond the trusted replay, true faucet separation, sub-1 mbit
body pipelining, barrier failure as a health error).

## 2.0.1 follow-ups

- A persistent chain-state checkpoint for cold starts that still require full
  state reconstruction; the hash-authenticated replay is in this release.
- True faucet separation (pre-funded wallet or producer submit RPC).
- Sub-1 mbit body pipelining.
- Barrier failure as a health error.
- A compact historical index beyond the configurable 1,000,000-block/entry ceiling.
- Per-token tracker rate limits (labels are already isolated for auth).
