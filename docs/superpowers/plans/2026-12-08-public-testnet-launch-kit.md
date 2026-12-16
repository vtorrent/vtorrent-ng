# Public Testnet Launch Kit Implementation Plan

> **Superseded in part 2026-12-16:** the public-testnet overlay is now enabled
> on both desktop and daemon (chat Phase 2B-2); the `use_overlay=false` steps
> below reflect the original 2026-12-08 launch-kit plan.

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A self-service public testnet: `VTRP`-magic regtest fast-stake chain, a seed-hosted faucet and 5-second block producer, desktop join/claim UI, epoch-based reset, and an operator runbook.

**Architecture:** A `--public-testnet` profile (regtest fast-stake, unisolated P2P, explicit seeds, no DHT/GitHub/DNS/overlay) on the `VTRP` magic. One seed runs `--testnet-faucet --testnet-producer`; the faucet and producer share the chain/mempool locks and `block_submit` broadcast path. The desktop reads `testnet.json`, archives a stale chain epoch, joins the seeds, and drives the faucet over Tauri HTTP commands. A reverse proxy exposes only the faucet path.

**Tech Stack:** Rust, tokio, axum, Tauri 2, React + TypeScript + Vitest.

**Spec:** `docs/superpowers/specs/2026-12-08-public-testnet-launch-kit-design.md`

## Global Constraints

- Public testnet magic is `[0x56, 0x54, 0x52, 0x50]` (`VTRP`); legacy `--testnet` stays `VTRT`.
- Public profile: `regtest=true`, `regtest_fast_stake=true`, `isolated=false`, `use_dht=false`, `bootstrap_enabled=false`, `use_overlay=false`, explicit seeds only.
- Faucet drip is 100 VTR; address cooldown 6 h; IP 3 claims/24 h; global 200 claims/24 h.
- The producer block interval is 5 seconds; the producer coinbase goes to the configured V address.
- Only one seed exposes the faucet and runs the producer; follower seeds run neither.
- Faucet v1 pays a `V…` address only; users convert V→Q in the desktop.
- The faucet route is the only unauthenticated write; all other RPC routes keep the existing API-key middleware.
- A missing `chain_epoch` marker or a changed epoch archives the desktop `<data-dir>/testnet` directory before starting fresh.
- No mainnet consensus change; the testnet chain is the regtest genesis with worthless coins.
- VTRP and VTRT nodes must never peer with each other or with mainnet.

## Review Focus

- A legacy `--testnet` or mainnet node must not peer with a public testnet node, and a public testnet node must not bootstrap to mainnet. Test: distinct magic and profile flags.
- A failed faucet claim must not create a block, exceed the fixed drip, or bypass address/global cooldowns. Test: rejected claims leave height unchanged.
- A producer/faucet race must not create competing blocks, and an ordinary send must confirm in the next producer block. Test: mempool tx included in a produced block; one chain tip.
- An old soak chain or a changed epoch must be archived, not silently kept, and the new chain must start from genesis. Test: old dir renamed, fresh genesis.
- The faucet route must be the only unauthenticated write; protected routes still require the API key. Test: no key rejected on a protected route, faucet accepted without one.

---

### Task 1: Public-testnet network profile and flags

**Files:**
- Modify: `vtorrent-core/src/network.rs`
- Modify: `vtorrent-p2p/src/message.rs`, `vtorrent-p2p/src/peer_manager.rs`
- Modify: `vtorrent-node/src/node/mod.rs`
- Modify: `vtorrent-daemon/src/config.rs`, `vtorrent-daemon/src/main.rs`
- Modify: `vtorrent-tauri/src/commands/node.rs`
- Tests: `vtorrent-p2p/src/peer_manager.rs` tests, `vtorrent-daemon/src/config.rs` tests, `vtorrent-tauri/src/commands/node.rs` tests.

**Interfaces:**
- Produces: `vtorrent_core::network::public_testnet::{NETWORK_MAGIC, P2P_PORT, RPC_PORT}`; `vtorrent_p2p::message::PUBLIC_TESTNET_NETWORK_MAGIC`; `PeerManager::with_transport_config_magic`; `NodeConfig.public_testnet`.
- Flags: `--public-testnet`, `--testnet-faucet`, `--testnet-producer`, `--testnet-producer-address`.

