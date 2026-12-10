# Final release candidate — v2.0.0

Status: **candidate `612cf5d` is built and the full workspace gate passed;
the 168-hour soak is blocked by external Bitcoin peer connectivity.** The
vTorrent fleet is healthy, but all three nodes fail every BTC header handshake
from this host IP. No window is running.

## Source and toolchain

| Item | Value |
|---|---|
| Shipping source commit | `612cf5d` (`612cf5d50f314ec0923cb04077fa9eb8bb990cd4`) |
| Toolchain | Rust 1.92.0 (`rust-toolchain.toml`) |
| Workspace lock | tracked at `release/Cargo.lock` |
| Docker bases | pinned by digest in `docker/Dockerfile` |

The P2P/storage fixes are `42814bd` (historical relay/proof suppression),
`36b9772` (`getdata` charged to the data budget), `922833b` (ignore tip-block
invs while far behind), `727c979` (pruned bodies from the store), `3671a77`
(bulk-response backpressure), `fcebc1f` (body windows), `38ff4c4` (byte-based
bulk budget + seed disconnect policy), `5a0faec` (one window in flight),
`cdec5a9` (30 s handshake + desktop log), `dd5cdad` (4× body cache),
`d19ab32` (header-batch reuse), `c3227f2` (store barrier + 500-header
batches), `efe8a63` (unconditional tip polling), `5219dea` (ratchet peer
heights), and `612cf5d` (drop duplicate header batches before decoding).
The desktop log rotates daily; the WebDriver E2E covers fresh-wallet claim and
persisted-wallet restart.

## Artifact

- Image: `vtorrent/node:release-5219dea`
- Image digest:
  `sha256:577e56ee813b8f87f3586dbd184124fd8015cd2ebe0ceba258724d7f5b3404cb`
- Daemon:
  `d5fc58126a4ab5b9b24d364b23aa63f5278414bd3fa3d52861d493f555e56b90`
- `btc-state-stage`:
  `ec930229c42428fdc2f731fa4e796d8577700fd88c7f1fa0c2e08d67ec4916b7`
- Linux package: `target/release/bundle/deb/vTorrent_2.0.0_amd64.deb`
  (14.50 MiB, SHA-256
  `57d78a08266211b42a82b3c2f4c002d8b3b3b4675ce7686594818da08c61e2a2`),
  built from `5219dea` with the live `testnet.json`.

## 168-hour soak

**Running on `release-5219dea`.** Window start `2026-12-10T00:25:38Z`, window
end `2026-12-17T00:25:38Z`. Fleet `release-5219dea` (RPC base `25950`),
evidence at `/tmp/opencode/release-5219dea`, Prometheus at
`http://127.0.0.1:23973`. The first observation at `2026-12-10T00:31:27Z`
showed tip agreement at height 7, Prometheus targets `3/3`, all three nodes
BTC-synced at 979,487, no missing samples, zero restarts, and RSS ~138–145
MiB.

The `release-efe8a63` window was retired at `23:23:15Z` for the dynamic
peer-height change. Earlier `release-c3227f2`, `release-d19ab32`,
`release-3671a77`, `release-fcebc1f`, `release-1bf9b3b`, and
`release-42814bd` windows were retired for the same class of fixes.

No shipping-daemon change may land after this start.

## Desktop journey

The WebDriver E2E (`scripts/desktop-e2e.sh`) created a fresh testnet wallet
and claimed through the real faucet button on the final build:

```
Claimed 100 VTR · txid f019ca78… · block 16547
```

The claim is confirmed on-chain. The app writes
`<app-data>/vtorrent.log` with node/sync lines. See `docs/desktop-e2e.md`.

## Cross-host verification

- **Dynamic peer heights:** a fresh Linux `5219dea` client synced from zero to
  16,520 in under three minutes with three peers, zero bans, zero `exceeded`,
  and zero orphan messages. The peer list ratcheted the sender height forward
  (16,321 observed at the query point) instead of freezing at the handshake.
- **Store barrier:** a fast-syncing Linux client reached 6,932, was stopped
  gracefully, and restarted with `Resuming from persisted chain at height
  6933` — the store was at the pre-stop tip.
- **256 kbit client:** reached 9,014 blocks in 600 s with zero bans,
  zero `exceeded`, zero orphan messages, and zero qdisc drops; throughput-
  bound, not stalled.
- **macOS stale-height fix:** two `efe8a63` nodes passed the handshake height
  and finished at 13,639 against a live seed tip of 13,640, both
  `syncing=false`. The `5219dea` macOS nodes are replaying the 13,639-block
  store on the Mac VM (startup replay is the known 2.0.1 checkpoint item).
- **Content identity:** daemon and `btc-state-stage` hashes inside the macOS
  image match; image IDs differ across Docker stores, so
  `scripts/verify-release-image.sh` checks content.

## Public testnet

- Host: `vtr-seed3` (`seed3.vtorrent.org`, `5.161.90.55`); image
  `vtorrent/node:release-5219dea` (daemon `d5fc5812…`).
- Seeds: `seed3.vtorrent.org:23526-23528`; faucet:
  `https://seed3.vtorrent.org/api/v1/testnet/faucet`.
- The mainnet seed service on `22526` is untouched.
- The faucet mints on the producer seed; a true split needs a producer-side
  submit RPC or a pre-funded faucet wallet. The public route is behind the
  dedicated Caddy container and the watchdog.

## Verification evidence

- Full workspace gate on `5219dea` passed: tests, `cargo fmt --check`, and
  workspace clippy with `-D warnings`.
- Node library: 341 tests, including barrier, stale-height, and peer-height
  regression tests; P2P 93 tests.
- UI: 94 Vitest tests, lint, TypeScript, and build clean.
- Desktop WebDriver E2E: 1 passing; live claim at block 16,547.
- `scripts/release-check.sh` runs the gate, frontend, optional E2E, image
  content, and artifact hashes in one command.

## Artifact identity

**Decision: the release identity is the daemon and `btc-state-stage` SHA-256
plus platform and entrypoint; Docker image IDs are informational.**
`scripts/verify-release-image.sh` enforces the content contract.

## Remaining gates

- Complete the 168-hour soak; sign off with `scripts/soak-finalize.sh`.
- Let the macOS `5219dea` store replay finish and confirm the tip; run the
  installed-app journeys on Intel macOS and Windows if hosts are available.
- Record the mainnet BTC-migration review if a funded legacy wallet will be
  migrated; otherwise keep the review flag unused for v2.0.0.
- Minisign `SHA256SUMS` with the release key; Apple Developer ID/notarization
  and Windows Authenticode certificates.
- Freeze the tree, re-run the full workspace gate, tag, and publish.

## 2.0.1 follow-ups

- Fast restart checkpoints (the macOS 13,639-block replay is slow).
- True faucet separation (pre-funded wallet or producer submit RPC).
- Sub-1 mbit body pipelining.
- Barrier failure becomes a health error instead of a warning.
