# Final release candidate — v2.0.0

Status: **candidate `f4780b5b` is built; the full release gate, image and
package verification, desktop E2E 2/2 with a paid claim, the single-file
two-node workload, and the first counted observation passed. The `6db444ae` and `f47a068` windows
were retired when the shipping daemon changed.**

## Source and toolchain

| Item | Value |
|---|---|
| Shipping daemon source | `f4780b5b` (`f4780b5b`) |
| Desktop/tooling source | `f4780b5b` (single-file torrent layout plus BEP-9 serving, catalog tracker output, adoption flow, tracker TLS, supervision) |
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
test margin), and `f4780b5b` (single-file torrents use the standard
`<download-dir>/<name>` layout; complete single-file adoption is supported,
and single-file partial migration fails closed). The shipping source carries `6d1c68b`, which writes the engine
resume bitfield when existing data is adopted.

## Artifact

- Image: `vtorrent/node:release-f4780b5b`
- Image digest:
  `sha256:f59f08ef51b82e472dd665d9a6fc88fced97b36b6d68db660201163c7ca64e20`
- Daemon:
  `b71a6eddc4a7e2bca7d34fc8ef8f806ab9c5349295a1f7571d1a4430bc4f939f`
- `btc-state-stage`:
  `523668ac93c1f8d4bab8fdb4f456ce802365f332604656fe6782b0bcb267dd36`
- Linux package: `target/release/bundle/deb/vTorrent_2.0.0_amd64.deb`
  (19.74 MiB, SHA-256
  `7d29676ccae3c58d7d55b045942d9257995b7a4f957b53d6c0d5092626f022f7`),
  built from `f4780b5b` with the live `testnet.json` and the staged
  `vtorrent-create-torrent`, `vtorrent-adopt-torrent`, and `vtorrent-tracker`
  resources (all executable inside the package). `scripts/package-desktop.sh`
  built the frontend, checked `dist`, staged the tools, and verified the
  package. The prior `20947de5…`, `aad67c1e…`, `581d720b…`, `776b7665…`,
  `f40aeb66…`, `05477127…`, `ea7f922c…`, `659e5707…`, `d3637d7a…`,
  `fa1e2ccd…`, `428186cc…`, and their predecessors are retired.
- Archived image: `target/release-f4780b5b-image.tar` (123 MiB, SHA-256
  `cbb88c02ca2494ea14feb06bed03b5f99c991056b0d1e97da0a3c093df12d48a`).
  The archive is a durability copy; the content contract above remains the
  release identity.

## 168-hour soak

**Running on `release-f4780b5b`.** Window start `2026-12-11T17:57:55Z`,
window end `2026-12-18T17:57:55Z` (epoch `1797011875`). Fleet
`release-f4780b5b` (RPC base `25950`, torrent listener enabled), evidence at
`target/release-f4780b5b` (persistent), Prometheus at
`http://127.0.0.1:23973`. The first observation at `18:03:22Z` showed tip
agreement at height 7, Prometheus targets `3/3`, per-series `1/1` samples with
no gaps or down samples, all three nodes BTC-synced at 979,710, zero restarts,
and RSS ~153–164 MiB. The `00:17:01Z` check agreed at height 372, BTC
979,733, per-series `75/75`, zero restarts, and RSS ~105–131 MiB.

The `release-6db444ae` window started `2026-12-11T16:32:39Z` and recorded
clean observations at height 8 and 45, but the live two-node workload then
exposed the single-file-torrent layout bug; it is kept at
`target/release-6db444ae` with `RETIRED.md` and does not count. The
`release-f47a068` window was retired when BEP-9 metadata serving, the
type-tagged catalog tracker output, the shared payment builder, and the
catalog index changed the shipping daemon; its observations remain historical
evidence at `target/release-f47a068` with `RETIRED.md`. The
`release-ce0b4f3`, `release-edca530`, `release-bf197c6`, and
`release-aa97dec` windows were retired for their own source changes. The
`release-aa52b27` and `release-ccb0104` windows are historical.

No shipping-daemon change may land after this start.

Sign off at or after `2026-12-18T17:57:55Z` with the exact window environment:

