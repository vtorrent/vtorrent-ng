# Torrent implementation status — v2.0.0

This records what the torrent feature actually does, so the release does not
claim more than the shipped code.

## Working

- **Core client** (`vtorrent-torrent`): BEP-3 `.torrent` and magnet parsing,
  BEP-9 metadata fetch, HTTP and UDP tracker announces including compact IPv6
  peers (`peers6`), DHT `get_peers` fallback, TCP peer wire that waits for the
  remote `Unchoke` and releases unanswered leases on `Choke`. A partial piece
  held by a choking peer is released as soon as another peer advertises it,
  including when the advertisement arrives after the `Choke`; when the choking
  peer is the only source, its partial data is kept until it unchokes or the
  stall timeout elapses. Idle peer tasks wake when work is released or a peer
  advertises new availability. The client also has rarest-first block
  scheduling, SHA-1 piece verification,
  resume files, disk-failure handling, rate limits, and the seed-ratio target.
  Tracker peers are converted to
  `SocketAddr` so IPv6 addresses are bracketed correctly.
- **Peer exchange (BEP-11).** The leecher advertises `ut_pex` in its BEP-10
  handshake, learns the peer's `ut_pex` id, and exchanges compact IPv4/IPv6
  address lists. Every added address passes the tracker target policy, is
  deduplicated in a bounded known-peer set, and is offered to the peer
  supervisor, which runs up to 200 peer tasks and queues the rest. PEX is
  disabled for private torrents. `dropped` lists are parsed but not applied,
  and PEX-discovered peers are not merged into the session's tracker snapshot.
- **Daemon**: RPC add/list/pause/resume/remove/force-remove/settings, and an
  opt-in inbound seeder (`--torrent-listen`, default off) that re-hashes pieces
  before serving them and serves the exact raw BEP-9 info dict when the
  original `.torrent` sidecar is registered. The seeder advertises torrents
  through HTTP trackers. Where DHT is enabled for a public torrent, the
  seeder sends `announce_peer` with the TCP port and no `implied_port`.
  The engine can use `get_peers` if trackers return no peers. Public testnet
  disables DHT.
- **Session and settings persistence**: the RPC daemon and desktop write
  `<data-dir>/torrents.json` with the source, wallet address, per-session
  download directory, paused state, creation time, rate limits, seed ratio,
  and the desktop seeding intent. A restart rebuilds the sessions; `.torrent`
  sources are stored as sidecars under `<data-dir>/torrents/`. A magnet that
  fetches BEP-9 metadata writes the raw info dict as a `.torrent` sidecar and
  switches its persisted source to that file, so a restart does not re-fetch
  it. Sessions loaded while the wallet is locked stay `Paused` and resume
  automatically on unlock.
- **Existing data adoption is automatic**: before the engine starts it verifies
  every piece of an existing complete download and writes both the ownership
  marker and the engine's `<info-hash>.vtorrent` resume bitfield. A verified
  torrent seeds immediately instead of restarting from zero. For a directory
  that already carries this torrent's ownership marker, an incomplete download
  is re-verified and the good pieces are written to the resume bitfield. The
  same `vtorrent-adopt-torrent` CLI is bundled in the desktop resources and
  exposed through **Torrent Tools → Adopt existing data**. The panel adds the
  adopted torrent to the session list and starts seeding in the same action.
  For unowned legacy partial data, the panel's optional source directory runs
  the explicit `--partial` migration: verified pieces are copied into a fresh
  managed directory, the target is never overwritten, and the remainder
  downloads normally. The add path also adopts unowned partial data
  automatically when every existing piece verifies and a multi-file root has
  no foreign files. A headless daemon can do the same through
  `POST /api/v1/torrent/adopt` with a local `.torrent` path and download
  directory.
- **Private torrents stay off the public DHT.** BEP-27 torrents are announced to
  their trackers and discovered from their tracker peers only. The engine and
  the inbound seeder skip the DHT fallback and `announce_peer` for them.
- **Disk-space precheck.** After metadata is available and resume pieces are
  verified, the engine requires the remaining bytes plus 64 MiB of free space.
  A download that cannot fit is marked `Error` with the required and available
  sizes before any peer transfer starts.
- **Force recheck.** `POST /api/v1/torrent/:id/recheck` and the desktop refresh
  button re-hash a paused, stopped, or errored session, rebuild its resume
  bitfield, and update the session's downloaded bytes. The session stays paused
  so the user can resume it.
- **File selection and priorities.** A paused session can set each file to Skip,
  Low, Normal, or High through `POST /api/v1/torrent/:id/files` and the desktop
  file panel. The scheduler requests only pieces that overlap a selected file,
  prefers High, then Normal, then Low, and uses rarest-first within a priority.
  Progress counts selected bytes. A piece shared with a skipped file is written
  in full, so a skipped file may contain partial data.
- **VTR holding gate.** Adding a torrent, or resuming an incomplete one, requires
  a confirmed VTR holding of `vtr_min_holding_sats`. The daemon defaults to
  100 VTR. The desktop defaults to 100 VTR on public testnet and mainnet,
  and zero on local regtest. The check counts
  spendable outputs, staking-address P2PKH or P2PQH outputs, and cold-stake
  scripts registered to this wallet. It does not count a P2CS output matched only
  by a staking address, so a staking service cannot qualify with delegated funds.
  Outputs must be at least `vtr_min_holding_age_secs` old. The daemon defaults
  to one hour. Desktop defaults are one hour on public testnet, 24 hours on
  mainnet and zero on local regtest. Pending mempool spends of
  qualifying outputs are subtracted. The engine rechecks before every retry and
  every 60 seconds while it runs, and pauses with the shortfall if the balance
  falls. A complete session can resume to seed. The daemon flags are
  `--vtr-min-holding-vtr` and `--vtr-min-holding-age-secs`; the desktop accepts
  `VTR_MIN_HOLDING_VTR` and `VTR_MIN_HOLDING_AGE_SECS`.
