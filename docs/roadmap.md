# vTorrent-NG Roadmap — Design Index & Sequencing

Status: living doc. Indexes the design docs in `docs/` by area, consensus
impact, dependencies, and recommended ship order. Update as designs land.

The [testnet product vision](testnet-vision.md) sets the current feature priorities,
VTR access policy, and acceptance criteria for the next testnet release. The
[torrent testnet audit](torrent-testnet-audit-2026-12-14.md) records current
capability gaps and their priorities.

## 1. How to read this

- **Consensus?** — `yes` means the change alters consensus rules and needs
  `docs/network-upgrade-design.md` activation (or a fresh genesis pre-mainnet).
  `no` means it ships independently.
- **Depends on** — designs that should land first.
- **Tier** — recommended sequencing (0 = post-soak consensus batch; 1 = quick
  wins; 2 = next; 3 = later).

## 2. Consensus-change designs (Tier 0 — post-soak batch)

| Design | Area | Depends on | Notes |
|---|---|---|---|
| `op-return-utxo-exclusion-design.md` | consensus | — | **REVERTED** (`e52facf`): the genesis legacy-distribution outputs are `OP_RETURN`, so exclusion is NOT a no-op — it forks. Needs a redesigned predicate or fresh genesis. |
| `cold-staking-p2cs-design.md` + `-implementation-plan.md` | consensus | op-return (shares fresh-genesis) | **CORE IMPLEMENTED** (`15ca950`): P2CS script + stakeability + R1 rule; script + stakeability + R1 rule + wallet key roles + coinstake signing + **COMPLETE**: script + stakeability + R1 rule + wallet keys + coinstake signing + RPC + UI + SPV proof |
| `governance-design.md` | consensus | network-upgrade | bounded params; no treasury v1; **impl plan** in `governance-implementation-plan.md` |
| `state-rent-design.md` | consensus | governance | recommend reclaimable-dust only |
| `multi-asset-swaps-design.md` | no (VTR) | — | other-chain adapters; VTR side unchanged |

**Sequencing:** `network-upgrade` (mechanism) → `op-return` + `cold-staking`
(fresh genesis) → `governance` → `state-rent`. Each needs its own soak.

## 3. Operational / infrastructure (Tier 1)

| Design | Depends on | Notes |
|---|---|---|
| `network-upgrade-design.md` | — | **CORE IMPLEMENTED**: BIP-9 versionbits state machine + `/deployments`; min-version/fork policy pending |
| `node-diagnostics-design.md` | — | **SHIPPED** (`85af58e`): `GET /api/v1/diagnostics` |
| `reindex-rescan-design.md` | diagnostics | **IMPLEMENTED** (`99ba4e79`): offline CLI and authenticated maintenance RPC for full and checkpoint reindex. Maintenance uses a separate key and reports progress. Read-only wallet rescan stays on normal RPC and CLI. |
| `fast-sync-design.md` | — | snapshot verified against `utxo_root` |
| `light-client-design.md` | — | checkpointed SPV; post-state proofs later |
| `block-explorer-design.md` | — | read-only over the store; no second index |
| `webhooks-integrations-design.md` | — | signed at-least-once event delivery |
| `btc-spv-soak-plan.md` | — | restore + soak BTC SPV; header-memory item |

## 4. Security & custody (Tier 1–2)

