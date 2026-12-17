# Shared Bitcoin Regtest Test Environment Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Give public-testnet testers a shared Bitcoin regtest node and fixed-drip BTC faucet, automatically configured in the desktop testnet profile, so independent testers can complete VTR/BTC swaps without running Bitcoin Core.

**Architecture:** Add a `btc` bitcoind service and a testnet-only Python HTTP faucet/miner sidecar to `docker/testnet/public`, expose only the faucet through Caddy, and add optional `btc_peer`/`btc_faucet_url` fields to `testnet.json`. Desktop startup applies the bundled BTC peer before the SPV loop starts, and `TestnetStatusCard` shows faucet status plus a **Get test BTC** action using the current regtest BTC address.

**Tech Stack:** Docker Compose, Bitcoin Core 26 regtest, Python 3 stdlib sidecar/tests, Rust/Tauri 2, React/TypeScript/Tailwind, Vitest, Caddy.

**Spec:** [docs/superpowers/specs/2026-12-17-shared-btc-testnet-design.md](../specs/2026-12-17-shared-btc-testnet-design.md)

## Global Constraints

- Work only on `feat/shared-btc-testnet`; do not push or merge without the user's choice. Keep v2.0.0 frozen.
- No consensus, mainnet, wallet-format, HTLC, or BTC SPV verification changes. No new Rust/frontend dependencies. Sidecar uses Python 3 standard library only.
- Exact defaults: faucet drip `10_000_000` sats (0.1 BTC), address cooldown `3600` s, IP window `86400` s with limit `5`, global limit `500` per 24h, active mining interval `10` s, active window `90` s, idle mining interval `60` s.
- Ports: bitcoind RPC `18443` internal only (never published); P2P `18444` internal, published as `${BTC_P2P_BIND:-0.0.0.0}:${BTC_P2P_PORT:-18448}:18444/tcp`.
- Secret: `secrets/btc-rpc-password` (0600, gitignored) mounted read-only into `btc` and `btc-faucet`; the `btc` wrapper entrypoint writes internal `bitcoin.conf` with mode 0600 before `exec bitcoind`; never log or commit the password.
- Caddy exposes only `/api/v1/testnet/faucet` -> `seed1:22525` and `/api/v1/testnet/btc-faucet` -> `btc-faucet:8080`; all other paths remain 404.
- Faucet HTTP responses match the existing VTR faucet JSON shapes (`enabled`, `drip_satoshis`, `address_cooldown_secs`, `ip_cooldown_secs`, `global_limit`, `global_remaining`; claim `address`, `amount_satoshis`, `txid`, `block_height`, `cooldown_secs`); errors are JSON `{"error":"..."}`. Status/claim return 503 when bitcoind/wallet is unavailable.
- `testnet.json` fields are optional: `btc_peer` and `btc_faucet_url`; bundled targets are `seed3.vtorrent.org:18448` and `https://seed3.vtorrent.org/api/v1/testnet/btc-faucet`. Missing/empty values keep manual Settings behavior.
- Desktop `start_node` adds optional `btc_peer` (`btcPeer` from JS). Precedence: non-empty `VTORRENT_BTC_PEER` env > supplied peer > none. Validate supplied peers as `host:port` before starting; set `rpc_state.btc_peer` before spawning the BTC sync loop.
- No BTC address rotation: desktop claims to its current regtest address; 0.1 BTC drip is intentionally large enough for many swaps.
- Use `TMPDIR="$PWD/target/test-tmp" TMP="$PWD/target/test-tmp" TEMP="$PWD/target/test-tmp"` for cargo/frontend commands (mkdir `target/test-tmp` first). From `vtorrent-ui`, use `TMPDIR="$PWD/../target/test-tmp" TMP="$PWD/../target/test-tmp" TEMP="$PWD/../target/test-tmp"`.
- Compose/Caddy smoke requires Docker; attempt it and record honestly if the environment cannot run it. Final release gate uses `RUN_DESKTOP_E2E=1 scripts/release-check.sh` on a clean tree.

## Review Focus

1. **Public faucet abuse and bad input:** invalid/wrong-network addresses, oversized bodies, duplicate claims within cooldown, exhausted IP/global limits, and bitcoind send failures must be rejected/503 without consuming limits or exposing RPC/wallet secrets; tests in Tasks 1 and 2.
2. **Secret and network isolation:** the RPC password must not appear in argv/docker inspect or logs; bitcoind RPC must have no published host port; only allowlisted Caddy paths resolve; missing secret or unhealthy bitcoind must fail safely; tests/smoke in Tasks 1, 2, 5.
3. **Restart/recovery idempotency:** an unfunded/partial/recreated faucet wallet must recover by bounded mining to maturity, a funded restart must not remine, and unavailable/unfunded service must report 503 rather than healthy; cooldown state reset on restart is documented; tests in Task 1 and runbook in Task 5.
4. **Desktop startup/config fallback:** missing/empty bundled BTC fields must keep manual peer flow working; invalid configured peer must fail before node startup; env override must win; mainnet behavior and manual Settings override must remain unchanged; tests in Task 3 and 4.
5. **Mining/confirmation and concurrency:** faucet claims include the transaction and return block height, active/idle mining advances six confirmations within the active window without runaway chain growth, and claim/miner RPC calls cannot race; tests in Task 1 and compose smoke in Task 2.

