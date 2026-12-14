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

- `cargo test -p vtorrent-torrent` passed on 2026-12-14 after the fixes: 178
  library tests, 2 live-swarm tests, 1 metadata-serving test, 2 temporary-root
  tests, and 1 two-peer split test. All 184 passed.
- `cargo test -p vtorrent-rpc --lib handlers::torrent` passed 35 tests,
  including the access gate, recheck, and file-priority paths. The wallet
  holding tests pass separately.
- The live-swarm test runs a real seeder listener, a local HTTP tracker, and the
  real engine over TCP. It downloads, verifies, and seeds a 50,000-byte torrent.
- The last full release gate passed on `acc72ac0`. The access-gate changes have
  targeted tests and Clippy, not a new full gate.
- The previous 168-hour window was retired at 22 hours. No soak currently covers
  this branch.

## Summary

| Area | State | Testnet decision |
|---|---|---|
| Core download and resume | Strong | File controls landed; add queue |
| Peer discovery | Partial | Private isolation is done; add PEX and interoperability tests |
| Client compatibility | Weak | Add PEX, encryption, and v2 only after interop testing |
| Earnings | Partial | Add lifetime totals, estimates, and export |
| Decentralized discovery | Basic | Build the Discover experience |
| Exchange | Partial | Provide a shared BTC test environment |
| Messaging | Missing | New subsystem, start after torrent P0 |
| Access policy | Verified | Configurable 100 VTR hold for add and resume; chat will reuse it |

## 1. Download management

| Capability | State | Evidence | Gap |
|---|---|---|---|
| Add `.torrent` and magnet links | Verified | `vtorrent-rpc/src/handlers/torrent.rs` (`add_torrent`); UI form in `TorrentPage.tsx` | None for basic add |
| File selection | Verified | `POST /api/v1/torrent/:id/files`; scheduler mask; desktop file panel | None |
| Per-file priority | Verified | `FilePriority` Skip, Low, Normal, High; priority-first scheduling in `scheduler.rs` | None |
| Sequential download | Missing | `scheduler.rs` is rarest-first only | Add a sequential mode for media and preview use |
| Download queue | Missing | Every add starts an engine; `SessionManager` only caps active sessions at 64 | Add a queue with active and waiting states |
| Bandwidth limits | Partial | `TorrentRateLimiter` is global (`AppState.torrent_limits`) | Add per-torrent limits and an automatic mode |
| Disk-space check | Verified | The engine checks free space after resume verification and refuses a download that cannot fit with 64 MiB headroom | None |
| Duplicate handling | Verified | `add_torrent_metainfo` rejects the same info hash with "Torrent is already added" | Also offer "open existing session" |
| Force recheck | Verified | `recheck_torrent_session` re-hashes an owned session, rebuilds the resume bitfield, and updates progress; RPC and desktop button | None |
| Move downloaded files | Missing | The global download directory applies to new adds only | Add a per-session move with verification |
| Time remaining | Missing | UI shows progress and speeds only | Compute and show ETA from the rolling rate |
| Peer and tracker diagnostics | Partial | RPC returns `peer_count`; UI shows the count | Show peer addresses, states, and tracker results |
| Restart recovery | Verified | Resume files, persistence, backoff, and live-swarm tests | Keep, extend to queue state |
| Private torrent isolation | Verified | `Metainfo::may_use_dht` keeps BEP-27 torrents off the DHT in the engine and seeder | None |

The core download path is sound. The missing file controls are the largest
client-parity gap. A torrent client without file selection feels incomplete to
users who download multi-file content.

## 2. Connectivity and compatibility

| Capability | State | Evidence | Gap |
|---|---|---|---|
| HTTP and UDP trackers | Verified | `tracker.rs`, `udp.rs`; tracker tests | None |
| Multiple tracker failover | Verified | Up to eight attempts within a 120-second deadline (`engine.rs`) | Expose per-tracker status |
| DHT peer discovery | Verified | `dht.rs`; engine fallback when trackers return no peers | Add private-torrent exclusion |
| Peer exchange (PEX) | Missing | `PeerMessage` has no `ut_pex` message | Add BEP-11 after interop testing |
| IPv6 | Partial | Seeder accepts IPv6, but compact tracker peers are parsed as 6-byte IPv4 only | Add IPv6 compact peers and DHT nodes |
| UPnP and NAT-PMP | Missing | No port-mapping code | Add inbound reachability for home users |
| Encrypted peer connections | Missing | Handshake is plaintext (`peer_wire.rs`) | Add MSE/PE or a reviewed equivalent |
| Web seeds | Missing | `Metainfo` has no `url-list` or `httpseeds` field | Add BEP-17 and BEP-19 |
| BitTorrent v2 and hybrid | Missing | `Metainfo` models v1 only | Add v2 after v1 interop is stable |
| Independent client interop | Untested | Live tests use only vTorrent's own seeder and engine | Test qBittorrent, Transmission, and libtorrent |

