# AGENTS.md

Guidance for AI agents and contributors working on the vTorrent-NG codebase.

## Project Overview

vTorrent-NG is a ground-up Rust rewrite of the vTorrent (VTR) cryptocurrency client — a
Proof-of-Stake blockchain that integrates BitTorrent incentives, a built-in atomic-swap DEX,
and legacy wallet recovery. Desktop UI is React + TypeScript + Tailwind, packaged with Tauri 2.

## Repository Layout

This is a Cargo workspace with 21 crates, a frontend, and standalone torrent
tools outside the workspace:

| Crate | Purpose |
|---|---|
| `vtorrent-core` | Crypto primitives, address encoding, network constants |
| `vtorrent-chat` | Encrypted P2P chat core (Noise IK, contacts, threads, magnets, store v3) |
| `vtorrent-chat-runtime` | Shared headless chat worker for desktop Tauri and daemon/RPC hosts |
| `vtorrent-pq` | Post-quantum (ML-DSA) signature and address primitives |
| `vtorrent-wallet` | Wallet management, key storage, TOTP 2FA, Argon2id encryption |
| `vtorrent-migrate` | Legacy `wallet.dat` parser (BerkeleyDB, AES-256-CBC) |
| `vtorrent-snapshot` | Legacy blockchain UTXO snapshot extractor |
| `vtorrent-node` | Consensus engine, blockchain state, mempool, PoS logic |
| `vtorrent-p2p` | P2P networking (tokio, message codec, PEX, DHT, ban manager) |
| `vtorrent-overlay` | Kademlia overlay for NAT traversal and peer relay |
| `vtorrent-spv` | SPV header chain + Bloom filter |
| `vtorrent-rpc` | Axum JSON-RPC server (wallet, node, SPV, DEX, torrent, chat) |
| `vtorrent-store` | Persistent block store (redb) |
| `vtorrent-daemon` | Production daemon binary (P2P + RPC + staking + chat runtime) |
| `vtorrent-tauri` | Tauri IPC bridge (Rust backend ↔ React frontend) |
| `vtorrent-script` | Bitcoin-style script engine (opcodes, standard scripts) |
| `vtorrent-onion` | Tor / I2P privacy transport |
| `vtorrent-cli` | Command-line client |
| `vtorrent-torrent` | BitTorrent client (metainfo, tracker, peer wire, incentives) |
| `vtorrent-wallet-service` | Shared payment builder (single `build_payment` path for daemon/tauri) |
| `vtorrent-btc` | Bitcoin SPV wallet (BIP39/BIP84, HTLC funding/claim/refund, regtest) |
| `vtorrent-ui` | React + TypeScript + Tailwind frontend (not a crate) |
| `tools/torrent-tools` | Standalone torrent creator + HTTP tracker (outside the workspace) |

## Build & Test Commands

```bash
# Build the whole workspace
cargo build --workspace

# Run all tests
cargo test --workspace

# Fast feedback while iterating (~4 min; skips the recovery scenarios)
scripts/test-fast.sh

# Formatting and linting (enforced in CI)
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features -- -D warnings

# Run the full daemon
cargo run -p vtorrent-daemon -- --rpc-addr 127.0.0.1:22525 --listen 0.0.0.0:22526

# Testnet mode (LAN/localhost multi-node testing)
cargo run -p vtorrent-daemon -- --testnet --listen 127.0.0.1:22526 --seed 127.0.0.1:22527

# Soak fleet status / daily observation (read-only)
scripts/soak-status.sh
scripts/soak-observe.sh

# Frontend
cd vtorrent-ui && pnpm install && pnpm dev
cd vtorrent-ui && pnpm lint

# Standalone torrent tools (outside the workspace)
cd tools/torrent-tools && cargo test --locked

# Stage the torrent tools for a desktop bundle (create-torrent + local tracker)
scripts/build-desktop-torrent-tools.sh

# Build and verify the Linux desktop package (.deb)
scripts/package-desktop.sh

# Desktop WebDriver E2E (webkitgtk-webdriver + tauri-driver)
scripts/desktop-e2e.sh
```

## Conventions

- **Rust edition 2021**, workspace dependencies declared centrally in the root `Cargo.toml`
  under `[workspace.dependencies]`. Add new shared deps there, not in individual crates.
- **Error handling**: `thiserror` for library error enums, `anyhow` for binaries.
- **Logging**: `tracing` + `tracing-subscriber` (never `println!` in library code).
- **Async**: `tokio` (full features) for networking; BEP-5 Kademlia DHT and a
  custom UDP overlay (not libp2p) for peer discovery and NAT traversal.
- **Serialization**: `serde` + `serde_json` for RPC, `bincode` for binary wire formats.
- **Security**: private keys are handled exclusively in the Rust backend; the JS frontend
  never receives key material. Passphrases are held in a zeroizing buffer while the
  wallet is unlocked (needed for re-encryption on save) and zeroized on lock/drop.
- **No comments unless necessary** — follow existing code style; the codebase is lightly
  commented with `///` doc comments on public items only.