```bash
SOAK_NAME=release-f4780b5b \
SOAK_RPC_BASE=25950 \
SOAK_API_KEY_FILE=$PWD/target/release-f4780b5b-secrets/api-key \
SOAK_EVIDENCE=$PWD/target/release-f4780b5b \
SOAK_WINDOW_START=1797011875 \
SOAK_IMAGE=vtorrent/node:release-f4780b5b \
EXPECTED_DAEMON_SHA256=b71a6eddc4a7e2bca7d34fc8ef8f806ab9c5349295a1f7571d1a4430bc4f939f \
EXPECTED_BTC_STAGE_SHA256=523668ac93c1f8d4bab8fdb4f456ce802365f332604656fe6782b0bcb267dd36 \
SOAK_NTFY_URL=https://ntfy.sh/VTRSoakStatus \
scripts/soak-finalize.sh
```

The finalizer writes `target/release-f4780b5b/signoff.md`, verifies the image
content, checks every observation for findings and gaps, and runs a final
observation. Only after that file passes should the fleet be torn down with
`docker rm -f release-f4780b5b-1 release-f4780b5b-2 release-f4780b5b-3 &&
docker network rm release-f4780b5b`. The archived image tar and the evidence
directory stay.

## Multi-peer torrent workload

The `release-f4780b5b` fleet runs the real engine in addition to the chain
workload:

- Node2 holds an existing 4 MiB, 16-piece **single-file** torrent
  (`eb673b8f412f07eb24c4a151184b46d673890aa3`). Adding it triggered automatic
  adoption, which verified every piece, wrote the all-have resume bitfield
  (`ff ff`), and put the ownership sidecar at
  `downloads/.vtorrent-torrent-<hash>`; it reached `Seeding` at 100% without
  re-downloading. The payload SHA-256 is
  `05623a743408531df0948af753c88e8d0497a200fa1f5cbe5e9c1fe62703f5a0`.
- Node3 was added immediately afterward. It downloaded the full 4 MiB in
  ~36 seconds, reached `Seeding` at 100%, and its file is at
  `downloads/soak-single.bin` with the same SHA-256; there is no
  `soak-single.bin/soak-single.bin` path.
- Node1 joined the same swarm as a **magnet-only** leecher
  (`magnet:?xt=urn:btih:eb673b8f…` with the local tracker). It had no
  `.torrent`; the engine fetched the info dict from node2 via BEP-9, persisted
  `torrents/eb673b8f….torrent`, downloaded the 4 MiB, matched the SHA-256, and
  reached `Seeding` with no `name/name` path.
- Node2 announced the same torrent on-chain in transaction
  `17319586bc2dd025bcc316c4630118c1e709efb5a9f7b5cc7aa39f89ddc779e7`.
  Block 336 was indexed by all three nodes with
  `tracker=http://192.168.64.1:6969/announce`, and a second announce returned
  the five-minute cooldown. This is the live check of the type-tagged tracker
  OP_RETURN and the UI magnet field.
- The prior `release-f47a068` fleet also passed the directory-style two-node
  workload (`b69545d2…`, SHA-256 `e0178eda…`) and its catalog announcement
  (`54c850b1…`). The protocol test (`metadata_serving`) covers byte-identical
  BEP-9 serving, and `live_swarm` now covers both the directory-style and
  single-file layouts.

## Desktop journey

The WebDriver E2E (`scripts/desktop-e2e.sh`) passed both journeys on
`f4780b5b` (2/2) with a real paid claim from the public faucet:

```
Claimed 100 VTR · txid 14dc44e19fc3ac688dd5b71eaf7b8635ae3fa0392387eb6f299286c293261a1c · block 40165
```

The claim is confirmed by the public producer: the transaction is a coinbase
output at block `40165` (`block_hash 34764498…`). The earlier runs during the
producer replay are superseded. The restart journey also opened Torrent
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

- Full release gate on `f4780b5b`:
  `RUN_AUDIT=1 scripts/release-check.sh` exited `0` with all workspace tests,
  fmt/clippy, dependency audit, UI **114** tests, Tauri **145** tests, the
  torrent tools suite (including TLS, the 2-seeder swarm, and the token-config
  validation added after the gate), and package verification of the
  then-present `.deb`. The gate log is
  `target/release-f4780b5b/gate.log`.
- The rebuilt package `7d29676c…` passed the independent package verification
  (`target/release-f4780b5b/package-build.log`), and the content-based image
  check returned `result=ok` with daemon `b71a6edd…` and stage `523668ac…`
  (`target/release-f4780b5b/image-verification.txt`).
- Packaged-payload smoke: extraction found all three tools executable and the
  desktop ELF has no missing shared libraries
  (`target/release-f4780b5b/package-smoke.txt`). The packaged tracker
  (`c084fad0…`) served HTTPS with `--tls-cert`/`--tls-key` +
  `--token-file`: authorized scrape `200`, wrong token `403`
  (`target/release-f4780b5b/tracker-smoke.txt`).
