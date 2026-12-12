# vTorrent 2.0.0 Release Notes

**Status: final release candidate; the 168-hour soak is running on
`49ffbc7b`. Not yet published.** These notes describe the daemon image
`vtorrent/node:release-49ffbc7b` (`sha256:9483deaa…`), daemon `0d066543…`,
`btc-state-stage` `fe091a6f…`, and desktop/tooling commit `49ffbc7b`
(`vTorrent_2.0.0_amd64.deb` `6fe5f7da…`), rust 1.92.0. Update the SHA, image
digest, and checksums at tag time.

## What vTorrent 2.0.0 is

A Rust Proof-of-Stake blockchain with a desktop client that combines four things in one
application: a VTR wallet, incentivized BitTorrent seeding, a peer-to-peer atomic-swap DEX
against Bitcoin, and recovery of legacy vTorrent balances.

- 60-second target block time, 5% annual staking reward, 20,000,000 VTR maximum supply.
- Minimum stake 1 VTR. Stake maturity between 6 hours and 6 days.
- Genesis embeds the legacy distribution: 59,375 addresses and 11,589,746.63 VTR claimable by
  old holders, with no exchange account required.

## Highlights of this release

### Native post-quantum authorisation

All new value-bearing authorisation is ML-DSA-65. The chain has no activation height: v2.0.0
starts on these rules, so there is no migration window for existing holders.

- New `Q…` addresses use an ML-DSA-65 key and a P2PQH output script. Staking, governance, the VTR
  swap leg, and the RPC hot wallet sign with the corresponding ML-DSA key.
- P2PQCS cold-stake contracts split a hot staking branch from a cold ML-DSA spending branch. The
  desktop creates, imports, funds, and delegates them; `vtorrent-cli cold-stake spend-pq` signs an
  offline withdrawal from the encrypted cold-spending seed, for raw or P2SH-wrapped contracts.
- The overlay session exchange is hybrid X25519 + ephemeral ML-KEM-768. `overlay.key` is unchanged
  and sessions are a hard cut; overlay peer authentication remains X25519, so active impersonation
  is out of scope for this release.
- Legacy P2PKH/P2CS spending, the BTC swap leg, order-announcement signatures, and ECDSA claims
  remain secp256k1. ECDSA is retained permanently for legacy claims because old keys cannot change.

### Governance is active

Governance turns on at the fixed height **120**, so it cannot be delayed by withholding
version bits. Holders can create proposals, vote yes/no/abstain, and see the authoritative tally in
the desktop app and over RPC. Proposals burn a 100 VTR deposit and are capped to the parameter set
the chain exposes: annual reward rate, reward age cap, minimum and maximum stake age, minimum
stake amount, target block time, and state-rent lifetime.

### State rent ships disabled, behind a vote

UTXO expiry is implemented and **off by default**. A governance proposal must set the lifetime,
bounded from one to forty years, before any output can expire. When enabled:

- Expiry is computed as creation height plus the lifetime. No output field changes, so the UTXO
  commitment and existing balances are untouched.
- Expired outputs become unspendable and are burned from supply at block application, with journal
  rollback on reorg.
- The lifetime can be raised or disabled by a later vote, never lowered, so a deadline can never
  move earlier.
- The wallet warns 30 days, 7 days, and 1 day before an output expires, and the dashboard lists
  outputs at risk with a direct path to spend them.

### Cold staking you can recover

The encrypted spending-key export records the staking address and locktime, so the P2CS and P2PQCS
scripts can be rebuilt. A desktop command imports the file, refuses a locktime mismatch or a file
from the older format, and verifies the rebuilt script before recording it. The offline spend
commands require the real funding transaction and a signed funding attestation from a pinned node
key, so an understated attestation cannot turn the difference into fee. Losing the app no longer
means losing a funded cold-stake output.

### Torrents that survive a bad disk