PEX and encryption are not required to exchange pieces with common clients, but
their absence makes vTorrent look immature and can fail private-tracker rules.
Run the interoperability matrix before choosing which compatibility work lands
first.

## 3. Earnings and settlement

| Capability | State | Evidence | Gap |
|---|---|---|---|
| Signed bandwidth receipts | Verified | `incentive.rs`; daemon and desktop tests | None |
| Per-torrent pending and settled totals | Verified | `TorrentPage.tsx`; `EarningsPage.tsx` | None |
| Lifetime totals | Verified | Earnings page supports 24 h, 7 d, 30 d, and all time | None |
| Pending and confirmed payments | Verified | Session summary and ledger | None |
| Earnings estimate | Missing | No rate projection | Show a range based on observed upload |
| Seeder reputation | Missing | No score or history beyond per-peer accounts | Design a non-transferable reputation signal |
| Payment failure explanation | Partial | Backoff and session errors are logged and shown | Show a per-payment reason and next retry |
| Spending budget and per-payment cap | Verified | Settings panel and persisted limits | None |
| Automatic settlement | Verified | Daemon and desktop workers | None |
| Reward export | Missing | No export command or button | Add CSV and JSON export |

The accounting exists. The missing parts are the explanations and totals that
make the reward system understandable without reading logs.

## 4. Decentralized discovery

| Capability | State | Evidence | Gap |
|---|---|---|---|
| On-chain announcements | Verified | `torrent_catalog.rs`; codec, index, reorg, and retry tests | Extend the record for discovery |
| Catalog persistence and reorg recovery | Verified | Catalog tests and live daemon evidence | None |
| Bounded historical scan | Partial | 50,000 blocks by default, 1,000,000 maximum | Archive and import older ranges |
| Search | Missing | `TorrentCatalogPanel.tsx` lists every entry | Local search index |
| Categories and tags | Missing | `CatalogEntry` has info hash, name, size, tracker, txid, height, time | Add a versioned metadata record |
| Recent, popular, and trending | Missing | No listing metrics | Add local and network signals |
| Seeder and leecher availability | Missing | Tracker responses carry `complete` and `incomplete`, but the catalog does not show them | Add availability with a timestamp |
| Publisher identity | Missing | `CatalogEntry` does not store the announcing address | Add a signed publisher field |
| Publisher profiles and subscriptions | Missing | No profiles | Build after publisher identity |
| Descriptions and screenshots | Missing | Payload is capped at 80 bytes and carries a name only | Add off-chain signed metadata |
| Ratings and comments | Missing | No review model | Build after moderation design |
| Favorites and watchlists | Missing | No local lists | Add local storage first |
| Duplicate detection | Partial | `merge_entry` keeps one row per info hash | Warn on near-duplicate names and sizes |
| One-click add | Verified | Catalog add button creates a magnet | Gated by the new VTR policy |
| One-click publish | Partial | Announce a live session with passphrase and TOTP | Add a guided publish flow |
| Community filtering and moderation | Missing | No filters or blocklists | Add local blocklists before shared lists |

The on-chain catalog is a foundation, not a discovery product. The current record
cannot carry categories, publisher identity, or descriptions. A versioned record
and an off-chain metadata layer are required before Discover can replace a
listing site.

## 5. Exchange and messaging

| Capability | State | Evidence | Gap |
|---|---|---|---|
| VTR and BTC order book | Partial | `TradePage.tsx`, DEX handlers, atomic-swap protocol | Polish and test the full journey |
| Atomic-swap recovery | Partial | Protocol, recovery handlers, and tests | Shared test environment and more adversarial tests |
| Shared BTC test environment | Missing | Public testnet selects Bitcoin regtest (`vtorrent-tauri/src/commands/node.rs`) | Provide a shared regtest or signet service |
| Encrypted direct messages | Missing | No chat module; the overlay and P2P layer provide transport only | New subsystem with a reviewed protocol |
| Contact discovery and blocking | Missing | None | Part of the chat MVP |
| Torrent and trade conversations | Missing | None | Depends on chat |