---

### Task 1: BTC faucet and mining sidecar

**Files:**
- Create: `docker/testnet/public/btc-faucet/btc_faucet.py`
- Create: `docker/testnet/public/btc-faucet/Dockerfile`
- Test: `docker/testnet/public/btc-faucet/test_btc_faucet.py`

**Interfaces:**
- Consumes: nothing from other tasks; internal bitcoind JSON-RPC at `BTC_RPC_URL` with Basic auth from `BTC_RPC_USER`/`BTC_RPC_PASSWORD_FILE`.
- Produces (used by compose/smoke in Task 2):
```python
# env-config names/defaults exactly as in Global Constraints
def load_config(env: Mapping[str, str] = os.environ) -> Config: ...
class RpcError(Exception): ...
class FaucetError(Exception):
    status: int
    message: str
class BitcoinRpc:
    def __init__(self, url: str, user: str, password: str, timeout: float = 10.0): ...
    def call(self, method: str, params: list | None = None) -> object: ...
    def call_wallet(self, wallet: str, method: str, params: list | None = None) -> object: ...
class FaucetLimits:
    def __init__(self, address_cooldown_secs: int, ip_window_secs: int, ip_limit: int, global_limit: int): ...
    def prune(self, now: float) -> None: ...
    def address_remaining(self, address: str, now: float) -> int: ...  # 0 = allowed
    def ip_allowed(self, client_ip: str, now: float) -> bool: ...
    def global_remaining(self, now: float) -> int: ...
    def record(self, address: str, client_ip: str, now: float) -> None: ...
def ensure_wallet(rpc: BitcoinRpc, wallet_name: str) -> None: ...
def ensure_funded(rpc: BitcoinRpc, wallet_name: str, miner_address: str, drip_sats: int) -> None: ...
def should_mine(now: float, mempool_nonempty: bool, last_activity: float, last_block: float, config: Config) -> bool: ...
class FaucetService:
    def __init__(self, rpc: BitcoinRpc, config: Config, limits: FaucetLimits | None = None, now=time.time): ...
    def status(self) -> dict: ...
    def claim(self, address: str, client_ip: str) -> dict: ...
    def note_activity(self) -> None: ...
    def mine_once(self) -> int: ...  # returns new block height
    def run_miner(self, stop_event: threading.Event) -> None: ...
def serve(config: Config, stop_event: threading.Event | None = None) -> None: ...
```
- HTTP endpoints: `GET /api/v1/testnet/btc-faucet` and `POST /api/v1/testnet/btc-faucet` on `BTC_FAUCET_HTTP_ADDR`; `ThreadingHTTPServer`; body cap 4096 bytes; `TRUST_PROXY`/`BTC_FAUCET_TRUST_PROXY=1` uses first `X-Forwarded-For` IP, otherwise peer IP.
- `claim(address, client_ip)` flow: trim/validate regtest address through bitcoind `validateaddress` (require `isvalid` and `bcrt1` prefix), enforce limits, `sendtoaddress` in BTC units (`drip_sats / 1e8`), mine one block immediately to the miner address (so response includes block height), record limits only after send success, update activity timestamp, return claim JSON. Missing/unfunded/wallet/RPC failures raise `FaucetError(503, ...)`.
- `ensure_wallet`: load wallet, create if absent, verify loaded. `ensure_funded`: if wallet mature/spendable balance (`getbalances` mine.trusted, or equivalent) is below one drip, mine 101 blocks to `miner_address`, verify balance; if still below drip raise `RpcError`. Funded restart must not mine.
- `run_miner`: poll every ≤2s; track mempool non-empty as activity; `should_mine` returns true when mempool non-empty or `now - last_activity <= active_window` with `now - last_block >= active_interval`, else when `now - last_block >= idle_interval`; serializes mining/claim wallet operations with a lock.
- `Dockerfile`: `FROM python:3.12-alpine`, copy `btc_faucet.py` to `/app/btc_faucet.py`, `EXPOSE 8080`, `ENTRYPOINT ["python3", "/app/btc_faucet.py"]` (runs as root for testnet secret-file compatibility).