A torrent pauses with an actionable error after eight consecutive piece-write failures instead of
re-downloading forever. A piece held past a 900-second hard deadline is reclaimed even if the peer
keeps dribbling blocks, so one slow peer cannot stall a swarm.

### DEX orders that can be trusted

Order gossip is signed by the maker over the full terms and bound to a deterministic order id.
Receivers verify before the order reaches the book, and locally placed orders now actually reach
peers.

### Public testnet

A self-service VTRP public testnet ships alongside mainnet: regtest fast-stake
consensus, a seed-hosted 100 VTR faucet that pays `V…` or `Q…` addresses, a
5-second block producer, and a desktop card with **Get test VTR** and
**Get test PQ VTR**. The RPC hot wallet spends both its `V…` and `Q…` outputs.
It is live at `seed3.vtorrent.org:23526-23528` with the faucet at
`https://seed3.vtorrent.org/api/v1/testnet/faucet`. Testnet coins are
worthless. The desktop separates testnet state and archives a stale chain when
the published epoch changes. See `docs/public-testnet.md`.

### Safer networking

- Only self-dialed peers count toward the outbound target, so an inbound flood cannot suppress peer
  discovery. Hardcoded bootstrap seeds are dialled as a last resort.
- Every peer send is time-bounded, and a stalled peer can no longer wedge the node event loop.
- Compact-filter downloads are capped by bytes, not message count.
- `addr` responses are limited per source per hour.
- Overlay endpoints are learned through PEX `overlayaddr`, an overlay DHT rendezvous, and GitHub
  seed lines. Peer-supplied endpoints are address-validated, source-ranked, rate-limited, and
  evicted on a static-key mismatch.
- An unsolicited overlay PUNCH no longer earns a 19x ACK: when the ACK budget is exhausted the
  responder sends a 17-byte stateless HMAC cookie and the initiator proves return routability
  before the large ACK.

### A node you can stop

The desktop can stop the node and release its listeners and state locks. Locking the wallet,
restoring a backup, and switching wallets now stop the node first, so staking and torrent sessions
end cleanly instead of leaving phantom state.

## Security fixes since the last review round

Two Critical and five High findings were found and fixed before this candidate. They are listed so
that anyone shipping or auditing a build can confirm it contains the fixes.

| Severity | Finding | Fix |
|---|---|---|
| Critical | An unauthenticated peer could crash the daemon by sending a version message whose user-agent split a UTF-8 character at the truncation point. | Truncation is character-safe at both sites, and an inbound-slot guard releases the counter on every exit path. |
| Critical | Block time was only bounded relative to the parent block, so with a genesis timestamp years old a bootstrap claimer could mint roughly three years of rewards in seconds. | A launch-time floor rejects production blocks dated before launch, and the height-1 block must meet it exactly. |
| High | A BTC claim using a non-minimal true selector was not recognised, so a maker could take BTC and still reclaim VTR. | Claims are identified by the hash-lock preimage rather than a fixed selector, and `OP_PUSHDATA1/2` pushes are recognised. |
| High | A peer that completed the handshake and stopped reading could stall the node event loop. | Every peer send is bounded and the loop never blocks on one peer. |
| High | VTR claim retries ignored a conflict, and a refund could be broadcast over a pending claim. | Claim conflicts are recorded and retried with a bump; a refund requires successful local admission and is refused while a claim is pending. |
| High | An app-created backup could not be restored because restore refused every entry the backup itself contained. | Backups are wallet-only and restore cleanly; BTC, swap, and cold-stake recovery data are preserved separately and documented. |
| High | `serde_json` 1.0.154 could overflow the stack while parsing deeply nested untrusted JSON, reachable through the RPC JSON extractors; two related advisories affected RawValue validation and error-message encoding. | Pin the patched `serde_json` 1.0.157 in `release/Cargo.lock`; `scripts/audit-deps.sh` passes with no unignored vulnerabilities. |