- **Discover.** The on-chain record is version 2 with a category byte and a
  reserved flags byte. Version 1 announcements remain readable and decode as
  `other`. The indexer derives the publisher from the first input's public key
  and stores it with the listing. The desktop Discover page supports search,
  category filters, newest/name/size sorting, publisher filtering, duplicate
  warnings, one-click add, tracker scrape availability, and locally saved
  favorites/watchlist filters (device-local, public info hashes only). Availability
  covers HTTP and HTTPS trackers; UDP trackers show unknown. The availability
  result is cached for one minute.
- **Download queue and per-torrent limits.** `AppState.max_active_downloads`
  (default 3) bounds concurrent engines. Waiting sessions use the `Waiting` state
  and a FIFO queue; the daemon and desktop run a supervisor that fills free slots
  every two seconds. Seeding does not hold a slot. Each session can override the
  global download and upload limits through
  `POST /api/v1/torrent/:id/limits`; zero inherits the global rate, and a live
  engine sees a change through its session limiter.
- **ETA and diagnostics.** The session response includes `eta_secs`, bounded peer
  addresses with ports, tracker URLs, the per-torrent limits, and the sequential
  download flag. The desktop shows the ETA and expands peer and tracker details.
- **Sequential download.** A paused, stopped, or errored session can switch from
  rarest-first to ascending piece order through
  `POST /api/v1/torrent/:id/sequential` or the desktop file panel. The engine
  snapshots the flag when it starts, so pause and resume to apply it.
- **Earnings summary and export.** The torrent page sums lifetime earned,
  pending, pending-owed, settled-earned, and settled-paid VTR across sessions,
  shows an average satoshi-per-GiB yield from uploaded bytes, and counts
  sessions that need attention. Export CSV includes per-session status,
  transfer bytes, earnings, pending and settled amounts, and failure text.
- **Automatic inbound port mapping.** The seeder requests a TCP mapping via
  UPnP. The settings show the external endpoint or the failure reason. The
  seeder updates HTTP trackers on the next scan after the port changes.
  Download attempts use the current port, including on retries. See
  [seeding instructions](torrent-seeding.md) for opt-out and manual forwarding.
  PCP and NAT-PMP are disabled. In isolated tests, `portmapper` 0.20.3
  changed the PCP nonce on renewal and attempted to remove a UDP mapping
  when releasing a TCP lease through NAT-PMP.
- **IPv6 DHT nodes.** The DHT lookup uses a dual-stack UDP socket, parses
  `nodes6` routing entries and 18-byte IPv6 peer values, advertises `n4`/`n6`
  in `want`, and normalizes IPv4-mapped sources for the socket. Hosts without
  IPv6 fall back to IPv4.
- **Dual-stack inbound seeding.** When the seeder is configured with an
  unspecified address, it binds a dual-stack IPv6 listener and accepts both
  native IPv6 and IPv4-mapped peers, falling back to IPv4 when the host has
  IPv6 disabled. IPv4-mapped sources are normalized before policies, account
  keys, and receipts, so they match the addresses the engine dials.
- **Shared settlement failure visibility.** The shared settlement worker
  records the last error, last attempt, and next retry on each active-network
  ledger debt. The torrent settings panel and RPC settings surface read the
  active ledger and expose `settlement_last_error`, `settlement_next_attempt_at`,
  `settlement_failed_debts`, `settlement_review_required`, and
  `settlement_ledger_unavailable`; per-session responses merge the matching
  ledger debt failure into the session view. Desktop and daemon paths use the
  same active-network ledger rules.
- **Move downloaded data.** A paused, stopped, or errored torrent can move to a
  per-session directory through `POST /api/v1/torrent/:id/move` or the desktop
  file panel. The disk helper checks the ownership marker, moves or copies the
  payload, verifies every piece at the destination, rolls back a same-filesystem
  rename on failure, and removes the source only after a verified copy. The
  source map and persisted state point at the new directory; the seeder is
  unregistered until the session is resumed.
- **Peer encryption (MSE/PE).** The peer wire supports Message Stream
  Encryption / Protocol Encryption: the fixed 768-bit MODE group, a 160-bit DH
  exponent, SHA-1 `req1`/`req2`/`req3` and `VC` verification, RC4 in each
  direction with the mandatory 1024-byte keystream discard, and the
  `crypto_provide`/`crypto_select` exchange. `--torrent-encryption` accepts
  `off`, `prefer` (default), or `require`; the desktop torrent settings panel
  saves the mode in `desktop-settings.json`, with `VTR_TORRENT_ENCRYPTION` as
  the fallback for a fresh profile. The RPC settings endpoint can change the
  mode for the current process. HTTP tracker announces add
  `supportcrypto=1` whenever encryption is enabled. `prefer` retries plaintext
  when an outbound MSE handshake fails; `require` refuses plaintext peers in
  both directions. Successful handshakes log the encryption status.
  RC4 is used for interoperability only; it is obfuscation against DPI and
  throttling, not strong confidentiality. The library default stays `off` so
  unit tests and callers that do not opt in are unchanged. qBittorrent 5.3.1
  only initiates MSE in its "Require encryption" mode; "Prefer encryption"
  accepts plaintext on outbound connections.
- **Daemon incentives**: signed bandwidth receipts (`ut_vtr`), a durable
  journal/ledger, periodic **on-chain VTR settlement** (every ~5 minutes, with
  a process budget and per-payment cap), and a removal guard while debt is
  outstanding.
