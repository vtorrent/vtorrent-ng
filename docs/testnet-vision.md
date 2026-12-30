# vTorrent testnet product vision

The maintainer endorsed this direction on 2026-12-14. The proposed release name
is **vTorrent 2.1.0 Testnet**. This document records product goals, not shipped features.

**Discover → Download → Seed → Earn → Trade → Communicate**

## 1. Current implementation and VTR access policy

Torrent sharing is the flagship. Anyone can explore the catalog before acquiring
VTR. Holding VTR gives users an ongoing reason to participate in the network.

| Action | Proposed access rule |
|---|---|
| Browse, search, and view public listings | Free at 0 VTR. No funded wallet required. |
| Download in vTorrent | Hold at least 100 VTR. |
| Use P2P chat | Hold at least 100 VTR. |

**100 VTR is the initial testnet proposal.** The same balance qualifies for both
features. Access does not spend VTR or charge per download or message. Publication
fees, seeding incentives, and trades are separate transactions. The threshold
applies to vTorrent, not to independent BitTorrent clients.

The torrent add and resume paths enforce this holding policy. The check counts
confirmed spendable, staking-address, and registered cold-stake VTR, requires the
outputs to be old enough, subtracts pending spends, and rechecks while a download
runs. [Chat](chat.md) uses the same holding check. The daemon defaults to
100 VTR and 3,600 seconds via `--vtr-min-holding-vtr` and
`--vtr-min-holding-age-secs`. The desktop defaults to zero on local regtest,
100 VTR held for one hour on public testnet and 100 VTR held for a day on mainnet.

Decide how swap reservations affect the qualifying balance. Verify what
happens to active sessions when the balance falls or
the wallet loses sync. Show the qualifying balance and shortfall before users
start an action. Test whether a new user can reach the threshold with testnet
coins and still cover fees. Keep the final amount open to testnet feedback.

The [torrent client](torrent-status.md) already supports magnets, torrent files,
DHT discovery where enabled, verified downloads, resume, creation, adoption,
and seeding rewards. Public testnet disables DHT.
Discover now indexes version 2 announcements with a category and a derived
publisher, and supports search, filtering, duplicate warnings, one-click add, and
tracker scrape availability. Trade has a VTR/BTC order book and atomic swaps.
Local favorites and watchlists, MSE/PE transport, and encrypted P2P chat are
available. Profiles, ratings, descriptions, publisher reputation, streaming,
and independent-client testing still need work. Desktop
validation across platforms remains open.

## 2. vTorrent Discover

Make discovery a primary destination. Users should be able to publish and find
content without depending on one listing website, search server, or tracker.

- Search locally by title, category, tag, or publisher. Browse recent, popular,
  and trending listings. Save favorites and watchlists.
- Show descriptions, screenshots, verified publisher identities, profiles,
  subscriptions, ratings, and comments. Distinguish publisher identity from content quality.
- Show when the client last observed seeders and leechers. Distinguish unknown
  availability from zero peers. Detect duplicates and support community filters.
- Let users publish from a seeding session and start a download from a listing.
  Keep private torrents and tracker credentials out of public announcements.

The first Discover MVP is implemented: search, category, publisher, duplicate
warning, one-click add, local lists, and tracker availability. Profiles,
ratings, comments, and moderation remain.

Build on `torrent_catalog.rs`. The proposed design uses small signed publication
commitments on the VTR chain, replicated off-chain metadata, and a local search
index. BitTorrent DHT finds peers. Keep descriptions, images, and comments off-chain.
Show what becomes permanent and public before publication. Test index recovery
after missing blocks and chain reorganizations. A listing does not guarantee a live seed.

## 3. Torrent client and earnings

Audit each capability before adding code. Compare behavior with qBittorrent and
Transmission using the same torrents and network conditions.

- **Downloads:** file selection, priorities, sequential mode, queues, scheduling,
  bandwidth controls, per-torrent limits, disk-space checks, duplicate handling,
  force recheck, moving files, time estimates, and recovery after interruption.
- **Connectivity:** peer and tracker diagnostics, peer exchange, IPv6, UPnP,
  NAT-PMP, tracker failover, web seeds, v2 and hybrid torrents, encrypted peer
  connections, and private torrent isolation.
- **Earnings:** show uploads, earnings per torrent, lifetime totals, pending and
  confirmed payments, estimates, and seeder reputation. Explain failures, expose
  spending budgets, automate settlement, and export reward history.

