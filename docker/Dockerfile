# vTorrent daemon — multi-stage build
# Build:  docker build -t vtorrent/node -f docker/Dockerfile .
# Run:    docker run vtorrent/node --listen 0.0.0.0:22526 --rpc-addr 127.0.0.1:22525

# Base images are pinned by digest for reproducible builds (see
# docs/mainnet-readiness.md §4). Update the digest deliberately (security
# updates), re-run the reproducible-build check, and bump the release notes.
FROM rust:1.92-slim@sha256:bf3368a992915f128293ac76917ab6e561e4dda883273c8f5c9f6f8ea37a378e AS builder
WORKDIR /build

RUN apt-get update && apt-get install -y --no-install-recommends \
    pkg-config libssl-dev \
    && rm -rf /var/lib/apt/lists/*

COPY Cargo.toml ./
# The workspace lockfile is tracked as release/Cargo.lock (root Cargo.lock is
# gitignored). Copy it to the name Cargo actually reads, or `--locked` fails.
COPY release/Cargo.lock ./Cargo.lock
# All workspace members must be present for `cargo build` to resolve the
# workspace — even crates the daemon does not depend on (e.g. vtorrent-tauri).
COPY vtorrent-core ./vtorrent-core
COPY vtorrent-chat ./vtorrent-chat
COPY vtorrent-chat-runtime ./vtorrent-chat-runtime
COPY vtorrent-wallet ./vtorrent-wallet
COPY vtorrent-migrate ./vtorrent-migrate
COPY vtorrent-snapshot ./vtorrent-snapshot
COPY vtorrent-node ./vtorrent-node
COPY vtorrent-pq ./vtorrent-pq
COPY vtorrent-p2p ./vtorrent-p2p
COPY vtorrent-torrent ./vtorrent-torrent
COPY vtorrent-rpc ./vtorrent-rpc
COPY vtorrent-overlay ./vtorrent-overlay
COPY vtorrent-spv ./vtorrent-spv
COPY vtorrent-store ./vtorrent-store
COPY vtorrent-daemon ./vtorrent-daemon
COPY vtorrent-script ./vtorrent-script
COPY vtorrent-onion ./vtorrent-onion
COPY vtorrent-cli ./vtorrent-cli
COPY vtorrent-btc ./vtorrent-btc
COPY vtorrent-tauri ./vtorrent-tauri
COPY vtorrent-wallet-service ./vtorrent-wallet-service

RUN cargo build --release --locked -p vtorrent-daemon --bins

FROM debian:bookworm-slim@sha256:7c7b2c966bc9ee8cedfeef67e0e279108992c77681fa595db4a9d65c06ccc587
RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates curl iptables \
    && rm -rf /var/lib/apt/lists/*

RUN useradd -m -u 1000 vtorrent
RUN install -d -o vtorrent -g vtorrent -m 0700 /home/vtorrent/.vtorrent
RUN install -d -o vtorrent -g vtorrent -m 0700 /data/node1 /data/node2 /data/node3
USER vtorrent
WORKDIR /home/vtorrent
VOLUME /home/vtorrent/.vtorrent

COPY --from=builder /build/target/release/vtorrent-daemon /usr/local/bin/vtorrent-daemon
# Experimental legacy BTC-state migration tool. Mainnet promotion remains
# hard-disabled in the binary until the procedure passes independent review.
COPY --from=builder /build/target/release/btc-state-stage /usr/local/bin/btc-state-stage

EXPOSE 22525 22526/tcp 22526/udp

ENTRYPOINT ["vtorrent-daemon"]