- **Desktop**: add magnet or `.torrent`, list sessions/progress/speeds/peers,
  pause/resume, remove debt-free sessions, force-remove a debt-bearing session
  with passphrase/TOTP (explicit write-off), and edit download directory, rate
  limits, seed ratio, and settlement budget/cap. The Tauri session list uses
  the same `TorrentSessionResponse` as the RPC API, so files, peers, trackers,
  limits, ETA, and the sequential flag cannot drift between the desktop and
  headless surfaces. Inbound seeding is an explicit
  opt-in toggle, persisted across restarts. The desktop runs the same durable
  incentive journal/ledger/payment worker as the daemon, installs the removal
  guard, settles with the configured budget/cap, and flushes on stop/app exit.
- **Creator and tracker tools**: `tools/torrent-tools` provides
  `vtorrent-create-torrent`, `vtorrent-tracker`, and
  `vtorrent-adopt-torrent` with tests and a real 2-seeder/1-leecher swarm
  test. All three are bundled as desktop resources and resolved through the
  binaries directory.
- **Tracker hardening**: the standalone tracker supports optional labelled
  token auth (`?token=` or `X-Tracker-Token`) from `--token` and a
  `label:token` file, per-IP fixed-window rate limiting with
  `429`/`Retry-After`, bounded limiter state, `--trust-proxy` for a reverse
  proxy, and optional built-in TLS (`--tls-cert`/`--tls-key`). The token file
  gives each client its own identity so one token can be rotated without
  changing the others; `--token-rate-limit` adds a per-label budget, and
  `SIGHUP` reloads the TLS PEM files without dropping the swarm, and
  `--state-file`/`--persist-interval` snapshot swarms across restarts (stale
  peers are dropped using the snapshot timestamp).
- **On-chain catalog**: announcements are standard 1-sat OP_RETURN outputs
  (`VTRT` + version + type + info hash + size + category + flags + name length
  + name, max 80 bytes). An optional second output carries one tracker URL.
  The indexer joins it to the primary record. The RPC exposes
  `GET /api/v1/torrent/catalog` and `POST /api/v1/torrent/catalog/announce`;
  the daemon/desktop index new blocks into `torrent-catalog.json`, roll back
  entries on reorg, and the desktop Torrent Tools page lists entries, adds them
  as magnet links (with the tracker when present), and lets you choose a
  complete public seed. A fresh index scans the last 50,000 blocks by default,
  configurable up to 1,000,000. Each wallet has a five-minute cooldown for
  admitted listings; failed mempool admission releases the reservation.
  The index keeps a bounded undo history of replaced and evicted rows, up to
  the configured entry limit. On restart a cursor whose block hash no longer
  matches the chain triggers a fresh scan within the configured history window.
  Older rows outside those bounds may require a wider rescan.
  Before signing, review the name, full info hash, size, category and tracker.
  The listing permanently links these details to the publishing wallet.
  Both desktop and HTTP check that the full torrent is a live registered public
  seed below the seed-ratio limit, with a matching reviewed session and tracker
  selection. A partial selection at 100% does not qualify. Only the first
  eligible plain public HTTP(S) tracker whose host resolves publicly among the first eight is published;
  otherwise the listing is trackerless and warns before approval.
  If the wallet locks or the active key changes before signing, the desktop
  clears the selection and credentials while keeping the last submitted
  transaction ID and fee visible. Unlock the correct wallet, select the torrent
  and review the listing again. The form never retries automatically. Admission
  and relay status are reported separately from mined confirmation.

## Limits and not-wired behavior

- The catalog includes the first plain tracker endpoint that fits in 74 bytes.
  It skips credentials, queries, fragments and paths other than `/` or
  `/announce`. A bare host with an optional port also qualifies. Check the
  hostname for private details. Without an eligible tracker, the desktop warns
  before publishing. Downloaders may find no peers on public testnet because
  DHT is disabled there. Existing typed listings remain readable. The indexer
  skips the older untyped layout.
  For this profile, publish a plain eligible tracker when a new downloader
  needs a first peer. A listing with a stripped token URL cannot supply one
  by itself. Discover warns before adding a trackerless listing. Supply a
  trusted tracker, choose **Add without tracker**, or cancel. If a listed
  tracker has stopped working, choose **Use another tracker** before adding.
  The replacement must be a plain public HTTP(S) URL with no credentials,
  query or fragment and only the root or `/announce` path. Validation checks
  addresses, not tracker availability. The tracker sees the torrent hash and
  connection address. The client saves the URL with the download. Discover
  leaves the listing and copied magnet unchanged. Peer exchange needs an
  existing connection.
- Version 2 announcements reserve two bytes for category and flags, leaving 43
  bytes for the name. Version 1 records still show, with category `other` and an
  unknown publisher.
- Availability is a best-effort tracker scrape. UDP trackers, token-gated
  trackers, and trackers without scrape return unknown.
- The catalog is announcement-only: there is no moderation, reputation, or
  on-chain registry of files beyond the OP_RETURN record. A fresh data
  directory scans only the configured history (50,000 blocks by default).
- A file selection requires the session to be paused, stopped, or in Error.
  Changing priorities while a transfer runs is rejected so the scan cannot race
  a piece write. Resume applies the new selection.
- A piece shared by a selected and a skipped file is downloaded and written in
  full. The skipped file can therefore contain partial data, but it is never
  counted as complete.
- The queue starts waiting sessions in FIFO order as slots free. Sequential
  download follows the same pause-before-change rule as file selection.
- The download manager does not preallocate files or use sparse-file maps.
- The holding balance subtracts pending mempool spends but does not subtract
  funds reserved for an open swap order or owed as incentive debt yet.
