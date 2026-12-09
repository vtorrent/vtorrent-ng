# Final release candidate — v2.0.0

Status: candidate; not tagged or published. The 168-hour soak is running.

## Source and toolchain

| Item | Value |
|---|---|
| Daemon source commit | `1bf9b3b` (`1bf9b3ba7ff9838f3f51aa4510e85e23839c29d4`) |
| Toolchain | Rust 1.92.0 (`rust-toolchain.toml`) |
| Workspace lock | tracked at `release/Cargo.lock` |
| Docker bases | pinned by digest in `docker/Dockerfile` |

Commits after `1bf9b3b` are tests, scripts, soak records, and docs; they do not
change the daemon or the shipped migration tool.

## Artifact

- Image: `vtorrent/node:release-1bf9b3b`
- Image digest:
  `sha256:8d2328c29d11e0e432808335f8af85fe727e279adaddcc654f5a1057e4189934`
- Daemon:
  `6329d6b5749c2652d9416aa86fd89a9e322801e7a4387448312ee967f51816ec`
- `btc-state-stage`:
  `fc54c01dacdaa65398b1142b2bf452d8db455a9cb68ce03a0b2cf8346c1da49e`

The daemon digest is identical to `release-734618e`; the later change was the
`--confirm-mainnet-review` migration assertion in `btc-state-stage` only.

## 168-hour soak

- Fleet: `release-1bf9b3b`
- Window: `2026-12-09T01:04:40Z` → `2026-12-16T01:04:40Z`
- Three isolated nodes (`--regtest --testnet --regtest-fast-stake --isolated
  --no-dht`); node1 faucet/seed, node2/node3 staking.
- BTC mainnet SPV on all three; all reached 979,353 headers and `synced: true`.
- Prometheus `127.0.0.1:25973`, 3/3 targets.
- Evidence: `target/soak-release-1bf9b3b/`; secrets:
  `target/release-1bf9b3b-secrets/`.
- Observation cron every 6 hours, watchdog hourly; the first observation at
  `2026-12-09T01:17:15Z` passed with 3/3 tip agreement, 0 restarts, and full
  scrape coverage.

## Public testnet

- Host: `vtr-seed3` (`seed3.vtorrent.org`, `5.161.90.55`); image
  `vtorrent/node:testnet-41516db` (daemon `6329d6b…`).
- Seeds: `seed3.vtorrent.org:23526-23528`; faucet:
  `https://seed3.vtorrent.org/api/v1/testnet/faucet`.
- The mainnet seed service on `22526` is untouched.
- Desktop config: `vtorrent-ui/public/testnet.json` (epoch `2026-12-09`,
  reset `2027-01-08`).

## Verification evidence

- Linux package: `target/release/bundle/deb/vTorrent_2.0.0_amd64.deb`
  (13.92 MiB, SHA-256
  `93403f745595ef6ab04308908b41d790b9f8abe67d9177a0ae778932b3c7de75`),
  built from the final source with the live `testnet.json`. The bundled binary
  launched under Xvfb with an isolated `HOME`/XDG data directory and rendered
  the full welcome screen; no wallet data was touched.
- `btc_state_stage`: 28 passed, including real SIGKILL tests at every
  stage/archive/promote publication step and lock contention.
- `btc_legacy_guard`: 7 passed.
- Full gate: `cargo test --workspace --all-features` passed with zero failures.
- Workspace `cargo clippy --workspace --all-targets --all-features -D warnings`
  and `cargo fmt --check`: clean.
- UI: `pnpm test` 94 passed, `pnpm lint`, `pnpm exec tsc --noEmit`, and
  `pnpm build` clean.
- Playwright: 8 passed, 1 skipped (`cold-stake.spec.ts` needs live app IPC).
- Public testnet host and compose smokes passed, including V+Q faucet claims
  and a mixed 150 VTR send.
- Reproducibility: a `--no-cache` rebuild from `1bf9b3b`
  (`vtorrent/node:release-1bf9b3b-repro`, image
  `sha256:895939e362188648007947cb2cb6f8e24efedcb2bdb076504eb9528b8309bf95`)
  produced the **identical** daemon `6329d6b…` and `btc-state-stage`
  `fc54c01…` binaries. The image ID differs from the soak image
  (`sha256:8d2328c…`) because the final layers carry build/apt timestamps. The
  daemon and tool digests are the reproducible artifacts and the soak basis; no
  daemon content differs.

## Remaining gates

- Run installed-app click-through journeys on the final tag: Linux
  create/join/faucet/send first, then Intel macOS and Windows if hosts are
  available. The Linux welcome screen has launched and rendered; Windows has
  never been exercised.
- Record the mainnet BTC-migration review if a funded legacy wallet will be
  migrated; otherwise keep the explicit review flag unused for v2.0.0.
- Minisign `SHA256SUMS` with the release key; Apple Developer ID/notarization
  and Windows Authenticode certificates.
- Decide whether image-ID reproducibility is required in addition to the
  binary digests; the current `--no-cache` rebuild is binary-identical only.
- Freeze the tree, re-run the full workspace gate, tag, and publish the release.
