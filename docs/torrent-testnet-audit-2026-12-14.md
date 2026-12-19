# Torrent testnet audit

Date: 2026-12-14
Branch: `release/2.0.1-improvements`
Code under audit: `d2ed3884` plus the documentation commit that adds this file.

This audit compares the shipped torrent client with the testnet vision in
[testnet-vision.md](testnet-vision.md). It records what the code does today, what
the tests prove, and what must change before a public testnet can call the
torrent feature complete.

The audit is a code and test review. It does not replace independent client
interoperability testing, a security review, or a soak on the final image.

## Evidence

- `cargo test -p vtorrent-torrent` passed on 2026-12-15 after the MSE/PE, PEX,
  IPv6, sequential, move, port-mapping, dual-stack seeder, and IPv6 DHT
  changes: 213 library tests, 2 live-swarm tests, 1 metadata-serving test, 1
  temporary-root uniqueness test, and 1 two-peer split test. All 218 passed.
- `cargo test -p vtorrent-rpc --lib handlers::torrent` passed 43 tests,
  including the access gate, recheck, file-priority, queue, limit, catalog,
  encryption-setting, sequential, and move paths.
- Port-mapping status and override tests pass. A consumer router still needs
  a field test.
- The dual-stack seeder test accepts IPv4 and IPv6 loopback connections when
  the host supports dual-stack. DHT tests cover `nodes6`, 18-byte IPv6 peer
  values, `n4`/`n6` want flags, and a live IPv6 loopback lookup. The seven holding tests cover the funded balance, age, staking-pool
  ownership, shortfall, add, resume, and continuous check.
- The Discover page tests cover listing, availability, duplicate warnings,
  search, and category filters. The UI suite passes 125 tests.
- The live-swarm test runs a real seeder listener, a local HTTP tracker, and the
  real engine over TCP. It downloads, verifies, and seeds a 50,000-byte torrent.
- A full release gate (`RUN_DESKTOP_E2E=1 scripts/release-check.sh`) passed
  after the queue, limit, ETA, diagnostics, and per-session payment-failure
  changes. It covered workspace, frontend, and torrent-tools tests, desktop
  WebDriver E2E, and the `.deb` package build and verification.
- Shared BTC regtest environment work on `feat/shared-btc-testnet` (`aabcd3c3`,
  `be14e9d0`, `417e5282`, `c22985be`): the public compose bundle adds `btc` and
  `btc-faucet` services on `vtr-testnet-btc` (`172.29.0.0/24`), Caddy allowlists
  both faucet routes, bundled `testnet.json` carries `btc_peer` and
  `btc_faucet_url`, `start_node` applies the configured peer with validation and
  environment precedence, and `TestnetStatusCard` renders BTC status plus
  **Get test BTC**. Evidence: sidecar 7/7 unit tests; targeted Tauri and frontend
  tests; frontend suite 42 files / 228 tests; local compose smoke passed through
  a temporary subnet-adjusted harness with existing image
  `vtorrent/node:testnet-41516db` (committed smoke locally blocked by an unrelated
  `review-rc7` Docker network holding `172.29.0.0/16`, and the default
  `testnet-f13c233` image rejects the pre-existing Q fixture). On 2026-12-17 the
  bundle was deployed on `seed3.vtorrent.org`: `btc` and `btc-faucet` are
  healthy, Caddy serves both faucet routes over HTTPS, and P2P `18448` is open
  while RPC `18443`/`8080` are closed. Live checks verified faucet status, a
  fresh `bcrt1` claim (`7fa799d4…`, block `105`, six confirmations), duplicate
  and invalid rejection, `/api/v1/info` 404, and a local daemon BTC SPV wallet
  receiving a live 0.1 BTC claim (`1aa965d6…`, block `114`). The
  independent-client swap field journey was completed on 2026-12-18 (next
  bullet).
- Separate-client BTC funding handoff landed on `fix/btc-funding-import`
  (`75e65c4c`, `8d44ab47`, `345202f2`): protected
  `POST /api/v1/swap/import-btc-funding` + Tauri command + swap workspace
  copy/import UI; sidecar/unit/UI tests cover validation, expiry policy, txid
  display-order round-trip, idempotency, persistence failure, and UI transitions.
  On 2026-12-18 two independent release-daemon clients completed a live
  public-testnet swap using the new handoff: VTR funding
  `9b153ee9…be1c` (height `147187`), BTC funding `0245602e…5b60` (block `551`),
  maker BTC claim `0c1fd494…fe37` (block `562`), taker VTR claim
  `4e2d205a…73a9` (height `147280`). Both claims had at least six confirmations.
  Both clients reported VTR `claimed`. Only the taker reported BTC `claimed`.
  The maker's last BTC status read `funded`.
