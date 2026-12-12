# Final release candidate — v2.0.0

Status: **candidate `9a1a24ba` is built; the full release gate, image and
package verification, the desktop E2E with a new paid claim, the finalizer dry
run, the single-file/unowned/magnet/headless-adopt workload, and the first
counted observation passed. The `f4780b5b`, `6db444ae`, and `f47a068` windows
were retired when the shipping daemon changed.**

## Source and toolchain

| Item | Value |
|---|---|
| Shipping daemon source | `9a1a24ba` (`9a1a24ba`) |
| Desktop/tooling source | `9a1a24ba` (single-file migration, unowned-partial adoption, headless adopt RPC, 10,000-block catalog, plus BEP-9 serving, tracker TLS, supervision) |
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
and `9a1a24ba` (single-file partial migration, verified unowned-partial
adoption, headless `torrent/adopt`, a 10,000-block catalog window, and
trusted fast restart replay with final UTXO-commitment verification). The
shipping source carries `6d1c68b`, which writes the engine resume bitfield when
existing data is adopted.

## Artifact

- Image: `vtorrent/node:release-9a1a24ba`
- Image digest:
  `sha256:eed7eb86ba5ec9ebf7620ade276816a118a207b7bb5bdd8ae1e97287987e4780`
- Daemon:
  `b6469aeefc7a26db5a664666a000ef2856422d32b73fe073806c84861792f813`
- `btc-state-stage`:
  `fe091a6f4bb891fa534ab031de9714abdfb244f9328fa55c9780bb4535fe463b`
- Linux package: `target/release/bundle/deb/vTorrent_2.0.0_amd64.deb`
  (19.80 MiB, SHA-256
  `5966e6a7a06e380b6c9a9a64b95615850e12bca3616bd61346307734e3f1f481`),
  built from `9a1a24ba` with the live `testnet.json` and the staged
  `vtorrent-create-torrent`, `vtorrent-adopt-torrent`, and `vtorrent-tracker`
  resources (all executable inside the package). `scripts/package-desktop.sh`
  built the frontend, checked `dist`, staged the tools, and verified the
  package. The prior `20947de5…`, `aad67c1e…`, `581d720b…`, `776b7665…`,
  `f40aeb66…`, `05477127…`, `ea7f922c…`, `659e5707…`, `d3637d7a…`,
  `fa1e2ccd…`, `428186cc…`, `7d29676c…`, and their predecessors are retired.
- Archived image: `target/release-9a1a24ba-image.tar` (123 MiB, SHA-256
  `5f71769dd3f142b983c0cc9969ea93abcd9fc720e19d27f13932bd61b5e2d671`).
  The archive is a durability copy; the content contract above remains the
  release identity.

## 168-hour soak

**Running on `release-9a1a24ba`.** Window start `2026-12-12T02:44:55Z`,
window end `2026-12-19T02:44:55Z` (epoch `1797043495`). Fleet
`release-9a1a24ba` (RPC base `25950`, torrent listener enabled), evidence at
`target/release-9a1a24ba` (persistent), Prometheus at
`http://127.0.0.1:23973`. The first observation at `02:50:28Z` showed tip
agreement at height 7, Prometheus targets `3/3`, per-series `1/1` samples with
no gaps or down samples, all three nodes BTC-synced at 979,744, zero restarts,
and RSS ~143–159 MiB.

The `release-f4780b5b` window was retired when the resoak batch added
single-file partial migration, verified unowned-partial adoption, the headless
adopt RPC, a 10,000-block catalog window, and trusted fast restart replay; its
evidence is kept at `target/release-f4780b5b` with `RETIRED.md`. The
`release-6db444ae` window was retired for the single-file-torrent layout bug;
the `release-f47a068` window when BEP-9 serving, the catalog tracker output,
the shared payment builder, and the catalog index changed the daemon. The
`release-ce0b4f3`, `release-edca530`, `release-bf197c6`, and
`release-aa97dec` windows were retired for their own source changes. The
`release-aa52b27` and `release-ccb0104` windows are historical.

No shipping-daemon change may land after this start.

Sign off at or after `2026-12-19T02:44:55Z` with the exact window environment:

