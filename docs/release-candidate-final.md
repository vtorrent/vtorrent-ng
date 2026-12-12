# Final release candidate — v2.0.0

Status: **candidate `49ffbc7b` is built; the full release gate, image and
package verification, the desktop E2E with a paid claim, the early finalizer
dry run, the catalog regression, and the first counted observation passed.**

## Source and toolchain

| Item | Value |
|---|---|
| Shipping daemon source | `49ffbc7b` (`49ffbc7b`) |
| Desktop/tooling source | `1858a952` (tracker snapshots, catalog copy/host UI, axum-server 0.8 on the 49ffbc7b daemon) |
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
and `49ffbc7b` (clippy allowance for the witnessed reserve helper). The
shipping source carries `6d1c68b`, which writes the engine resume bitfield when
existing data is adopted.

## Artifact

- Image: `vtorrent/node:release-49ffbc7b`
- Image digest:
  `sha256:9483deaa65129ff04908db54a160c59e7a743e6bfa310b052af7a4c9139f2b76`
- Daemon:
  `0d066543ed0eed93cf43305215d0448b6cb312fa3b8b0cdc2a946c520e90607a`
- `btc-state-stage`:
  `fe091a6f4bb891fa534ab031de9714abdfb244f9328fa55c9780bb4535fe463b`
- Linux package: `target/release/bundle/deb/vTorrent_2.0.0_amd64.deb`
  (19.91 MiB, SHA-256
  `6fe5f7da7cce35e86070a65d5eaaf530a7a2565528ae80dc31d2d8bcba91d211`),
  built from `49ffbc7b` with the live `testnet.json`, tracker hardening, and
  the governance stake-reserve fix. All three tools are executable inside the
  package. The prior `20947de5…`, `aad67c1e…`, `581d720b…`, `776b7665…`,
  `f40aeb66…`, `05477127…`, `ea7f922c…`, `659e5707…`, `d3637d7a…`,
  `fa1e2ccd…`, `428186cc…`, `7d29676c…`, `5966e6a7…`, and their predecessors
  are retired.
- Archived image: `target/release-49ffbc7b-image.tar` (123 MiB, SHA-256
  `c76dfcda90a7f667381157c986b511def4fd2aaddf377387cc43a164a723becf`).
  The archive is a durability copy; the content contract above remains the
  release identity.

## 168-hour soak

**Running on `release-49ffbc7b`.** Window start `2026-12-12T04:31:09Z`,
window end `2026-12-19T04:31:09Z` (epoch `1797049869`). Fleet
`release-49ffbc7b` (RPC base `25950`, torrent listener enabled), evidence at
`target/release-49ffbc7b` (persistent), Prometheus at
`http://127.0.0.1:23973`. The first observation at `04:36:36Z` showed tip
agreement at height 8, Prometheus targets `3/3`, per-series `1/1` samples with
no gaps or down samples, all three nodes BTC-synced at 979,752, zero restarts,
and RSS ~120–159 MiB. The early finalizer dry run passed.

The `release-9a1a24ba` window was retired after its live workload exposed the
catalog/governance staking-coin spend conflict; `49ffbc7b` fixes the selection.
Its evidence is kept at `target/release-9a1a24ba` with `RETIRED.md`. The
`release-f4780b5b` window was retired when the resoak batch added single-file
partial migration, verified unowned-partial adoption, the headless adopt RPC, a
50,000-block configurable catalog window, and trusted fast restart replay; the
`release-6db444ae` window was retired for the single-file layout bug; the
`release-f47a068` window when BEP-9 serving, the catalog tracker output, the
shared payment builder, and the catalog index changed the daemon. The
`release-ce0b4f3`, `release-edca530`, `release-bf197c6`, and
`release-aa97dec` windows were retired for their own source changes. The
`release-aa52b27` and `release-ccb0104` windows are historical.

No shipping-daemon change may land after this start.

Sign off at or after `2026-12-19T04:31:09Z` with the exact window environment:

```bash
SOAK_NAME=release-49ffbc7b \
SOAK_RPC_BASE=25950 \
SOAK_API_KEY_FILE=$PWD/target/release-49ffbc7b-secrets/api-key \
SOAK_EVIDENCE=$PWD/target/release-49ffbc7b \
SOAK_WINDOW_START=1797049869 \
SOAK_IMAGE=vtorrent/node:release-49ffbc7b \
EXPECTED_DAEMON_SHA256=0d066543ed0eed93cf43305215d0448b6cb312fa3b8b0cdc2a946c520e90607a \
EXPECTED_BTC_STAGE_SHA256=fe091a6f4bb891fa534ab031de9714abdfb244f9328fa55c9780bb4535fe463b \
SOAK_NTFY_URL=https://ntfy.sh/VTRSoakStatus \
scripts/soak-finalize.sh
```

The finalizer writes `target/release-49ffbc7b/signoff.md`, verifies the image
content, checks every observation for findings and gaps, and runs a final
observation. Only after that file passes should the fleet be torn down with
`docker rm -f release-49ffbc7b-1 release-49ffbc7b-2 release-49ffbc7b-3 &&
docker network rm release-49ffbc7b`. The archived image tar and the evidence
directory stay.

## Multi-peer torrent workload

The `release-49ffbc7b` fleet runs the real engine in addition to the chain
workload:

- Node3 holds a complete 4 MiB, 16-piece **single-file** torrent
  (`4075050339474cd22d259e2f4b4c056728073456`, payload SHA-256
  `83378b23187031a569f6d00bfd1c01c3f55fe5e4887d0cc895046ebf5c992cf4`) and
  reached `Seeding` at 100%.
