# Torrent implementation status — v2.0.0

This records what the torrent feature actually does, so the release does not
claim more than the shipped code.

## Working

- **Core client** (`vtorrent-torrent`): BEP-3 `.torrent` and magnet parsing,
  BEP-9 metadata fetch, HTTP and UDP tracker announces, DHT `get_peers`
  fallback, TCP peer wire, rarest-first block scheduling, SHA-1 piece
  verification, resume files, disk-failure handling, rate limits, and the
  seed-ratio target.
- **Daemon**: RPC add/list/pause/resume/remove/force-remove/settings, and an
  opt-in inbound seeder (`--torrent-listen`, default off) that re-hashes pieces
  before serving them. Registered torrents are advertised through trackers and
  the public DHT (`announce_peer`).
- **Daemon incentives**: signed bandwidth receipts (`ut_vtr`), a durable
  journal/ledger, periodic **on-chain VTR settlement** (every ~5 minutes, with
  a process budget and per-payment cap), and a removal guard while debt is
  outstanding.
- **Desktop**: add magnet or `.torrent`, list sessions/progress/speeds/peers,
  pause/resume, remove debt-free sessions, force-remove a debt-bearing session
  with passphrase/TOTP (explicit write-off), and edit download directory, rate
  limits, and seed ratio. Inbound seeding is an explicit opt-in toggle and
  reports how many torrents are served. The desktop runs the same durable
  incentive journal/ledger/payment worker as the daemon, installs the removal
  guard, settles with the configured budget/cap, and flushes on stop/app exit.
- **Creator and tracker tools**: `tools/torrent-tools` provides
  `vtorrent-create-torrent` (files/directories to a validated `.torrent`) and
  `vtorrent-tracker` (standalone HTTP announce/scrape tracker) with tests and a
  real 2-seeder/1-leecher swarm test. They are deliberately outside the
  workspace, so the daemon image and soak lock are untouched; CI runs them in a
  dedicated job. The desktop bundles both binaries and exposes them through
  **Torrent Tools → Create & Track**.
- **Existing data**: `vtorrent-adopt-torrent` verifies every piece and writes
  both the ownership marker and the engine's `<info-hash>.vtorrent` resume
  bitfield. Adoption now makes a verified complete torrent seed immediately
  instead of re-downloading it. The CLI is built from `vtorrent-torrent` and is
  not yet bundled with the desktop or daemon image, and the add path does not
  auto-adopt; that wiring is a 2.0.1 item.

## Not wired in the desktop

- On-chain discovery/catalog and the on-chain torrent registry are not
  implemented; DHT is peer discovery only.
- Existing data is adopted through the operator CLI, not automatically on add.
- Tracker hardening (TLS, access control, per-IP rate limiting) is required
  before exposing it beyond localhost.
- A hard kill (`SIGKILL`) of the desktop can leave the loopback tracker child
  running; normal exit and the Stop button kill it.

## Validation

- `cargo test -p vtorrent-torrent` — 160 tests, including disk/resume,
  scheduler, peer-wire, tracker, DHT, seeder, and incentive tests. The adoption
  tests assert that the resume bitfield marks every adopted piece and that the
  engine can load it.
- `cargo test -p vtorrent-torrent --test live_swarm` — a real seeder listener, a
  local HTTP tracker, and the real engine over TCP. A 50,000-byte torrent is
  downloaded, SHA-verified, written to disk, and the session reaches `Seeding`
  after the 35-second final-receipt grace. The seeder also exercises the DHT
  announce path.
- Pause/resume: the RPC handler test verifies `Paused` plus engine-token
  cancellation; resume restarts the engine from the persisted bitfield.
- UI: add, pause/resume, `.torrent`, force-remove, seeding settings, creator,
  tracker, and settlement budget/cap are covered by Vitest and the desktop
  WebDriver journey.
- Desktop settlement: `cargo test -p vtorrent-tauri` (**129 tests**) covers the
  journal/ledger/intents/worker, startup reconciliation, the removal guard,
  the stop/app-exit flush, and the creator/tracker command validation and
  lifecycle.
- Torrent tools: `cargo test` in `tools/torrent-tools` (**21 tests**),
  including a real 2-seeder/1-leecher swarm through the new tracker.
- **Multi-peer soak workload:** node2 adopted a 4 MiB, 16-piece torrent
  (`b69545d2…`) and reached `Seeding` at 100% in about 60 seconds without
  re-downloading. Node3 joined with no data, downloaded the torrent through
  the local tracker, and its file matches the source SHA-256
  (`e0178eda…`). Both nodes report `Seeding` at 100% while the 168-hour fleet
  runs with `seed_torrent=1`.
- The live swarm and tool-swarm tests remain the protocol-level coverage; the
  soak workload adds real two-node transfer and adoption evidence over the full
  window.

## 2.0.1 candidates

- On-chain discovery/catalog and the on-chain torrent registry.
- Bundle `vtorrent-adopt-torrent` and auto-adopt verified complete data on add
  (or expose it in the desktop).
- Tracker TLS/access control/per-IP rate limiting before non-local exposure.
- Native file picker and a persisted settlement budget/cap (the current
  budget/cap is session-scoped and applies on the next node start).
- Reap the loopback tracker child after an app `SIGKILL`.
