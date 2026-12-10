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
  reports how many torrents are served.
- **Existing data**: `vtorrent-adopt-torrent` verifies and adopts complete or
  partial data.

## Not wired in the desktop

- The desktop does not run the daemon's incentive ledger/payment worker. Its
  own download debts cannot settle from the app; force-remove is the explicit
  write-off safety valve. Seeding income arrives from peers on-chain.
- Discovery/catalog, torrent creation, and a tracker server are DRAFT design
  documents, not shipped code.
- The on-chain torrent registry is not implemented; DHT is peer discovery only.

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
- The final 168-hour soak fleet runs with **`seed_torrent=1`** (the inbound
  listener and seeder are enabled); the live swarm test exercises the engine
  and tracker/DHT discovery. A multi-peer torrent workload is a 2.0.1 soak.

## 2.0.1 candidates

- Desktop incentive-settlement worker (reuse the daemon ledger path).
- Discovery/catalog, torrent creator, and tracker server.
- A multi-peer live swarm soak, including a seeder with a wallet and receipts.