- [Crash recovery test](public-testnet.md#live-deployment-2026-12-09) on order
  `37aaf389…4dc5`: both clients recovered after `SIGKILL` and rejected early
  refunds. Bitcoin Core and both clients confirmed the taker's BTC refund
  `d1d83e1e…db55` at block `775` with nine confirmations. The maker reported
  `spent_elsewhere` for the same spend the taker reported as `refunded`.
  A fresh SPV scan with the fix recognized the same refund without a local
  refund ID at 19 confirmations. At VTR expiry the original clients could no
  longer see funding in the memory cache. After restarting with store-backed
  reconciliation, the maker refunded VTR in `52a67a52…1427` at height `153878`.
  Both clients reported `refunded` on both chains with at least 14 VTR and
  368 BTC confirmations. Two Linux desktop profiles also verified both live
  faucets, restart and both claims on `9d2a49d6…`. See `public-testnet.md`.
- Per-session incentive payment failures and retry landed on
  `feat/incentive-failure-mapping` (`e572fe60`) with targeted Rust and frontend
  tests and the full release gate above. `PeerBandwidthAccount` stores the
  sanitized bounded reason and failure time; `IncentiveSummary` aggregates
  failed peers, latest error, and earliest
  retry; desktop and daemon workers record failures, clear them on success, and
  drain a deduplicated bounded retry queue; session responses merge live
  failures with ledger debts by info hash; Torrent rows show the notice and
  Retry payment action; Earnings shows a failed-session attention note; and CSV
  export includes the failure columns. See `docs/rpc-api.md`.
- The maintainer retired `release-bf0c6800` on 2026-12-14 at 00:41:45 UTC,
  after 22 hours and 22 minutes. None of that time counts toward the next
  168-hour soak. No soak currently covers this branch.

### Linux desktop checks, 2026-12-19

Two desktop profiles ran in separate network namespaces on one Linux host.
They used a local tracker, a local STUN responder, and a private chain with
the public-testnet holding policy. The tests used real output ages.

- On the `8a42baac` package, young outputs did not qualify. After one hour,
  wallets with 100 and 100.01 VTR could add the same magnet and open chat.
  Wallets with 0 and 99.99 VTR could do neither.
- On the `5783c429` package, three wallet lock and reopen cycles released the
  chain database, BTC writer lock, and node listener. Both chat clients kept
  eight unique messages after restart, including 8 KiB texts in both
  directions. The test also covered muting, presence, address proof consent,
  and a trade thread with a synthetic reference. It placed no order.
- A development build reproduced [one-sided session loss](chat.md#if-the-recipient-locks-the-wallet).
  The sender recovered the original message ID after restarting chat. Blocking
  prevented reimport. Unblocking and restarting left the contact removed.
- A development build with the receipt fixes transferred a 16 MiB file in 64
  pieces. The downloader paid 781,250 base units. After damage to 48 pieces,
  it kept 16 good pieces and paid 585,937 for the 12 MiB repair. A separate
  restart kept eight pieces and paid 683,593 for the remaining 14 MiB. Each
  payment had a 1,000-unit fee and six confirmations. The two wallets and a
  separate node agreed on the outputs. The tests checked the CSV data before
  the native save dialog.
- Tracker loss and peer loss both recovered in the original session. The
  tracker test split payment into two 8 MiB windows. The seeder credited
  15.25 MiB and 0.75 MiB separately, leaving a one-unit rounding difference.
  See [receipt accounting](torrent-seeding.md#reading-earnings-and-payments).
- The `5a8e1c10` Linux package passed 12 scenarios across 34 desktop windows.
  All 14 CSV files saved to disk matched the live session fields. For 12 of
  them the test also compared every byte with the browser's export. A third
  profile downloaded all 64 pieces from the restarted downloader after the
  original publisher went offline. Its 781,250-unit payment stayed pending
  through restarts before mining and at five confirmations. It settled at six,
  with one budget charge and no repeat payment. Silent and partial-frame peers
  disconnected after 300 seconds. A complete keepalive at 20 seconds moved the
  disconnect to 320 seconds.
- With a simulated UPnP gateway, the same package displayed TCP 32022 but sent
  22630 to the HTTP tracker. A corrected development build sent 32022 on the
  next scan, removed the lease on disable, and reacquired it after an immediate
  restart. The test also covered a same-port lease and saved opt-out. The
  gateway had no uplink. This test cannot establish internet reachability.

## Summary

| Area | State | Testnet decision |
|---|---|---|
| Core download and resume | Strong | Queue, limits, sequential order, and verified moves landed |
| Peer discovery | Partial | Use HTTP trackers. DHT seeder announcements and consumer-router testing remain open. |
| Client compatibility | Verified | Transmission 4.1.5 and qBittorrent 5.3.1 verified in both directions with MSE/PE |
| Earnings | Strong | Lifetime totals, average yield, CSV export, and per-session payment-failure explanations with retry landed |
| Decentralized discovery | Partial | Discover MVP landed; add profiles, favorites, ratings, and moderation |
| Exchange | Strong | Independent daemons verified settlement and both refunds after a crash. Linux desktop wallets verified the live faucet, handoff and settlement after restart. |
| Messaging | Verified on Linux | [Public daemon test](chat.md#public-nat-field-test) and [isolated desktops](#linux-desktop-checks-2026-12-19). Independent consumer NATs remain untested. |
| Access policy | Verified | Configurable 100 VTR hold for add and resume; chat reuses it |

## 1. Download management

| Capability | State | Evidence | Gap |
|---|---|---|---|
| Add `.torrent` and magnet links | Verified | `vtorrent-rpc/src/handlers/torrent.rs` (`add_torrent`); UI form in `TorrentPage.tsx` | None for basic add |
| File selection | Verified | `POST /api/v1/torrent/:id/files`; scheduler mask; desktop file panel | None |
| Per-file priority | Verified | `FilePriority` Skip, Low, Normal, High; priority-first scheduling in `scheduler.rs` | None |
| Sequential download | Verified | Ascending-order scheduler mode; paused-session RPC and desktop file-panel toggle | None |
| Download queue | Verified | `Waiting` state, FIFO queue, slot supervisor; default 3 active engines | Add priority ordering |
| Bandwidth limits | Verified | Global limiter plus per-session overrides and live updates | Add adaptive mode |
| Disk-space check | Verified | The engine checks free space after resume verification and refuses a download that cannot fit with 64 MiB headroom | None |
| Duplicate handling | Verified | `add_torrent_metainfo` rejects the same info hash with "Torrent is already added" | Also offer "open existing session" |
| Force recheck | Verified | `recheck_torrent_session` re-hashes an owned session, rebuilds the resume bitfield, and updates progress; RPC and desktop button | None |
| Move downloaded files | Verified | `engine_disk::move_completed_torrent` verifies ownership and every destination piece; RPC and desktop file-panel move | None |
| Time remaining | Verified | `TorrentSession::eta_secs` and the desktop ETA | None |
| Peer and tracker diagnostics | Verified | RPC peer addresses/ports, tracker list, desktop expandable details | Add per-peer transfer state |
| Restart recovery | Verified | Resume files, persistence, backoff, and live-swarm tests | Keep, extend to queue state |
| Private torrent isolation | Verified | `Metainfo::may_use_dht` keeps BEP-27 torrents off the DHT in the engine and seeder | None |

The core download path and per-file controls are in place. File selection,
priorities, sequential order, and verified moves cover the everyday
client-parity gaps. The seeder supports UPnP, and users can retry failed
payments per session. Phase 2A desktop
messaging, Phase 2B-1 desktop magnets and torrent/trade threads, Phase 2B-2
shared runtime plus HTTP RPC/daemon chat, and Phase 2B-3 outbound chat relay
sending have landed. The daemon public-testnet profile enables the overlay for
chat. Section 5 records the public NAT field results and their limits.

## 2. Connectivity and compatibility

| Capability | State | Evidence | Gap |
|---|---|---|---|
| HTTP and UDP trackers | Verified | `tracker.rs`, `udp.rs`; tracker tests | None |
| Multiple tracker failover | Verified | Up to eight attempts within a 120-second deadline (`engine.rs`) | Expose per-tracker status |
| DHT peer discovery | Partial | Engine `get_peers` fallback and private-torrent exclusion | Fix and verify the [BitTorrent `announce_peer` request](torrent-status.md) |
| Peer exchange (PEX) | Verified | BEP-11 `ut_pex` negotiation, added/added6 parsing, bounded discovery queue; disabled for private torrents | Send dropped lists and surface PEX peers in diagnostics |
| IPv6 | Verified | Compact tracker peers (`peers6`), dual-stack seeder accept, and IPv6 DHT `nodes6`/peer values | None |
| Port mapping | Partial | UPnP, persisted desktop choice and settings status. PCP and NAT-PMP are disabled. | Test a consumer router with an external peer |
| Encrypted peer connections | Verified | MSE/PE (RC4, 1024-byte discard) in `mse.rs`; `off`/`prefer`/`require`; persisted desktop setting; `supportcrypto=1` announces; Transmission and qBittorrent showed `encrypted=true` in both directions | Per-peer encryption status in diagnostics |
| Web seeds | Missing | `Metainfo` has no `url-list` or `httpseeds` field | Add BEP-17 and BEP-19 |
| BitTorrent v2 and hybrid | Missing | `Metainfo` models v1 only | Add v2 after v1 interop is stable |
| Independent client interop | Verified | Transmission 4.1.5 and qBittorrent 5.3.1 transfer torrents in both directions with MSE/PE and match the bytes | v2 and uTP clients |

PEX and MSE/PE are no longer gaps: the client exchanges peers with BEP-11 and
encrypts peer traffic with MSE/PE, verified against Transmission and
qBittorrent. The remaining compatibility work is v2, DHT IPv6, uTP, and NAT;
run that matrix before choosing which item lands first.

## 3. Earnings and settlement

| Capability | State | Evidence | Gap |
|---|---|---|---|
| Signed bandwidth receipts | Verified | `incentive.rs`; daemon and desktop tests | None |
| Per-torrent pending and settled totals | Verified | `TorrentPage.tsx`; `EarningsPage.tsx` | None |
| Lifetime totals | Verified | Earnings page supports 24 h, 7 d, 30 d, and all time | None |
| Pending and confirmed payments | Verified | Session summary and ledger | None |
| Earnings estimate | Partial | Torrent page shows average satoshis/GiB from uploaded bytes | Add a range based on observed upload |
| Seeder reputation | Missing | No score or history beyond per-peer accounts | Design a non-transferable reputation signal |
| Payment failure explanation | Verified | `PeerBandwidthAccount` stores a sanitized bounded reason (<=256 UTF-8 bytes, controls collapsed) and failure time; `IncentiveSummary` reports failed peers, latest error, and earliest retry; desktop and daemon workers record real errors, clear them on success, and drain a deduplicated bounded retry queue; `TorrentSessionResponse` adds `vtr_failed_payment_peers`, `vtr_last_payment_error`, and `vtr_next_payment_retry_at` after merging live failures with ledger debts by info hash; Torrent rows show the notice and **Retry payment**; Earnings shows a failed-session attention note | None |
| Spending budget and per-payment cap | Verified | Settings panel and persisted limits | None |
| Automatic settlement | Verified | Daemon and desktop workers | None |
| Reward export | Verified | Torrent page CSV export includes status, transfer bytes, earnings, pending and settled amounts, and payment-failure count, reason, and next-retry columns | Add JSON export if requested |

The accounting exists. Average yield, CSV export, per-session payment-failure
explanations with retry, and the desktop settlement failure/next-retry banner
sit alongside the lifetime totals. Restored ledger debts are mapped to live
sessions read-only by info hash; a missing, unreadable, or malformed ledger is
ignored by the listing endpoints.

## 4. Decentralized discovery

| Capability | State | Evidence | Gap |
|---|---|---|---|
| On-chain announcements | Verified | `torrent_catalog.rs`; v2 category record, publisher derivation, codec, index, reorg, and retry tests | None |
| Catalog persistence and reorg recovery | Verified | Catalog tests and live daemon evidence | None |
| Bounded historical scan | Partial | 50,000 blocks by default, 1,000,000 maximum | Archive and import older ranges |
| Search | Verified | `DiscoverPage.tsx` name and publisher search | Add a ranked local index for large catalogs |
| Categories and tags | Partial | Version 2 category byte; desktop filter | Tags are not represented |
| Recent, popular, and trending | Partial | Newest/name/size sort | No popularity or trending metrics |
| Seeder and leecher availability | Verified | Tracker scrape endpoint, one-minute cache, Discover badges | UDP trackers show unknown |
| Publisher identity | Verified | Derived from the first input public key and shown in Discover | Not a signed publisher profile |
| Publisher profiles and subscriptions | Missing | No profiles | Build after signed publisher identity |
| Descriptions and screenshots | Missing | Payload carries a name and category only | Add off-chain signed metadata |
| Ratings and comments | Missing | No review model | Build after moderation design |
| Favorites and watchlists | Missing | No local lists | Add local storage first |
| Duplicate detection | Verified | Discover warns on matching normalized name and size | Similar-name matching is basic |
| One-click add | Verified | Catalog add button creates a magnet | Gated by the new VTR policy |
| Publish from Torrent Tools | Partial | Explicit public seed selection, preview, passphrase and optional TOTP. Both signing paths reject private and incomplete seeds. | Verify on independent machines |
| Community filtering and moderation | Missing | No filters or blocklists | Add local blocklists before shared lists |

The catalog now carries a category in version 2, and the indexer derives a
publisher from the announcing input. Discover supports search, category filters,
publisher filtering, sorting, duplicate warnings, one-click add, and tracker
scrape availability. Profiles, favorites, ratings, descriptions, and moderation
remain open. The on-chain record is still a compact announcement; rich metadata
needs a signed off-chain layer.

## 5. Exchange and messaging

| Capability | State | Evidence | Gap |
|---|---|---|---|
| VTR and BTC order book | Partial | `TradePage.tsx`, DEX handlers, atomic-swap protocol; live two-client public-testnet swap completed with separate-client funding import on daemons (`9b2f76f1…`) and Linux desktop (`9d2a49d6…`) | Native clipboard testing and UI polish |
| Atomic-swap recovery | Verified on daemons and Linux desktop | Live claims after desktop restart and both daemon refunds after forced restart (`37aaf389…`) | Desktop refunds and more adversarial tests |
| Shared BTC test environment | Verified | Public-testnet `btc` and `btc-faucet` deployed on `seed3.vtorrent.org` on 2026-12-17. Verified live HTTPS claims, SPV receipt, Linux desktop **Get test BTC** and independent swaps on daemon and desktop clients. | Cross-platform smoke testing |
| Encrypted direct messages | Verified on Linux | Two desktops exchanged 8 KiB messages. Daemons exchanged the same size directly with a public peer and over forced relay after `857ccc15`. | Direct discovery across independent NATs |
| Contact discovery and blocking | Verified on Linux | The public daemon test covered relay acceptance. The desktops checked local endpoint confirmation, the default holding policy, blocking, and restart. | Receiver-only unlock can leave messages unconfirmed. |
| Torrent and trade conversations | Verified on Linux | The public relay carried both types. Desktops verified thread routing and received a magnet without starting a download. | Desktop smoke across networks |

Phase 2A delivers the reviewed chat core for the desktop: independent keys, encrypted
history, Noise IK over the overlay, requests, delivery acknowledgements, presence, and
an optional address proof. Phase 2B-1 adds desktop torrent and public trade threads,
bounded structured messages with `FLAG_STRUCTURED`, thread summaries/filtering, and
locally rendered magnet cards with an explicit wallet-gated **Download** through the
existing holding policy. Phase 2B-2 extracts the shared headless runtime, stores
encrypted per-network chat secrets in `HotWalletData` v3, exposes authenticated
`/api/v1/chat` routes on the daemon and desktop in-process RPC server, and enables the
daemon public-testnet overlay. Phase 2B-3 adds direct-first best-effort relay sending
through up to 3 directly connected mutual overlay peers, default-on active-session
relay forwarding with per-peer/global frame and byte quotas, bounded reply route
caching, and unchanged delivery state: only the recipient's chat Ack marks Delivered
and failed attempts still end Unconfirmed. Relays see encrypted frames plus
source/target/timing/size metadata (no plaintext, contacts, tokens, thread/magnet
content, or anonymity), can drop/delay/correlate traffic, and provide no
store-and-forward or offline delivery.

The [2026-12-18 UTC field test](chat.md#public-nat-field-test) exposed a delay
that could outlast fragment reassembly. The shared worker now lets queued
fragments share a failed direct connection attempt. The public relay ran the
original binary throughout. The test used one NAT and disposable profiles with
a zero holding threshold. The chat wire, store, and RPC formats stayed unchanged.

## 6. Access policy

Browsing is free. Adding a torrent, or resuming an incomplete one, requires a
confirmed VTR holding. The daemon, public testnet, and mainnet default to 100
VTR; local regtest defaults to 0. The daemon flags are `--vtr-min-holding-vtr`
and `--vtr-min-holding-age-secs`; the desktop accepts `VTR_MIN_HOLDING_VTR` and
`VTR_MIN_HOLDING_AGE_SECS`.

The implemented check:

- Counts spendable outputs at the hot wallet addresses, staking-address P2PKH or
  P2PQH outputs, and cold-stake scripts registered to this wallet. It does not
  count a P2CS output matched only by a staking address, so a staking service
  cannot qualify with delegated funds. Outpoints are deduplicated.
- Does not count unconfirmed outputs.
- Requires each output to be at least `vtr_min_holding_age_secs` old. Defaults:
  1 hour on public testnet, 24 hours on mainnet, 0 on local regtest.
- Subtracts mempool inputs that spend qualifying outputs, so moving funds lowers
  the balance before the spend confirms.
- Runs on add, resume, every engine retry, and every 60 seconds while the engine
  runs. If the balance falls, the engine is cancelled and the session pauses with
  the shortfall. A complete session may resume to seed.
- Reports the required and current balance in the error. The desktop add form
  shows the requirement and holding age from the torrent settings response.
- Reuses `require_vtr_holding` for chat.

The check does not subtract swap reservations or outstanding incentive debt
yet. It also does not reserve 100 VTR per active download; one qualifying holding
unlocks downloads on that wallet. Revisit both before mainnet.

**Hard limit:** this is a local policy in an open-source client. A modified
client can skip it. An on-chain bond or project-run seeders and trackers that
verify a holding proof are required for enforcement beyond the local client.

## 7. Prioritized plan

### P0: before public testnet

Private torrent isolation, the disk-space precheck, force recheck, file selection
with per-file priorities, the VTR holding gate, and the Discover MVP landed on
2026-12-14. The shared BTC regtest service/faucet and desktop configuration with
**Get test BTC** are implemented, deployed on `seed3.vtorrent.org` on
2026-12-17, and verified live for HTTPS faucet status/claim/confirmations and a
local daemon BTC SPV receive. On 2026-12-18 the separate-client BTC funding
handoff enabled two independent release-daemon clients to complete a live
public-testnet VTR/BTC swap with 6+ confirmations on both chains. A second swap
verified crash recovery and both refunds. The [Linux desktop checks](#linux-desktop-checks-2026-12-19)
used isolated networks. Desktop refunds, cross-platform testing, and the
full release check and soak on the final image remain open.

| Item | Size | Why |
|---|---|---|
| Independent client interoperability matrix | M | Transmission and qBittorrent passed in both directions |
| Desktop refunds and clipboard | S | Verify expiry recovery and native clipboard transfers outside headless WebKit |
| Linux and Windows smoke journeys | M | The testnet is a desktop product |
| Fresh full gate and a new soak on the final image | L | Release evidence |

### P1: before the testnet is called complete

The queue, per-torrent limits, ETA, peer/tracker diagnostics, sequential
download, verified file moves, earnings export with per-session payment-failure
mapping and retry, Phase 2A chat, Phase 2B-2 shared runtime plus HTTP RPC/daemon
chat, and Phase 2B-3 outbound relay sending landed. No P1 items remain open;
remaining work is P0 release evidence and a fresh soak.

### P2: after testnet feedback

- BitTorrent v2 and hybrid torrents.
- Web seeds.
- Rating, comments, profiles, and subscriptions.
- Streaming.
- Community channels and Phase 2B advanced chat.
- Torrent v2 migration tooling.

## 8. Acceptance tests

The testnet release does not pass until these journeys run on independent
machines with the shipped desktop build:

1. Browse the catalog with a zero balance. Search, open a listing, and confirm
   that browsing works without VTR.
2. Try to add a download below 100 VTR. See the shortfall and no session. Fund
   the wallet, then add the same download successfully.
3. Select two of four files, set one to high priority, and complete the
   download. Verify only the selected files exist.
4. Start a download that cannot fit on disk. See a clear refusal before any data
   is written.
5. Force a recheck after deleting one piece. Confirm the client repairs the file.
6. Select a complete public seed on client A. Compare the preview with the
   listing on client B, then download it. Repeat with a synthetic tracker token.
   Check the omission warning and confirm the listing contains no tracker.
7. Repeat the transfer with qBittorrent or Transmission as the seeder, then as
   the leecher.
8. Stop the tracker during a transfer. Confirm DHT discovery continues.
9. Mark a torrent private. Confirm it stays out of DHT, PEX and the catalog.
   Check that a rejected publication leaves the wallet balance unchanged.
10. Restart during a transfer. Confirm resume, then seed and receive a reward.
11. Trade VTR for BTC on the shared test environment, then interrupt and recover
    one swap.
12. Send an encrypted message between two clients. Confirm delivery, blocking,
    and that messages are not on chain. Repeat with direct connectivity blocked
    through a third relay node and confirm delivery through the relay.
13. Complete the full soak on the final image with zero failure findings.

## 9. Open decisions

| Decision | Recommended default | Owner |
|---|---|---|
| Which funds count for the 100 VTR threshold | Implemented: confirmed spendable, staked, and delegated; decide whether to subtract swap reservations | Product |
| Testnet Bitcoin environment | Shared regtest and faucet on `seed3.vtorrent.org`; live HTTPS faucet/SPV receive, two-client swap and interrupted recovery verified. Linux desktop verified **Get test BTC** and manual funding import. | Release |
| Discover metadata storage | Signed off-chain records with on-chain commitments | Architecture |
| Chat protocol | A reviewed end-to-end encrypted protocol, separate identity keys | Security and product |
| Private torrent support | Enforce isolation and hide private torrents from public discovery | Product |
| Compatibility order | v2 next; PEX and MSE/PE landed | Engineering |

## 10. Limits of this audit

- Transmission 4.1.5 interoperability was run in both directions on
  2026-12-14 with MSE/PE active: vTorrent downloaded an 8 MiB torrent from
  Transmission and seeded it back, matching the payload each time. See
  `docs/interop-2026-12-14-transmission.md`.
- qBittorrent 5.3.1 (libtorrent 2.1.3) interoperability was run in both
  directions on 2026-12-15 with MSE/PE active. qBittorrent used Require
  encryption for the reverse direction. See
  `docs/interop-2026-12-15-qbittorrent.md`.
- PEX negotiation was observed with Transmission 4.1.5 and a two-seeder
  vTorrent swarm completed. A peer learned solely through PEX is not part of
  the automated gate.
- Both reverse harnesses advertise the host's LAN address because some clients
  avoid loopback peers. qBittorrent's Prefer encryption accepts plaintext on
  outbound connections; its Require encryption mode initiates MSE.
- No Windows or macOS desktop journey was run on this commit.
- No public multi-host testnet run was performed.
- The shared BTC regtest service/faucet and desktop **Get test BTC** flow were
  exercised by sidecar unit tests, targeted Tauri/frontend tests, and a local
  compose smoke through a temporary subnet-adjusted harness. The committed smoke
  did not run directly on the audit host because an unrelated Docker network held
  `172.29.0.0/16` and the default `testnet-f13c233` image rejected the pre-existing
  Q fixture. The services were deployed to `seed3.vtorrent.org` on 2026-12-17;
  live HTTPS status, claim and six confirmations, duplicate/invalid rejection,
  Caddy 404 isolation, and a local daemon BTC SPV receive were verified. On
  2026-12-18 two independent release-daemon clients completed a live
  public-testnet swap using the new verified BTC funding import endpoint
  (`9b2f76f1…` order; VTR funding `9b153ee9…`, BTC funding `0245602e…`, maker
  BTC claim `0c1fd494…`, taker VTR claim `4e2d205a…`; both claims confirmed
  on-chain). Both refunds confirmed after interruption on order `37aaf389…`.
  The Linux desktop **Get test BTC** click returned 0.1 BTC at block 1176.
- The retired 22-hour window does not cover this branch.
- Linux daemon chat passed [direct and forced relay tests](chat.md#public-nat-field-test)
  over the public internet. The desktop tests used a single Linux host.
  Separate consumer NATs and automatic port mapping on a home router remain open.