- [ ] **Step 1: Write failing Python unittest suite**
```python
# test_btc_faucet.py, stdlib unittest only; use fake BitcoinRpc recording calls and injected now values
status_shape_is_read_only_and_reports_limits:
  # GET/status returns enabled/drip 10000000/cooldowns/global_remaining; no send/mine calls.
claim_validates_address_and_sends_fixed_drip_then_mines:
  # invalid address / mainnet-style address -> FaucetError 400, no send/mine/limit record;
  # valid bcrt1 address -> validateaddress called, sendtoaddress(amount=0.1 BTC), generate 1 block,
  # returns amount_satoshis 10000000, 64-hex txid, block_height, cooldown_secs 3600.
claim_enforces_address_ip_and_global_limits:
  # same address within 3600s rejected; 6th claim from one IP in 86400s rejected; global 500 rejected;
  # expired entries prune; each rejection does not send/mine.
rpc_failure_does_not_consume_cooldown_and_returns_503:
  # validateaddress/sendtoaddress/generate failures raise FaucetError(503) and leave limits unchanged;
  # status also returns 503 when wallet/RPC unavailable.
startup_mining_recovers_unfunded_wallet_and_skips_when_funded:
  # unfunded wallet -> ensure_wallet creates/loads, ensure_funded mines 101 blocks, funding verified;
  # funded wallet -> no generate call; still-unfunded after mining -> error/503.
mining_schedule_uses_active_window_and_idle_interval:
  # active window after activity mines at 10s; idle mines at 60s; no mining before interval;
  # claim updates activity; concurrent claim/mine path uses the lock.
proxy_header_trust_is_explicit:
  # TRUST_PROXY=0 ignores X-Forwarded-For; TRUST_PROXY=1 uses first XFF value; body >4096 rejected.
```
- [ ] **Step 2: Run focused tests to verify failure**

Run: `python3 -m unittest discover -s docker/testnet/public/btc-faucet -p 'test_*.py' -v`
Expected: FAIL because module/implementation does not exist.

- [ ] **Step 3: Implement `btc_faucet.py` and `Dockerfile`.**

Implement env parsing, JSON-RPC client (Basic auth, wallet path `/wallet/<name>`, timeout, RPC error mapping), limits, startup wallet/funding, miner thread, HTTP handler, and claim/status endpoints. Keep error text bounded and never include the password. Ensure `SIGTERM`/`KeyboardInterrupt` stop the miner/server cleanly.

- [ ] **Step 4: Run tests to verify pass**

Run: `python3 -m unittest discover -s docker/testnet/public/btc-faucet -p 'test_*.py' -v`
Expected: all sidecar tests PASS.

- [ ] **Step 5: Commit**

```bash
git add docker/testnet/public/btc-faucet/btc_faucet.py docker/testnet/public/btc-faucet/Dockerfile docker/testnet/public/btc-faucet/test_btc_faucet.py
git commit -m "feat(testnet): add regtest BTC faucet sidecar"
```

---

### Task 2: Public bundle compose/Caddy wiring and compose smoke

**Files:**
- Create: `docker/testnet/public/btc/bitcoin-entrypoint.sh`
- Modify: `docker/testnet/public/docker-compose.yml`
- Modify: `docker/testnet/public/Caddyfile`
- Modify: `docker/testnet/public/Caddyfile.tls.example`
- Modify: `docker/testnet/public/.env.example`
- Modify: `docker/testnet/public/testnet.json.example`
- Modify: `scripts/smoke/public-testnet-compose.sh`

**Interfaces:**
- Consumes: Task 1 sidecar image context `./btc-faucet`, endpoints, env defaults, secret path `/run/secrets/btc-rpc-password`.
- Produces: services `btc` and `btc-faucet`, dedicated network `vtr-testnet-btc` (subnet `172.29.0.0/24`) joined by `btc`, `btc-faucet`, and `caddy`; `btc` publishes `${BTC_P2P_BIND:-0.0.0.0}:${BTC_P2P_PORT:-18448}:18444/tcp`; no host port for `18443` or sidecar `8080`; Caddy routes both faucet paths.

- [ ] **Step 1: Create `docker/testnet/public/btc/bitcoin-entrypoint.sh` with mode 755**

Script must:
- `set -eu`; read `/run/secrets/btc-rpc-password` (fail clearly if missing/empty), never echo it.
- Write `/home/bitcoin/.bitcoin/bitcoin.conf` with umask 077 containing `regtest=1`, `server=1`, `txindex=1`, `peerblockfilters=1`, `blockfilterindex=1`, `fallbackfee=0.0002`, `rpcbind=0.0.0.0`, `rpcallowip=172.29.0.0/24`, `rpcport=18443`, `port=18444`, `listen=1`, `rpcuser=vtrbtc`, `rpcpassword=<secret>`.
- `exec bitcoind -conf=/home/bitcoin/.bitcoin/bitcoin.conf -printtoconsole=1`.