Additional hardening: restoring over a 2FA-protected wallet now requires the current passphrase and
code, so an older backup cannot silently remove the second factor.

## Desktop changes

- The welcome screen footer no longer overlaps the last card at short window heights.
- Wallet entry cards are ordered by first use and each has a keyboard focus ring.
- Choosing a goal highlights the cards that goal leads to.
- Goal chips have unambiguous accessible names.
- The in-app version reads **2.0.0**, matching the installers.

## Downloads

| Platform | File |
|---|---|
| macOS (Apple Silicon) | `vTorrent_2.0.0_aarch64.dmg` |
| macOS (Intel) | `vTorrent_2.0.0_x64.dmg` |
| Windows | `vTorrent_2.0.0_x64-setup.exe` (NSIS installer) |
| Linux (Debian/Ubuntu) | `vTorrent_2.0.0_amd64.deb` |
| Linux (AppImage) | `vTorrent_2.0.0_amd64.AppImage` |

### Installers are unsigned

The bundles carry no code signature and no notarization. Consequences:

- **macOS:** Gatekeeper refuses the app until the quarantine attribute is removed. Either run
  `xattr -dr com.apple.quarantine /Applications/vTorrent.app` after copying it, or build from
  source.
- **Windows:** SmartScreen warns about an unknown publisher.
- **Linux:** no signature check applies to the `.deb` or AppImage.

Verify the download against the published `SHA256SUMS`. Checksums detect corruption and tampering
in transit; they do not prove who built the artifact. If `SHA256SUMS.minisig` is present, verify it
against `release/minisign.pub` with `scripts/verify-release.sh`.

## Verification

- Rust workspace: the full suite passed; formatting and Clippy are clean with warnings denied.
  This includes the cold-stake attestation E2E in debug and release mode, the offline P2CS and
  P2PQCS spend tests, and the P2PQCS funding-to-spend chain test.
- Desktop UI: **112 tests**, lint and TypeScript clean.
- Desktop WebDriver E2E: creates a testnet wallet, proves the embedded node
  advances past height 100, claims 100 VTR through the real faucet button
  (txid `788babd9…`, block 39,417), then unlocks the persisted wallet in a
  second session (restart journey), and opens Torrent Tools. The final run
  logged the public producer replay as a temporary faucet `502`; the UI shows
  the real message and the E2E treats only a rate limit or availability as a
  non-claim. Runner:
  `scripts/desktop-e2e.sh`; see `docs/desktop-e2e.md`.
- Torrent live swarm: a real seeder listener, a local HTTP tracker, and the
  real engine over TCP; a 50,000-byte payload is downloaded and SHA-verified,
  including the DHT announce path (`cargo test -p vtorrent-torrent --test
  live_swarm`). Pause/resume has a daemon state/token test and desktop UI
  coverage.
- Desktop settlement and tools: **141 Tauri tests**, including the
  journal/ledger/intents/worker, startup recovery, removal guard,
  stop/app-exit flush, persisted settlement limits, creator/tracker/adopt
  command validation, and stale tracker cleanup.
- Torrent tools: **28 tests** in `tools/torrent-tools`, including tracker
  token/rate-limit security tests and a real 2-seeder/1-leecher swarm through
  the HTTP tracker.
- Real Bitcoin Core: **7 of 7** integration tests, including a two-node HTLC swap settling on
  regtest and a taker claiming VTR from a separate node.
- Fuzz targets: 10-minute runs (481,627 and 389,445,564 executions) across the peer codec, the
  bounded decoder, the script engine, and PSBT handling, with no crash.
- Fault injection on a throwaway three-node fleet: restart, network partition, and `SIGKILL` all
  recovered and converged on the same tip.