```bash
SOAK_NAME=release-9a1a24ba \
SOAK_RPC_BASE=25950 \
SOAK_API_KEY_FILE=$PWD/target/release-9a1a24ba-secrets/api-key \
SOAK_EVIDENCE=$PWD/target/release-9a1a24ba \
SOAK_WINDOW_START=1797043495 \
SOAK_IMAGE=vtorrent/node:release-9a1a24ba \
EXPECTED_DAEMON_SHA256=b6469aeefc7a26db5a664666a000ef2856422d32b73fe073806c84861792f813 \
EXPECTED_BTC_STAGE_SHA256=fe091a6f4bb891fa534ab031de9714abdfb244f9328fa55c9780bb4535fe463b \
SOAK_NTFY_URL=https://ntfy.sh/VTRSoakStatus \
scripts/soak-finalize.sh
```

The finalizer writes `target/release-9a1a24ba/signoff.md`, verifies the image
content, checks every observation for findings and gaps, and runs a final
observation. Only after that file passes should the fleet be torn down with
`docker rm -f release-9a1a24ba-1 release-9a1a24ba-2 release-9a1a24ba-3 &&
docker network rm release-9a1a24ba`. The archived image tar and the evidence
directory stay.

## Multi-peer torrent workload

The `release-9a1a24ba` fleet runs the real engine in addition to the chain
workload:

- Node3 holds a complete 4 MiB, 16-piece **single-file** torrent
  (`2d714cf795e8f555514a02a5ad89a5f695817d7a`, payload SHA-256
  `be9676cace3560cce5c1cad8302decde914b4259fe7e446b990d344587dbb06f`) and
  reached `Seeding` at 100%.
- Node2 started from an **unowned partial** copy: the first two pieces were
  valid and the rest corrupt. The new add path logged
  `Adopted verified unowned partial torrent data … verified=2`, wrote the
  ownership marker and resume bitfield, downloaded the remaining pieces from
  node3, reached `Seeding`, and matched the full SHA-256.
- Node1 joined with only a magnet (`2d714cf7…`, local tracker). It had no
  `.torrent`; it fetched the raw info dict from the swarm via BEP-9, persisted
  `torrents/2d714cf7….torrent`, downloaded the 4 MiB, matched the SHA-256, and
  reached `Seeding` with no `name/name` path.
- Node1 also called the new headless `POST /api/v1/torrent/adopt` endpoint for
  a separate 1 MiB torrent (`680fcd1d…`, payload SHA-256
  `58df01bb…`). It returned `adopted_pieces: 4`, wrote the sidecar and marker,
  and the session reached `Seeding` at 100%.
- Node2 announced `2d714cf7…` on-chain in transaction
  `5f8ead75ba48d84eae484f55749d71596e938b13bccdba886f7ddb02cc45210a`.
  On this fleet the announcement did not mine because node2's only UTXO is its
  staking coin; the catalog unit test and the prior `f4780b5b` live run cover
  the indexed-tracker path. A second announce hit the five-minute cooldown.
- The prior `release-f4780b5b` fleet passed the single-file adoption,
  magnet-only BEP-9, headless adopt, and catalog tracker-indexing checks; the
  `release-f47a068` fleet passed the directory-style workload.

## Desktop journey

The WebDriver E2E (`scripts/desktop-e2e.sh`) passed both journeys on
`9a1a24ba` (2/2) with a real paid claim from the public faucet:

```
Claimed 100 VTR · txid de2d2cb9e0f85e6e90713b3f6835bac27d556b23ca323e0804d3e3b05c780dcf · block 42098
```

The claim is confirmed by the public producer: the transaction is a coinbase
output at block `42098` (`block_hash a212039c…`). The restart journey also opened Torrent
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

- Full release gate on `9a1a24ba`:
  `RUN_AUDIT=1 scripts/release-check.sh` exited `0` with all workspace tests,
  fmt/clippy, dependency audit, UI **114** tests, Tauri **145** tests, the
  torrent tools suite (including TLS, the 2-seeder swarm, and token-config
  validation), the tools lockfile audit, and package verification of the
  then-present `.deb`. The gate log is `target/release-9a1a24ba/gate.log`.
- The rebuilt package `5966e6a7…` passed independent verification
  (`target/release-9a1a24ba/package-build-final.log`), and the content-based image
  check returned `result=ok` with daemon `b6469aee…` and stage `fe091a6f…`
  (`target/release-9a1a24ba/image-verification.txt`).
- Packaged-payload smoke: all three tools executable, no missing desktop
  libraries (`target/release-9a1a24ba/package-smoke-final.txt`). The packaged
  tracker (`138f70e8…`) served HTTPS with `--tls-cert`/`--tls-key` +
  `--token-file`, accepted a SIGHUP reload, and kept the swarm serving:
  authorized scrape `200`, wrong token `403`, post-reload scrape `200`
  (`target/release-9a1a24ba/tracker-smoke-final.txt`). The tracker hardening
  is tools-only; the daemon/app binaries and the paid claim are unchanged.