- [ ] **Step 2: Update `docker/testnet/public/docker-compose.yml`**

Add:
- `btc` service: `image: ${BTC_IMAGE:-bitcoin/bitcoin:26}`, `user: "0:0"`, `container_name: vtr-testnet-btc`, `restart: unless-stopped`, `depends_on` none, `entrypoint: ["/bin/sh", "/usr/local/bin/bitcoin-entrypoint.sh"]`, no `command`, volumes `./data/btc:/home/bitcoin/.bitcoin`, `./btc/bitcoin-entrypoint.sh:/usr/local/bin/bitcoin-entrypoint.sh:ro`, `./secrets/btc-rpc-password:/run/secrets/btc-rpc-password:ro`; ports `${BTC_P2P_BIND:-0.0.0.0}:${BTC_P2P_PORT:-18448}:18444/tcp`; network `vtr-testnet-btc`; healthcheck `CMD-SHELL` `bitcoin-cli -regtest -conf=/home/bitcoin/.bitcoin/bitcoin.conf getblockchaininfo >/dev/null` with interval/timeout/retries/start_period.
- `btc-faucet` service: `build: { context: ./btc-faucet }`, `image: ${BTC_FAUCET_IMAGE:-vtorrent/btc-faucet:testnet}`, `user: "0:0"`, `container_name: vtr-testnet-btc-faucet`, `restart: unless-stopped`, `depends_on: { btc: { condition: service_healthy } }`, environment values matching Task 1 env names (`BTC_RPC_URL: http://btc:18443`, `BTC_RPC_USER: vtrbtc`, `BTC_RPC_PASSWORD_FILE: /run/secrets/btc-rpc-password`, `BTC_WALLET: testnet-faucet`, `BTC_FAUCET_HTTP_ADDR: 0.0.0.0:8080`, `${BTC_FAUCET_*}` defaults as design, `BTC_FAUCET_TRUST_PROXY: "1"`), secret mount read-only, network `vtr-testnet-btc`, healthcheck GET `http://127.0.0.1:8080/api/v1/testnet/btc-faucet` via Python.
- `caddy` joins both `vtr-public-testnet` and `vtr-testnet-btc`, depends_on seed1 and btc-faucet.
- Add `vtr-testnet-btc` network with IPAM subnet `172.29.0.0/24` (keep existing `vtr-public-testnet`).

- [ ] **Step 3: Update Caddyfiles, `.env.example`, and `testnet.json.example`**

- `Caddyfile` and `Caddyfile.tls.example`: keep existing `@faucet` path -> `seed1:22525`; add `@btc_faucet path /api/v1/testnet/btc-faucet` -> `reverse_proxy btc-faucet:8080`; `respond 404` last.
- `.env.example`: add `BTC_P2P_BIND=0.0.0.0`, `BTC_P2P_PORT=18448`, `BTC_FAUCET_IMAGE=vtorrent/btc-faucet:testnet`, and optional faucet/mining env defaults (`BTC_FAUCET_DRIP_SATS=10000000`, `BTC_FAUCET_ADDRESS_COOLDOWN_SECS=3600`, `BTC_FAUCET_IP_COOLDOWN_SECS=86400`, `BTC_FAUCET_IP_LIMIT=5`, `BTC_FAUCET_GLOBAL_LIMIT=500`).
- `docker/testnet/public/testnet.json.example`: add optional `"btc_peer": "testnet.example.org:18448"` and `"btc_faucet_url": "https://testnet.example.org/api/v1/testnet/btc-faucet"`.

- [ ] **Step 4: Extend `scripts/smoke/public-testnet-compose.sh`**

Copy `$BUNDLE/btc` and `$BUNDLE/btc-faucet` into `$WORK`; create `$WORK/secrets/btc-rpc-password` (32 random bytes hex, chmod 600); export `BTC_P2P_BIND=127.0.0.1`, `BTC_P2P_PORT` (default 18458), `BTC_FAUCET_IMAGE` if needed; set `BTC_RPC_PASSWORD_FILE` not needed on host. Add waits/assertions:
- Wait for `http://127.0.0.1:${FAUCET_PORT}/api/v1/testnet/btc-faucet` status `enabled: true`, drip `10000000`.
- Generate a `bcrt1` address with `compose exec -T btc bitcoin-cli -regtest -conf=/home/bitcoin/.bitcoin/bitcoin.conf -rpcwallet=testnet-faucet getnewaddress`.
- POST claim through Caddy; assert `amount_satoshis` 10000000, 64-hex txid, numeric block height; duplicate claim is rejected with 4xx/error JSON; invalid address (e.g. `not-an-address`) returns 4xx.
- Poll `gettransaction <txid>` via bitcoin-cli until `confirmations >= 6` (timeout ~120s).
- Assert `compose port btc 18443` is empty; assert `http://127.0.0.1:${FAUCET_PORT}/api/v1/info` still fails/404.
- Keep all existing VTR faucet/sync/send assertions green.

