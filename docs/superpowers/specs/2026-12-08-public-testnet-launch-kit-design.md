# Public testnet launch kit

**Status: superseded in part 2026-12-16.** The public-testnet overlay is now
enabled on both desktop and daemon (chat Phase 2B-2); the `use_overlay = false`
profile details below record the original 2026-12-08 launch-kit design.

**Status: proposed 2026-12-08.** A self-service public testnet built on the
existing regtest fast-stake chain, with the testnet P2P magic, a seed-hosted
faucet, and a desktop “Get test VTR” flow.

## Intent

The next milestone is a month-long testnet that real users can join and exercise
without operator help. Today the desktop testnet profile is `regtest` with
**mainnet P2P magic** and `isolated=true`; the soak fleet used **testnet magic**
and was isolated. Those profiles cannot talk to each other, and there is no
public seed list or faucet. This kit makes one public profile for seeds and
desktop users, adds a faucet, and gives the testnet a usable onboarding path.

## Goals

- One public testnet profile: regtest fast-stake consensus, testnet P2P magic,
  unisolated P2P, explicit seeds only, no mainnet DHT/GitHub/DNS bootstrap, no
  overlay.
- A seed-hosted faucet route with a fixed drip and address/IP/global cooldowns.
- A desktop testnet configuration (seeds + faucet URL), a status card, and a
  “Get test VTR” action.
- An operator runbook and a two-node smoke that proves a user can join, claim,
  and transact.
- No mainnet consensus change and no mainnet impact.

## Non-goals

- A new testnet genesis or normal 60-second PoS rules; the testnet is the
  regtest fast-stake chain with worthless coins.
- A block explorer.
- A Q-address faucet in v1. The faucet pays the user’s default `V…` address;
  the desktop can send V→Q for PQ testing. A Q faucet is a follow-up.
- Captchas, accounts, or a hosted faucet SaaS.
- Public exposure of any RPC route other than the faucet.

## Approaches considered

1. **Public profile + faucet route on the seed (chosen).** One `--public-testnet`
   profile and separate `--testnet-faucet` / `--testnet-producer` opt-ins on one
   seed. A reverse proxy exposes only the faucet path; the rest of the RPC stays
   private. Smallest deployable unit that still lets users transact.
2. **Public profile + separate faucet service.** Safer RPC isolation but a
   second service, seed API key distribution, and another deployment unit.
3. **Public profile only, manual coins.** No faucet; poor self-service.

## Chain and profile

- **P2P magic:** a distinct public-testnet magic
  `[0x56, 0x54, 0x52, 0x50]` (`VTRP`). Legacy `--testnet` keeps `VTRT`; the
  two chains cannot peer, so a legacy testnet node cannot exchange
  incompatible blocks with the public testnet. The desktop testnet profile
  selects `public_testnet = true` (not the legacy `testnet` flag).
- **Consensus:** `regtest = true`, `regtest_fast_stake = true`, same genesis
  and supply rules as the regtest chain.
- **Networking:** `isolated = false`; `use_dht = false`;
  `bootstrap_enabled = false`; `use_overlay = false`; only explicit
  `extra_seeds` are dialled. P2P `addr`/PEX remains available.
- **Daemon flags:** `--public-testnet` sets the profile above and requires no
  other testnet flags. `--regtest` alone remains isolated. `--testnet` alone
  keeps the legacy mainnet-genesis testnet behavior. `--testnet-faucet`
  exposes the faucet route; `--testnet-producer` runs the block producer;
  `--testnet-producer-address V…` is the coinbase destination and is required
  with the producer. The faucet seed runs all three; follower seeds run none.
- **Data directory:** the desktop uses `<data-dir>/testnet`, as today, so
  mainnet and testnet state never mix.
- **Startup:** log a loud `PUBLIC TESTNET — worthless coins` warning and the
  magic; never start this profile silently.
