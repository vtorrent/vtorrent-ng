# Final release candidate — v2.0.0

Status: **candidate `c3227f2` is built, the full workspace gate passed, and
the 168-hour soak is running.** The previous `d19ab32` window was retired for
the store-backpressure and header-batch changes.

## Source and toolchain

| Item | Value |
|---|---|
| Shipping source commit | `c3227f2` (`c3227f28d5661a61f222054d0891e5723ccfb2be`) |
| Toolchain | Rust 1.92.0 (`rust-toolchain.toml`) |
| Workspace lock | tracked at `release/Cargo.lock` |
| Docker bases | pinned by digest in `docker/Dockerfile` |

The P2P/storage fixes are `42814bd` (historical relay/proof suppression),
`36b9772` (`getdata` charged to the data budget), `922833b` (ignore tip-block
invs while far behind), `727c979` (serve pruned block bodies from the store),
`3671a77` (backpressure for bulk block responses), `fcebc1f` (body windows),
`38ff4c4` (byte-based bulk budget + seed disconnect policy), `5a0faec` (one
window in flight), `cdec5a9` (30 s handshake + desktop log), `dd5cdad` (4× body
cache), `d19ab32` (header-batch reuse), and `c3227f2` (store persistence
barrier + 500-header batches).

## Artifact

- Image: `vtorrent/node:release-c3227f2`
- Image digest:
  `sha256:cf9173078f755e5447127187391ddfcef4befa3eeebc8dd8963e21a30395eaa4`
- Daemon:
  `20c51a7be6ceee9c9d7a21239d29992b81d6f8eb2970d3d4ba195fbacb81d4da`
- `btc-state-stage`:
  `27701cef7e55450ed4e84998a365f04ce71bd6cec1c7ecba36ccef5034977e05`
- Linux package: `target/release/bundle/deb/vTorrent_2.0.0_amd64.deb`
  (14.50 MiB, SHA-256
  `3c105bed636b90d66c2a39f621f6c2e5c0012d4287dff8bf319dc2d7dfab3d91`),
  built from `c3227f2` with the live `testnet.json`.

## 168-hour soak

**Running on `release-c3227f2`.** Window start `2026-12-09T18:19:28Z`, window
end `2026-12-16T18:19:28Z`. Fleet `release-c3227f2` (RPC base `25950`),
evidence at `/tmp/opencode/release-c3227f2`, Prometheus at
`http://127.0.0.1:23973`. The first observation at `2026-12-09T18:25:29Z`
showed tip agreement at height 7, Prometheus targets `3/3`, all three nodes
BTC-synced at 979,455, no missing samples, and zero restarts.

The `release-d19ab32` window was retired at `2026-12-09T16:56:16Z` when the
persistence-barrier and 500-header changes landed; earlier `release-3671a77`,
`release-fcebc1f`, `release-1bf9b3b`, and `release-42814bd` windows were
retired for the same class of sync/storage fixes.

No shipping-daemon change may land after this start.

## Desktop journey

The `d19ab32` build passed the full installed-app journey and the WebDriver
E2E. The `c3227f2` rebuild (SHA-256 above) passed the WebDriver E2E again:
fresh testnet wallet, dashboard testnet card, real **Get test VTR** click, and

```
Claimed 100 VTR · txid b59df86a… · block 12201
```

The claim is confirmed on-chain. The app writes
`<app-data>/vtorrent.log` with node/sync lines. Runner:
`scripts/desktop-e2e.sh`; see `docs/desktop-e2e.md`.

## Cross-host verification

- **Store barrier:** a fast-syncing Linux client reached 6,932, was stopped
  gracefully, and restarted with `Resuming from persisted chain at height
  6933` — the store was at the pre-stop tip, not an old checkpoint.
- **256 kbit client:** reached 9,014 blocks in 600 s with zero bans, zero
  `exceeded`, zero orphan messages, and zero qdisc drops. The 600 s timeout was
  throughput-bound (the chain was ~12,000); the default test timeout is 900 s.
- **Normal Linux client:** the `d19ab32` image synced to the live tip with
  zero bans/exceeded/orphans; the `c3227f2` change is the same path plus the
  persistence barrier.
- **macOS Docker nodes:** two Intel/Colima nodes ran `release-c3227f2` from
  fresh volumes and reached the live tip (12,351/12,361) with three peers,
  zero bans, zero `exceeded`, and 134 out-of-order orphan messages (all
  resolved).
- **Content identity:** the daemon and `btc-state-stage` hashes inside the
  macOS image match the candidate; image IDs differ across Docker stores, so
  `scripts/verify-release-image.sh` checks content.

## Public testnet

- Host: `vtr-seed3` (`seed3.vtorrent.org`, `5.161.90.55`); image
  `vtorrent/node:release-c3227f2` (daemon `20c51a7…`).
- Seeds: `seed3.vtorrent.org:23526-23528`; faucet:
  `https://seed3.vtorrent.org/api/v1/testnet/faucet`.
- The mainnet seed service on `22526` is untouched.
- The faucet still mints on the producer seed; a true split needs a
  producer-side submit RPC or a pre-funded faucet wallet. The public route is
  behind the dedicated Caddy container and the watchdog.

## Verification evidence

- Full workspace gate on `c3227f2` passed: tests, `cargo fmt --check`, and
  workspace clippy with `-D warnings`.
- Node library: 340 tests, including the new persistence-barrier wait/mark
  test; clippy is clean.
- UI: 94 Vitest tests, lint, TypeScript, and build clean.
- Desktop WebDriver E2E: 1 passing; live claim at block 12,201.
- Release tooling: `scripts/verify-release-image.sh`, `scripts/soak-finalize.sh`
  (dry-run validated), and the stricter observation script are in place.

## Artifact identity

**Decision: the release identity is the daemon and `btc-state-stage` SHA-256
plus platform and entrypoint; Docker image IDs are informational.** Docker
stores rewrite image IDs on `save`/`load`; the binary digests match.
`scripts/verify-release-image.sh` enforces the content contract.

## Remaining gates

- Complete the 168-hour soak; sign off with `scripts/soak-finalize.sh`.
- The macOS Docker nodes already reached the `c3227f2` tip; run the
  installed-app journeys on Intel macOS and Windows if hosts are available.
- Record the mainnet BTC-migration review if a funded legacy wallet will be
  migrated; otherwise keep the review flag unused for v2.0.0.
- Minisign `SHA256SUMS` with the release key; Apple Developer ID/notarization
  and Windows Authenticode certificates.
- Freeze the tree, re-run the full workspace gate, tag, and publish.