- [ ] **Step 5: Verify syntax/config and smoke**

Run:
```bash
python3 -m unittest discover -s docker/testnet/public/btc-faucet -p 'test_*.py' -v
bash -n scripts/smoke/public-testnet-compose.sh
TESTNET_IMAGE=vtorrent/node:testnet PUBLIC_IP=127.0.0.1 PRODUCER_ADDRESS=VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k docker compose -f docker/testnet/public/docker-compose.yml config -q
TESTNET_IMAGE=vtorrent/node:testnet PUBLIC_IP=127.0.0.1 PRODUCER_ADDRESS=VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k docker compose -f docker/testnet/public/docker-compose.yml -f docker/testnet/public/docker-compose.tls.yml config -q
```
Expected: unit tests pass; shell syntax and both compose configs exit 0. Attempt `bash scripts/smoke/public-testnet-compose.sh` with a built testnet image if Docker and the image are available (build via documented `git archive` command if needed); record exact pass/failure or why it could not run.

- [ ] **Step 6: Commit**

```bash
git add docker/testnet/public/btc/bitcoin-entrypoint.sh docker/testnet/public/docker-compose.yml docker/testnet/public/Caddyfile docker/testnet/public/Caddyfile.tls.example docker/testnet/public/.env.example docker/testnet/public/testnet.json.example scripts/smoke/public-testnet-compose.sh
git commit -m "feat(testnet): wire shared BTC regtest service into public bundle"
```

---

### Task 3: Desktop testnet config and start-node BTC peer plumbing

**Files:**
- Modify: `vtorrent-ui/src/hooks/useTestnetConfig.ts`
- Create: `vtorrent-ui/src/hooks/useTestnetConfig.test.ts`
- Modify: `vtorrent-ui/src/hooks/useWallet.tsx`
- Modify: `vtorrent-ui/src/hooks/useWallet.test.tsx`
- Modify: `vtorrent-ui/src/components/TestnetStatusCard.test.tsx` (fixture fields only)
- Modify: `vtorrent-ui/public/testnet.json`
- Modify: `vtorrent-tauri/src/commands/node.rs`
- Modify: `vtorrent-tauri/src/commands/settings.rs`
- Modify: `vtorrent-tauri/src/commands/node/tests.rs`
- Modify: `vtorrent-tauri/src/commands/test_support.rs`

**Interfaces:**
- Consumes: existing `validate_btc_peer` in `commands/settings.rs`; existing `loadTestnetConfig`/`start_node` flow; existing testnet start-node journey harness.
- Produces:
```ts
export interface TestnetConfig {
  chainEpoch: string
  resetAt: string
  seeds: string[]
  faucetUrl: string
  btcPeer: string
  btcFaucetUrl: string
}
// loadTestnetConfig parses optional btc_peer / btc_faucet_url; missing -> ''
// useWallet.startNode accepts optional btcPeer and invokes start_node with { network, seeds, chainEpoch, btcPeer }
```
```rust
// vtorrent-tauri/src/commands/settings.rs
pub(crate) fn validate_btc_peer(peer: &str) -> Result<()> { ... }

// vtorrent-tauri/src/commands/node.rs
pub(crate) fn select_start_btc_peer(
    env_peer: Option<String>,
    configured_peer: Option<String>,
) -> crate::error::Result<Option<String>>;

pub async fn start_node(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    network: Option<String>,
    seeds: Option<Vec<String>>,
    chain_epoch: Option<String>,
    btc_peer: Option<String>,
) -> Result<NodeInfoResult>;

pub(crate) async fn start_node_with_app<R: tauri::Runtime + 'static>(
    app: tauri::AppHandle<R>,
    state: tauri::State<'_, AppState>,
    network: Option<String>,
    seeds: Option<Vec<String>>,
    chain_epoch: Option<String>,
    btc_peer: Option<String>,
) -> Result<NodeInfoResult>;
```
- `select_start_btc_peer`: trim/filter empty values; validate non-empty configured peer via `validate_btc_peer` (return `InvalidInput` before node work); non-empty env peer wins over configured peer; returns effective peer or None.
- `start_node_with_app`: compute effective peer early using `select_start_btc_peer(std::env::var("VTORRENT_BTC_PEER").ok(), btc_peer)?`; set `rpc_state.btc_peer` before `run_sync_loop` (replacing the existing standalone env assignment). Mainnet behavior unchanged when None.