- **Seeds and epoch:** `vtorrent-ui/public/testnet.json` (bundled with the
  desktop) holds:

  ```json
  {
    "chain_epoch": "2026-12-15T00:00:00Z",
    "reset_at": "2026-12-15T00:00:00Z",
    "seeds": ["seed1.example.org:22526"],
    "faucet_url": "https://seed1.example.org/api/v1/testnet/faucet"
  }
  ```

  The UI fetches `/testnet.json`; an absent file means an empty seed list and a
  disabled faucet. The custom-seed field remains an override. The operator
  replaces the file at packaging time. A missing epoch marker in an existing
  `<data-dir>/testnet` (the old soak chain) or a changed `chain_epoch` makes the
  app stop the node and atomically rename the directory to
  `testnet-backup-<timestamp>` before starting a fresh chain.

## Faucet

- **Routes:** `GET /api/v1/testnet/faucet` returns the drip, cooldowns, and
  global remaining without minting; `POST /api/v1/testnet/faucet` with
  `{ "address": "V…" }` claims. Both are unauthenticated and available only
  when both `public_testnet` and `testnet_faucet` are enabled. The GET path is
  what the status card probes; no claim or cooldown is consumed.
- **Drip:** 100 VTR (100 × COIN). The request cannot choose an amount.
- **Cooldowns:** per address 6 hours, per IP 3 claims per 24 hours, global 200
  claims per 24 hours. The handler returns the remaining cooldown and a
  human-readable error.
- **Single faucet/producer seed:** only the seed started with
  `--testnet-faucet` exposes the route, and only the seed started with
  `--testnet-producer` creates blocks. The desktop points `faucet_url` at that
  seed. Other seeds remain followers. A `tokio` block-creation lock is shared
  by the faucet handler and producer so the two never build competing blocks.
- **Block producer:** every 5 seconds, the producer builds a block containing
  the current mempool transactions plus a coinbase to the configured testnet
  producer address, appends it, and broadcasts it. This confirms ordinary
  sends and swaps without waiting for a faucet claim.
- **Mint path:** the faucet reuses the existing `chain.mint_to_address` path
  and the same creation lock. A claim mints a block immediately; the producer
  resumes from the new tip. No other staker is required on the testnet.
- **Audit:** log every claim with address, IP, txid, and height. Keep the
  in-memory cooldown maps pruned; restart resets the cooldown state (acceptable
  for a testnet, documented).
- **Protection:** the existing `require_api_key` middleware stays on every other
  route. The faucet route has its own body size limit and IP limiter. No
  `X-Forwarded-For` trust by default; operators exposing the RPC behind a proxy
  must document that the peer IP is the proxy’s.

## Desktop

- Replace the current testnet `NodeConfig` (`regtest`, mainnet magic,
  `isolated=true`) with the public profile: `public_testnet=true`,
  `regtest=true`, `regtest_fast_stake=true`, `isolated=false`,
  `use_dht=false`, `bootstrap_enabled=false`, `use_overlay=false`,
  `extra_seeds` from `testnet.json` or the UI override.
- On start, compare `chain_epoch` with the marker inside
  `<data-dir>/testnet`; archive a stale chain as described above and show a
  reset notice. The first public-testnet start archives the old soak chain.
- Add a testnet status card: chain badge, height, peers,
  syncing, faucet URL availability, and the testnet reset date from
  `testnet.json`.
- Add **Get test VTR** on the Dashboard (and the Staking empty state): calls
  the configured faucet URL with the wallet’s default address, shows the drip,
  txid/height, and cooldown errors.
- The network picker’s testnet description changes from “joins the soak
  network” to the public testnet profile and a link to the reset/runbook.
- No faucet action in mainnet mode; the button is hidden and the RPC request is
  refused.

## Operator deployment

