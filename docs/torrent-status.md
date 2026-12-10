# Torrent implementation status — v2.0.0

This records what the torrent feature actually does, so the release does not
claim more than the shipped code.

## Working

- **Core client** (`vtorrent-torrent`): BEP-3 `.torrent` and magnet parsing,
  BEP-9 metadata fetch, HTTP and UDP tracker announces, DHT `get_peers`
  fallback, TCP peer wire, rarest-first block scheduling, SHA-1 piece
  verification, resume files, disk-failure handling, rate limits, and the
  seed-ratio target.
- **Daemon**: RPC add/list/remove/force-remove/settings, and an opt-in inbound
  seeder (`--torrent-listen`, default off) that re-hashes pieces before serving
  them.
- **Daemon incentives**: signed bandwidth receipts (`ut_vtr`), a durable
  journal/ledger, periodic **on-chain VTR settlement** (every ~5 minutes, with
  a process budget and per-payment cap), and a removal guard while debt is
  outstanding.
- **Desktop**: add magnet or `.torrent`, list sessions/progress/speeds/peers,
  remove debt-free sessions, and edit download directory, rate limits, and seed
  ratio. Removal errors are shown. The UI reports whether inbound seeding is on.
- **Existing data**: `vtorrent-adopt-torrent` verifies and adopts complete or
  partial data.

## Not wired in the desktop

- The desktop does not start a `SeederRegistry`; a completed torrent shows
  `Seeding` but is not served to inbound peers.
- The desktop does not run the daemon's incentive ledger/payment worker. Its
  download debts cannot settle from the app. The normal remove refuses a
  session with outstanding incentives; the force-remove command exists but has
  no UI. The force path is an explicit write-off.
- Pause/resume has state but no RPC or engine control; the UI button is
  disabled.
- Discovery/catalog, torrent creation, and a tracker server are DRAFT design
  documents, not shipped code.
- DHT `announce_peer` exists in `dht.rs` but the engine only uses `get_peers`;
  there is no DHT announce or on-chain registry.

## Validation

- `cargo test -p vtorrent-torrent` — 160 tests, including disk/resume,
  scheduler, peer-wire, tracker, DHT, seeder, and incentive tests.
- `cargo test -p vtorrent-torrent --test live_swarm` — a real seeder listener, a
  local HTTP tracker, and the real engine over TCP. A 50,000-byte torrent is
  downloaded, SHA-verified, written to disk, and the session reaches `Seeding`
  after the 35-second final-receipt grace.
- The final 168-hour soak fleet runs with **`seed_torrent=0`**, so torrent
  traffic is not part of that window.

## 2.0.1 candidates

- Desktop seeder and incentive-settlement worker (reuse the daemon path).
- Pause/resume RPC and UI.
- Force-remove UI with passphrase/TOTP and a clear write-off warning.
- Discovery/catalog, torrent creator, tracker server, and DHT `announce_peer`.
- A multi-peer live swarm soak, including a seeder with a wallet and receipts.