| Design | Depends on | Notes |
|---|---|---|
| `watch-only-wallets-design.md` | — | **IMPLEMENTED** (`86e72855`, `2958099a`, `f83867aa`, `06128446`, `5e7c23f1`, `3ed615fe`): encrypted desktop v7 and RPC hot-wallet v4 single-address/xpub watch-only storage, public-only BIP32 derivation/scan/generate/remove, separate watched balances and address flags, no-sign/send isolation, desktop UI, RPC endpoints, indexed lazy-batch scan, and tests shipped; locked watch-only visibility over RPC is in-process after unlock/import (restart requires unlock/auth) |
| `hardware-wallet-signing-design.md` | watch-only | Signer trait + PSBT-lite |
| `multisig-wallets-design.md` | hardware-signing | P2SH P2MS; partial signing |
| `wallet-backup-recovery-design.md` | — | seed vs file; verify; OTP hygiene |
| `passphrase-rotation-design.md` | backup-recovery | **PARTIAL**: passphrase re-encryption shipped (wallet/RPC/desktop/UI); key rotation sweep pending |
| `message-signing-design.md` | — | **SHIPPED** (`961710d`): sign/verify-message RPC |
| `hd-discovery-design.md` | backup-recovery | **IMPLEMENTED** (`86e72855`, `631ae9ee`, `c0a3eb37`, `2958099a`, `f83867aa`, `06128446`, `5e7c23f1`, `73e067dc`, `3ed615fe`): encrypted v7 HD indices, BIP44 VTR derivation, indexed lazy gap-batch receive/change discovery with cached roots and WIFs only for used keys, fixed BIP32/BIP44/xpub vectors, public-only account xpub export/derivation, next-index persistence, desktop enable/restore/generate/scan UI, RPC hot-wallet v4 watch-only xpub parity, and BTC-seed safety guard (node stopped; legacy/missing/history state refused) shipped; RPC mnemonic/HD-key import remains intentionally unsupported |
| `transaction-preview-design.md` | — | **SHIPPED** (`1ce1fe3`): `POST /wallet/preview` dry-run |

## 5. Wallet & UX (Tier 1)

| Design | Depends on | Notes |
|---|---|---|
| `earnings-view-design.md` | — | **SHIPPED** (`4498fe5`): `GET /api/v1/earnings/summary` + Earnings page |
| `notifications-design.md` | — | **SHIPPED**: toasts + feed over the event WS + swap-deadline alerts (`/swap/deadlines`) |
| `atomic-swap-ux-design.md` | — | guided wizard + deadline tracker |
| `payment-requests-design.md` | — | **PARTIAL** (`7ed7560`, `51c78c7b`, `9ff9e2d0`, `68ca3fbb`, `ae98ff48`, `efeffeb9`, `5eab3b47`): VTR URI + receive QR + bounded request sidecar/matching + send-flow URI prefill; shared Rust URI validation shipped in UI with async race guard and invalid-URI errors; single-pass matching and quarantine-collision hardening shipped |
| `wallet-organization-design.md` | — | **PARTIAL** (`5b86513`, `47755a89`, `056b8a96`, `eb6ccad3`, `c8098035`, `ca01b753`, `85120fb0`, `ea416f4f`, `b140e6db`, `24ea0a72`, `4a4ee1e2`, `287a1eec`): contacts + tx notes shipped; desktop V/Q + stored cold-stake history and RPC V/Q + persisted cold-stake history/export fixed; multi-address RPC hot wallet v5 (extra spendable keys, import/remove endpoints, all-key balance/send/consolidation/cold-stake/staking/history/preview/utxos, persisted staking-intent removal guard, compressed-WIF validation) shipped; identity-bound DEX/swap/governance/torrent/incentive/chat-proof/message flows resolve primary or additional keys and restore recovery records for every unlocked key; hot-wallet v6 adds per-extra-key chat secrets with selectable RPC chat identity/profiles; `.vtr` name registry/resolver, register/update RPC, contact name storage and RPC/desktop send resolution shipped; desktop `.vtr` list/resolve/register/update panel with privacy warning shipped |
| `wallet-export-statements-design.md` | wallet-organization, earnings-view | **SHIPPED** (`314fb1a`, `585a9afa`, `f328658b`, `e986a959`): CSV/JSON export, period statements/range exports, Earnings and Activity export actions, backend-rendered saves, and private desktop `0600` export files |
| `staking-efficiency-design.md` | — | **PARTIAL** (`a2244261`, `777540ab`, `c5ad1ada`, `57da3826`, `5e8190d2`, `9adbbf6e`, `c38c3ab4`, `6d72e73b`, `1a1a49d2`): read-only stake health/UTXO maturity, consolidation guidance, quote-bound confirmed dust-sweep broadcast shipped (governance-lock excluded, 300s single-use quotes, 256-input cap), fresh-address consolidation, and an opt-in local proposal policy shipped with failed-preview persistence hardening; automatic execution is intentionally not shipped/never silent (policy only proposes a preview and warns on fee cap); remaining staking-efficiency items pending |
| `staking-pools-design.md` | cold-staking | trustless delegation first |
| `mobile-companion-design.md` | notifications, watch-only | scoped paired tokens |