- A `scripts/start-public-testnet.sh` or compose profile starts:
  - `seed1`: `--public-testnet --testnet-faucet --testnet-producer
    --testnet-producer-address <V…> --seed <seed2,seed3>`, RPC bound to
    `127.0.0.1` with an API key for protected routes, P2P 22526/tcp+udp.
  - `seed2`/`seed3`: `--public-testnet --seed seed1:22526`, followers.
- A reverse proxy (Caddy/nginx sample in the runbook) exposes only
  `GET/POST /api/v1/testnet/faucet` on the faucet seed; the seed RPC is never
  published directly. P2P 22526/tcp+udp is public on every seed.
- DNS records (or a documented IP list) for the testnet seeds; the
  `testnet.json` resource points at the proxy URL.
- Reset runbook: bump `chain_epoch`, wipe the seed data dirs, restart, and
  announce the reset date. Desktop clients archive their stale testnet chain
  automatically on the epoch change.
- The retired soak fleet is not reused; the public testnet is a separate
  deployment with worthless coins.

## Security and failure modes

- The distinct `VTRP` magic prevents peering with both mainnet and the legacy
  `VTRT` testnet; DHT/GitHub/DNS bootstrap and overlay are off, so a public
  testnet node cannot leak into mainnet discovery.
- The faucet is a mint. The fixed drip and three cooldowns bound abuse; the
  global cap bounds chain growth per day. Restarting the faucet seed resets the
  cooldown maps, which is documented.
- The faucet route is public by design. It must be the only unauthenticated
  write route; a test asserts every other sensitive route still requires the
  API key when configured.
- A single faucet seed is a single point of failure. If it is down, users can
  still sync and transact but cannot claim; the status card shows the faucet
  unavailable.
- A testnet reset invalidates balances and open contracts; the app shows the
  reset date and the runbook explains recovery (new wallet or rescan).

## Tests

- Daemon: `--public-testnet` sets the `VTRP` magic, regtest fast-stake,
  unisolated, DHT/GitHub/DNS/overlay off; `--regtest` alone stays isolated;
  `--testnet` alone keeps `VTRT` and the legacy chain.
- Producer: a public-testnet node with `--testnet-producer` appends a block
  with a mempool transaction within the interval; a node without the flag does
  not produce blocks.
- Faucet: fixed amount, address cooldown, IP cooldown, global cap, invalid
  address, GET status does not mint, non-public mode returns not-found, other
  sensitive routes still require the API key.
- Epoch: a `testnet.json` epoch change archives the old desktop testnet data
  dir and starts from genesis; a missing marker on the old soak chain is
  treated as stale.
- Desktop: testnet profile fields and seed parsing; faucet URL from
  `testnet.json`; Get test VTR calls the configured URL and surfaces cooldown
  errors; no faucet in mainnet mode.
- Smoke: two nodes with `--public-testnet` (one faucet seed, one follower)
  connect over testnet magic, the follower claims a drip, the block propagates,
  and the follower sees the balance.
- Full Tauri/UI/fmt/clippy gates.

## Rollout

- No mainnet consensus change; the daemon binary changes only for the new
  flags and the testnet faucet route.
- Update `docs/explorer-faucet-policy.md` with the testnet faucet policy,
  `docs/mainnet-readiness.md` with the public testnet item, the desktop
  network copy, and the release notes.
- The first public testnet deployment is an operator step; the app ships with
  an empty `testnet.json` until the seed addresses and faucet URL are known.

## Open decisions settled

- Regtest fast-stake chain over a distinct `VTRP` magic: chosen.
- Seed-hosted faucet route behind a reverse-proxy allowlist: chosen.
- A seed block producer confirms ordinary transactions every 5 seconds: chosen.
- Chain-epoch mismatch archives the old testnet data dir: chosen.
- A public `GET` faucet status route does not mint: chosen.
- Fixed 100 VTR drip, address 6 h, IP 3/day, global 200/day: defaults; operator
  may tune the global cap in the runbook.
- V-address faucet only in v1; V→Q conversion in the desktop.
