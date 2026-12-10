# vtorrent-torrent-tools

Standalone tools for vTorrent-NG, kept outside the root Cargo workspace so the
daemon image, release lockfile, and running soak are untouched.

## Binaries

### `vtorrent-create-torrent`

Build a deterministic BEP-3 v1 torrent from a file or directory.

```bash
cargo run --bin vtorrent-create-torrent -- ./payload \
  --announce https://tracker.example/announce \
  --announce-list "https://backup.example/announce" \
  --piece-length 256KiB \
  --private \
  --output payload.torrent
```

- Walks directories deterministically and rejects symlinks, sockets, devices,
  empty selections, non-UTF-8 names, and unsafe path components.
- Hashes SHA-1 pieces across file boundaries with a fixed 64 KiB read buffer.
- Bounds: 16 KiB–16 MiB piece length, 100 000 files, 1 000 000 pieces
  (the node's own parser limits), and 1 TiB total payload.
- Writes the torrent atomically and validates it through
  `vtorrent_torrent::metainfo::Metainfo::from_bytes` before publishing.
- Prints info hash, piece count/size, total size, and output path.

### `vtorrent-tracker`

In-memory HTTP tracker with `/announce` and `/scrape`.

```bash
cargo run --bin vtorrent-tracker -- --listen 127.0.0.1:0
```

The bound address is printed on startup (port 0 picks a free port). Defaults:
30-minute announce interval, 30-minute peer timeout, 2 000 peers per torrent,
10 000 torrents. `info_hash`/`peer_id` are decoded as raw 20-byte values, peers
are keyed by `info_hash + peer_id`, and responses use BEP-23 compact peers
(`peers` and `peers6`). No authentication and no persistence.

## Tests

```bash
cargo fmt -- --check
cargo clippy --all-targets -- -D warnings
cargo test
```

Coverage includes creator round-trips through the node parser, byte/hash
stability, cross-file pieces, symlink/traversal/empty-selection rejection,
tracker announce/scrape through the real `HttpTracker` client, malformed query
rejection, peer expiry, and a live swarm with two seeders and one leecher
driven by the shipping seeder/engine code.

## Follow-ups to ship

- Package both binaries in the release artifacts / Docker image (this crate is
  intentionally not a workspace member, so the image build must opt in).
- Add the tracker URL and creator flow to the desktop UI / CLI once product
  decides where torrents are published.
- Decide whether the tracker should support TLS termination, access control, or
  persistence before exposing it beyond localhost.