- A download whose seeder is not yet serving retries with jittered backoff and
  resets its budget on progress; after ten stalled attempts the session stops
  with the byte count in its error. A session in a retry backoff is `Queued`
  and can be paused.
- The leecher announces the node's torrent listen port, and the tracker omits
  the requester's own endpoint. A node that also runs the inbound seeder does
  not dial itself. The peer task also drops a connection whose handshake echoes
  our own peer id, which covers stale tracker entries and PEX self-addresses.
- PEX accepts `added`/`added6` but ignores `dropped` lists. PEX-discovered peers
  are not added to the session's tracker snapshot, so the per-session peer list
  shows tracker/DHT peers only.
- After the last piece, the engine gives final receipts a short grace and then
  closes its download connections, so the session reaches `Seeding` about a
  minute after completion.
- The seeder can serve BEP-9 metadata only when the raw info dict was
  registered from the `.torrent` sidecar; a session that lost its sidecar
  serves pieces but not metadata.
- Single-file torrents use the standard `<download-dir>/<name>` layout with a
  per-info-hash `.vtorrent-torrent-<hash>` marker. Single-file partial
  migration is supported for both the standard and old `name/name` source
  layouts. Automatic unowned adoption refuses a multi-file root containing
  any foreign file; use the guided `--partial` migration there.
- The 64 MiB shared assembly budget bounds retained accepted block payload;
  full-piece capacity is committed when a piece starts so saturation cannot
  strand active pieces. Completion now verifies and writes directly from the
  charged block buffers instead of cloning full pieces and file segments. A
  synthetic 17-peer, 68 MiB saturation run measured roughly 71 MiB peak RSS
  above baseline with about 74 MiB/s throughput and capacity recovery in under
  a second.
- Native file dialogs cover the creator source/output and adoption paths; the
  add-torrent flow still uses the existing text/magnet inputs.
- Automatic adoption adds and seeds the session; if the wallet is locked the
  data is still adopted and the UI says to unlock and add it from the list.
- Tracker TLS is built in, but certificate issuance and renewal are the
  operator's job; the tracker reads the PEM files once at startup. Query-string
  tokens can still leak into access logs, so prefer the header.
- A hard kill (`SIGKILL`) of the app can leave the loopback tracker child
  running. The desktop sweeps a stale `tracker.pid` on Linux and macOS and uses
  `tasklist`/`taskkill` on Windows. An app-instance PID guard stops a second UI
  instance from reaping the first instance's tracker.
- Settlement budget/cap and seeding intent are persisted in the desktop
  settings file. The desktop polls the tracker and restarts an unexpectedly
  exited child up to three times in ten minutes; after that it stays stopped
  until the user starts it again, so a broken binary cannot loop forever.
- The seeder scans for completed registrations every 5 seconds; a leecher
  added in that window retries with backoff (six attempts) rather than
  stopping. Both were validated on the soak fleet.

## Validation

- `cargo test -p vtorrent-torrent` — the torrent suite, including disk/resume,
  scheduler, peer-wire, tracker, DHT, seeder, and incentive tests. After the
  private-isolation, disk-space, recheck, file-selection, holding, scrape, queue,
  limit, MSE/PE, IPv6 peer, PEX, sequential, move, port-mapping, dual-stack
  seeder, IPv6 DHT, choke handoff, work-wakeup, availability-cache,
  selection-lookup, sparse-peer selection, per-block assembly-budget, capacity
  saturation, pipelined-rejection, marker-concurrency, and streaming
  verification/block-write changes: **289 library tests and 8 integration
  tests**, all passing. Scheduler and engine-accounting tests cover immediate
  and later-advertiser partial-piece handoff, unchoke preservation,
  stalled-owner reclamation, work-version wakeups, availability-count
  synchronization, the owned-piece selection mirror, sparse-peer bit iteration,
  assembly-budget conservation and saturation recovery, rejected-block credit
  exclusion, concurrent marker waiting, out-of-order verification, and
  multi-file block writes.
- `cargo test --offline --locked --workspace --all-features --no-fail-fast`
  on the combined local stack:
  **2,724 passed, 0 failed, 15 ignored across 80 targets** at `59af680e`.
