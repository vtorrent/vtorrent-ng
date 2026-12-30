# Torrent testnet audit, December 30, 2026

**First gap: a new downloader needs a way to find its first peer.** A public
catalog listing can reach Discover without a tracker. With DHT disabled, a
fresh session for that listing stops before it obtains metadata. A reachable
seeder alone is insufficient. Restoring tracker access partway through a
transfer tests a different case.

This review covers production code at `c00f81d8cf5cfe394d5d32cb3442af2ea1a7fdba`
and adds a comparison to the existing swarm test. It updates the
[December 14 audit](torrent-testnet-audit-2026-12-14.md), including its later
Linux results. The [release decision](mainnet-readiness.md#release-decision)
still applies. No release candidate or soak time results from this audit.

## Why the first connection matters

1. The [catalog](../vtorrent-rpc/src/handlers/torrent_catalog.rs) checks a
   complete public seed. A tracker with a query token cannot accompany the
   announcement. If no other endpoint qualifies, the publisher sees a warning.
2. [Discover](../vtorrent-ui/src/pages/DiscoverPage.tsx) builds a magnet with
   the info hash and name. It adds `tr` only for a listed tracker.
3. Both the [desktop profile](../vtorrent-tauri/src/commands/node.rs) and
   [daemon profile](../vtorrent-daemon/src/config.rs) disable DHT on public
   testnet. The [engine](../vtorrent-torrent/src/engine.rs) needs a peer for
   BEP-9 metadata before it can use peer exchange. An empty initial peer list
   leaves the magnet unresolved. The [RPC supervisor](../vtorrent-rpc/src/handlers/torrent.rs)
   can retry. `Stopped` below describes a single engine attempt.

In [live_swarm.rs](../vtorrent-torrent/tests/live_swarm.rs), the single-file
test starts one loopback seeder and an HTTP tracker. With DHT off, the first
session gets just the hash and name. It stops with no peers, pieces, sidecar
or payload. A fresh session for the same hash with tracker URLs reaches
`Seeding`, saves the trackers and matches the original bytes. The test starts
at magnet parsing. It does not publish a transaction or drive the desktop.

**Next independent-client test:** start two isolated profiles on a synthetic
chain with the public holding and DHT settings. First verify zero-balance
search and the aged download and chat thresholds below, at and above 100 VTR.
Then compare A's publication preview with B's indexed listing and downloaded
bytes. Use a controlled resolver and tracker fixture without relaxing public
endpoint validation. Repeat with only a synthetic token URL. Check that no
token enters the listing, magnet or logs. On B, distinguish an unresolved
magnet from a completed download. Separately interrupt the tracker and peer
after transfer begins and verify recovery, reseeding and a single settlement.

Before claiming tracker-independent discovery, agree on an allowed first-peer
source for public testnet. Until then, show the missing peer source before
add and explain how to obtain a working magnet. Keep private torrents isolated.
The older acceptance step that expects DHT during tracker loss requires a
separate DHT-enabled lab profile with local bootstrap nodes.

## Evidence and reproduction

The Linux runs used cached dependencies, the reviewed lock copied to the
workspace root, installed UI dependencies and fresh TOTP state per command.
Run from the repository root. Each command creates a disposable Linux network
namespace with only loopback up. Allow 35 seconds for final swarm receipts.

```bash
if [ ! -e Cargo.lock ]; then cp release/Cargo.lock Cargo.lock; fi
cmp release/Cargo.lock Cargo.lock || exit 1
export PATH="$HOME/.install-action/bin:$PATH"
export TMPDIR="$PWD/target/test-tmp" TMP="$PWD/target/test-tmp" TEMP="$PWD/target/test-tmp"
mkdir -p -m 700 "$TMPDIR"
isolated() {
    local state
    state=$(mktemp -d "$TMPDIR/audit.XXXXXXXX") || return 1
    VTORRENT_TOTP_STATE_DIR="$state" unshare -Urn bash -ec 'ip link set lo up; exec "$@"' _ "$@"
}
isolated cargo test --offline --locked -p vtorrent-torrent
isolated cargo test --offline --locked -p vtorrent-rpc --lib handlers::torrent
isolated cargo test --offline --locked -p vtorrent-tauri --lib commands::torrent
isolated cargo test --offline --locked -p vtorrent-rpc --lib -- holding staking_pool_delegations
isolated cargo test --offline --locked -p vtorrent-tauri --lib -- below_holding mutation_rechecks_holding
(cd vtorrent-ui && isolated pnpm exec vitest run DiscoverPage discoverLists Torrent EarningsPage LocalTrackerPanel)
```

The torrent suite passed 289 library and eight integration tests. The
torrent filters passed 57 RPC and 43 Tauri tests. The UI passed 106 tests
in 15 files using simulated backends. The holding filters passed 13 RPC and
two Tauri tests, with some RPC overlap. A test can skip IPv6 internally on
unsupported hosts.

Verified means the named behavior passed locally. Partial means a narrower
case worked or source inspection supports only part of the journey. Missing
means the reviewed implementation has no such feature. Untested means this
run provides no fresh exercise. Historical results retain their original scope.

## Download management

| Capability | State | Evidence and remaining check |
|---|---|---|
| Add `.torrent` and magnet links | Verified | RPC add and adoption checks, swarm metadata and byte comparison with tracker. |
| File selection | Partial | Scheduler skips unwanted pieces. A shared boundary piece can write part of a skipped file. Test aligned and shared boundaries separately before promising absent files. |
| Per-file priority | Verified | Scheduler prefers high priority over rarity. RPC persists priorities and refuses active edits. |
| Sequential download | Verified | Scheduler orders pieces and RPC persists the paused-session setting. Streaming remains missing. |
| Download queue | Partial | RPC counts active slots. Restart a full queue and check waiting order and cancellations. |
| Bandwidth limits | Verified | Limiter wakes waiting peers and throttled swarm commands stay responsive. |
| Disk-space check | Partial | Engine checks headroom. Use a constrained volume to verify refusal before payload writes. |
| Duplicate handling | Partial | `add_torrent_metainfo` checks the hash. Race two adds and verify a single session. |
| Force recheck | Verified | RPC rehashes owned data and updates progress. Repeat repair on the installed client. |
| Move downloaded files | Verified | RPC moves complete data and updates the source. |
| Time remaining | Verified | Session ETA uses selected bytes remaining and speed. |
| Peer and tracker diagnostics | Partial | Session details expose endpoints. Distinguish unavailable metadata from zero active peers in Discover. |
| Restart recovery | Partial | RPC restores paused sessions and waits for unlock. Repeat the historical interrupted transfer through payment. |
| Private torrent isolation | Partial | Private metainfo excludes DHT and catalog eligibility. Capture DHT and PEX traffic and check unchanged funds on rejected publication. |

## Connectivity and compatibility

| Capability | State | Evidence and remaining check |
|---|---|---|
| HTTP and UDP trackers | Verified | Local HTTP swarm and UDP connect and announce test. |
| Multiple tracker failover | Partial | Sidecar retains both URLs. Make the first endpoint fail and require the second to supply the only peer. |
| DHT peer discovery | Partial | `14bbb2bd` corrected the announcement encoding. [DHT tests](../vtorrent-torrent/src/dht.rs) decode the TCP port and token and exercise local lookup. Verify two clients through a local DHT node that stores and returns the announcement. |
| Peer exchange (PEX) | Partial | Supervisor deduplicates and queues addresses. Complete a transfer from a peer learned only through PEX. |
| IPv6 | Partial | Compact peers and `nodes6` parsing pass. Require a full IPv6 transfer on a capable host. |
| Port mapping | Partial | HTTP tracker sees lease changes and loss. Verify inbound reachability through a consumer router separately. |
| Encrypted peer connections | Verified | MSE/PE tests cover encrypted transport, fallback and rejection in required mode. |
| Web seeds | Missing | Add HTTP seed metadata and range verification to the v1 client. |
| BitTorrent v2 and hybrid | Missing | Add v2 file trees and piece verification with hybrid fixtures. Catalog version 2 is unrelated. |
| Independent client interop | Untested | Repeat the historical [Transmission](interop-2026-12-14-transmission.md) and [qBittorrent](interop-2026-12-15-qbittorrent.md) transfers in both directions on this build. |

## Earnings and settlement

| Capability | State | Evidence and remaining check |
|---|---|---|
| Signed bandwidth receipts | Verified | Incentive tests require receipts and reject replay and excess credit. |
| Per-torrent pending and settled totals | Verified | Session accounting and torrent UI tests separate pending and earned amounts. |
| Lifetime totals | Partial | The earnings summary retains transfer totals after settlement. Compare the all-time view across removal and restart. |
| Pending and confirmed payments | Verified | Payment test requires six confirmations for settlement. |
| Earnings estimate | Partial | Torrent page reports observed yield per GiB. Add sample size and a range before forecasting. |
| Seeder reputation | Missing | Define how to score verified service without transferring reputation between identities. |
| Payment failure explanation | Verified | Incentive and desktop command tests cover sanitized reasons and retry. |
| Spending budget and per-payment cap | Verified | Payment tests enforce both caps. Desktop rejects a cap above budget. |
| Automatic settlement | Partial | Retry and confirmation rules pass separately. Repeat the worker restart and check one debit at six confirmations. |
| Reward export | Partial | UI tests exercise CSV generation. Repeat the native save and compare with the ledger on each platform. |

## Discovery and publishing

| Capability | State | Evidence and remaining check |
|---|---|---|
| On-chain announcements | Verified | RPC round-trips the codec and indexes announcements and tracker outputs in fixtures. |
| Catalog persistence and reorg recovery | Verified | RPC restores evictions after disk round-trip, rejects stale cursors and retries missing bodies. |
| Bounded historical scan | Partial | Default catch-up is 50,000 blocks, maximum 1,000,000. Test recovery beyond a fresh profile's window. |
| Search | Verified | Discover tests filter listings by search and category. |
| Categories and tags | Partial | Version 2 carries a category. Define tags in signed metadata. |
| Recent, popular, and trending | Partial | Discover sorts by recency. Define abuse-resistant ranking before adding popularity. |
| Seeder and leecher availability | Partial | Scrape parsing and badges pass. Keep unsupported trackers unknown and show observation age. |
| Publisher identity | Partial | RPC derives a publisher from the first input key. Verify signed profile binding separately. |
| Publisher profiles and subscriptions | Missing | Define profile verification and local follows. |
| Descriptions and screenshots | Missing | Add bounded signed off-chain records and validate content before display. |
| Ratings and comments | Missing | Define abuse controls and review ownership before accepting posts. |
| Favorites and watchlists | Verified | `77466484` added local lists. Discover and `discoverLists` tests cover filtering, persistence, corrupt storage and limits. |
| Duplicate detection | Verified | Discover warns about matching names and sizes. This does not establish content identity. |
| One-click add | Partial | Discover submits a magnet. Prove the listed source yields verified bytes on another client. |
| Publish from Torrent Tools | Partial | Desktop checks authentication and UI warns about tracker omission. Compare preview, indexed listing and actual transfer on separate profiles. |
| Community filtering and moderation | Missing | Add local publisher and listing filters before shared moderation. |

## Access and adjacent journeys

The [December 19 Linux checks](torrent-testnet-audit-2026-12-14.md#linux-desktop-checks-2026-12-19)
covered 0, 99.99, 100 and 100.01 VTR on one host. They also recorded repair,
restart, tracker loss, reseeding and payment on specific builds. The current
holding checks cover shortfalls and age. **Access remains partial** until
installed clients repeat zero-balance browsing and both access boundaries.
Keep the [chat history](chat.md) and [swap field evidence](public-testnet.md)
separate from this local audit. Use new synthetic fixtures for recovery.

| Capability | State | Evidence and remaining check |
|---|---|---|
| VTR and BTC order book | Partial | Historical settlement used manual handoff. Demonstrate the full order lifecycle and reserved funds on installed clients. |
| Atomic-swap recovery | Untested | Prior claims and refunds used specific builds. Repeat interrupted recovery locally on the intended shipping build. |
| Shared BTC test environment | Untested | Deployment evidence is historical. Require separate authorization for service checks. |
| Encrypted direct messages | Untested | Holding checks do not establish delivery between installed clients. Repeat the two-client delivery and restart checks. |
| Contact discovery and blocking | Untested | Repeat contact acceptance, block and reimport rejection on independent profiles. |
| Torrent and trade conversations | Untested | Verify thread separation and delivery with direct connectivity blocked. |

Installed Linux, macOS and Windows acceptance, security review and a fresh
168-hour soak remain open under the [roadmap](testnet-vision.md#7-roadmap-and-acceptance-criteria).