## Key Details

- **Network magic**: `0x56 0x54 0x52 0x58` (`"VTRX"`); legacy was `0x19 0x3b 0x2f 0x5a`.
- **Ports**: P2P `22526`, RPC `22525` (testnet uses the same defaults).
- **Consensus**: Proof-of-Stake, 60s target block time, 5% annual reward, min stake 1 VTR,
  min stake age 6 hours (max stake age 6 days), max supply 20,000,000 VTR.
- **Address format**: Base58Check prefix `70` (`V...`); WIF prefix `198` (`W...`).
- **Genesis**: deterministic, embeds a legacy UTXO snapshot (59,375 addresses,
  11,589,746.63 VTR) for old-holder claims.
- **DNS seeds**: `seed1.vtorrent.org` (Falkenstein DE), `seed2.vtorrent.org`
  (Helsinki FI), and `seed3.vtorrent.org` (Ashburn US), managed at IONOS.
  Bootstrap peers also published via `bootstrap/peers.txt` (GitHub-hosted)
  and `BOOTSTRAP_PEERS` (see `docs/dns-seeds.md`).

## Performance

Benchmark suite in `vtorrent-node/benches/consensus_hotpath.rs` (criterion):

| Benchmark | Result |
|---|---|
| `compute_stake_modifier` | ~83 ns |
| `stake_kernel_hash` | ~76 ns |
| `check_stake_kernel` | ~75 ns |
| `compute_pos_reward` | ~2 ns |
| `build_stake_block` (1u/0tx) | ~256 ns |
| `build_stake_block` (50u/50tx) | ~7.6 µs |
| `chain_add_block` (snapshot-backed regtest) | ~11.6 ms |
| `merkle_root` (1 tx) | ~182 ns |
| `merkle_root` (10 tx) | ~2.5 µs |
| `merkle_root` (100 tx) | ~24.3 µs |
| `sighash` (1 input P2PKH) | ~138 ns |
| `sighash` (5 inputs) | ~231 ns |
| `sighash` (20 inputs) | ~563 ns |

Key optimizations:
- **Incremental sighash**: Hashes transaction fields directly via `Sha256::update()`
  instead of cloning + serializing the full transaction. 56-91% faster depending
  on input count. Verified bit-identical to bincode reference via unit test.
- **Static Secp256k1 context**: `LazyLock<Secp256k1<All>>` avoids per-engine RNG re-seeding.
- **Merkle root in-place reduction**: Single `compute_merkle_root_from_txids` with
  caller-provided scratch buffer. 7-10% faster than per-level Vec allocation.

## CI

GitHub Actions (`.github/workflows/build.yml`) runs on every push/PR:
1. `cargo test --workspace --all-features`
2. `cargo fmt --all -- --check` + `cargo clippy ... -D warnings`
3. `cargo audit` (weekly + on push)
4. `cargo machete` (unused dependency detection)
5. Benchmark regression gate (`scripts/bench-gate.sh`, >25% threshold)
6. Desktop builds (Linux/macOS/Windows) only on `v*` tags.

## Key Docs

| Doc | Purpose |
|---|---|
| `docs/mainnet-readiness.md` | Launch checklist (consensus, soak, seeds, release) |
| `docs/oncall-runbook.md` | On-call procedures (restart, reorg, ban, recovery) |
| `docs/explorer-faucet-policy.md` | Explorer deferral + faucet policy |
| `docs/backup-policy.md` | Seed node backup + genesis/snapshot archival |
| `docs/rpc-api.md` | Complete RPC reference (53 endpoints) |
| `docs/dns-seeds.md` | DNS seed deployment guide |
| `docs/atomic-swap-protocol.md` | Cross-chain HTLC flow + timing |

## Operational Features

- **Mempool persistence**: `mempool.json` saved every 60s + on graceful shutdown;
  re-verified against UTXO set on reload via `admit_with_chain_fee`.
- **Staking auto-resume**: `staking.json` persists intent; auto-resumes on
  wallet unlock after restart.
- **Wallet persistence**: Encrypted wallet (Argon2id + ChaCha20-Poly1305) at
  `<data-dir>/wallet.json` (0600, atomic); restored locked on startup.
- **Reorg persistence**: `rollback_tip` + fork-block appends; store self-heals
  corrupt tails at startup.
- **Event-bridge lag reconciliation**: Dropped `NewBlock` events trigger full
  store rebuild from in-memory chain.
- **Release overflow-checks**: `[profile.release] overflow-checks = true` —
  consensus arithmetic panics (rejects block) instead of silently wrapping.

## Never Commit

- Wallet/key files (`*.dat`, `*.wallet`, `*.key`, `*.pem`) — gitignored.
- Snapshot binaries (`*.snapshot`, `*.snap`) — distributed separately.
- `Cargo.lock` is gitignored (workspace library pattern), except the reviewed
  `release/Cargo.lock` and `tools/torrent-tools/Cargo.lock` files; standalone
  tool builds and tests use `--locked`.