- Soak: **168-hour window running on `release-49ffbc7b`**, started
  `2026-12-12T04:31:09Z` and ending `2026-12-19T04:31:09Z`. The first
  observation at `04:36:36Z` showed tip agreement at height 8, BTC 979,752,
  all three nodes BTC-synced, per-series samples `1/1`, zero restarts, and
  zero failure findings. The fleet seeded a complete 4 MiB single-file
  torrent on node3; node2 started from an unowned partial copy, the new path
  verified two pieces, downloaded the rest, and matched SHA-256 `83378b23…`;
  node1 joined by magnet only and fetched the info dict via BEP-9; the
  headless adopt RPC verified a separate 1 MiB torrent with
  `adopted_pieces: 4`; the catalog announcement mined at block 7 with its
  tracker using a non-stake payment input. The desktop E2E passed 2/2 on the
  final UI/tools package; the public faucet's per-IP cap was the accepted
  non-claim, and the confirmed paid claim remains `1a06de58…` at block
  `43373` from the same daemon/faucet path. The `9a1a24ba`,
  `f4780b5b`, and `6db444ae` windows were retired when the shipping daemon
  changed; `f47a068`, `ce0b4f3`, and `edca530` were retired for their own
  source changes. See `docs/soak-log.md` 2026-12-12.

### Final candidate changes

- Torrents can be paused and resumed; pause cancels the engine and preserves
  the resume bitfield. Registered seeders advertise through the public DHT as
  well as trackers. Sessions and settings (source, wallet, per-session
  download directory, paused state, rate limits, seed ratio, and desktop
  seeding intent) persist in `<data-dir>/torrents.json` and are restored on
  restart; sessions restored while the wallet is locked stay paused and resume
  on unlock. Existing complete data is verified and adopted automatically
  before the engine starts, so it seeds immediately instead of re-downloading;
  an owned partial download is verified and its good pieces are resumed. A
  completed seed announces within 5 seconds, and a leecher added in that
  window retries with backoff rather than stopping. A magnet's fetched BEP-9
  metadata is persisted as a `.torrent` sidecar, the seeder serves that raw
  info dict to other peers, and the catalog publishes the live tracker in a
  second OP_RETURN so a catalog magnet can resolve in a vTorrent-only swarm.
  On restart the store now verifies each stored block's hash against the
  height index, replays without repeating script/signature checks or per-block
  UTXO-root recomputation, and verifies the final UTXO commitment once; any
  mismatch falls back to the fully validated replay. The catalog scans the
  most recent 50,000 blocks by default (previously 2,000; configurable to
  1,000,000), enforces a five-minute
  per-wallet cooldown, and the desktop unlock prompt retries the
  announcement after an unlock timeout. The adopt panel adds the torrent and
  starts seeding after verification, and can copy verified pieces from unowned
  legacy partial data into a fresh managed directory. Single-file BEP-3
  torrents use the standard `<download-dir>/<name>` layout with a
  per-info-hash ownership sidecar; complete single-file adoption works,
  single-file partial migration handles both the standard and old `name/name`
  source layouts, and the add path adopts unowned partial data automatically
  when every piece verifies and a multi-file root has no foreign files. A
  headless daemon can call `POST /api/v1/torrent/adopt` to verify and add
  existing data in one step. Tracker orphan cleanup now covers Linux, macOS,
  and Windows, with an app-instance guard against the two-instance race; an
  unexpectedly exited loopback tracker is restarted up to three times in ten
  minutes.
  The desktop can opt into inbound seeding, force-remove a debt-bearing
  session with passphrase/TOTP, and settles incentives with the daemon's
  durable journal/ledger/payment worker, including recovery on restart and a
  flush on node stop/app exit. The Torrents page accepts `.torrent` files and
  reports seeding/removal state accurately. **Torrent Tools** exposes the
  bundled creator, adopt, and tracker binaries with validated paths, URLs,
  native file pickers, and lifecycle. Settlement budget/cap persist across app
  restarts and apply on the next node start. On-chain announcements use a
  1-sat OP_RETURN; the node indexes new blocks, rolls back entries on reorg,
  and the catalog panel can add a torrent as a magnet or announce a live
  session. The standalone tracker supports labelled tokens (`--token` or a
  `label:token` file), per-IP rate limiting, `--trust-proxy` behind a reverse
  proxy, optional built-in TLS (`--tls-cert`/`--tls-key`), per-token rate
  limits, `SIGHUP` certificate reload, and optional swarm snapshots across
  restarts. The catalog panel shows the tracker host and can copy the magnet.
  Catalog and governance spends use
  the same structural stake reserve as incentive payments, so a single-coin
  staker cannot build a transaction that conflicts with its coinstake.