- [ ] **Step 1: Write the failing profile tests**

Add a peer-manager test asserting the three magics are distinct and `with_transport_config_magic` stores the supplied magic. Add a daemon config test that parses `--public-testnet` and asserts the resulting profile: `public_testnet=true`, `testnet=false`, `regtest=true`, `regtest_fast_stake=true`, `isolated=false`, `use_dht=false`, `bootstrap_enabled=false`, `use_overlay=false`. Add a test that `--regtest` alone still sets `isolated=true` and `--testnet` alone remains `VTRT`.

- [ ] **Step 2: Run to verify failure**

Run: `cargo test -p vtorrent-p2p public_testnet_magic; cargo test -p vtorrent-daemon public_testnet_profile`
Expected: FAIL, constants/fields not found.

- [ ] **Step 3: Implement the constants and profile**

- Add `public_testnet` module in `vtorrent-core/src/network.rs` with `VTRP`, `P2P_PORT=22526`, `RPC_PORT=22525`, mainnet address prefixes, `MAX_SUPPLY`, `COIN`.
- Add `PUBLIC_TESTNET_NETWORK_MAGIC` in `vtorrent-p2p/src/message.rs`.
- Add `PeerManager::with_transport_config_magic(best_height, listen_addr, network_magic, transport)`; keep `with_transport_config` delegating with VTRX/VTRT.
- Add `NodeConfig.public_testnet`; in `Node::start`, select `PUBLIC_TESTNET_NETWORK_MAGIC` when true, else `TESTNET_NETWORK_MAGIC` when `testnet`, else VTRX, and pass it to the peer manager.
- Add the daemon flags:
  - `--public-testnet` conflicts with `--testnet`, implies the profile above.
  - `--testnet-faucet` and `--testnet-producer` require `--public-testnet`.
  - `--testnet-producer-address V…` is required with `--testnet-producer`.
- Set `rpc_state.public_testnet` and `rpc_state.testnet_faucet` in `vtorrent-daemon/src/main.rs`.
- Set the Tauri testnet profile to `public_testnet=true`, `testnet=false`, `regtest=true`, `regtest_fast_stake=true`, `isolated=false`, `use_dht=false`, `bootstrap_enabled=false`, `use_overlay=false`; keep the `testnet` data dir and `resolve_network` chain ID `vtorrent-regtest`.
- Log `PUBLIC TESTNET — worthless coins (VTRP)` at startup.

- [ ] **Step 4: Run tests**

Run: `cargo test -p vtorrent-p2p public_testnet_magic; cargo test -p vtorrent-daemon public_testnet_profile; cargo test -p vtorrent-tauri --features test-util start_node`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add vtorrent-core/src/network.rs vtorrent-p2p/src/message.rs vtorrent-p2p/src/peer_manager.rs vtorrent-node/src/node/mod.rs vtorrent-daemon/src/config.rs vtorrent-daemon/src/main.rs vtorrent-tauri/src/commands/node.rs
git commit -m "feat(testnet): add the VTRP public-testnet profile"
```

---

### Task 2: Testnet block builder and producer

**Files:**
- Create: `vtorrent-node/src/testnet.rs` (production block builder)
- Modify: `vtorrent-node/src/lib.rs`
- Modify: `vtorrent-rpc/src/handlers/regtest.rs` (reuse the builder in `mine_block`)
- Modify: `vtorrent-daemon/src/main.rs` (producer task)
- Tests: `vtorrent-node/src/testnet.rs`, `vtorrent-daemon` tests if needed.

**Interfaces:**
- Produces: `vtorrent_node::testnet::build_testnet_block(chain: &mut Chain, mempool: &mut Mempool, address: &str, amount: u64) -> Result<(Block, u32)>`.
- Consumes: the `block_submit` channel already wired by the daemon.

- [ ] **Step 1: Write the failing builder test**

Create a regtest chain and mempool, add a signed/mempool transaction or use the existing test helper, call `build_testnet_block(&mut chain, &mut mempool, "VDR9…", COIN)`, and assert:
- The returned block height is `chain.best_height()`.
- The block contains the coinbase to the address and the mempool transaction.
- `chain.add_block` accepted it and the mempool transaction is no longer pending (or the chain holds it).

- [ ] **Step 2: Run to verify failure**

Run: `cargo test -p vtorrent-node build_testnet_block`
Expected: FAIL, module/function not found.

- [ ] **Step 3: Implement the builder and producer**

- Move the block-construction logic from `vtorrent-rpc/src/handlers/regtest.rs::mine_block` into `build_testnet_block`; keep the handler calling it.
- The builder parses a V address, builds a coinbase, drains valid mempool transactions, computes the merkle root, builds the header from the current tip, calls `chain.add_block`, and returns the block/height.
- In `vtorrent-daemon/src/main.rs`, after the RPC state and `block_submit` are wired, spawn a task when `--testnet-producer` is set:
  - Every 5 seconds, lock chain then mempool, call `build_testnet_block` with the configured producer address and `COIN`, then `block_submit.try_send(block)`.
  - Log the producer address and interval at startup.
- The faucet and producer share the chain/mempool locks, so they cannot build competing blocks.

- [ ] **Step 4: Test the producer path**

Add a test or deterministic helper that runs one producer step and asserts a block is appended and submitted. Use a 1-second or direct step in tests; do not wait 5 seconds.

Run: `cargo test -p vtorrent-node build_testnet_block; cargo test -p vtorrent-daemon testnet_producer`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add vtorrent-node/src/testnet.rs vtorrent-node/src/lib.rs vtorrent-rpc/src/handlers/regtest.rs vtorrent-daemon/src/main.rs
git commit -m "feat(testnet): add the block builder and producer"
```