## 4. In-client exchange

Complete one reliable VTR/BTC market before adding pairs. Build on `TradePage.tsx`
and the [atomic swap protocol](atomic-swap-protocol.md). Show limit orders, market
depth, completed-trade charts, history, open orders, cancellation, and reserved funds.
Preview fees and rates. Guide settlement, show refund deadlines, and recover after restart.

The desktop public-testnet profile selects Bitcoin regtest. The shared BTC test
environment is implemented in the public-testnet compose bundle: one `btc`
regtest node, a fixed-drip `btc-faucet` sidecar behind the Caddy allowlist, bundled
`testnet.json` `btc_peer`/`btc_faucet_url` fields, and the desktop **Get test BTC**
action. Targeted Rust/frontend tests, sidecar unit tests, and a compose smoke run
through a temporary subnet-adjusted harness passed locally. The services were
deployed on `seed3.vtorrent.org` on 2026-12-17: live HTTPS faucet status, a
fixed-drip claim with six confirmations, duplicate/invalid rejection, Caddy 404
isolation, and a local daemon BTC SPV receive were verified. The separate-client
BTC funding import endpoint/UI landed on 2026-12-18, and two independent
release-daemon clients completed a live public-testnet VTR/BTC swap with 6+
confirmations on both chains. In a second swap, both clients recovered after
forced termination, rejected early refunds and verified both refunds after
expiry with the reconciliation fixes. Two Linux desktop profiles then verified
the live faucets, manual swap handoff, restart and both claims (`9d2a49d6…`).
Desktop refunds and cross-platform validation remain open.

## 5. Encrypted P2P messaging

Start with end-to-end encrypted direct messages using a reviewed protocol.
Keep chat keys separate from spending keys. Keep messages off-chain and local
history encrypted. Make wallet identity linking and presence opt-in. Design the
balance check so chat recipients do not need the sender's wallet balance.

Include contact requests, QR contacts, delivery acknowledgments, blocking, muting,
spam controls, magnet sharing, torrent discussions, and trade conversations.
Later candidates include group chats, community channels, offline delivery,
BitTorrent file sharing, disappearing messages, and device synchronization.

## 6. Desktop navigation

| Destination | Main views |
|---|---|
| Home | Activity and next actions |
| Discover | Search, trending, categories, following, favorites |
| Torrents | Downloading, seeding, completed, create and publish, tools |
| Earnings | Rewards, payments, and history |
| Trade | Markets, orders, and swap history |
| Messages | Conversations, contacts, and communities |
| Wallet | VTR, BTC, send, receive, and transactions |
| Other destinations | Staking, governance, activity, and settings |

## 7. Roadmap and acceptance criteria

| Phase | Deliverable | Priority |
|---|---|---|
| 1 | Torrent audit, interoperability, and reliability (see the [current audit](torrent-testnet-audit-2026-12-30.md) and [December 14 record](torrent-testnet-audit-2026-12-14.md)) | P0 |
| 2 | Decentralized catalog, discovery, and search | P0 |
| 3 | Publishing, reputation, and community features | P0 |
| 4 | VTR access, seeding rewards, and settlement | P0 |
| 5 | In-client exchange completion | P1 |
| 6 | Encrypted P2P messaging | P1 |
| 7 | Unified desktop experience and onboarding | P1 |
| 8 | Streaming and advanced torrent compatibility | P2 |
| 9 | Security review and Linux, macOS, and Windows validation | Release gate |
| 10 | Fresh 168-hour soak on the feature-complete candidate | Release gate |
| 11 | Public testnet release | Launch |

The release demonstration must cover these journeys:

- Install, join testnet, and search at zero balance. Verify download and chat
  access just below, exactly at, and above the selected threshold.
- Publish on one client. Discover and download on another without a central
  listing service. Repeat with unavailable trackers and intermittent peers.
- Restart during a transfer, resume, verify the files, seed, and receive rewards.
- Complete a trade and separately demonstrate recovery from an interrupted swap.
- Exchange encrypted messages between independent clients and verify blocking.
- Pass the full soak on the final image. No time from the retired `bf0c6800`
  window counts toward it.

## 8. Release direction and first action

Prioritize the complete torrent journey over expanding the number of markets or
chat modes. Start with a reproducible torrent audit. Record each capability as
verified, partial, missing, or untested, with evidence and a proposed fix for each
gap. Use the results to plan Discover and the first independent-client test.
