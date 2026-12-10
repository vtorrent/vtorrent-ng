# Final release candidate — v2.0.0

Status: **candidate `ccb0104` is built and the BTC peer blocker is fixed; the
full workspace gate is running and the 168-hour soak starts after it.** No
window is currently active.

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

## 168-hour soak

**No window is running.** The `release-612cf5d` window was retired at
`02:17Z` after all three nodes failed every BTC header handshake for an hour.
The vTorrent fleet was healthy; the failure was the SPV client advertising
`relay=true`, which let peers flood transaction invs and consume the 10 s
header deadline.

`ccb0104` sets `relay=false` and parallelizes compact-filter peer discovery.
A fresh probe then found four filter peers immediately and synced
**979,522 headers in about seven minutes** with `synced=true`. The
`612cf5d`, `5219dea`, `efe8a63`, `c3227f2`, `d19ab32`, `3671a77`,
`fcebc1f`, `1bf9b3b`, and `42814bd` windows were retired as the
corresponding fixes landed; none count.

The next window starts on `release-ccb0104` after the full workspace gate.
No shipping-daemon change may land after that start.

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

- Full workspace gate on `612cf5d` passed; the `ccb0104` gate is running.
- BTC library: 242 tests, 1 ignored; the relay/chatter and discovery paths
  are covered.
- UI: 94 Vitest tests, lint, TypeScript, and build clean.
- Desktop WebDriver E2E: 2 passing; claim at block 22,217 and restart.
- Release tooling: `scripts/verify-release-image.sh`,
  `scripts/soak-finalize.sh` (dry-run validated), `scripts/release-check.sh`.

## Artifact identity

**Decision: the release identity is the daemon and `btc-state-stage` SHA-256
plus platform and entrypoint; Docker image IDs are informational.**
`scripts/verify-release-image.sh` enforces the content contract.

## Remaining gates

- Pass the `ccb0104` workspace gate, then start and complete the 168-hour
  soak; sign off with `scripts/soak-finalize.sh`.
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