---

### Task 3: Testnet faucet routes and policy

**Files:**
- Modify: `vtorrent-rpc/src/state.rs` (public_testnet, testnet_faucet, faucet state)
- Modify: `vtorrent-rpc/src/handlers/regtest.rs` (GET/POST handlers, shared mint)
- Modify: `vtorrent-rpc/src/server.rs` (public routes)
- Modify: `vtorrent-rpc/src/models.rs` (response types)
- Tests: `vtorrent-rpc/src/server/server_tests.rs` or handler tests.

**Interfaces:**
- Produces: `GET/POST /api/v1/testnet/faucet`; `TestnetFaucetStatus { enabled, drip_satoshis, address_cooldown_secs, ip_cooldown_secs, global_remaining }`; `TestnetFaucetResponse { txid, block_height, amount_satoshis, cooldown_secs }`.
- Consumes: `build_testnet_block` from Task 2; `block_submit`.

- [ ] **Step 1: Write the failing policy tests**

Add tests:
- GET status in public-testnet/faucet mode returns 100 VTR, 6 h, 200 remaining; the height does not change.
- POST with a valid address mints 100 VTR, returns txid/height, and the height increases by one.
- A second POST for the same address returns a cooldown error and does not change the height.
- A global-cap test with the cap set to 1 rejects the second unique address.
- Non-public or faucet-disabled mode returns 404/forbidden.
- A protected route still returns unauthorized without the API key while the faucet accepts without it.

- [ ] **Step 2: Run to verify failure**

Run: `cargo test -p vtorrent-rpc testnet_faucet`
Expected: FAIL, routes/handlers not found.

- [ ] **Step 3: Implement the routes and policy**

- Add `RpcAppState.public_testnet: bool`, `testnet_faucet: bool`, and a `testnet_faucet_state` mutex.
- Add the policy constants: drip 100 VTR, address 6 h, IP 3/24 h, global 200/24 h.
- The GET handler returns status only when both flags are set; otherwise 404/forbidden.
- The POST handler validates the V address, checks address and global cooldowns (and best-effort IP from `ConnectInfo`), then locks chain+mempool, calls `build_testnet_block` with the drip, and sends the block via `block_submit`.
- Register `get(testnet_faucet_status).post(testnet_faucet)` on the public router. The auth middleware stays on the protected router.
- Keep the existing `/api/v1/faucet` regtest route unchanged.
- Add a body limit (small JSON) and the existing public IP rate limiter to the faucet route.

- [ ] **Step 4: Run tests**