- [ ] **Step 1: Write failing frontend config/start tests**

- `useTestnetConfig.test.ts`: mock `fetch('/testnet.json')`; test `btc_peer`/`btc_faucet_url` parse to `btcPeer`/`btcFaucetUrl`; missing/empty fields default to `''`; existing fields unchanged; request failure rejects as before.
- Extend `useWallet.test.tsx`: existing testnet `createWallet` test config includes `btc_peer: 'seed3.vtorrent.org:18448'` and expects `start_node` payload `{ network:'testnet', seeds:['seed1.example:22526'], chainEpoch:'epoch-1', btcPeer:'seed3.vtorrent.org:18448' }`; add mainnet start test (mock wallet start) expecting `btcPeer: null`; verify explicit `btcPeer` option not overwritten by config.

Run from `vtorrent-ui`:
`TMPDIR="$PWD/../target/test-tmp" TMP="$PWD/../target/test-tmp" TEMP="$PWD/../target/test-tmp" pnpm test -- src/hooks/useTestnetConfig.test.ts src/hooks/useWallet.test.tsx`
Expected: FAIL because fields/argument/helper absent.

- [ ] **Step 2: Write failing Rust start-node tests**

Add to `commands/node/tests.rs`:
```rust
select_start_btc_peer_prefers_env_validates_configured_and_ignores_blank:
  // configured valid -> Some; blank -> None; invalid "bad-peer" -> Err(InvalidInput);
  // env "env.example:18448" overrides configured "cfg.example:18448".
start_node_rejects_invalid_btc_peer_before_starting:
  // mock app/state; start_node_with_app(network testnet, None, None, Some("bad-peer"))
  // returns InvalidInput and leaves state.node empty.
desktop_journey_applies_configured_btc_peer_before_sync:
  // extend existing desktop_journey_create_join_faucet_send or add fixture start with
  // btc_peer Some("seed3.vtorrent.org:18448"); assert handle.rpc_state.btc_peer is Some(peer)
  // and btc_network is Regtest after start; pass None for existing calls updated.
```
Update all `start_node`/`start_node_with_app` call sites (`commands/test_support.rs`, `commands/node/tests.rs`) with the new argument.

Run: `mkdir -p target/test-tmp && TMPDIR="$PWD/target/test-tmp" TMP="$PWD/target/test-tmp" TEMP="$PWD/target/test-tmp" cargo test -p vtorrent-tauri commands::node::tests`
Expected: FAIL because signature/helper absent.

- [ ] **Step 3: Implement config/UI/backend plumbing**

- `useTestnetConfig.ts`: add fields and parsers; update `EMPTY`.
- `useWallet.tsx`: add `btcPeer?: string` to startNode options type; for `network === 'testnet'`, load config whenever any of chainEpoch/seeds/btcPeer is missing, preserve explicit inputs, fill missing from config; invoke `start_node` with `btcPeer: btcPeer ?? null`. Update other `startNode` callback type annotations/call sites if needed.
- Update `TestnetStatusCard.test.tsx` config fixture with empty `btcPeer`/`btcFaucetUrl` so required `TestnetConfig` fields typecheck; Task 4 adds the BTC UI tests.
- `vtorrent-ui/public/testnet.json`: add `"btc_peer": "seed3.vtorrent.org:18448"` and `"btc_faucet_url": "https://seed3.vtorrent.org/api/v1/testnet/btc-faucet"` while preserving existing fields.
- `settings.rs`: make `validate_btc_peer` `pub(crate)`.
- `node.rs`: add select helper and new arg; validate/set peer before sync loop; update command signature/registration (Tauri auto maps camelCase `btcPeer`).
- `test_support.rs` and node tests: update calls/fixtures and add tests.

- [ ] **Step 4: Run focused and crate tests**

