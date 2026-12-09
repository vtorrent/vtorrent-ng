# Final release candidate — v2.0.0

Status: **candidate `d19ab32` is built, verified on Linux and macOS, and the
168-hour soak is running.** The full workspace gate passed.

## Source and toolchain

| Item | Value |
|---|---|
| Shipping source commit | `d19ab32` (`d19ab3278059e5974ca3bbd69e935bdcb1009b21`) |
| Docs/test HEAD at soak start | `7cf419a` (`7cf419a8a2aab8c46761762bc078a98ae8bb0faa`) |
| Toolchain | Rust 1.92.0 (`rust-toolchain.toml`) |
| Workspace lock | tracked at `release/Cargo.lock` |
| Docker bases | pinned by digest in `docker/Dockerfile` |

The P2P sync fixes are `42814bd` (historical relay/proof suppression),
`36b9772` (`getdata` charged to the data budget), `922833b` (ignore tip-block
invs while far behind), `727c979` (serve pruned block bodies from the store),
`3671a77` (backpressure for bulk block responses), `fcebc1f` (fetch bodies in
64-block windows), `38ff4c4` (byte-based bulk budget + seed disconnect policy),
`5a0faec` (one sync window in flight), `cdec5a9` (30 s handshake tolerance +
desktop log file), `dd5cdad` (4× event-buffer body cache), and `d19ab32`
(reuse the received header batch across body windows).

## Artifact

- Image: `vtorrent/node:release-d19ab32`
- Image digest:
  `sha256:a1ddb5772f0af43e8902f52bc5b7da428fb9c0b9bd5efef63e12f04879eb8dfb`
- Daemon:
  `c84f485403edca231d8aac38a283373de72fc70bed92bbd54f4983fc8680848f`
- `btc-state-stage`:
  `315388ad440c3d40ac65a14e36dfdafddcf31c4ddfa6a0c7d22af912260e4874`
- Linux package: `target/release/bundle/deb/vTorrent_2.0.0_amd64.deb`
  (14.49 MiB, SHA-256
  `727f50f11257061952ef27a3d80cbc6bf94469b67135dea295dbd0ab465440c7`),
  built from `d19ab32` with the live `testnet.json`.

## 168-hour soak

**Running on `release-d19ab32`.** Window start `2026-12-09T11:30:44Z`, window
end `2026-12-16T11:30:44Z`. Fleet `release-d19ab32` (RPC base `25950`),
evidence at `/tmp/opencode/release-d19ab32`, Prometheus at
`http://127.0.0.1:23973`.

The first observation at `2026-12-09T11:36:40Z` showed tip agreement at height
7, Prometheus targets `3/3`, no missing samples, and zero restarts. Nodes 1
and 2 initially failed their first BTC header peers and synced after the
5-minute retry; by `11:41Z` all three were BTC-synced at height 979,414.

Previous windows were retired, not signed off:

- `release-3671a77` — started `05:22:25Z`, retired at `07:15Z` when the macOS
  eager-fetch self-ban was found.
- `release-1bf9b3b` — retired at height 109 after 1 h 50 m for the sync
  relay/proof flood fix.
- `release-42814bd` — retired at height 38 for the `getdata` budget fix.
- `release-fcebc1f` — started `08:30:29Z`, retired when the bulk byte budget,
  seed policy, single-window, header-reuse, cache, and logging fixes landed.

No shipping-daemon change may land after this start; test, docs, script, and UI
changes do not reset the clock.

## Desktop journey

The `3671a77` build passed the full installed-app journey: fresh testnet
wallet, sync from height 1 to the live tip, 100 VTR and 100 test PQ VTR claimed
from the live faucet, and 200 VTR shown on the dashboard.

The `d19ab32` rebuild (SHA-256 above) created a fresh testnet wallet in an
isolated `HOME`, synced to the live tip (7,430) with three peers, and wrote
`<app-data>/vtorrent.log` with node/sync lines. The Xvfb pointer mapping was
unreliable again for the main-content faucet button, so the claim buttons were
not re-driven; the claim path is unchanged from `3671a77` where both claims
passed. The new log file is the durable diagnostic from this run.

## Cross-host verification

- Linux headless client on `release-d19ab32`: synced from height 1 to the live
  tip (7,252) with three peers, zero bans, zero `exceeded`, zero orphan
  messages.
- Throttled client (`scripts/slow-client-sync-test.sh`, 1 mbit veth): synced
  to 7,333 in 227 s, zero bans, zero `exceeded`, 20 out-of-order orphan
  messages, no failure.
- Two macOS Docker nodes (Intel, Colima/vz): both synced to the live tip
  (7,474) with three peers, zero bans, zero `exceeded`, zero orphans.
- The daemon and `btc-state-stage` hashes inside the macOS image match the
  candidate binaries exactly; the image ID differs across Docker stores, so
  `scripts/verify-release-image.sh` checks content instead.

## Public testnet

- Host: `vtr-seed3` (`seed3.vtorrent.org`, `5.161.90.55`); image
  `vtorrent/node:release-d19ab32` (daemon `c84f485…`).
- Seeds: `seed3.vtorrent.org:23526-23528`; faucet:
  `https://seed3.vtorrent.org/api/v1/testnet/faucet`.
- The mainnet seed service on `22526` is untouched.
- Desktop config: `vtorrent-ui/public/testnet.json` (epoch `2026-12-09`,
  reset `2027-01-08`).

## Verification evidence

- Full workspace gate on `d19ab32`: `cargo test --workspace --all-features`
  passed; `cargo fmt --all -- --check` passed; workspace clippy with
  `-D warnings` passed.
- Node library: 339 tests; the new P2P tests cover the byte/message budgets,
  seed disconnect policy, one-window rule, pending-header reuse, detached
  batches, and pruned-body serving.
- `btc_state_stage`: 28 passed, including real SIGKILL tests and locks.
- `btc_legacy_guard`: 7 passed.
- UI: 94 Vitest tests, lint, TypeScript, and build clean; Playwright 8 passed,
  1 skipped.
- Public testnet host and compose smokes passed, including V+Q claims and a
  mixed 150 VTR send.
- Release tooling: `scripts/verify-release-image.sh` passes for the candidate;
  `scripts/soak-finalize.sh` and the stricter observation script are in place.

## Remaining gates

- Complete the 168-hour soak; sign off with `scripts/soak-finalize.sh`.
- Run installed-app click-through journeys on Intel macOS and Windows if hosts
  are available.
- Record the mainnet BTC-migration review if a funded legacy wallet will be
  migrated; otherwise keep the review flag unused for v2.0.0.
- Minisign `SHA256SUMS` with the release key; Apple Developer ID/notarization
  and Windows Authenticode certificates.
- Decide whether image-ID reproducibility is required in addition to the
  binary digests.
- Freeze the tree, re-run the full workspace gate, tag, and publish.