Run: `cargo test -p vtorrent-rpc testnet_faucet`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add vtorrent-rpc/src/state.rs vtorrent-rpc/src/handlers/regtest.rs vtorrent-rpc/src/server.rs vtorrent-rpc/src/models.rs
git commit -m "feat(testnet): add the public faucet policy"
```

---

### Task 4: Desktop config, epoch archive, and faucet commands

**Files:**
- Create: `vtorrent-ui/public/testnet.json` (sample/empty seeds)
- Modify: `vtorrent-tauri/Cargo.toml` (add the workspace `reqwest` dependency)
- Modify: `vtorrent-tauri/src/commands/node.rs` (`start_node` profile + epoch archive)
- Modify: `vtorrent-tauri/src/commands/wallet.rs` or `node.rs` (faucet HTTP commands)
- Modify: `vtorrent-tauri/src/main.rs` (register commands)
- Modify: `vtorrent-ui/src/hooks/useWallet.tsx` / `useNetwork.tsx` (epoch/seeds pass-through)
- Tests: `vtorrent-tauri/src/commands/node.rs` tests, `vtorrent-tauri/src/commands/wallet/tests.rs`.

**Interfaces:**
- `start_node(network, seeds, chain_epoch: Option<String>)`; `prepare_testnet_data_dir(data_dir, epoch) -> Result<()>`.
- `testnet_faucet_status(faucet_url) -> Result<Value>`; `request_testnet_faucet(faucet_url, address) -> Result<Value>`.

- [ ] **Step 1: Write the failing epoch tests**

- With an existing `<data-dir>/testnet` and no `chain-epoch` marker, `prepare_testnet_data_dir` renames it to `testnet-backup-<timestamp>` and creates a fresh `testnet`.
- With the same epoch marker, the directory is kept.
- With a different epoch marker, the directory is archived and recreated.
- The archived directory still contains its old files.

- [ ] **Step 2: Run to verify failure**

Run: `cargo test -p vtorrent-tauri --features test-util testnet_epoch`
Expected: FAIL, helper not found.

- [ ] **Step 3: Implement the profile and epoch handling**

- Add the `chain_epoch: Option<String>` argument to `start_node`; the TS `startNode`/`unlock` options pass it through.
- In the testnet profile, call `prepare_testnet_data_dir` before opening the chain, then set the public-testnet fields from Task 1 and the seeds from `testnet.json`/UI.
- The helper reads `<testnet>/chain-epoch`; a missing or different value renames the directory to a unique backup and recreates it with 0700, then writes the new epoch.
- Add the workspace `reqwest` dependency to `vtorrent-tauri/Cargo.toml`.
- Add a Tauri `testnet_faucet_status(faucet_url)` and `request_testnet_faucet(faucet_url, address)` using `reqwest` with a 15-second timeout; return the JSON or a readable error. Validate the URL is `http(s)`.
- Add a sample `testnet.json` with empty `seeds`, `faucet_url`, `chain_epoch`, and `reset_at`.

- [ ] **Step 4: Run tests**

Run: `cargo test -p vtorrent-tauri --features test-util testnet_epoch; cargo test -p vtorrent-tauri --features test-util start_node`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add vtorrent-ui/public/testnet.json vtorrent-tauri/src/commands/node.rs vtorrent-tauri/src/commands/wallet.rs vtorrent-tauri/src/main.rs vtorrent-ui/src/hooks/useWallet.tsx vtorrent-ui/src/hooks/useNetwork.tsx
git commit -m "feat(testnet): add desktop config, epoch reset, and faucet commands"
```

---

### Task 5: Desktop testnet status and Get test VTR

**Files:**
- Create: `vtorrent-ui/src/hooks/useTestnetConfig.ts`
- Create: `vtorrent-ui/src/components/TestnetStatusCard.tsx`
- Modify: `vtorrent-ui/src/pages/DashboardPage.tsx` (card + faucet action)
- Modify: `vtorrent-ui/src/components/NetworkPicker.tsx` (copy)
- Tests: `vtorrent-ui/src/components/TestnetStatusCard.test.tsx`, `DashboardPage.test.tsx` if needed.

**Interfaces:**
- Consumes: `testnet.json` (`chain_epoch`, `reset_at`, `seeds`, `faucet_url`); Tauri faucet commands from Task 4.

- [ ] **Step 1: Write the failing UI test**

- Mock `/testnet.json` with a faucet URL and reset date; render the card in testnet mode; assert the network badge, faucet drip, and reset date.
- Click **Get test VTR**; assert `request_testnet_faucet` is called with the URL and default address; mock a cooldown error and assert it is shown.
- Render in mainnet mode and assert the button is absent.