From repo root:
```bash
mkdir -p target/test-tmp
TMPDIR="$PWD/target/test-tmp" TMP="$PWD/target/test-tmp" TEMP="$PWD/target/test-tmp" cargo test -p vtorrent-tauri commands::node::tests
TMPDIR="$PWD/target/test-tmp" TMP="$PWD/target/test-tmp" TEMP="$PWD/target/test-tmp" cargo test -p vtorrent-tauri commands::settings::tests
cd vtorrent-ui && TMPDIR="$PWD/../target/test-tmp" TMP="$PWD/../target/test-tmp" TEMP="$PWD/../target/test-tmp" pnpm test -- src/hooks/useTestnetConfig.test.ts src/hooks/useWallet.test.tsx && pnpm exec tsc --noEmit
```
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add vtorrent-ui/src/hooks/useTestnetConfig.ts vtorrent-ui/src/hooks/useTestnetConfig.test.ts vtorrent-ui/src/hooks/useWallet.tsx vtorrent-ui/src/hooks/useWallet.test.tsx vtorrent-ui/public/testnet.json vtorrent-tauri/src/commands/node.rs vtorrent-tauri/src/commands/settings.rs vtorrent-tauri/src/commands/node/tests.rs vtorrent-tauri/src/commands/test_support.rs
git commit -m "feat(testnet): apply bundled BTC peer from testnet config"
```

---

### Task 4: Testnet status card BTC faucet UI

**Files:**
- Modify: `vtorrent-ui/src/hooks/useBtc.tsx` (export `fetchBtcAddress`)
- Modify: `vtorrent-ui/src/components/TestnetStatusCard.tsx`
- Modify: `vtorrent-ui/src/components/TestnetStatusCard.test.tsx`

**Interfaces:**
- Consumes: Task 1/2 `/api/v1/testnet/btc-faucet` response shapes; Task 3 `TestnetConfig.btcFaucetUrl`; existing `testnetFaucetStatus`, `requestTestnetFaucet` in `hooks/useNode.tsx`; existing `get_btc_address` command via `fetchBtcAddress`.
- Produces:
```ts
// useBtc.tsx
export async function fetchBtcAddress(): Promise<string>; // existing private helper exported; Tauri invoke get_btc_address / RPC fallback
// TestnetStatusCard props unchanged
// new testids: testnet-btc-faucet-claim, testnet-btc-faucet-result, testnet-btc-faucet-error
```
- Component behavior: when `network === 'testnet'` and `config.btcFaucetUrl` non-empty, fetch faucet status with `testnetFaucetStatus(config.btcFaucetUrl)` and resolve `fetchBtcAddress()` (skip/clear when node missing; show `BTC wallet not ready` if address lookup fails). Render BTC section inside the existing card: `BTC faucet: 0.1 BTC per claim · N claims left today` (or unavailable/checking/not configured), a **Get test BTC** button disabled while busy, without URL, or without address, calling `requestTestnetFaucet(config.btcFaucetUrl, btcAddress)`; success text with formatted BTC amount (0.1 BTC) + txid + block height; errors via existing `formatInvokeError(..., 'BTC faucet claim failed')` rendering escaped text. Keep VTR faucet controls and mainnet hidden behavior unchanged. No status/address fetch when URL empty or network not testnet.

- [ ] **Step 1: Write failing component tests**

Extend `TestnetStatusCard.test.tsx` mocks with `../hooks/useBtc` `fetchBtcAddress` (default resolves `bcrt1qtestaddress`); keep fixture `btcPeer`/`btcFaucetUrl` empty for existing tests and use `{ ...config, btcFaucetUrl: 'https://faucet.example/api/v1/testnet/btc-faucet' }` in BTC tests so existing VTR-only tests do not fetch BTC state. Add:
```tsx
shows_btc_faucet_status_and_claims_to_btc_address:
  // renders 0.1 BTC per claim and enables testnet-btc-faucet-claim;
  // click -> requestTestnetFaucet called once with btcFaucetUrl and bcrt1qtestaddress;
  // result testid shows 0.1 BTC, txid, block height.
btc_faucet_disabled_and_unavailable_states:
  // fetchBtcAddress rejects -> shows BTC wallet not ready and disables claim;
  // config.btcFaucetUrl '' -> shows not configured and disables; no claim call.
btc_faucet_claim_error_is_inline:
  // rejected claim with {message:'...cooldown...'} shows testnet-btc-faucet-error with message;
  // mainnet render hides both VTR and BTC controls.
