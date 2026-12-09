# Final release candidate — v2.0.0

Status: **candidate built and installed-app verified; the 168-hour soak starts
on `release-3671a77` after the final workspace gate.** The desktop sync blocker
is fixed and the Linux join journey passes.

## Source and toolchain

| Item | Value |
|---|---|
| Daemon source commit | `3671a77` (`3671a7701614ea697de400c4507bdccfa5a34933`) |
| Toolchain | Rust 1.92.0 (`rust-toolchain.toml`) |
| Workspace lock | tracked at `release/Cargo.lock` |
| Docker bases | pinned by digest in `docker/Dockerfile` |

The P2P sync fixes are `42814bd` (historical relay/proof suppression),
`36b9772` (`getdata` charged to the data budget), `922833b` (ignore tip-block
invs while far behind), `727c979` (serve pruned block bodies from the store),
and `3671a77` (backpressure for bulk block responses). `6a58e81` gives the
public-testnet producer watchdog a startup grace. Later commits are tests,
scripts, soak records, and docs.

## Artifact

- Image: `vtorrent/node:release-3671a77`
- Image digest:
  `sha256:247b5f0366edbff50587cb2528b52c29d8ff2f22eb971c2890c9b5db40395d9c`
- Daemon:
  `66c3cff1f320ccd1ce550bbd1c9af3edcb3fa1573f32e97b0bfbda4ea59d0845`
- `btc-state-stage`:
  `094744fa4c44ff67bc04ca9a927d0a3aaf82f980658317ca2c8b5c68e17e3173`

## 168-hour soak

**Running on `release-3671a77`.** Window start `2026-12-09T05:22:25Z`, window
end `2026-12-16T05:22:25Z`. Fleet `release-3671a77` (RPC base `25950`),
evidence at `/tmp/opencode/release-3671a77`, Prometheus at
`http://127.0.0.1:23973`. The first observation at `2026-12-09T05:29:07Z`
showed tip agreement at height 8, Prometheus targets `3/3`, no missing
samples, and zero restarts.

The previous windows were retired, not signed off:

- `release-1bf9b3b` — retired at height 109 after 1 h 50 m because the sync
  relay/proof flood fix landed.
- `release-42814bd` — retired at height 38 because the `getdata` budget fix
  landed.

No shipping-daemon change may land after this start; test, docs, script, and UI
changes do not reset the clock.

## Desktop journey

The Linux `.deb` (13.93 MiB, SHA-256
`7e97f9c22c1e5d3d1667b09187b4f8c76601085a556c7002020264647ddfe647`), built
from `3671a77` with the live `testnet.json`, passed the installed-app journey:

- created a testnet wallet in a fresh isolated `HOME`;
- synced from height 1 to the live tip over three seeds (heights 526 → 2,034 →
  2,966, `Fully synced`);
- claimed 100 VTR for `VSyfq9CHmNkgTtCwYC6Ee9A3DRZA3TsCik`, txid
  `c9f78b6edb2cfd32b4789f85afc882d8755d1a0fa4f0c75bff998b2e595de9e2`,
  block 3,008;
- claimed 100 test PQ VTR for `QXjnekeFG1gDxGdHxzm8kVXJcf55V9dfkL`, txid
  `a96a605ae093bab691c3bba03552f64a777a37afee11e241ee1fbdf100437943`,
  block 3,014;
- dashboard showed 200 VTR at height 3,016 with three peers.

Full record: `docs/2026-12-09-linux-desktop-journey.md`.

The previous candidate stalled at height 1 because the seeds answered
`notfound` for pruned block bodies (`727c979`) and every large block response
was truncated at the 64-message writer queue (`3671a77`). A headless client on
`release-3671a77` independently synced from height 1 to the live tip 2,857 in
about 60 s with zero `notfound` and zero rejected blocks.

## Public testnet

- Host: `vtr-seed3` (`seed3.vtorrent.org`, `5.161.90.55`); image
  `vtorrent/node:release-3671a77` (daemon `66c3cff…`).
- Seeds: `seed3.vtorrent.org:23526-23528`; faucet:
  `https://seed3.vtorrent.org/api/v1/testnet/faucet`.
- The mainnet seed service on `22526` is untouched.
- Desktop config: `vtorrent-ui/public/testnet.json` (epoch `2026-12-09`,
  reset `2027-01-08`).

## Verification evidence

- Linux package: `target/release/bundle/deb/vTorrent_2.0.0_amd64.deb`
  (13.93 MiB, SHA-256
  `7e97f9c22c1e5d3d1667b09187b4f8c76601085a556c7002020264647ddfe647`),
  built from `3671a77` with the live `testnet.json`; the installed-app journey
  above renders, creates, syncs, and claims.
- Headless client on `release-3671a77` synced to the live tip with the fixed
  daemon; no `notfound` responses, no rejected blocks.
- `btc_state_stage`: 28 passed, including real SIGKILL tests and locks.
- `btc_legacy_guard`: 7 passed.
- Full workspace gate on `3671a77`: `cargo test --workspace --all-features`
  passed, `cargo fmt --all -- --check` passed, and workspace clippy passed with
  `-D warnings`.
- Node and P2P regression tests for the two sync fixes pass.
- UI: 94 Vitest tests, lint, TypeScript, and build clean; Playwright 8 passed,
  1 skipped.
- Public testnet host and compose smokes passed, including V+Q claims and a
  mixed 150 VTR send.
- Reproducibility: the earlier `--no-cache` rebuild matched the previous
  daemon/tool digests; repeat on `3671a77` at the final tag.

## Remaining gates

- Start and complete the 168-hour soak on `release-3671a77`.
- Run installed-app click-through journeys on Intel macOS and Windows if hosts
  are available.
- Record the mainnet BTC-migration review if a funded legacy wallet will be
  migrated; otherwise keep the review flag unused for v2.0.0.
- Minisign `SHA256SUMS` with the release key; Apple Developer ID/notarization
  and Windows Authenticode certificates.
- Decide whether image-ID reproducibility is required in addition to the
  binary digests.
- Freeze the tree, re-run the full workspace gate, tag, and publish.
