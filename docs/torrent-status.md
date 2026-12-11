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
  reports how many torrents are served. The desktop now runs the same durable
  incentive journal/ledger/payment worker as the daemon, installs the removal
  guard, settles with the daemon's budget/cap, and flushes on stop/app exit.
- **Creator and tracker tools**: `tools/torrent-tools` provides
  `vtorrent-create-torrent` (files/directories to a validated `.torrent`) and
  `vtorrent-tracker` (standalone HTTP announce/scrape tracker) with tests and a
  real 2-seeder/1-leecher swarm test. They are deliberately outside the
  workspace, so the daemon image and soak lock are untouched; CI runs them in a
  dedicated job.
- **Existing data**: `vtorrent-adopt-torrent` verifies and adopts complete or
  partial data.

## Not wired in the desktop

- On-chain discovery/catalog and the on-chain torrent registry are not
  implemented; DHT is peer discovery only.
- The creator/tracker are CLI tools; there is no Create page or tracker setup
  UI yet.
- Tracker hardening (TLS, access control, per-IP rate limiting) is required
  before exposing it beyond localhost.
- The desktop settlement budget/cap is fixed at the daemon defaults (10 VTR /
  1 VTR); there is no user setting yet.

## Validation

- `cargo test -p vtorrent-torrent` — 160 tests, including disk/resume,
  scheduler, peer-wire, tracker, DHT, seeder, and incentive tests.
- `cargo test -p vtorrent-torrent --test live_swarm` — a real seeder listener, a
  local HTTP tracker, and the real engine over TCP. A 50,000-byte torrent is
  downloaded, SHA-verified, written to disk, and the session reaches `Seeding`
  after the 35-second final-receipt grace. The seeder also exercises the DHT
  announce path.
- Pause/resume: the RPC handler test verifies `Paused` plus engine-token
  cancellation; resume restarts the engine from the persisted bitfield.
- UI: add, pause/resume, `.torrent`, force-remove, and seeding settings are
  covered by Vitest and the desktop WebDriver journey.
- Desktop settlement: `cargo test -p vtorrent-tauri` (114 tests) covers the
  journal/ledger/intents/worker, startup reconciliation, the removal guard,
  and the stop/app-exit flush. The first-day soak fleet also ran with the
  torrent listener enabled and zero failures.
- Torrent tools: `cargo test` in `tools/torrent-tools` (21 tests), including a
  real 2-seeder/1-leecher swarm through the new tracker.
- The final 168-hour soak fleet runs with **`seed_torrent=1`** (the inbound
  listener and seeder are enabled); the live swarm and 2-seeder tests exercise
  the engine and tracker/DHT discovery. A multi-peer torrent workload in the
  168-hour soak is a 2.0.1 item.

## 2.0.1 candidates

- On-chain discovery/catalog, Create page, and tracker setup UI.
- Tracker TLS/access control/per-IP rate limiting before non-local exposure.
- Desktop settlement budget/cap setting.
- A multi-peer torrent workload in the 168-hour soak.
