# Shared Bitcoin regtest test environment

Status: proposed for approval. Public-testnet infrastructure and desktop onboarding change only. No consensus, mainnet, wallet-format, HTLC, or BTC SPV verification changes.

## Intent

Independent public-testnet testers must be able to complete the VTR/BTC atomic-swap journey without running their own Bitcoin node or risking real BTC. Today the desktop public-testnet profile runs the BTC SPV wallet in Bitcoin regtest, but requires a manually configured BTC peer and has no source of regtest BTC. The public seed deployment hosts only VTR seeds and the VTR faucet. This change adds a shared regtest Bitcoin service and faucet to the public-testnet deployment, and makes the desktop discover and use them from the bundled testnet configuration.

## Goals

- Run one shared Bitcoin Core regtest node on the public-testnet seed host with public P2P and private RPC.
- Provide a public, fixed-drip regtest BTC faucet that validates addresses, enforces address/IP/global limits, sends BTC, and advances the regtest chain so transactions reach confirmations.
- Make the desktop public-testnet profile apply a bundled BTC peer automatically and offer a **Get test BTC** action on the testnet status card while keeping the manual Settings peer override.
- Keep mainnet behavior unchanged and keep all Bitcoin RPC off the public internet.
- Document deployment, reset, and usage, and add local tests and a compose smoke that prove the bundle works.

## Non-goals

- Bitcoin signet support or any new Bitcoin network/address code in the product.
- Mainnet BTC faucet or any mainnet/testnet VTR faucet behavior change.
- Changes to consensus, wallet formats, BTC state formats, HTLC scripts, swap verification thresholds, SPV trust rules, or desktop release packaging beyond bundled `testnet.json`.
- A hosted explorer, persistent faucet accounting, or automatic VTR/BTC faucet correlation.
- Auto-selecting a BTC peer for daemon seeds that do not configure a BTC wallet; daemon CLI testers continue to pass explicit `--btc-regtest` / `--btc-peer` flags.
- Automatically resetting the BTC chain when the VTR testnet epoch changes.

## Approaches considered

1. **Shared regtest on the testnet seed host plus a faucet/mining sidecar (chosen).** Matches the desktop's existing regtest BTC wallet and SPV path, keeps the environment under project control, and works for independent testers. Cost is one additional bitcoind service and one small testnet-only sidecar.
2. **Use Bitcoin signet.** Less infrastructure, but requires adding signet network/address/magic support across `vtorrent-btc` and depends on an external faucet. Rejected as more product-code risk for a testnet-only need.
3. **Local self-service regtest kit.** Document starting bitcoind and funding a tester address. Rejected because outsider testers would still need to operate and fund a Bitcoin node, failing the "shared" goal.

## Design

### 1. Public-testnet compose topology

Extend `docker/testnet/public/docker-compose.yml`:

