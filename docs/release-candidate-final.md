# Final release candidate — v2.0.0

Status: **candidate `ccb0104` is built, the full workspace gate passed, the
BTC peer blocker is fixed, and the 168-hour soak is running.**

## Source and toolchain

| Item | Value |
|---|---|
| Shipping source commit | `ccb0104` (`ccb010467da4f2c677dd3cb4fb116ffff15ae207`) |
| Toolchain | Rust 1.92.0 (`rust-toolchain.toml`) |
| Workspace lock | tracked at `release/Cargo.lock` |
| Docker bases | pinned by digest in `docker/Dockerfile` |

The P2P/storage/BTC fixes include `42814bd`, `36b9772`, `922833b`, `727c979`,
`3671a77`, `fcebc1f`, `38ff4c4`, `5a0faec`, `cdec5a9`, `dd5cdad`, `d19ab32`
(header-batch reuse), `c3227f2` (store barrier + 500-header batches),
`efe8a63` (unconditional tip polling), `5219dea` (dynamic peer heights),
`612cf5d` (pre-decode duplicate guard + daily log), and `ccb0104` (Bitcoin
`relay=false` + parallel compact-filter peer discovery).

## Artifact

- Image: `vtorrent/node:release-ccb0104`
- Image digest:
  `sha256:37e1d3ba06620058ee675aba6fd0e036a9bf5054f05c3aeea5adfcc0e3436d25`
- Daemon:
  `534816902802c713ee0754d6b563f62b6f91c2de39f1efd145717fcd0906188d`
- `btc-state-stage`:
  `4aec8d4cb04d5eb64b3c5edf2d9e6285e2ac75cb81502242a4833de03a93b79f`
- Linux package: `target/release/bundle/deb/vTorrent_2.0.0_amd64.deb`
  (14.61 MiB, SHA-256
  `d3637d7a405f23e3bf3778c8e2b29b841d695c765ce769951c8466587d74c5f5`),
  built from `ccb0104` with the live `testnet.json`.
- Archived image: `target/release-ccb0104-image.tar` (121 MiB, SHA-256
  `f508c184924c3b248d485908dcc12d6c0645572ca4f3631f0fe7d86151b561d5`).
  The archive is a durability copy; the content contract above remains the
  release identity.

## 168-hour soak

**Running on `release-ccb0104`.** Window start `2026-12-10T08:32:22Z`, window
end `2026-12-17T08:32:22Z`. Fleet `release-ccb0104` (RPC base `25950`),
evidence at `target/release-ccb0104` (persistent), Prometheus at
`http://127.0.0.1:23973`. The first observation at `2026-12-10T08:38:33Z`
showed tip agreement at height 8, Prometheus targets `3/3`, **all three
nodes BTC-synced at 979,525**, no missing samples, zero restarts, and RSS
~130–149 MiB.

The `release-612cf5d` window was retired at `02:17Z` after the BTC handshake
failure. `ccb0104` sets the SPV version `relay=false` and parallelizes
compact-filter discovery; the probe and the fleet both synced. Earlier
`release-5219dea`, `release-efe8a63`, `release-c3227f2`, `release-d19ab32`,
`release-3671a77`, `release-fcebc1f`, `release-1bf9b3b`, and
`release-42814bd` windows were retired as the corresponding fixes landed;
none count.

No shipping-daemon change may land after this start.

Sign off at or after `2026-12-17T08:32:22Z` with the exact window environment:

```bash
SOAK_NAME=release-ccb0104 \
SOAK_RPC_BASE=25950 \
SOAK_API_KEY_FILE=$PWD/target/release-ccb0104-secrets/api-key \
SOAK_EVIDENCE=$PWD/target/release-ccb0104 \
SOAK_WINDOW_START=1796891542 \
SOAK_IMAGE=vtorrent/node:release-ccb0104 \
scripts/soak-finalize.sh
```

The finalizer writes `target/release-ccb0104/signoff.md`, verifies the image
content, checks every observation for findings and gaps, and runs a final
observation. Only after that file passes should the fleet be torn down with
`docker rm -f release-ccb0104-1 release-ccb0104-2 release-ccb0104-3 &&
docker network rm release-ccb0104`. The archived image tar and the evidence
directory stay.

## Desktop journey

The WebDriver E2E (`scripts/desktop-e2e.sh`) passed both journeys on the final
build:

```
Claimed 100 VTR · txid 76c44b25… · block 22217
```

The claim is confirmed on-chain. A second session unlocked the persisted
wallet and reached the dashboard. The app writes a daily rotated
`<app-data>/vtorrent.log.YYYY-MM-DD`. See `docs/desktop-e2e.md`.

## Cross-host verification

- **Bitcoin SPV:** four compact-filter peers found in seconds; 979,522 headers
  synced in ~7 minutes; `synced=true`.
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
  `vtorrent/node:release-ccb0104` (daemon `53481690…`).
- Seeds: `seed3.vtorrent.org:23526-23528`; faucet:
  `https://seed3.vtorrent.org/api/v1/testnet/faucet`.
- The mainnet seed service on `22526` is untouched.
- The faucet mints on the producer seed; a true split needs a producer-side
  submit RPC or a pre-funded faucet wallet. The public route is behind the
  dedicated Caddy container and the watchdog.

## Verification evidence

- Full workspace gate on `ccb0104` passed: tests, `cargo fmt --check`, and
  workspace clippy with `-D warnings`.
- BTC library: 242 tests, 1 ignored; the relay/chatter and discovery paths
  are covered.
- UI: 94 Vitest tests, lint, TypeScript, and build clean.
- Desktop WebDriver E2E: 2 passing; claim at block 22,217 and restart.
- Release tooling: `scripts/verify-release-image.sh`,
  `scripts/soak-finalize.sh` (dry-run validated), `scripts/release-check.sh`.
- Soak gates now catch the ways a window could pass silently: the observer
  fails when a node's BTC header tip is unchanged for three consecutive
  observations; the finalizer fails if **any** hourly block recorded a
  failure finding, not just the final one; and it rejects a gap between
  observations longer than two hours (`SOAK_MAX_GAP_HOURS`).
- `scripts/verify-release-image.sh` with both expected digests returned
  `result=ok` (`target/release-ccb0104/image-verification.txt`).
- `scripts/soak-status.sh` reports BTC height/sync and the observation age and
  failure count, so a dead cron is visible in a manual check.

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

## 2.0.1 follow-ups

- Fast restart checkpoints (the macOS replay remains slow).
- True faucet separation (pre-funded wallet or producer submit RPC).
- Sub-1 mbit body pipelining.
- Barrier failure as a health error.