- The public testnet faucet pays `Q…` P2PQH addresses, and the desktop card has
  **Get test PQ VTR**. The RPC hot wallet now spends both its `V…` and `Q…`
  UTXOs, reports the Q balance, and returns Q change to a Q recipient.
- Cold-stake funding attestations now reject inconsistent
  `tip_height`/`confirmations`/TTL fields, and the RPC refusal names the
  observed and required confirmation counts.
- The producer watchdog persists its first height baseline, so a stall is
  actually detected.
- `btc-state-stage` holds writer locks on the legacy source, staged output, and
  archive, and has real SIGKILL tests at each publication/archival step. It is
  shipped in the release image. Mainnet promotion requires the recorded review
  and `--confirm-mainnet-review`; migration is not automatic.
- A syncing node no longer relays historical blocks, floods stake-proof
  requests, charges `getdata` to the control budget, chases tip-block invs
  while far behind, or receives `notfound` for block bodies that are still in
  the store. Bulk block responses apply writer-queue backpressure.
- The receive-side bulk budget is **byte-based** (128 MiB/10 s) rather than a
  5,000-message count, and bootstrap seeds that exceed a budget are
  disconnected without ban points. One 64-block body window is in flight at a
  time; the 2,000-header batch is kept and consumed across windows instead of
  being re-fetched every 64 blocks.
- The version handshake allows 30 s on slow NAT paths. The desktop now writes
  a `vtorrent.log` under its app-data directory with node and sync lines.
- The Linux desktop journey runs through Tauri driver/WebKitWebDriver/WDIO
  (`scripts/desktop-e2e.sh`): a fresh wallet, a real dashboard card, and a live
  **Get test VTR** click. The first run claimed 100 VTR at block 11,567.
- The node waits for the block store to mark each accepted block (or reorg
  top) as durable, up to 30 s, so a fast sync cannot outrun the event bridge
  and restart from an old checkpoint. The chain retains 4,096 block bodies
  (four event-bridge buffers), and the daemon warns below 4×.
- Header sync requests 500 headers per batch instead of 2,000; the client
  retains the batch and consumes it across 64-block body windows, reducing
  burst size on slow links.
- The tip poll is unconditional, and peer heights now ratchet forward from
  contiguous header batches and accepted blocks. A long sync can pass the
  height advertised at handshake time; the old stale value left macOS nodes
  226 blocks behind and drove inv/relay decisions. Duplicate header batches
  are rejected before decoding while a body window is in flight.
- The desktop log rotates daily (`vtorrent.log.YYYY-MM-DD`) instead of
  growing without bound.
- The Bitcoin SPV client no longer advertises `relay=true` (which flooded it
  with transaction invs and consumed the header deadline), and compact-filter
  peer discovery runs eight connections in parallel instead of 64 serial
  5 s probes.
- The installed desktop, a Linux headless client, a 1 mbit throttled client,
  and two macOS Docker nodes all sync from height 1 to the live public-testnet
  tip with zero bans; the throttled client showed only minor out-of-order
  orphan messages.
- The public testnet is live on `vtr-seed3` (see above); the mainnet seed
  service on `22526` is untouched.

## Known limitations

Read these before trusting the release with meaningful value.