- [ ] **Step 2: Run to verify failure**

Run: `cd vtorrent-ui && pnpm test -- TestnetStatusCard.test.tsx`
Expected: FAIL, component/hook not found.

- [ ] **Step 3: Implement the hook and card**

- `useTestnetConfig` fetches `/testnet.json`, returns a typed config with empty defaults on failure.
- `TestnetStatusCard` shows the chain badge, height/peers/syncing, faucet status (GET via the Tauri command), reset date, and **Get test VTR**.
- The button calls `request_testnet_faucet(faucetUrl, defaultAddress)`; success shows the drip/txid/height, error shows the cooldown message.
- Render the card only when the active network is testnet; mainnet mode hides it.
- Pass `chain_epoch` from `useTestnetConfig` through `startNode` and `unlock` so the Tauri epoch check runs on every testnet start.
- Update the NetworkPicker testnet copy to the public testnet profile and reset/runbook link.

- [ ] **Step 4: Run tests**

Run: `cd vtorrent-ui && pnpm test -- TestnetStatusCard.test.tsx && pnpm test -- StakingPage.test.tsx`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add vtorrent-ui/src/hooks/useTestnetConfig.ts vtorrent-ui/src/components/TestnetStatusCard.tsx vtorrent-ui/src/pages/DashboardPage.tsx vtorrent-ui/src/components/NetworkPicker.tsx vtorrent-ui/src/components/TestnetStatusCard.test.tsx
git commit -m "feat(ui): add testnet status and faucet"
```

---

### Task 6: Operator runbook, proxy allowlist, and two-node smoke

**Files:**
- Create: `scripts/start-public-testnet.sh`
- Create: `docs/public-testnet.md` (runbook, Caddy/nginx allowlist sample, DNS/firewall/reset)
- Create: `scripts/smoke/public-testnet.sh` (two-node smoke)
- Modify: `docs/explorer-faucet-policy.md`, `docs/mainnet-readiness.md`, `docs/release-notes-v2.0.0.md`

- [ ] **Step 1: Write the two-node smoke**

The smoke starts a faucet/producer seed with `--public-testnet --testnet-faucet --testnet-producer --testnet-producer-address <V…> --rpc-addr 127.0.0.1:<p1> --listen 127.0.0.1:<p2>` and a follower with `--public-testnet --seed 127.0.0.1:<p2> --rpc-addr 127.0.0.1:<p3> --listen 127.0.0.1:<p4>`. It posts the faucet for the known test address (`VDR9EJ…`, WIF `WKDp3Q…`), imports/unlocks that wallet on the follower, waits for the follower tip to reach the mint height, and asserts the follower has the output. It then sends from the follower to a second address via the follower RPC and asserts the producer includes the send in a later block (the follower relays it to the seed).

- [ ] **Step 2: Run the smoke until it fails**

Run: `bash scripts/smoke/public-testnet.sh`
Expected: FAIL until the script and flags are wired.

- [ ] **Step 3: Write the runbook and proxy sample**

Document:
- Seed1 flags and follower flags.
- Caddy/nginx allowlist exposing only `GET/POST /api/v1/testnet/faucet`; seed RPC bound to `127.0.0.1`.
- P2P 22526/tcp+udp, faucet proxy TLS, DNS, `testnet.json` example.
- Faucet constants and reset procedure (`chain_epoch` bump, wipe seeds, restart, announce).
- The testnet is worthless; no explorer; V-only faucet.
- Update the explorer/faucet policy and readiness/release notes.

- [ ] **Step 4: Run the smoke and gates**

Run: `bash scripts/smoke/public-testnet.sh; cargo test -p vtorrent-node; cargo test -p vtorrent-rpc; cargo test -p vtorrent-tauri --features test-util; cargo fmt --all -- --check; cargo clippy --workspace --all-targets --all-features -- -D warnings; cd vtorrent-ui && pnpm test && pnpm lint && pnpm exec tsc --noEmit`
Expected: all pass.

- [ ] **Step 5: Commit**

```bash
git add scripts/start-public-testnet.sh scripts/smoke/public-testnet.sh docs/public-testnet.md docs/explorer-faucet-policy.md docs/mainnet-readiness.md docs/release-notes-v2.0.0.md
git commit -m "docs(testnet): add the public testnet runbook and smoke"
```