## 6. Torrent economy (Tier 1–2)

| Design | Depends on | Notes |
|---|---|---|
| `incentive-verification-design.md` | — | reciprocal signed receipts (fixes unverifiable pay) |
| `torrent-reputation-design.md` | incentive-verification | verified signals + Sybil cost |
| `incentive-micropayments-design.md` | incentive-verification | netting/batching/channels |
| `torrent-discovery-design.md` | op-return | on-chain registry + DHT + indexer |
| `torrent-creator-design.md` | discovery | build/seed/publish |
| `torrent-streaming-design.md` | — | sequential priority + range server |
| `seeding-policy-design.md` | — | caps, ratio/seed-time, queue |
| `torrent-peer-encryption-design.md` | — | MSE/PE (defeat DPI) |
| `tracker-server-design.md` | — | self-hosted BEP-3/15 tracker |

## 7. DEX & privacy (Tier 2)

| Design | Depends on | Notes |
|---|---|---|
| `dex-orderbook-design.md` | — | price-time priority, partial fills |
| `privacy-design.md` | — | Dandelion++, strict onion-only, PEX/torrent hardening |
| `name-service-design.md` | op-return | **PARTIAL** (`24ea0a72`, `4a4ee1e2`, `287a1eec`): `.vtr` OP_RETURN registry, resolver, register/update RPC, contact names and send resolution shipped; desktop name panel shipped; pricing/auctions and punycode deferred |
| `fee-market-design.md` | — | **PARTIAL** (`145e7807`): advisory estimates use local confirmation history with mempool fallback. Single-pair CPFP and exact-fee acceleration are available through RPC, CLI, and desktop Activity. Automatic wallet fees remain unchanged. Mixed-input acceleration is pending. |

## 8. Dependency highlights

- **Fresh genesis cluster:** `op-return`, `cold-staking`, `governance`,
  `state-rent` all touch the commitment/UTXO set → batch them into one
  activation to avoid repeated fresh-genesis events.
- **Cold-staking unlocks:** watch-only, hardware-signing, multisig, pools.
- **Verification unlocks:** reputation, micropayments (both consume verified
  receipts).
- **Wallet-organization remaining work:** desktop history and activity include
  all `V…` and `Q…` wallet keys plus stored P2CS/P2PQCS cold-stake scripts;
  RPC history and export cover all primary/additional hot-wallet `V…`/`Q…`
  addresses plus registry-persisted cold-stake scripts while unlocked.
  Desktop `.vtr` name management UI (list/resolve/register/update with privacy
  warning) is shipped alongside the RPC registry and send resolution.
- **Network-upgrade is the gate** for every consensus change.

## 9. Suggested first three (after sign-off)

1. **Wallet-organization remainder** (name-service `.vtr` contact resolution; desktop/RPC V/Q/cold-stake history, multi-address RPC hot wallet v5, identity-bound RPC parity, and per-key chat identity selection are shipped).
2. **Earnings-view** (product value, no consensus).
3. **Network-upgrade + op-return + cold-staking** (the consensus batch).

## 10. Existing (pre-session) design docs

`block-body-pruning-design.md`, `utxo-commitment-scratch-design.md`,
`memory-observability-design.md`, `parallel-fetch-design.md`,
`atomic-swap-protocol.md`, `consensus-parameters.md`, `explorer-faucet-policy.md`,
`dns-seeds.md`, `backup-policy.md`, `oncall-runbook.md`, `rpc-api.md`,
`mainnet-readiness.md`, `soak-log.md`, `wallet-recovery.md`, the code/security
reviews, and `release-notes-beta.3.md`.
