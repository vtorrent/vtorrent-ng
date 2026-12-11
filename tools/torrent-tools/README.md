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
- `--json` prints one machine-readable object instead
  (`info_hash`, `name`, `piece_count`, `piece_length`, `total_size`,
  `file_count`, `output`); the desktop app uses it through `create_torrent`.

### `vtorrent-adopt-torrent`

Verifies every piece of an existing complete download, writes the ownership
marker, and writes the engine's `<info-hash>.vtorrent` resume bitfield so the
next add seeds immediately instead of downloading again. The desktop stages it
and exposes it through **Torrent Tools → Adopt existing data**; the add path
also adopts automatically before the engine starts.

### `vtorrent-tracker`

In-memory HTTP tracker with `/announce` and `/scrape`.

```bash
cargo run --bin vtorrent-tracker -- --listen 127.0.0.1:0
```

The bound address is printed on startup (port 0 picks a free port). Defaults:
30-minute announce interval, 30-minute peer timeout, 2 000 peers per torrent,
10 000 torrents. `info_hash`/`peer_id` are decoded as raw 20-byte values, peers
are keyed by `info_hash + peer_id`, and responses use BEP-23 compact peers
(`peers` and `peers6`). No persistence.

#### Access control

A shared token can gate both endpoints:

```bash
VTORRENT_TRACKER_TOKEN='long-random-value' \
  cargo run --bin vtorrent-tracker -- --listen 127.0.0.1:8080 --rate-limit 120
```

| Flag | Environment variable | Meaning |
|---|---|---|
| `--token <TOKEN>` | `VTORRENT_TRACKER_TOKEN` | Require a shared token on announce and scrape |
| `--rate-limit <N>` | `VTORRENT_TRACKER_RATE_LIMIT` | Allow `N` announce/scrape requests per minute per IP |
| `--trust-proxy` | — | Use the first `X-Forwarded-For` address for limits and peer addresses |

Clients present the token either as a query parameter or as a header:

```text
GET /announce?info_hash=...&token=<TOKEN>
GET /announce?info_hash=...    X-Tracker-Token: <TOKEN>
```

A missing or wrong token returns HTTP 403 with a small bencoded failure body;
the expected token is never echoed. No token configured means auth is disabled.
Prefer the environment variable over `--token`: command-line arguments are
visible in the process list. The token is compared in constant time, but it is
shared by every client, so rotate it by restarting the tracker. A token in the
query string can also end up in proxy access logs; the header avoids that.

Rate limiting is **disabled by default** so the desktop's local tracker keeps
its existing behavior. Enable it for any reachable deployment. Requests over
the limit return HTTP 429 with `Retry-After` and a bencoded failure body.
Announce and scrape share one per-IP bucket; buckets cover a fixed 60-second
window. All requests count, including ones rejected for a bad token, which
throttles token guessing. Tracking is bounded to 65 536 addresses: expired
buckets are pruned on use and by the background sweeper, and when the cap is
reached new addresses are rejected with 429 rather than growing memory without
limit.

`X-Forwarded-For` is ignored unless `--trust-proxy` is set, because any client
can forge the header. It is used both for rate limiting and for the peer address
advertised to other peers, so a proxy deployment must enable it or every client
will appear to the swarm as the proxy's address. Only enable it when the tracker
is unreachable except through a reverse proxy that overwrites the header (see
the TLS note below). NAT also groups unrelated clients behind one address, so a
low limit can throttle a whole LAN.

#### TLS

The tracker does not terminate TLS. It is built on `axum`'s plain HTTP server
and the crate has no TLS stack; adding `rustls`/`tokio-rustls` would pull a
large new dependency set into these standalone tools. Terminate TLS at a
reverse proxy instead and keep the tracker on loopback or a private network.

Caddy (sets `X-Forwarded-For` itself):

```text
tracker.example {
    reverse_proxy 127.0.0.1:8080
}
```

nginx:

```nginx
server {
    listen 443 ssl;
    server_name tracker.example;
    ssl_certificate     /etc/letsencrypt/live/tracker.example/fullchain.pem;
    ssl_certificate_key /etc/letsencrypt/live/tracker.example/privkey.pem;

    location / {
        proxy_pass http://127.0.0.1:8080;
        proxy_set_header X-Forwarded-For $remote_addr;
    }
}
```

Run the tracker with `--listen 127.0.0.1:8080 --trust-proxy` and use the HTTPS
URL as the torrent's announce URL. The token itself still travels in the query
string or header, so keep it out of proxy access logs or prefer the header.

## Tests

```bash
cargo fmt -- --check
cargo clippy --all-targets -- -D warnings
cargo test
```

Coverage includes creator round-trips through the node parser, byte/hash
stability, cross-file pieces, symlink/traversal/empty-selection rejection,
tracker announce/scrape through the real `HttpTracker` client, malformed query
rejection, peer expiry, token auth via query and header, 403/429 responses,
rate-limit recovery, `X-Forwarded-For` trust behavior, and a live swarm with
two seeders and one leecher driven by the shipping seeder/engine code.

## Desktop integration

The Tauri app exposes **Create torrent**, **Adopt existing data**,
**On-chain catalog**, and **Local tracker** panels (`/torrents/tools`). It runs
the bundled binaries; it does not link the crate, so the daemon image is
unaffected.

Stage the binaries before packaging:

```bash
scripts/build-desktop-torrent-tools.sh
```

The script copies the three release binaries into `vtorrent-tauri/binaries/`,
which `tauri.conf.json` bundles as a resource. The app resolves them from
`$RESOURCE/binaries/` (or `VTORRENT_TORRENT_TOOLS_DIR`), and falls back to
`tools/torrent-tools/target/{release,debug}/` in debug builds.

## Residual tracker work

- TLS is terminated at a reverse proxy; the binary is HTTP-only.
- The tracker is in-memory; peers are lost when it stops.
- `--trust-proxy` must only be used behind a proxy that overwrites
  `X-Forwarded-For`.