Chat is the largest new subsystem in the vision. It needs its own threat model,
protocol choice, storage design, and review. Do not attach it to wallet keys.

## 6. Access policy

Browsing is free. Adding a torrent, or resuming an incomplete one, now requires
a confirmed VTR holding. The daemon, public testnet, and mainnet default to 100
VTR; local regtest defaults to 0. The daemon flag is `--vtr-min-holding-vtr`; the
desktop accepts `VTR_MIN_HOLDING_VTR`.

The implemented check:

- Counts confirmed spendable outputs at the hot wallet addresses, staked outputs
  at the staking address, and registered cold-stake scripts. Outpoints are
  deduplicated, so an address that is both the change and staking address is not
  counted twice.
- Does not count unconfirmed outputs.
- Runs on add and resume. An active transfer continues if the balance later
  falls. A failed resume leaves the session paused.
- Reports the required and current balance in the error. The desktop add form
  shows the requirement from the torrent settings response.
- Reuses `require_vtr_holding` for chat when that surface lands.

The check does not subtract swap reservations or outstanding incentive debt
yet. It counts owned confirmed outputs even if they are committed elsewhere.
Revisit that before mainnet if the policy should count only free funds.

## 7. Prioritized plan

### P0: before public testnet

Private torrent isolation, the disk-space precheck, force recheck, file selection
with per-file priorities, and the VTR holding gate landed on 2026-12-14. The
remaining items are still open.

| Item | Size | Why |
|---|---|---|
| Discover MVP: search, categories, publisher, availability, duplicate warning | L | Flagship differentiator |
| Independent client interoperability matrix | M | Prove the client works outside its own swarm |
| Shared BTC test environment | M | Trading must be testable by outsiders |
| Linux and Windows smoke journeys | M | The testnet is a desktop product |
| Fresh full gate and a new soak on the final image | L | Release evidence |

### P1: before the testnet is called complete

| Item | Size | Why |
|---|---|---|
| Queue and per-torrent limits | M | Many downloads at once |
| Move files and ETA | M | Everyday client use |
| Peer and tracker diagnostics | M | Support and trust |
| Lifetime earnings, estimates, export, failure reasons | M | The reward loop must be understandable |
| PEX and encrypted peer connections | L | Compatibility and privacy |
| Chat MVP: direct messages, contacts, blocking | XL | New product surface |
| UPnP and NAT-PMP | M | Home-network seeding |

### P2: after testnet feedback

- BitTorrent v2 and hybrid torrents.
- Web seeds.
- Rating, comments, profiles, and subscriptions.
- Streaming.
- Community channels and advanced chat.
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
6. Publish a torrent on client A. Find it by name and category on client B.
   Download it without a central listing service.
7. Repeat the transfer with qBittorrent or Transmission as the seeder, then as
   the leecher.
8. Stop the tracker during a transfer. Confirm DHT discovery continues.
9. Mark a torrent private. Confirm it does not announce to DHT or PEX.
10. Restart during a transfer. Confirm resume, then seed and receive a reward.
11. Trade VTR for BTC on the shared test environment, then interrupt and recover
    one swap.
12. Send an encrypted message between two clients. Confirm delivery, blocking,
    and that messages are not on chain.
13. Complete the full soak on the final image with zero failure findings.

## 9. Open decisions

| Decision | Recommended default | Owner |
|---|---|---|
| Which funds count for the 100 VTR threshold | Implemented: confirmed spendable, staked, and delegated; decide whether to subtract swap reservations | Product |
| Testnet Bitcoin environment | Shared regtest service with documented keys | Release |
| Discover metadata storage | Signed off-chain records with on-chain commitments | Architecture |
| Chat protocol | A reviewed end-to-end encrypted protocol, separate identity keys | Security and product |
| Private torrent support | Enforce isolation and hide private torrents from public discovery | Product |
| Compatibility order | PEX, then encryption, then v2 | Engineering |

## 10. Limits of this audit

- No qBittorrent or Transmission interoperability run was performed.
- No Windows or macOS desktop journey was run on this commit.
- No public multi-host testnet run was performed.
- The retired 22-hour window does not cover this branch.
- The VTR threshold and chat protocol are proposals, not implemented behavior.