- **BTC filter-header trust has no independent anchor.** BIP157 filters are not committed in block
  headers, so two colluding peers could hide a maker's claim and a taker could lose the funded BTC.
  Treat swaps as requiring honest peer connectivity until a separate observation source exists.
- **A very long BTC filter scan can lose partial progress** and restart from the same cursor if one
  pass exceeds its time budget.
- **A fresh node can be eclipsed** by attacker peers. It cannot be made to accept a wrong consensus
  chain, but it can be stalled.
- **The soak window runs regtest-fast staking.** It proves availability, restart resilience, and
  scrape coverage, not mainnet 60-second cadence or real peer churn.
- **The proof service can briefly delay the node event loop** while it reconstructs a proof.
- **No independent human security review was commissioned.** The review behind the fixes above was
  AI-authored and is disclosed as such; the maintainer accepted the residual risk for this release.
- **PQ cold-stake withdrawal has two paths.** The desktop withdraws from a raw P2PQCS contract with
  the running local node, a reviewed quote, and the encrypted spending-key file. P2SH-wrapped
  contracts and fully offline signing use `vtorrent-cli cold-stake spend-pq`.
- **Overlay confidentiality is post-quantum; overlay identity is not.** Sessions use hybrid
  X25519 + ML-KEM-768, but peer authentication still relies on X25519, so an active impersonation
  of a known node is out of scope.
- **Desktop torrent scope.** The desktop can download, pause/resume, seed
  inbound when explicitly enabled, settle incentives with the daemon's durable
  journal/ledger/payment path, force-remove a debt-bearing session, create
  torrents, adopt verified existing data, run the bundled local tracker, and
  browse/announce the on-chain catalog. Catalog metadata still comes from DHT
  or the torrent's own trackers; a fresh data directory does not scan
  historical announcements. Tracker TLS is terminated at a reverse proxy, and
  stale tracker cleanup after `SIGKILL` is Linux-only. See
  `docs/torrent-status.md`.
- **Windows desktop is not exercised.** The Linux `.deb` journey verifies the
  embedded node advances past height 100 and claims the live faucet; earlier
  candidates exercised Intel macOS click-through.
- **State rent has never been active on a public chain.** It is implemented and tested on regtest
  only.
- **`bincode` 1.x** is pinned and unmaintained. It is part of the consensus byte format, so changing
  it would require a new genesis. Compensating controls are documented in `docs/mainnet-readiness.md`.

## First launch and the checkpoint

The network starts at a deterministic genesis that embeds the legacy distribution. Expect the
first blocks shortly after the seeds agree on the genesis hash.

After 10,000 blocks (about seven days), a checkpoint is published as `HEIGHT:HASH` in these notes
and in `docs/checkpoints.md`, then passed to every seed with `--checkpoint`. Do not run a public
seed without one afterwards: without it, a new node can be fed a long-range forged chain from
genesis, and minimum block spacing only slows that down.

## Upgrading

There is no earlier mainnet chain. Existing vTorrent holders recover their balance by importing the
legacy `wallet.dat` or by submitting a claim for their snapshot address.

A daemon or desktop data directory from a pre-v3 BTC build may contain
`btc_utxos.json` or `btc_utxos-<network>.json`. The wallet refuses to open that
state until it is migrated with `btc-state-stage` (stage → archive → promote).
Mainnet promotion additionally requires the recorded review and
`--confirm-mainnet-review`. See `docs/btc-legacy-migration.md`; this is an
operator/advanced recovery path, not an automatic migration.

## Reporting a problem

Include the daemon version, the block height, the network, and the exact command or screen that
failed. Do not paste a passphrase, a WIF, a seed phrase, or a `wallet.dat` file into any report.
Wallet issues that involve funds should be reported privately rather than in a public issue.

## Credits

Built by the vTorrent maintainer with AI assistance for implementation and review. Consensus,
wallet, and swap code were reviewed by frontier AI models; the review records are in `docs/`.
