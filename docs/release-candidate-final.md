# Final release candidate — v2.0.0

Status: **blocked by the desktop testnet sync stall.** The candidate is built,
but no 168-hour window is running and the desktop join journey is not complete.

## Source and toolchain

| Item | Value |
|---|---|
| Daemon source commit | `922833b` (`922833b85318dd12792417a18e38392953aa3134`) |
| Toolchain | Rust 1.92.0 (`rust-toolchain.toml`) |
| Workspace lock | tracked at `release/Cargo.lock` |
| Docker bases | pinned by digest in `docker/Dockerfile` |

The P2P sync fixes are in `42814bd` (historical relay/proof suppression),
`36b9772` (`getdata` charged to the data budget), and `922833b` (ignore
tip-block invs while far behind). Later commits are tests, scripts, soak
records, and docs.

## Artifact

- Image: `vtorrent/node:release-922833b`
- Image digest:
  `sha256:44b3bb453a90ddb82ba060b529d4d1ed2452b65aa6ff7b67bae9fdc2136854ea`
- Daemon:
  `840904d12467712e33ce0ff67e0e65f3f2922571f2e0761315372c7bcb92ab20`
- `btc-state-stage`:
  `fc54c01dacdaa65398b1142b2bf452d8db455a9cb68ce03a0b2cf8346c1da49e`

## 168-hour soak

**No window is running.** The previous windows were retired, not signed off:

- `release-1bf9b3b` — retired at height 109 after 1 h 50 m because the sync
  relay/proof flood fix landed.
- `release-42814bd` — retired at height 38 because the `getdata` budget fix
  landed.

The soak must restart on `release-922833b` only after the desktop sync blocker
is fixed and the installed-app journey completes.

## Desktop blocker

On the final app, the Linux bundle launches, creates the testnet wallet, and
claims 100 VTR from the live faucet. The embedded node connects to all three
seeds but stalls at height 1 with queued P2P data; the seeds no longer ban it,
but the app does not advance. A fresh headless daemon on `922833b` reproduces
the stall: it receives `Block parent unknown` for a parent chain that is not
the active block 1/2. The tip-block-inv skip did not resolve it. This must be
diagnosed before the soak.

## Public testnet

- Host: `vtr-seed3` (`seed3.vtorrent.org`, `5.161.90.55`); image
  `vtorrent/node:release-922833b` (daemon `840904d…`).
- Seeds: `seed3.vtorrent.org:23526-23528`; faucet:
  `https://seed3.vtorrent.org/api/v1/testnet/faucet`.
- The mainnet seed service on `22526` is untouched.
- Desktop config: `vtorrent-ui/public/testnet.json` (epoch `2026-12-09`,
  reset `2027-01-08`).

## Verification evidence

- Linux package: `target/release/bundle/deb/vTorrent_2.0.0_amd64.deb`
  (13.92 MiB, SHA-256
  `b52711201d22c409c3ee1bef61afc2ae535577d870e23c8b2645d6599ca6299e`),
  built from `36b9772` with the live `testnet.json` (the `922833b` inv-skip
  change is daemon-only and not in this desktop build). The welcome screen
  renders under Xvfb; wallet creation and the faucet claim work; the node sync
  stalls as above.
- `btc_state_stage`: 28 passed, including real SIGKILL tests and locks.
- `btc_legacy_guard`: 7 passed.
- Full workspace gate passed before the two P2P fixes; the node touched by the
  fixes passed its 331-test library suite and clippy. Re-run the full gate after
  the sync fix.
- UI: 94 Vitest tests, lint, TypeScript, and build clean; Playwright 8 passed,
  1 skipped.
- Public testnet host and compose smokes passed, including V+Q claims and a
  mixed 150 VTR send.
- Reproducibility: the earlier `--no-cache` rebuild matched the previous
  daemon/tool digests; repeat on `922833b` at the final tag.

## Remaining gates

- Fix the desktop node sync stall and re-run the installed-app journey.
- Start and complete the 168-hour soak on the final image.
- Run installed-app click-through journeys (Linux first, then Intel macOS and
  Windows if hosts are available).
- Record the mainnet BTC-migration review if a funded legacy wallet will be
  migrated; otherwise keep the review flag unused for v2.0.0.
- Minisign `SHA256SUMS` with the release key; Apple Developer ID/notarization
  and Windows Authenticode certificates.
- Decide whether image-ID reproducibility is required in addition to the
  binary digests.
- Freeze the tree, re-run the full workspace gate, tag, and publish.