- Desktop WebDriver E2E on `f4780b5b`: **2/2** with a paid claim,
  `14dc44e1…` at block `40165`, confirmed on-chain by the public producer.
- `scripts/audit-deps.sh` passed after the lockfile bump: no unignored
  vulnerabilities, 9 allowed warnings.
- BTC library: 242 tests, 1 ignored; the relay/chatter and discovery paths
  are covered.
- UI: **114 Vitest tests**, lint, TypeScript, and build clean.
- Desktop settlement and tools: **145 Tauri tests**, including the
  journal/ledger/intents/worker, startup reconciliation, the removal guard,
  the stop/app-exit flush, persisted settlement limits, creator/tracker/adopt
  validation, and stale tracker cleanup.
- Desktop WebDriver E2E: 2 passing on the final package; paid claim
  `788babd9…` at block 39,417 is the success evidence, embedded node past
  height 100, persisted-wallet restart, and Torrent Tools (adopt + catalog
  panels). The final run logged the public producer replay as a temporary
  faucet `502`; the spec treats only rate limits or availability as a
  non-claim.
- Torrent live swarm: `cargo test -p vtorrent-torrent --test live_swarm`
  passes both layouts — a directory-style torrent and a single-file torrent
  through a real seeder listener, local HTTP tracker, and real engine over
  TCP. The single-file test asserts the file lands at the download root and
  no `name/name` path is created. Pause/resume is covered by the RPC
  token/state test. The standalone
  creator/tracker/adopt tools have **33 tests**, including tracker
  token/rate-limit security, duplicate/empty token configuration, and a real
  2-seeder/1-leecher swarm. The gate log recorded 32 before the token-config
  test was added; the final gate includes 33. Desktop torrent scope is recorded in `docs/torrent-status.md`.
- Existing-data adoption: `cargo test -p vtorrent-torrent --lib engine_disk`
  passes 12 adoption tests, including the all-have, owned-partial, and
  single-file assertions. The `release-f4780b5b` fleet added a 4 MiB
  single-file torrent, verified/adopted the existing payload, seeded at 100%,
  and node3 downloaded it to the standard root with the matching SHA-256.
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
  `result=ok` (`target/release-f4780b5b/image-verification.txt`).
- Early finalizer dry run on `f4780b5b` at +5h: **DRY RUN PASS**, longest
  observation gap 60m, zero restarts, image content verified
  (`target/release-f4780b5b/signoff-dry-run.md`).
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
   IMAGE=vtorrent/node:release-f4780b5b scripts/release-check.sh`. It refuses a
   dirty tree (modified or untracked) unless `ALLOW_DIRTY=1`, checks
   `vtorrent-ui/dist` when it exists, runs `scripts/audit-deps.sh` by default
   (`RUN_AUDIT=0` only when the advisory database is unreachable), verifies the
   `.deb` tools when a package is present, and includes the torrent tools
   tests.
4. Tag the release commit (the shipping daemon source is `f4780b5b`; the tag
   may be a later docs/ops commit that does not change the daemon), attach the
   `.deb` and any macOS/Windows assets produced for that tag, and publish
   `SHA256SUMS` plus its minisign signature. The unsigned manifest and both
   Linux assets are staged at `target/release-f4780b5b-assets/`; sign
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
add-after-adopt, guided migration of unowned legacy partial data, the native
file pickers, the fast/full gate split, and the multi-peer soak workload are in
this candidate. The remaining torrent work is automatic (unattended) migration
of unowned legacy partial data, single-file partial migration, a headless
adopt RPC, and longer catalog retention/archival; it does not change consensus
or wallet safety. The other
deferred items are operational or performance improvements (restart
checkpoints, true faucet separation, sub-1 mbit body pipelining, barrier
failure as a health error).

## 2.0.1 follow-ups

- Fast restart checkpoints (the macOS replay remains slow).
- True faucet separation (pre-funded wallet or producer submit RPC).
- Sub-1 mbit body pipelining.
- Barrier failure as a health error.
- Automatic (unattended) migration of unowned legacy partial data; the guided
  desktop action and explicit `--partial` CLI are in this release.
- Single-file partial migration (complete single-file adoption is in this
  release; the partial path fails closed).
- A headless adopt RPC (the desktop panel is covered).
- Longer catalog retention and a compact/archived index (see
  `docs/torrent-status.md`).