- Desktop WebDriver E2E on `9a1a24ba`: **2/2** with a paid claim,
  `de2d2cb9…` at block `42098`, confirmed on-chain by the public producer.
- `scripts/audit-deps.sh` passed after the lockfile bump: no unignored
  vulnerabilities, 9 allowed warnings.
- BTC library: 242 tests, 1 ignored; the relay/chatter and discovery paths
  are covered.
- UI: **114 Vitest tests**, lint, TypeScript, and build clean.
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
  creator/tracker/adopt tools have **34 tests**, including tracker
  token/rate-limit security, duplicate/empty token configuration, and a real
  2-seeder/1-leecher swarm. The gate log recorded 32 before the token-config and per-label rate-limit
  tests were added; the final gate includes 34. Desktop torrent scope is recorded in `docs/torrent-status.md`.
- Existing-data adoption: `cargo test -p vtorrent-torrent --lib engine_disk`
  passes the all-have, owned-partial, single-file, and unowned-partial
  assertions. The `release-9a1a24ba` fleet seeded a complete 4 MiB single-file
  torrent on node3, started node2 from an unowned partial copy (the new path
  logged `verified=2`), downloaded the rest, and matched the full SHA-256; the
  headless adopt RPC returned `adopted_pieces: 4` on a second torrent.
- On-chain catalog: RPC unit tests cover the codec, type-tagged tracker
  output, indexing, cap, cooldown, and reorg rollback. A live `f4780b5b`
  fleet announced a torrent, indexed the entry with its tracker at block 336
  on all three nodes, and enforced the cooldown. On `9a1a24ba` the announcement
  stayed unminable because node2's only UTXO is its staking coin; that is a
  fleet-wallet condition, not a catalog-code change.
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
  `result=ok` (`target/release-9a1a24ba/image-verification.txt`).
- Early finalizer dry run on `9a1a24ba`: **DRY RUN PASS**, image content and
  the first observation verified (`target/release-9a1a24ba/signoff-dry-run.md`).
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
   IMAGE=vtorrent/node:release-9a1a24ba scripts/release-check.sh`. It refuses a
   dirty tree (modified or untracked) unless `ALLOW_DIRTY=1`, checks
   `vtorrent-ui/dist` when it exists, runs `scripts/audit-deps.sh` by default
   (`RUN_AUDIT=0` only when the advisory database is unreachable), verifies the
   `.deb` tools when a package is present, and includes the torrent tools
   tests.
4. Tag the release commit (the shipping daemon source is `9a1a24ba`; the tag
   may be a later docs/ops commit that does not change the daemon), attach the
   `.deb` and any macOS/Windows assets produced for that tag, and publish
   `SHA256SUMS` plus its minisign signature. The unsigned manifest and both
   Linux assets are staged at `target/release-9a1a24ba-assets/`; sign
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
BEP-9 metadata serving from the seeder, the on-chain catalog with
type-tagged tracker records, bounded history and cooldowns, labelled tracker
tokens, built-in tracker TLS, per-IP rate limiting, crash supervision of the
desktop tracker, cross-platform tracker cleanup, the app-instance guard,
add-after-adopt, guided and single-file partial migration, verified unowned
partial adoption on add, the headless `POST /api/v1/torrent/adopt` endpoint,
the 10,000-block catalog window, trusted fast restart replay (hash-authenticated
stored blocks with a final UTXO-commitment check and full-replay fallback), the
native file pickers, the fast/full gate split, and the multi-peer soak workload
are in this candidate. The remaining
torrent work is a compact/archived catalog index beyond 10,000 blocks; it does
not change consensus or wallet safety. The other deferred items are
operational or performance improvements (a persistent chain-state checkpoint
for cold starts beyond the trusted replay, true faucet separation, sub-1 mbit
body pipelining, barrier failure as a health error).

## 2.0.1 follow-ups

- A persistent chain-state checkpoint for cold starts that still require full
  state reconstruction; the hash-authenticated replay is in this release.
- True faucet separation (pre-funded wallet or producer submit RPC).
- Sub-1 mbit body pipelining.
- Barrier failure as a health error.
- A compact/archived catalog index beyond the 10,000-block/entry window.
- Per-token tracker rate limits (labels are already isolated for auth).
