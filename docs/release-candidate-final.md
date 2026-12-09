# Final release candidate — v2.0.0

Status: **candidate `efe8a63` is built; the full workspace gate is running and
no 168-hour window is active.** The previous `c3227f2` window was retired for
the stale-handshake-height fix.

## Source and toolchain

| Item | Value |
|---|---|
| Shipping source commit | `efe8a63` (`efe8a634a75840811d66b8dc56d09b372e6e8e25`) |
| Toolchain | Rust 1.92.0 (`rust-toolchain.toml`) |
| Workspace lock | tracked at `release/Cargo.lock` |
| Docker bases | pinned by digest in `docker/Dockerfile` |

The P2P/storage fixes are `42814bd` (historical relay/proof suppression),
`36b9772` (`getdata` charged to the data budget), `922833b` (ignore tip-block
invs while far behind), `727c979` (serve pruned block bodies from the store),
`3671a77` (backpressure for bulk block responses), `fcebc1f` (body windows),
`38ff4c4` (byte-based bulk budget + seed disconnect policy), `5a0faec` (one
window in flight), `cdec5a9` (30 s handshake + desktop log), `dd5cdad` (4× body
cache), `d19ab32` (header-batch reuse), `c3227f2` (store barrier + 500-header
batches), and `efe8a63` (poll headers even when the handshake height is
stale).

## Artifact

- Image: `vtorrent/node:release-efe8a63`
- Image digest:
  `sha256:f697f348a8a1b3a89e1c4d3d200409cea83f2af1bdc105450b746e14c2687436`
- Daemon:
  `50cd03ee98f89fe3327041e7e796c17217bc268601b60b5e74a498290239b785`
- `btc-state-stage`:
  `27701cef7e55450ed4e84998a365f04ce71bd6cec1c7ecba36ccef5034977e05`
- Linux package: `target/release/bundle/deb/vTorrent_2.0.0_amd64.deb`
  (14.50 MiB, SHA-256
  `eb6ba93153e5e1f2879b40117d5a549baef7e14a1a266bffb9b33665a2be8329`),
  built from `efe8a63` with the live `testnet.json`.

## 168-hour soak

**No window is running.** The `release-c3227f2` window started at
`18:19:28Z` and was retired at `18:28:16Z`: the macOS nodes finished a long
sync at 12,500 while the public seeds had advanced to 12,726. The sync ticker
was gated on the height advertised at handshake time (12,350), so it stopped
short and followed only new invs at production rate. `efe8a63` polls
`getheaders` unconditionally on the tip cadence.

Earlier `release-d19ab32`, `release-3671a77`, `release-fcebc1f`,
`release-1bf9b3b`, and `release-42814bd` windows were retired for the same
class of sync/storage fixes. The next window starts on `release-efe8a63` only
after the full workspace gate passes.

## Desktop journey

The `c3227f2` build passed the WebDriver E2E with a live claim at block
12,201. The `efe8a63` rebuild (SHA-256 above) passed it again:

```
Claimed 100 VTR · txid a060c3e1… · block 12943
```

The app writes `<app-data>/vtorrent.log` with node/sync lines. Runner:
`scripts/desktop-e2e.sh`; see `docs/desktop-e2e.md`.

## Cross-host verification

- **Store barrier:** a fast-syncing Linux client reached 6,932, was stopped
  gracefully, and restarted with `Resuming from persisted chain at height
  6933` — the store was at the pre-stop tip, not an old checkpoint.
- **256 kbit client:** reached 9,014 blocks in 600 s with zero bans, zero
  `exceeded`, zero orphan messages, and zero qdisc drops; throughput-bound,
  not stalled.
- **macOS stale-height finding:** the `c3227f2` macOS nodes stopped at 12,500
  while the seeds were at 12,726. `efe8a63` removes the stale-handshake gate;
  two fresh macOS nodes are re-syncing the final image.
- **Content identity:** daemon and `btc-state-stage` hashes inside the macOS
  image match the candidate; image IDs differ across Docker stores, so
  `scripts/verify-release-image.sh` checks content.

## Public testnet

- Host: `vtr-seed3` (`seed3.vtorrent.org`, `5.161.90.55`); image
  `vtorrent/node:release-efe8a63` (daemon `50cd03ee…`).
- Seeds: `seed3.vtorrent.org:23526-23528`; faucet:
  `https://seed3.vtorrent.org/api/v1/testnet/faucet`.
- The mainnet seed service on `22526` is untouched.
- The faucet still mints on the producer seed; a true split needs a
  producer-side submit RPC or a pre-funded faucet wallet. The public route is
  behind the dedicated Caddy container and the watchdog.

## Verification evidence

- Full workspace gate on `c3227f2` passed; the `efe8a63` gate is running.
- Node library: 341 tests, including the persistence barrier and stale-height
  regression tests; clippy is clean.
- UI: 94 Vitest tests, lint, TypeScript, and build clean.
- Desktop WebDriver E2E: 1 passing; live claim at block 12,943.
- Release tooling: `scripts/verify-release-image.sh`, `scripts/soak-finalize.sh`
  (dry-run validated), and the stricter observation script are in place.

## Artifact identity

**Decision: the release identity is the daemon and `btc-state-stage` SHA-256
plus platform and entrypoint; Docker image IDs are informational.**
`scripts/verify-release-image.sh` enforces the content contract.

## Remaining gates

- Pass the `efe8a63` workspace gate, then start and complete the 168-hour
  soak; sign off with `scripts/soak-finalize.sh`.
- Confirm the fresh macOS nodes catch up to the live tip (the stale-height
  regression); run the installed-app journeys on Intel macOS and Windows if
  hosts are available.
- Record the mainnet BTC-migration review if a funded legacy wallet will be
  migrated; otherwise keep the review flag unused for v2.0.0.
- Minisign `SHA256SUMS` with the release key; Apple Developer ID/notarization
  and Windows Authenticode certificates.
- Freeze the tree, re-run the full workspace gate, tag, and publish.
