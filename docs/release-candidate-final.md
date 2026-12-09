# Final release candidate — v2.0.0

Status: **candidate `fcebc1f` is built, verified on Linux and macOS, and the
168-hour soak is running.** The previous `3671a77` window was retired when the
macOS cross-host test found an eager-fetch self-ban.

## Source and toolchain

| Item | Value |
|---|---|
| Daemon source commit | `fcebc1f` (`fcebc1f6b398bc6547ee2cccbdd9b2bf25e71109`) |
| Toolchain | Rust 1.92.0 (`rust-toolchain.toml`) |
| Workspace lock | tracked at `release/Cargo.lock` |
| Docker bases | pinned by digest in `docker/Dockerfile` |

The P2P sync fixes are `42814bd` (historical relay/proof suppression),
`36b9772` (`getdata` charged to the data budget), `922833b` (ignore tip-block
invs while far behind), `727c979` (serve pruned block bodies from the store),
`3671a77` (backpressure for bulk block responses), and `fcebc1f` (fetch block
bodies in bounded 64-block windows). `6a58e81` gives the public-testnet
producer watchdog a startup grace. Later commits are tests, scripts, soak
records, and docs.

## Artifact

- Image: `vtorrent/node:release-fcebc1f`
- Image digest:
  `sha256:c1d7cedbef355a8a8361edc8b85bf159f8d45444b59ceae7f010880a94d6cab8`
- Daemon:
  `3f41d3c79baf5fdbbec2fa5e77e74fe43d6e23f9154e0d6ee50a0d397f3cb872`
- `btc-state-stage`:
  `094744fa4c44ff67bc04ca9a927d0a3aaf82f980658317ca2c8b5c68e17e3173`
- Linux package: `target/release/bundle/deb/vTorrent_2.0.0_amd64.deb`
  (13.93 MiB, SHA-256
  `40d7e3efe18df9aec310ab4436f31d6aab87c6957bea6a5e46e0f8f2d36cb79c`),
  built from `fcebc1f` with the live `testnet.json`.

## 168-hour soak

**Running on `release-fcebc1f`.** Window start `2026-12-09T08:30:29Z`, window
end `2026-12-16T08:30:29Z`. Fleet `release-fcebc1f` (RPC base `25950`),
evidence at `/tmp/opencode/release-fcebc1f`, Prometheus at
`http://127.0.0.1:23973`. The first observation at `2026-12-09T08:36:16Z`
showed tip agreement at height 7, Prometheus targets `3/3`, all three nodes
BTC-synced at 979,398, no missing samples, zero restarts, and RSS ~155 MiB per
node.

The previous windows were retired, not signed off:

- `release-3671a77` — started `05:22:25Z`, retired at `07:15Z` when the macOS
  test found the eager-fetch self-ban.
- `release-1bf9b3b` — retired at height 109 after 1 h 50 m because the sync
  relay/proof flood fix landed.
- `release-42814bd` — retired at height 38 because the `getdata` budget fix
  landed.

No shipping-daemon change may land after this start; test, docs, script, and UI
changes do not reset the clock.

## Desktop journey

The `3671a77` build passed the full installed-app journey: fresh testnet
wallet, sync from height 1 to the live tip, 100 VTR and 100 test PQ VTR claimed
from the live faucet, and 200 VTR shown on the dashboard.

The `fcebc1f` rebuild created a fresh testnet wallet in an isolated `HOME` and
synced to the live tip (height 5,146 → 5,268) with three peers, confirming the
windowed P2P fix in the embedded node. The faucet buttons were not re-driven in
this run because the Xvfb pointer mapping became unreliable; the claim path is
unchanged from the `3671a77` build where both V and PQ claims passed.

## Cross-host verification

- Linux headless client on `release-fcebc1f`: synced from height 1 to the live
  tip (4,986) with three peers, **zero** `notfound`, **zero** rejected blocks,
  **zero** orphan messages, and **zero** bans.
- Two macOS Docker nodes (Intel Mac, Colima/Apple Virtualization.framework,
  4 vCPU / 8 GB): both synced to the live tip (5,060) with three peers,
  **zero** bans, **zero** `exceeded` messages, and **zero** orphan messages.
  A graceful restart replayed the store and resumed without chain loss.
- The daemon and `btc-state-stage` hashes inside the macOS image match the
  candidate binaries exactly. Docker assigned a different image ID after
  `save`/`load`, so the binary digests are the authoritative content check.

The macOS test is what exposed the eager-fetch self-ban: the client requested
the whole 2,000-header batch from three peers, exceeded its own 5,000-message
/10 s data budget on a slow link, and banned its bootstrap seeds. `fcebc1f`
requests only 64 contiguous blocks per round and leaves the rest for the next
`getheaders` round.

## Public testnet

- Host: `vtr-seed3` (`seed3.vtorrent.org`, `5.161.90.55`); image
  `vtorrent/node:release-fcebc1f` (daemon `3f41d3c…`).
- Seeds: `seed3.vtorrent.org:23526-23528`; faucet:
  `https://seed3.vtorrent.org/api/v1/testnet/faucet`.
- The mainnet seed service on `22526` is untouched.
- Desktop config: `vtorrent-ui/public/testnet.json` (epoch `2026-12-09`,
  reset `2027-01-08`).

## Verification evidence

- Full workspace gate on `3671a77` passed; the full gate on `fcebc1f` also
  passed (`cargo test --workspace --all-features`, `cargo fmt --check`, and
  workspace clippy with `-D warnings`).
- `btc_state_stage`: 28 passed, including real SIGKILL tests and locks.
- `btc_legacy_guard`: 7 passed.
- UI: 94 Vitest tests, lint, TypeScript, and build clean; Playwright 8 passed,
  1 skipped.
- Public testnet host and compose smokes passed, including V+Q claims and a
  mixed 150 VTR send.
- Reproducibility: the earlier `--no-cache` rebuild matched the previous
  daemon/tool digests; repeat on `fcebc1f` at the final tag.

## Remaining gates

- Pass the `fcebc1f` workspace gate, then start and complete the 168-hour soak.
- Run installed-app click-through journeys on Intel macOS and Windows if hosts
  are available.
- Record the mainnet BTC-migration review if a funded legacy wallet will be
  migrated; otherwise keep the review flag unused for v2.0.0.
- Minisign `SHA256SUMS` with the release key; Apple Developer ID/notarization
  and Windows Authenticode certificates.
- Decide whether image-ID reproducibility is required in addition to the
  binary digests.
- Freeze the tree, re-run the full workspace gate, tag, and publish.