- **`btc`**: `bitcoin/bitcoin:26` (same image family as `docker/testnet/docker-compose.yml`), regtest mode:
  - RPC bound internally on port `18443`, never published to the host. Use a shared internal credential supplied from `secrets/btc-rpc-password` (created by the operator with the same pattern as `secrets/rpc-api-key`, never committed). The stock bitcoin image has no password-file flag, so the `btc` service uses a small wrapper entrypoint that reads the mounted secret and writes an internal `bitcoin.conf` (mode 0600 inside the container, not in argv) before `exec bitcoind`; this keeps the password out of `docker inspect`/process arguments. Give `btc` and `btc-faucet` compatible container users/permissions to read the mounted secret (both may run as root for this testnet-only bundle, matching the public seed services), and document the host secret ownership/mode.
  - P2P listens on `18444` internally and is published as `${BTC_P2P_BIND:-0.0.0.0}:${BTC_P2P_PORT:-18448}:18444/tcp`.
  - Flags: `-regtest=1`, `-server=1`, `-txindex=1`, `-peerblockfilters=1`, `-blockfilterindex=1`, `-fallbackfee=0.0002`, `-printtoconsole=1`, plus RPC allow rules limited to the compose network.
  - Persistent bind mount `./data/btc:/home/bitcoin/.bitcoin` (already covered by the bundle's ignored `data/` directory). Healthcheck uses `getblockchaininfo`.
- **`btc-faucet`**: testnet-only sidecar built from `docker/testnet/public/btc-faucet/Dockerfile` via the compose `build:` context (`image: ${BTC_FAUCET_IMAGE:-vtorrent/btc-faucet:testnet}`), exposing HTTP on `8080` only on the compose network (no host port). It depends on healthy `btc` and talks only to internal bitcoind RPC. It reads the same internal RPC credential file. This is a local bundle build, not a separately published release image; deployment docs use `docker compose up -d --build`, and the bundle smoke copies/builds the sidecar context.
- **`caddy`**: add an allowlisted route for `POST`/`GET /api/v1/testnet/btc-faucet` forwarding to `btc-faucet:8080`, alongside the existing VTR faucet route to `seed1:22525`. Every other path still returns 404. Update both `Caddyfile` and `Caddyfile.tls.example`.
- Update `.env.example`: `BTC_P2P_BIND=0.0.0.0`, `BTC_P2P_PORT=18448`, and defaults for faucet/mining tuning (all optional; sidecar defaults below). Extend the bundle smoke work directory/script to copy the sidecar context and set a test RPC password.

Firewall/host requirement (documented, not automated): open TCP `18448` on the public seed host. Port `18443` remains closed externally.

### 2. BTC faucet and confirmation-mining sidecar

Implement a small Python 3 standard-library HTTP service in `docker/testnet/public/btc-faucet/btc_faucet.py` with a minimal `Dockerfile` (no pip dependencies). This is testnet infrastructure only, so it does not change the release daemon image or workspace dependencies.

Configuration is environment-driven:

| Variable | Default | Meaning |
|---|---|---|
| `BTC_RPC_URL` | `http://btc:18443` | Internal bitcoind JSON-RPC URL |
| `BTC_RPC_USER` | `vtrbtc` | Internal RPC user |
| `BTC_RPC_PASSWORD_FILE` | `/run/secrets/btc-rpc-password` | Read-only internal RPC password file |
| `BTC_WALLET` | `testnet-faucet` | bitcoind wallet that owns faucet UTXOs |
| `BTC_FAUCET_HTTP_ADDR` | `0.0.0.0:8080` | Internal listen address |
| `BTC_FAUCET_DRIP_SATS` | `10000000` | Fixed drip: 0.1 BTC (covers many test swaps) |
| `BTC_FAUCET_ADDRESS_COOLDOWN_SECS` | `3600` | Per-address cooldown (1 hour) |
| `BTC_FAUCET_IP_COOLDOWN_SECS` | `86400` | Per-IP rate window |
| `BTC_FAUCET_IP_LIMIT` | `5` | Claims per IP per window |
| `BTC_FAUCET_GLOBAL_LIMIT` | `500` | Global claims per 24 hours |
| `BTC_FAUCET_TRUST_PROXY` | `0` | Trust `X-Forwarded-For` only when set to `1` in compose behind Caddy |
| `BTC_MINE_ACTIVE_INTERVAL_SECS` | `10` | Block interval while transactions are active |
| `BTC_MINE_ACTIVE_WINDOW_SECS` | `90` | Period after activity during which blocks continue at the active interval |
| `BTC_MINE_IDLE_INTERVAL_SECS` | `60` | Idle block interval to advance height/time |

Startup behavior:

1. Wait for bitcoind RPC, then ensure the `BTC_WALLET` wallet exists and is loaded (`loadwallet`, creating it if absent with load-on-startup).
2. Select a wallet receive address as the regtest miner address.
3. Ensure the faucet has at least one spendable drip by querying the wallet's mature/spendable balance. If it is below the drip, mine blocks to the miner address until at least one coinbase matures (101 blocks on a fresh/empty chain; this also recovers a partial initial mine or a recreated wallet). This is idempotent: a normally funded restart does not mine extra recovery blocks. If bitcoind/wallet remains unavailable or unfunded after bounded retries, the service reports unavailable (503) on status and claims rather than advertising a healthy faucet.
4. Start the background miner thread.

The desktop uses its current regtest BTC address for claims. No BTC address-rotation feature is added; a single 0.1 BTC drip is deliberately large enough for many test swaps, and the per-address cooldown limits repeat claims to one per hour. The faucet wallet is replenished by background coinbase rewards; a claim while the wallet cannot fund the drip returns 503 without consuming cooldown.

Background mining rule: track the last time the mempool was non-empty (and treat every faucet claim as activity). While within the active window or while the mempool is non-empty, mine one block every `BTC_MINE_ACTIVE_INTERVAL_SECS`; otherwise mine one block every `BTC_MINE_IDLE_INTERVAL_SECS`. This makes a newly broadcast faucet or swap transaction reach six confirmations in about a minute while keeping idle chain growth to roughly 1,440 blocks/day. Serialize mining and faucet wallet operations with a process lock so a claim cannot race a block generation.

HTTP contract (internal service, reached publicly only through Caddy):

- `GET /api/v1/testnet/btc-faucet` — returns the same JSON shape as the VTR faucet status so existing desktop types/commands can be reused:
  ```json
  {
    "enabled": true,
    "drip_satoshis": 10000000,
    "address_cooldown_secs": 3600,
    "ip_cooldown_secs": 86400,
    "global_limit": 500,
    "global_remaining": 500
  }
  ```
  Reading status does not send BTC or consume limits. If bitcoind or the faucet wallet is unavailable/unfunded, return 503 with `{"error":"..."}` so the desktop shows unavailable.
- `POST /api/v1/testnet/btc-faucet` — body `{"address":"bcrt1..."}`. Flow:
  1. Bound/parse JSON; trim address, require non-empty and length bounds.
  2. Validate it as a regtest Bitcoin address via bitcoind `validateaddress` (and require a `bcrt1` address); reject invalid/wrong-network addresses without consuming limits.
  3. Check per-IP limit, per-address cooldown, and global 24-hour cap; prune expired entries on each request. Reject with 400 and a clear message.
  4. Send the fixed `BTC_FAUCET_DRIP_SATS` to the address from the faucet wallet, then immediately mine one block so the transaction is included; record the cooldown/limits only after the send succeeds.
  5. Return:
     ```json
     {
       "address": "bcrt1...",
       "amount_satoshis": 10000000,
       "txid": "<64 hex>",
       "block_height": 123,
       "cooldown_secs": 3600
     }
     ```
- Errors return JSON `{"error": "<message>"}` and an appropriate 4xx/5xx status. Bitcoind connectivity/send failures return 503 without consuming cooldown. Cap request body size (for example 4 KiB). Do not log RPC credentials or full request bodies.
- Cooldown/limit maps are in-memory and reset on sidecar restart, matching the existing VTR faucet behavior; document this.

### 3. Desktop testnet configuration and UI

- Extend `vtorrent-ui/src/hooks/useTestnetConfig.ts`:
  - Add `btcPeer: string` and `btcFaucetUrl: string` to `TestnetConfig`, parsed from optional `btc_peer` and `btc_faucet_url` keys in `/testnet.json`; missing/empty values default to `''`.
  - Update `vtorrent-ui/public/testnet.json.example` with example fields, and update the bundled `vtorrent-ui/public/testnet.json` to target the shared seed host:
    ```json
    "btc_peer": "seed3.vtorrent.org:18448",
    "btc_faucet_url": "https://seed3.vtorrent.org/api/v1/testnet/btc-faucet"
    ```
    Deployment of the matching services on that host is a release step; the fields are optional so an older deployment without them degrades to manual configuration.
- Extend desktop node startup:
  - Add optional `btc_peer` to the Tauri `start_node` command (`start_node_with_app`), exposed as camelCase `btcPeer` to the frontend.
  - In `useWallet.startNode`, for network `testnet`, load the bundled config whenever the caller did not supply `btcPeer` (also filling missing seeds/chain epoch as today) and pass `btcPeer: config.btcPeer || null` to `start_node`.
  - Backend validates any supplied peer with the existing host:port validation (`validate_btc_peer`, shared with `set_btc_peer`) and sets `rpc_state.btc_peer` before spawning the BTC sync loop. Precedence: non-empty `VTORRENT_BTC_PEER` environment override (existing operator override) > supplied `btc_peer` > none. Mainnet continues to use DNS/cache/configured peer behavior unchanged; manual Settings peer entry still overrides the in-memory peer for the running session.
- Extend `TestnetStatusCard`:
  - When network is `testnet` and `config.btcFaucetUrl` is configured, fetch faucet status using the existing Tauri faucet HTTP helpers (`testnetFaucetStatus`) and resolve the current regtest BTC address via the existing `get_btc_address` command.
  - Display a concise BTC section: regtest faucet status (`0.1 BTC per claim`, remaining claims), and a **Get test BTC** button (`data-testid="testnet-btc-faucet-claim"`). The button is disabled while busy, when no faucet URL is configured, or when no BTC address is available; show a clear `BTC wallet not ready` state if address lookup fails.
  - On claim success show amount/txid/block height (`data-testid="testnet-btc-faucet-result"`); on rejection show the existing formatted error in `data-testid="testnet-btc-faucet-error"`.
  - Keep the existing VTR faucet controls and all mainnet hiding behavior unchanged. The existing generic Tauri faucet commands can be reused because the response shapes match; update frontend types/tests as needed.
- Daemon CLI usage is documented only: testers using a daemon pass `--btc-regtest --btc-peer seed3.vtorrent.org:18448` plus their normal BTC seed flags. No daemon profile change is required.

### 4. Documentation and deployment

- Update `docs/public-testnet.md` with:
  - the new `btc` and `btc-faucet` services, secrets/creation, published P2P port `18448`, Caddy routes, faucet defaults/cooldowns, and reset procedure (remove `./data/btc`, restart `btc`/`btc-faucet`; note this invalidates regtest BTC and open swaps);
  - verification commands (`public-testnet-btc`/compose smoke, status/claim curl examples), `secrets/btc-rpc-password` creation/permissions, `docker compose up -d --build`, and desktop usage (`btc_peer`/`btc_faucet_url`, Get test BTC, Settings override);
  - operator deployment checklist for `seed3.vtorrent.org`, including startup funding recovery behavior and when to reset `./data/btc`.
- Update `docker/testnet/public/testnet.json.example` and `vtorrent-ui/public/testnet.json` as above.
- Update `docs/testnet-vision.md` and the testnet audit/open-decision references to record the shared regtest environment as implemented with local compose evidence; do not claim live field/swap evidence until the seed deployment and independent-client swap journey have actually run.

## Testing and verification

- **Sidecar unit tests** (`python3 -m unittest` with a fake bitcoind JSON-RPC): status shape without side effects; invalid/wrong-network address does not consume limits; fixed drip and response shape; per-address cooldown, per-IP limit/window, global cap and pruning; RPC send failure returns 503 and does not burn cooldown; startup funding recovery (unfunded wallet mines to maturity, funded restart does not remine, unfunded failure reports 503); mining decision (active/idle) and claim-triggered activity; body-size/error handling. Keep tests standard-library only.
- **Compose smoke** (extend `scripts/smoke/public-testnet-compose.sh` or add a BTC-focused script using the public bundle): copy/build the sidecar, start the stack with `btc`, verify Caddy exposes status and rejects invalid addresses, claim to a `bcrt1` address generated from the bitcoin wallet, assert fixed amount/txid/block height, assert duplicate claim is rejected, wait for at least six confirmations through the auto-miner, assert the bitcoin RPC port is not published and non-faucet Caddy paths still return 404.
- **Tauri/Rust tests**: `start_node` accepts a valid bundled peer and sets `rpc_state.btc_peer` before BTC sync; rejects an invalid peer; environment override wins; existing start-node/faucet tests updated for the new optional argument.
- **Frontend tests**: `useTestnetConfig` parses/defaults the new fields; `useWallet.startNode` sends `btcPeer` from bundled config for testnet and leaves mainnet behavior unchanged; `TestnetStatusCard` shows BTC faucet status, claims to the BTC address, handles unavailable/disabled/error states, and remains hidden on mainnet; update existing fixtures/mocks.
- **Regression gates**: run workspace tests, frontend lint/tests/typecheck, and full release gate after code changes. The local compose smoke requires Docker; report whether it ran.

## Security and failure modes

- Bitcoin RPC is never published; only the allowlisted BTC faucet route is exposed through Caddy, with the sidecar on the internal network. The sidecar never exposes arbitrary RPC or mining controls; it calls only `validateaddress`, `sendtoaddress`, wallet setup, and one-block `generatetoaddress`.
- Faucet requests are fixed-drip, address-validated, bounded by per-address/IP/global limits, and limited in body size. Regtest coins are worthless and the faucet holds no real value.
- A malformed/oversized request or invalid address is rejected before any wallet send or cooldown record. RPC/password material is never logged or returned.
- Mining advances blocks for confirmations/expiry without unbounded request-driven mining; background block cadence is fixed/configurable and persistent chain growth is bounded in practice.
- If the faucet or bitcoind is unavailable, the desktop shows an unavailable/error state; manual swaps and the existing VTR faucet remain unaffected. If the BTC chain is reset, old regtest BTC UTXOs/swaps are invalid and the runbook documents the reset.
- No mainnet paths, consensus rules, wallet formats, HTLC formats, or release daemon binaries change.

## Implementation order (for the plan)

1. Sidecar implementation + unit tests.
2. Public compose/Caddy/config example topology + compose smoke.
3. Desktop config typing/start-node peer plumbing + Tauri/Rust tests.
4. TestnetStatusCard BTC faucet UI + frontend tests.
5. Docs/audit updates, bundled testnet config, local verification, full release gate; then operator deployment/field swap verification notes as remaining release evidence.