- Ten [historical fee](fee-market-design.md#fee-estimates) tests cover deadlines,
  fallback, sync, expiry, CPFP, restart, and RPC reporting. The HTTP test uses
  21 signed payments across three heights and checks that the recommended
  rate stays unchanged. The compiled daemon restarts with empty history.
  Node tests restore completed and pending samples.
- Ten [maintenance reindex](reindex-rescan-design.md#run-a-maintenance-session)
  tests cover store ownership, atomic replay, authentication, isolated startup,
  progress, concurrent submissions, panic handling, and shutdown. The loopback
  test disconnects after acceptance. The wallet check verifies unchanged bytes.
- Seven [offline checkpoint](reindex-rescan-design.md) tests cover governance
  continuation, history and snapshot corruption, full rebuild parity with a
  signed spend, and recovery after an aborted checkpoint replacement. Two of
  the seven run the compiled CLI against temporary databases, including
  missing and locked stores. The fixtures do not exercise a reward that
  depends on a changed rate or a legitimate nonempty legacy claim table.
- Thirteen wallet CPFP RPC tests cover exact fees, additional keys, authentication,
  expiry, replay, competing spends, parent confirmation, the signed fee ceiling,
  high-rate parent eligibility, admission rejection and relay queue failure.
  They also check opt-in, selection changes, fee gaps and a 546-sat return.
  Four of the 13 cover eligibility polling. They limit how many entries the
  search visits, check the two-input fee ceiling, and verify that the next
  lookup reflects competing spends and vote locks. The
  [desktop benchmark](cpfp-eligibility-benchmark.md) measures the Rust helper
  alone and the Tauri command including JSON serialization.
- The CLI parser requires an exact fee and rejects credential flags. The compiled
  CLI tests use a loopback server. The portable preview test checks the extra
  outpoint and total. On Linux, a private terminal test checks that the CLI
  hides credential input and sends one confirmation request per invocation.
  For both relay outcomes, it verifies the receipt's inputs, fee, return address
  and amount, child ID, signed size, combined rate, and relay status.
- The 17 node CPFP policy tests cover signed admission, package priority and block order,
  atomic replacement, capacity limits, expiry, confirmation, restart, and
  reorg recovery with competing payments and a raised fee floor. With either
  input order, mixed children reload from `mempool.json` even when the file
  lists the child first with incorrect fees. Tests check recomputed fees and
  both input reservations. They also confirm the parent alone, roll back its
  block, then mine the pair together and check that the reservations clear.
  Activity reports the child fee as a net debit before and after parent confirmation.
- The desktop CPFP regtest covers non-default key selection, HTTP quote
  separation, wallet reopening, node identity changes, rejection of a stale
  parent, and revocation after TOTP verification while admission waits.
  Nine UI tests cover selection, edits, expiry, delayed responses, mixed funding,
  fee gaps, receipt acknowledgment and fresh previews after errors. Chromium
  checks at 375, 768, and 1440 pixels used synthetic wallet and IPC responses.
  They verified the immediate lookup, the 15-second refresh, suppression of
  overlapping checks, recovery after a failed check, and keyboard confirmation.
- Wallet rescan tests cover confirmation, unlock, sync and concurrency checks,
  range bounds, replacement of the pinned tip, and a spend of an earlier output.
  The CLI test checks height parsing and rejects a passphrase argument.
- RPC multi-address hot wallet v5: encrypted `extra_keys`, authenticated
  address import/remove endpoints, multi-key balance/address listing/send/
  consolidation/cold-stake/staking/history, watch-only cleanup, and
  lock/unlock secret-lifecycle tests.
- RPC multi-key identity parity: shared V/Q key resolution across DEX, swaps/
  claims/refunds/reconciliation/auto-claim, governance and message-signing
  optional address selection, torrent add/receipt signing/incentive payments/
  catalog publication, and chat address proofs; recovery records restore for
  every unlocked key with cross-key duplicate conflict rejection.
- RPC hot-wallet v6 and per-key chat identity: `extra_keys` store per-network
  encrypted `chat_secrets`, v1-v5 payloads upgrade on authenticated writes,
  `/api/v1/chat/identity` selects an owned primary/additional V address
  (lock/expiry/removal clears selection), and chat host/worker resolve the
  selected identity's profile for status, enable/disable, orphan detection and
  profile snapshot rebuilds.
- `.vtr` name service: local source-aware OP_RETURN registry/resolver with
  canonical lowercase-ASCII names, reserved list, 144-block freshness warning,
  input-from-owner registration/update proof, fail-closed pruned-history
  handling, cached incremental scanning, `/api/v1/names` resolve/register/update
  endpoints, `.vtr` contact storage, and `.vtr` resolution in RPC preview/send
  and desktop `quote_vtr`/`send_vtr`; desktop Settings name panel supports
  list/resolve/register/update with an on-chain privacy warning.
- RPC multi-address hardening: persisted staking-intent removal guard,
  public-only address listing metadata, multi-key preview with exact P2PQH input
  sizing/Q-recipient change/staking-reserve mirroring, default all-key UTXO and
  stake-health aggregation, and uncompressed WIF rejection.
- Fresh-address consolidation and proposal policy: `Wallet::fresh_receive_address`
  (next HD receive address when HD is enabled, otherwise a new random key),
  authenticated RPC fresh-address quote persisting a v5 extra key and cleaning
  matching watch-only entries, confirm bound to the quoted destination, and a
  local `consolidation-policy.json` sidecar (`0600`, atomic, validated defaults
  with disabled fallback) exposed through GET/POST policy routes and desktop
  commands; the UI shows a threshold proposal banner and fee-cap warning and
  never auto-sends.
- Consolidation preview hardening: failed fresh previews no longer persist an
  RPC extra key or desktop HD/random key; RPC request `Debug` redacts passphrase
  and OTP; desktop policy inputs clamp to integer backend bounds; tests cover
  auth/TOTP rejection, watch-only cleanup, sidecar private mode/temp cleanup,
  and desktop stopped-node/no-dust/HD-index failures.
- Wallet scan optimization: main-chain output-script activity index maintained
  across reorgs/rollbacks (pruned-body safe) plus lazy gap-batch HD/xpub
  derivation; tests cover pruned-history discovery and reorg index updates.
- RPC hot-wallet v4 watch-only parity: protected watch-only address/xpub
  add/remove/list/scan/generate endpoints, encrypted public-only v4 payload
  with v1-v3 migration, separate `watch_only` balance/address flags, locked
  public visibility after unlock/import, and no-spend isolation tests (no RPC
  mnemonic import).
- Transmission 4.1.5 interop: **PASS in both directions** on 2026-12-14, with
  MSE/PE active. vTorrent downloaded an 8 MiB torrent from Transmission
  (`encrypted=true`) and seeded the same payload back to Transmission using its
  default `preferred` encryption (`encrypted=true`). The download harness found
  and fixed a zero-length leecher bitfield; the seed harness found the missing
  MSE support. See `docs/interop-2026-12-14-transmission.md`. On 2026-12-22 a
  follow-up download with the engine waiting for remote `Unchoke` completed in
  a 60-second script run including Transmission startup and seeding setup, rather
  than waiting out the 90-second block lease timeout.
- qBittorrent 5.3.1 (libtorrent 2.1.3) interop: **PASS in both directions** with
  MSE/PE. `scripts/interop-qbittorrent.sh` sets qBittorrent to Require
  encryption for the reverse direction and asserts `encrypted=true` in both
  directions. See `docs/interop-2026-12-15-qbittorrent.md`.
- MSE/PE: DH agreement, RC4 discard, full initiator/receiver round-trip,
  encrypted `PeerConnection` round-trip, `prefer` plaintext fallback, and
  `require`/`off` rejection are covered by unit tests. The tracker URL builder
  advertises `supportcrypto=1` only when encryption is enabled. The desktop
  settings panel persists the mode without dropping the settlement keys, and
  the RPC setter rejects an unknown mode.
- IPv6 tracker peers: compact `peers6` records are merged with IPv4 peers, and
  the engine builds `SocketAddr` values so IPv6 peers connect instead of
  failing on an ambiguous `ip:port` string. The desktop brackets IPv6 addresses
  in the peer diagnostics.
- Sequential download: the scheduler test proves ascending piece selection, the
  RPC test proves a running session must be paused and that a rejected change
  leaves the mode intact, and the desktop checkbox is covered by a component
  test.
- Move downloaded data: tests cover single-file and multi-file layouts, the
  forced copy path, ownership refusal, existing-destination refusal, SHA-1
  rollback on a corrupt payload, and the RPC source-map update.
- Port mapping: a loopback HTTP tracker checks port assignment, reassignment
  and loss. Tests also cover manual forwarding and listener shutdown. An
  isolated UPnP gateway verified the desktop's tracker port and lease removal.
  A consumer router and an independent external peer still need a field test.
- PEX: `ut_pex` negotiation with Transmission 4.1.5
  (`peer_pex_id=Some(1)`), inbound PEX parsing, and a two-seeder vTorrent
  swarm. Unit tests cover IPv4/IPv6 encode/decode, flags, zero ports, and
  malformed payloads. A peer learned solely through PEX is not part of the
  automated gate yet.
- `cargo test -p vtorrent-rpc --lib handlers::torrent` — **43 tests**, including
  the access gate, recheck, file-priority, queue, limit, catalog, and encryption
  settings paths.
- `cargo test -p vtorrent-tauri --lib commands::torrent` — **36 tests**.
- Frontend: **405 tests across 55 files**, including the earnings summary/CSV helper, period
  statement panel, Activity full-history exports, browser/desktop private save
  flow, Discover local favorites/watchlist persistence and filters, watch-only
  balance separation/management and selector filtering, watch-only xpub
  import/scan/generate/remove and HD xpub export controls, HD wallet
  enable/restore/address-generation controls, stake-health UTXO table and
  quote-bound dust-consolidation flow, payment URI prefill with shared-parser
  race/error handling, settlement-failure notice, port-mapping notices and
  preference, sequential toggle, move action, SelectField reset/viewport
  placement/live repositioning, and the full desktop session shape.
- **Isolated host integration**: the non-default `discovery-lab` feature
  adds `POST /api/v1/torrent/discovery` (API key required) and the Tauri
  `torrent_discovery` command. Only an enrolled Rust fixture can enable
  traffic. Ordinary startup has no fixture, even with all features built.
  Run `scripts/test-torrent-discovery.sh --hosts` for concurrent trackerless
  transfers or `--fallback` for the separate local HTTP tracker case. Run
  `scripts/test-torrent-hosts.sh` for the daemon and desktop adapters.
  The three nodes share the in-process regression fixture. Authenticated
  frames cross UDP sockets and file transfers use TCP on the namespace's
  loopback interface. These tests cover neither public negotiation nor NAT.
  The [design](superpowers/specs/2026-12-31-opt-in-torrent-discovery-design.md)
  describes the disclosure, consent, bandwidth and recovery boundaries.
- **Installed desktop discovery acceptance**: the non-default
  `e2e-discovery-fixture` feature lets a packaged Linux desktop binary attach
  the existing namespace fixture to the live node for `tauri-driver` and
  WebKitWebDriver journeys. `scripts/desktop-discovery-e2e.sh` builds and
  verifies a `.deb`, extracts it into a private directory and runs inside a
  loopback-only namespace. It requires an owner-only fixture config, no
  default route and no bootstrap or DHT traffic. The receiver journey creates
  a wallet, enables opt-in discovery and inbound seeding, waits for verified
  metadata, and pauses a throttled download after one verified 16,384-byte
  piece, before the first receipt. It checks ownership and the piece contents,
  reopens the same profile, checks the restored chain height and partial file,
  and retries with fresh evidence. The receiver verifies the complete file and
  starts seeding. The proof checks that the new upload and signed receipt cover
  the remaining 507,904 bytes and that the ledger records 23,651 base units. The
  publisher journey uses the packaged UI to announce a trackerless public seed,
  enable sharing and per-seed consent, serve a synthetic receiver and verify
  exact bytes and reseeding. Additional packaged resilience journeys cover
  per-seed withdrawal cancelling a pending round, missing/replaced/expired
  evidence failing closed without lookup, same-session local tracker fallback
  from an isolated partial copy with payload bytes served by the fixture seed,
  1/8/32 KiB/s discovery settings capped by lower finite torrent limits, one-slot
  queueing across wallet lock and restart, and hard-kill recovery to the same
  paused Discover session, preserved partial file and no automatic overlay retry.
  Ordinary builds never enable the fixture. The
  [acceptance design](superpowers/specs/2026-12-31-installed-discovery-acceptance-design.md)
  and [resilience design](superpowers/specs/2026-12-31-desktop-discovery-resilience-design.md)
  describe the boundaries.
- **Coordinator-free multi-desktop discovery proof**:
  `scripts/desktop-discovery-multiprocess.sh` builds one packaged Linux
  desktop `.deb` and runs three packaged desktop processes in a loopback-only
  namespace: publisher, mutual neighbor and receiver. There is no coordinator
  binary, socket or remote eligibility API. Each desktop has its own HOME/XDG
  profile, wallet, node key, chain, catalog, torrent queue, UI, overlay UDP
  socket, private agent socket and fixture discovery runtime. Peers are
  mutually enrolled from owner-only fixture files and accept discovery frames
  only on authenticated live overlay generations. A launcher-owned Python
  driver performs fixture setup, block mining and sync, observation, settlement
  retries and proof assertions; it never sends discovery frames, enrolls
  peers, approves consent or inserts evidence. UI specs use their own app
  status and driver markers, never a combined Rust status.

  The default journey proves one-hop metadata distribution
  publisher-to-neighbor-to-receiver, verified exact metadata, explicit
  Discover Add, direct UDP challenge confirmation and per-dial rechecks with
  fresh dial identifiers echoed by Allow, link-generation pinning through
  confirmation, and rejection of replayed rechecks or Allows.
  Direct TCP transfer follows with exact bytes, ownership markers without hard links,
  reseeding, and one 24,414-base-unit settlement with six confirmations and
  matching ledger. It also checks two further settlement retry requests, queue
  drains, account and mempool stability through another worker interval,
  persisted state after shutdown, per-app monotonic atomic Rust status
  sequences with stable terminal content, three distinct PIDs, executable
  paths, profiles, wallets, node IDs and UDP endpoints, and no coordinator
  process or socket. Each surviving app writes a final snapshot on request
  before UI teardown. This ends status updates only. The driver compares it
  with live state and checks that shutdown leaves the bytes unchanged. Before
  emergency cleanup the driver requires every app process to exit and every
  fixture UDP and publisher TCP endpoint to be bindable again; wallet lock
  releases the receiver agent socket and overlay UDP port while the app remains
  open. For a killed app, the last atomic record is final once its process exits.
  The withdrawal stage proves that stopping sharing while
  a metadata round is paused cancels the publisher round before any frame,
  leaves no receiver evidence or session, opens tracker review on Add, and
  produces no TCP attempt or payment.

  `scripts/desktop-discovery-multiprocess.sh --resilience` runs six cases.
  An optional argument selects `consent`, `publisher`, `receiver`, `lock`,
  `neighbor`, or `neighbor-transfer`. The launcher uses a private PID
  namespace and counts TCP SYNs to the publisher port through namespace-local
  AF_PACKET observations, rejecting dropped observations or unexpected ports.
  The `consent` case withdraws sharing before forwarding, just before the
  publisher sends its candidate, after the candidate reply, after direct
  confirmation, before fallback and before payload. The before-forwarding case
  stays withdrawn until the lookup fails, then re-shares for the next explicit
  retry. Later cases withdraw and re-share before release so the old activation
  is denied. The cumulative dial-check and SYN checkpoints are 1/0, 3/1 and
  6/3; withdrawal during an established payload connection permits that
  connection to finish and settle once. The proof also covers the remote
  withdrawal limit: the neighbor can forward a request under its own opt-in,
  but the withdrawn publisher withholds candidate, confirmation and allow.

  `publisher`, `receiver` and `lock` interrupt after one verified
  16,384-byte piece before a signed receipt and recover by reopening the same
  three profiles with fresh processes. Recovery checks matching three-block
  tips, replays heights 1 to 3, verifies the original publisher file, restores
  one paused Discover download after requiring all three apps to retain the
  original height-three tip, requires fresh opt-ins and explicit retry,
  refetches metadata over BEP-9 and serves 507,904 more bytes for one payment
  of 23,651 base units and six confirmations. The consent retry also requires
  fresh metadata after the payload-denial dial. Expired metadata assemblies
  retire their round, metadata forwarding has its own task set, invalid and
  oversized frames consume their rate bucket and byte accounting, enrollment
  reconciles the authenticated generation under the peer lock, and agent
  shutdown drains admitted mutations while cancelling idle readers. A hard-killed receiver retains
  a paused magnet and no `.vtorrent` piece checkpoint. The engine writes
  verified `.torrent` metadata before payload transfer and fetches it again
  on retry. `neighbor` kills the neighbor
  before Add, proves the lookup fails closed with no candidate or TCP attempt,
  then recovers with fresh opt-ins and completes a fresh transfer for 24,414
  base units. `neighbor-transfer` kills the neighbor after the first verified
  piece during an established direct transfer and proves the direct transfer
  finishes without interruption for one 24,414-base-unit payment.

  After each completed transfer, the driver requests settlement twice more,
  waits for the retry queue to empty, checks account and mempool stability
  through another worker interval, and verifies the ledger and payment intents
  after shutdown. The worker has no per-request completion signal.

  These [coordinator-free cases](superpowers/specs/2027-01-01-coordinator-free-discovery-design.md)
  use explicit fixture enrollment and private Unix sockets on Linux. They
  exclude crashes during payment submission, production peer negotiation, NAT
  traversal, public testnet discovery, and installed clients on other
  operating systems. The previous trusted-coordinator proof remains preserved
  in the published `test/multiprocess-discovery-resilience` branch and its
  sealed evidence.
- **Public metadata experiment**: `scripts/test-torrent-discovery.sh --batches`
  runs the [batch design](superpowers/specs/2026-12-31-public-metadata-batches-design.md)
  in an isolated Linux namespace. A consenting seed sends two public `info`
  dictionaries on simulated minute ticks. The neighbor and downloader each
  check the exact bytes against their own catalog and chain. A missing entry
  causes no listing request. Publishers disclose file paths and piece hashes
  to recipients. Opting out stops local participation but cannot recall
  distributed metadata. The lab covers a fixed testnet topology, a strict
  subset of v1 torrents and an in-memory cache. Default desktop and daemon
  discovery remain unchanged.
- **Mutual neighbor experiment**: `scripts/test-torrent-discovery.sh --introduction`
  runs a Linux-only test with three authenticated overlay identities. The
  downloader and seed initially know only their mutual neighbor. The neighbor
  learns the requested catalog transaction and forwards it once. The seed
  confirms its torrent port over a new direct overlay link. The downloader
  then requests metadata and file bytes over TCP. No torrent bytes pass through
  the neighbor.
  The fixture checks the original public torrent independently and restricts
  dialing to prebound test sockets. Neither safeguard has a public equivalent
  here. The experiment does not enable overlay torrent discovery in the
  desktop or daemon, prove NAT traversal, or change the need for a first peer
  on public testnet. See the [design](superpowers/specs/2026-12-30-overlay-mutual-introduction-design.md).
- [Two-client discovery test](../scripts/test-torrent-discovery.sh): on Linux,
  run `scripts/test-torrent-discovery.sh` with `iproute2`, `unshare`, user
  namespaces, cached Cargo dependencies and a root `Cargo.lock` matching
  `release/Cargo.lock`. The script gives a disposable network namespace only
  loopback, with a literal tracker address assigned to it. Public endpoint
  validation stays on. The ignored test runs alone because DHT settings are
  process-wide.
  - Two RPC clients in one process use distinct synthetic wallets, data
    directories and chains. A registers verified data, reviews the tracker and
    signs a listing. The fixture passes blocks directly to B and invokes the
    catalog indexer. B reads the listing with zero balance and constructs a
    magnet from the returned fields.
  - With a one-hour minimum age and old fixture blocks, the test compares
    torrent admission and chat eligibility at 0, 99.99, 100 and 100.01 VTR.
    The token-only tracker stays out of the signed listing and the magnet.
    Even above the threshold, the resulting session cannot find a first peer.
  - With a plain tracker at exactly 100 VTR, B receives part of a 512 KiB
    file. A stops serving and the tracker returns HTTP 503 on retry. Once
    both return, the same session must finish, match the original bytes and
    register for seeding. The incentive worker submits one payment to a
    local channel. The fixture checks the recipient, the amount, pending
    status at five confirmations, settlement at six and one budget charge.
    The trackerless case must incur no charge.
  - This exercises in-process HTTP routes and real TCP transfers. It does
    not drive the Discover UI, relay blocks over P2P, test an installed
    client, or establish that trackerless downloads work on public testnet.
- `cargo test -p vtorrent-torrent --test live_swarm` — a real seeder listener, a
  local HTTP tracker, and the real engine over TCP. A 50,000-byte torrent is
  downloaded, SHA-verified, written to disk, and the session reaches `Seeding`
  after the 35-second final-receipt grace. The download tests disable DHT.
  See the [December 30 audit](torrent-testnet-audit-2026-12-30.md) for the
  trackerless comparison and the limits of DHT coverage.
- Session persistence: RPC unit tests round-trip a paused session, settings,
  and the source map; a live debug daemon added a 4 MiB torrent, auto-adopted
  the existing payload, seeded at 100%, restarted with the wallet locked
  (`Paused`), and resumed to `Seeding` on unlock.
- On-chain catalog: RPC unit tests cover the codec, script parsing, indexing,
  and reorg rollback. A live debug daemon announced a 4 MiB torrent
  (`b69545d2…`), mined the transaction, returned the catalog entry at block 3,
  and restored the index after a restart.
- Desktop settlement and tools: **226 Tauri tests**, including the
  journal/ledger/intents/worker, period statement/export and private export
  file commands, stake-health, quote-bound dust-consolidation (including 2FA,
  minimum-output rejection, fresh-address persistence, and proposal policy
  commands), HD enable/restore/generate/scan, watch-only
  xpub import/scan/generate/remove and HD xpub export, wallet safety
  (node-stopped and BTC-state refusal guards), and payment-request persistence
  commands, startup reconciliation, the removal guard, the stop/app-exit
  flush, creator/tracker/adopt command validation, stale tracker cleanup, and
  persisted settlement limits.
- UI: **405 Vitest tests**, lint, TypeScript, and build clean (pre-existing Vite
  chunk warnings only), including the period statement, Activity export,
  Discover favorites/watchlist, watch-only settings/balance/count separation
  and xpub management, HD wallet setup/restore/generate/scan and xpub export,
  stake-health, proposal-policy banner/fee-warning and fresh-address controls,
  and quote-bound dust-consolidation panels, creator, adoption, tracker,
  catalog, SelectField and settings panels.
- Torrent tools: **38 tests** in `tools/torrent-tools`, including real HTTP
  tracker security tests, TLS and certificate reload, per-label rate limits,
  token validation, and the 2-seeder/1-leecher swarm.
- **Multi-peer soak workload:** node2 adopted a 4 MiB, 16-piece torrent
  (`b69545d2…`) and seeded at 100% without re-downloading. Node3 downloaded it
  through the local tracker and matched SHA-256 `e0178eda…`. Both stay
  registered while the fleet runs with `seed_torrent=1`.

## 2.0.1 candidates

- Catalog tracker URL/extra metadata, a bounded historical scan, and an
  explicit fee/spam policy.
- Cross-platform stale tracker reaping without the two-instance race.
- A compact historical index beyond the configurable 1,000,000-block/entry
  ceiling; the persisted catalog file is the archive up to that bound.
- Per-token tracker rate limits (labels are already isolated for auth).