- Node2 started from an **unowned partial** copy (two valid pieces, the rest
  corrupt). The new add path logged `Adopted verified unowned partial torrent
  data … verified=2`, wrote the marker/resume, downloaded the rest from node3,
  reached `Seeding`, and matched the full SHA-256.
- Node1 joined with only a magnet (`40750503…`, local tracker), fetched the raw
  info dict via BEP-9, persisted the sidecar, downloaded the 4 MiB, matched the
  SHA-256, and reached `Seeding` with no nested path.
- Node1 also called `POST /api/v1/torrent/adopt` for a separate 1 MiB torrent
  (`eb6e1467…`, payload SHA-256 `807e302e…`); it returned `adopted_pieces: 4`
  and the session reached `Seeding`.
- Node2 announced `40750503…` on-chain in transaction
  `11c8bda9dbc5e5c212fe886f2d972da7ec11e84f74908a2537d9dd700753188b`.
  It mined at block 7, all three nodes indexed the entry with
  `tracker=http://192.168.64.1:6969/announce`, and the spend used a non-stake
  payment input. The single-staking-coin refusal is covered by the
  `governance_payment_preserves_the_only_stake_coin` wallet-service test.
- The prior `9a1a24ba` fleet exposed the staking-coin spend conflict; the
  `f4780b5b` fleet passed the earlier catalog tracker-indexing run.

## Desktop journey

The WebDriver E2E (`scripts/desktop-e2e.sh`) passed both journeys on the final
UI/tools package (2/2). This run hit the public faucet's per-IP cap, which the
spec accepts as a non-claim. The paid-claim evidence remains from the
`cb93f7b3` package (same daemon and faucet path, before the UI/tools-only
rebuild):

```
Claimed 100 VTR · txid 1a06de58072fa0b95c682d5d8e790744ab43e948695080841fa97d1db6b0b451 · block 43373
```

The claim is confirmed by the public producer: the transaction is a coinbase
output at block `43373` (`block_hash 87208962…`). The restart journey also opened Torrent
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

## Verification evidence

- Full release gate on `49ffbc7b`:
  `RUN_AUDIT=1 scripts/release-check.sh` exited `0` with all workspace tests,
  fmt/clippy, dependency audit, UI **114** tests, Tauri **145** tests, the
  torrent tools suite at 34 tests, the tools lockfile audit, and package
  verification of the then-present `.deb`. The gate log is
  `target/release-49ffbc7b/gate.log`. The post-gate tracker snapshot and
  catalog-copy changes are tooling/UI-only; their suites pass at UI 115 and
  tools 36, and the daemon source is unchanged.
- The rebuilt UI/tools package `6fe5f7da…` passed independent verification
  (`target/release-49ffbc7b/package-build-tls.log`), and the content-based image
  check returned `result=ok` with daemon `0d066543…` and stage `fe091a6f…`
  (`target/release-49ffbc7b/image-verification.txt`).
- Packaged-payload smoke: all three tools executable, no missing desktop
  libraries (`target/release-49ffbc7b/package-smoke-tls.txt`). The packaged
  tracker (`3155072c…`) served HTTPS with `--tls-cert`/`--tls-key` +
  `--token-file`, accepted a SIGHUP reload, wrote a state snapshot, and kept
  the swarm serving: authorized scrape `200`, wrong token `403`, post-reload
  scrape `200` (`target/release-49ffbc7b/tracker-smoke-tls.txt`).
  `axum-server 0.8` removes the unmaintained `rustls-pemfile`; the tools audit
  now reports only the known `bincode` warning.
- Desktop WebDriver E2E on the final UI/tools package: **2/2**; the public
  faucet per-IP cap was the accepted non-claim. The paid claim `1a06de58…` at
  block `43373` is from the same daemon/faucet path on `cb93f7b3`.
- Deterministic faucet fixture: `FAUCET_FIXTURE=1 scripts/desktop-e2e.sh`
  passed **1/1** with the fixed local claim, without the public faucet or the
  height-100 wait. The `e2e-faucet-fixture` feature is test-only and absent
  from the release package; the package remains `6fe5f7da…`.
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
  on all three nodes, and enforced the cooldown. On `49ffbc7b`, the announcement
  mined at block 7 with the tracker and used a non-stake payment input; the
  single-staking-coin refusal is covered by
  `governance_payment_preserves_the_only_stake_coin`.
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
  `result=ok` (`target/release-49ffbc7b/image-verification.txt`).
- Early finalizer dry run on `49ffbc7b`: **DRY RUN PASS**, image content and
  the first observation verified (`target/release-49ffbc7b/signoff-dry-run.md`).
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
   IMAGE=vtorrent/node:release-49ffbc7b scripts/release-check.sh`. It refuses a
   dirty tree (modified or untracked) unless `ALLOW_DIRTY=1`, checks
   `vtorrent-ui/dist` when it exists, runs `scripts/audit-deps.sh` by default
   (`RUN_AUDIT=0` only when the advisory database is unreachable), verifies the
   `.deb` tools when a package is present, and includes the torrent tools
   tests.
4. Tag the release commit (the shipping daemon source is `49ffbc7b`; the tag
   may be a later docs/ops commit that does not change the daemon), attach the
   `.deb` and any macOS/Windows assets produced for that tag, and publish
   `SHA256SUMS` plus its minisign signature. The unsigned manifest and both
   Linux assets are staged at `target/release-49ffbc7b-assets/`; sign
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
