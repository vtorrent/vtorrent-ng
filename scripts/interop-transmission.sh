#!/usr/bin/env bash
# Manual interoperability test: vTorrent downloads from a real Transmission
# seeder through the bundled HTTP tracker.
#
# Not part of the release gate. Requires Docker and network access to pull the
# LinuxServer Transmission image. Run it on a machine where ports 26900 and
# 26904 are free.
#
#   scripts/interop-transmission.sh
#
# The test creates an 8 MiB deterministic payload, creates a single-file
# torrent, seeds it with Transmission, downloads it with the vTorrent engine,
# and compares the bytes.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# shellcheck source=scripts/find-python.sh
source "$ROOT/scripts/find-python.sh"
# shellcheck source=scripts/ensure-release-lock.sh
source "$ROOT/scripts/ensure-release-lock.sh"
WORK="$ROOT/target/interop-transmission"
TOOLS="$ROOT/tools/torrent-tools/target/release"
TRACKER_PORT="${TRACKER_PORT:-26900}"
PEER_PORT="${PEER_PORT:-26904}"
CONTAINER="vtr-interop-transmission"
TRACKER_PID=""

cleanup() {
    docker rm -f "$CONTAINER" >/dev/null 2>&1 || true
    if [[ -n "$TRACKER_PID" ]]; then
        kill "$TRACKER_PID" >/dev/null 2>&1 || true
    fi
}
trap cleanup EXIT

if ! command -v docker >/dev/null 2>&1; then
    echo "docker is required" >&2
    exit 2
fi

rm -rf "$WORK"
mkdir -p "$WORK/seed" "$WORK/torrents" "$WORK/watch" "$WORK/leech" "$WORK/config"

"$PYTHON" - "$WORK/seed/payload.bin" <<'PY'
import sys
path = sys.argv[1]
data = bytes((i * 7 + 13) % 256 for i in range(8 * 1024 * 1024))
with open(path, "wb") as file:
    file.write(data)
PY

echo "== build tools =="
cargo build --release --locked --manifest-path "$ROOT/tools/torrent-tools/Cargo.toml" --bins
cargo build --locked -p vtorrent-torrent --example interop_download

echo "== create torrent =="
"$TOOLS/vtorrent-create-torrent" "$WORK/seed/payload.bin" \
    --announce "http://127.0.0.1:$TRACKER_PORT/announce" \
    --piece-length 262144 \
    --output "$WORK/torrents/payload.torrent"

# Transmission may remove a torrent from its watch directory after adding it.
# Keep a separate copy for the vTorrent download.
cp "$WORK/torrents/payload.torrent" "$WORK/payload.torrent"

echo "== start tracker =="
"$TOOLS/vtorrent-tracker" --listen "127.0.0.1:$TRACKER_PORT" >"$WORK/tracker.log" 2>&1 &
TRACKER_PID=$!
for _ in $(seq 1 50); do
    if (exec 3<>"/dev/tcp/127.0.0.1/$TRACKER_PORT") 2>/dev/null; then
        exec 3>&-
        break
    fi
    sleep 0.1
done
if ! kill -0 "$TRACKER_PID" 2>/dev/null; then
    echo "tracker failed to start" >&2
    cat "$WORK/tracker.log" >&2
    exit 1
fi

echo "== start transmission =="
docker rm -f "$CONTAINER" >/dev/null 2>&1 || true
docker run -d --name "$CONTAINER" \
    --network host \
    -e PUID="$(id -u)" -e PGID="$(id -g)" \
    -e USER=admin -e PASS=admin -e PEERPORT="$PEER_PORT" \
    -v "$WORK/config:/config" \
    -v "$WORK/seed:/downloads" \
    -v "$WORK/watch:/watch" \
    lscr.io/linuxserver/transmission:latest >/dev/null
echo "network mode: $(docker inspect -f '{{.HostConfig.NetworkMode}}' "$CONTAINER")"

echo "waiting for Transmission RPC and seeding"
ready=0
for _ in $(seq 1 180); do
    if docker exec "$CONTAINER" transmission-remote 127.0.0.1:9091 -n admin:admin -l >/dev/null 2>&1; then
        ready=1
        break
    fi
    sleep 1
done
if [[ "$ready" != "1" ]]; then
    echo "Transmission RPC did not become ready" >&2
    docker logs "$CONTAINER" >&2 || true
    exit 1
fi

# The image defaults to /downloads/complete. Point the session at the mounted
# seed directory before handing it the torrent.
docker exec "$CONTAINER" transmission-remote 127.0.0.1:9091 -n admin:admin -w /downloads >/dev/null
cp "$WORK/torrents/payload.torrent" "$WORK/watch/"

seeding=0
for _ in $(seq 1 180); do
    info="$(docker exec "$CONTAINER" transmission-remote 127.0.0.1:9091 -n admin:admin -t 1 -i 2>/dev/null || true)"
    if grep -Eq 'Percent Done: 100%|State: Seeding' <<<"$info"; then
        seeding=1
        break
    fi
    sleep 1
done
if [[ "$seeding" != "1" ]]; then
    echo "Transmission did not reach seeding" >&2
    docker exec "$CONTAINER" transmission-remote 127.0.0.1:9091 -n admin:admin -l >&2 || true
    exit 1
fi

echo "Transmission torrent:"
docker exec "$CONTAINER" transmission-remote 127.0.0.1:9091 -n admin:admin -t 1 -i || true
echo "Transmission trackers:"
docker exec "$CONTAINER" transmission-remote 127.0.0.1:9091 -n admin:admin -t 1 -it || true
echo "Transmission session:"
docker exec "$CONTAINER" transmission-remote 127.0.0.1:9091 -n admin:admin -si || true
if (exec 3<>"/dev/tcp/127.0.0.1/$PEER_PORT") 2>/dev/null; then
    exec 3>&-
    echo "peer port $PEER_PORT is reachable"
else
    echo "peer port $PEER_PORT is NOT reachable" >&2
    exit 1
fi
sleep 5

echo "== download with vTorrent =="
"$ROOT/target/debug/examples/interop_download" "$WORK/payload.torrent" "$WORK/leech" \
    2>&1 | tee "$WORK/leech.log"
if ! grep -Eq 'encrypted.*true' "$WORK/leech.log"; then
    echo "vTorrent did not negotiate MSE with Transmission" >&2
    exit 1
fi

echo "== verify =="
cmp "$WORK/seed/payload.bin" "$WORK/leech/payload.bin"
echo "interop download from Transmission: PASS (MSE)"