```
Run from `vtorrent-ui`: `TMPDIR="$PWD/../target/test-tmp" TMP="$PWD/../target/test-tmp" TEMP="$PWD/../target/test-tmp" pnpm test -- src/components/TestnetStatusCard.test.tsx`
Expected: FAIL because BTC UI/address helper absent.

- [ ] **Step 2: Implement hook export and component**

Export `fetchBtcAddress` from `useBtc.tsx`; add BTC state/effects and section to `TestnetStatusCard.tsx`; add local BTC formatting helper (strip trailing zeros, display 0.1 BTC) and bounded display/error handling. Use cancellation flags for effects and disable button during claim.

- [ ] **Step 3: Run focused tests and frontend checks**

From `vtorrent-ui`:
```bash
TMPDIR="$PWD/../target/test-tmp" TMP="$PWD/../target/test-tmp" TEMP="$PWD/../target/test-tmp" pnpm test -- src/components/TestnetStatusCard.test.tsx
TMPDIR="$PWD/../target/test-tmp" TMP="$PWD/../target/test-tmp" TEMP="$PWD/../target/test-tmp" pnpm test && TMPDIR="$PWD/../target/test-tmp" TMP="$PWD/../target/test-tmp" TEMP="$PWD/../target/test-tmp" pnpm lint && pnpm exec tsc --noEmit
```
Expected: PASS.

- [ ] **Step 4: Commit**

```bash
git add vtorrent-ui/src/hooks/useBtc.tsx vtorrent-ui/src/components/TestnetStatusCard.tsx vtorrent-ui/src/components/TestnetStatusCard.test.tsx
git commit -m "feat(ui): add shared testnet BTC faucet claim"
```

---

### Task 5: Documentation, deployment notes, and full release gate

**Files:**
- Modify: `docs/public-testnet.md`
- Modify: `docs/testnet-vision.md`
- Modify: `docs/torrent-testnet-audit-2026-12-14.md`
- Modify: `docs/superpowers/plans/2026-12-17-shared-btc-testnet.md` only if status checkboxes/report references needed (do not rewrite history)
- Optional: `docs/rpc-api.md` only if clarifying daemon flags/reference; no new daemon RPC route.

**Interfaces:**
- Consumes: all prior tasks and their verification evidence.
- Produces: accurate operator/runbook documentation and final gate evidence; no code changes expected in this task.

- [ ] **Step 1: Update docs honestly**

- `docs/public-testnet.md`: add Bitcoin regtest section covering:
  - services `btc`, `btc-faucet`, Caddy allowlist routes, published P2P port `18448`, private RPC, `secrets/btc-rpc-password` creation (`head -c 32 /dev/urandom | od -An -tx1 | tr -d ' \n' > secrets/btc-rpc-password && chmod 600`), `docker compose up -d --build`, firewall opening TCP `18448`, TLS Caddyfile update.
  - faucet defaults (0.1 BTC, 3600s address cooldown, 5/IP/24h, 500 global/24h), in-memory cooldown reset on restart, status/claim curl examples, `testnet.json` `btc_peer`/`btc_faucet_url`, desktop **Get test BTC** flow, manual settings override, daemon CLI flags (`--btc-regtest --btc-peer seed3.vtorrent.org:18448` plus BTC seed flags).
  - reset procedure: stop `btc`/`btc-faucet`, remove `./data/btc`, restart; resets chain/wallet and invalidates open regtest BTC/swap state; recovery behavior on unfunded/partial wallet startup; operator deployment checklist for `seed3.vtorrent.org`.
  - verify command(s): sidecar unittest and compose smoke (note Docker requirement).
- `docs/testnet-vision.md`: update in-client exchange paragraph/open decision to note shared regtest service/faucet implemented (local compose evidence; live field validation pending).
- `docs/torrent-testnet-audit-2026-12-14.md`: update Exchange/shared BTC rows and P0/release-evidence narrative to say shared regtest service/faucet + desktop config/Get test BTC are implemented with local compose smoke and targeted tests; clearly list live seed deployment and independent-client swap field journey as remaining release evidence (do not mark them verified until actually run). Update open decisions table testnet Bitcoin environment row accordingly.

- [ ] **Step 2: Commit docs**

```bash
git add docs/public-testnet.md docs/testnet-vision.md docs/torrent-testnet-audit-2026-12-14.md
git commit -m "docs(testnet): document shared BTC regtest environment"
```

- [ ] **Step 3: Run final verification on clean tree**

```bash
python3 -m unittest discover -s docker/testnet/public/btc-faucet -p 'test_*.py' -v
mkdir -p target/test-tmp
TMPDIR="$PWD/target/test-tmp" TMP="$PWD/target/test-tmp" TEMP="$PWD/target/test-tmp" pnpm --dir vtorrent-ui build
git status --short
TMPDIR="$PWD/target/test-tmp" TMP="$PWD/target/test-tmp" TEMP="$PWD/target/test-tmp" RUN_DESKTOP_E2E=1 scripts/release-check.sh
```
Expected: sidecar tests pass; frontend build succeeds and tree remains clean (dist is ignored); full release gate `result=ok` with workspace/frontend/torrent-tools tests, desktop E2E, audit, and `.deb` package verification. Record exact counts/artifact size/SHA and any limitation (e.g., compose smoke not runnable without Docker/testnet image). If Docker and testnet image are available, also run `bash scripts/smoke/public-testnet-compose.sh` and record its result; otherwise report the exact reason it was not run.

- [ ] **Step 4: Whole-branch review handoff**

Run the whole-branch review against spec + plan after all tasks; fix load-bearing findings in one wave with scoped re-review, and re-run the full gate if code changes. Do not push or merge without the user's choice.
