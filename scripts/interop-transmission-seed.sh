#!/usr/bin/env bash
# Manual interoperability test: vTorrent seeds, Transmission downloads.
#
# Not part of the release gate. Requires Docker and network access to pull the
# LinuxServer Transmission image. Uses tracker 26900, seeder 26906, and peer
# 26904; free those ports first.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# shellcheck source=scripts/find-python.sh
source "$ROOT/scripts/find-python.sh"
# shellcheck source=scripts/ensure-release-lock.sh
source "$ROOT/scripts/ensure-release-lock.sh"
WORK="$ROOT/target/interop-transmission-seed"
TOOLS="$ROOT/tools/torrent-tools/target/release"
TRACKER_PORT="${TRACKER_PORT:-26900}"
SEEDER_PORT="${SEEDER_PORT:-26906}"
PEER_PORT="${PEER_PORT:-26904}"
CONTAINER="vtr-interop-transmission-seed"
TRACKER_PID=""
SEEDER_PID=""
# Transmission refuses to dial loopback peer addresses, so advertise the
# host's LAN address. Override with ADVERTISE_IP on unusual networks.
ADVERTISE_IP="${ADVERTISE_IP:-$(ip -4 route get 1.1.1.1 2>/dev/null | awk '{print $7; exit}')}"
if [[ -z "${ADVERTISE_IP:-}" ]]; then
    ADVERTISE_IP="$(hostname -I 2>/dev/null | awk '{print $1}')"
fi
if [[ -z "${ADVERTISE_IP:-}" ]]; then
    echo "could not determine a LAN address; set ADVERTISE_IP" >&2
    exit 2
fi

cleanup() {
    docker rm -f "$CONTAINER" >/dev/null 2>&1 || true
    [[ -n "$SEEDER_PID" ]] && kill "$SEEDER_PID" >/dev/null 2>&1 || true
    [[ -n "$TRACKER_PID" ]] && kill "$TRACKER_PID" >/dev/null 2>&1 || true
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
data = bytes((i * 11 + 5) % 256 for i in range(8 * 1024 * 1024))
with open(path, "wb") as file:
    file.write(data)
PY

echo "== build tools =="
cargo build --release --locked --manifest-path "$ROOT/tools/torrent-tools/Cargo.toml" --bins
cargo build --locked -p vtorrent-torrent --example interop_seed

echo "== create torrent =="
torrent_json="$("$TOOLS/vtorrent-create-torrent" "$WORK/seed/payload.bin" \
    --announce "http://$ADVERTISE_IP:$TRACKER_PORT/announce" \
    --piece-length 262144 \
    --output "$WORK/torrents/payload.torrent" \
    --json)"
echo "$torrent_json"
info_hash="$("$PYTHON" -c 'import json,sys; print(json.load(sys.stdin)["info_hash"])' <<<"$torrent_json")"
cp "$WORK/torrents/payload.torrent" "$WORK/payload.torrent"
raw_hash="$("$PYTHON" -c 'import sys; print("".join(f"%{b:02X}" for b in bytes.fromhex(sys.argv[1])))' "$info_hash")"

echo "== start tracker =="
"$TOOLS/vtorrent-tracker" --listen "$ADVERTISE_IP:$TRACKER_PORT" >"$WORK/tracker.log" 2>&1 &
TRACKER_PID=$!
for _ in $(seq 1 50); do
    if (exec 3<>"/dev/tcp/$ADVERTISE_IP/$TRACKER_PORT") 2>/dev/null; then
        exec 3>&-
        break
    fi
    sleep 0.1
done

echo "== start vTorrent seeder =="
"$ROOT/target/debug/examples/interop_seed" "$WORK/payload.torrent" "$WORK/seed" "$SEEDER_PORT" "$ADVERTISE_IP" \
    >"$WORK/seeder.log" 2>&1 &
SEEDER_PID=$!
ready=0
for _ in $(seq 1 100); do
    if grep -q "SEEDER_LISTENING" "$WORK/seeder.log" 2>/dev/null; then
        ready=1
        break
    fi
    sleep 0.1
done
if [[ "$ready" != "1" ]]; then
    echo "vTorrent seeder did not start" >&2
    cat "$WORK/seeder.log" >&2
    exit 1
fi
if ! (exec 3<>"/dev/tcp/$ADVERTISE_IP/$SEEDER_PORT") 2>/dev/null; then
    echo "vTorrent seeder port $SEEDER_PORT is not reachable" >&2
    cat "$WORK/seeder.log" >&2
    exit 1
fi
exec 3>&-

echo "waiting for the tracker to see the vTorrent seeder"
seeding=0
for _ in $(seq 1 60); do
    body="$(curl -fsS "http://$ADVERTISE_IP:$TRACKER_PORT/scrape?info_hash=$raw_hash" 2>/dev/null || true)"
    if [[ "$body" == *"completei1e"* ]]; then
        seeding=1
        break
    fi
    sleep 0.5
done
if [[ "$seeding" != "1" ]]; then
    echo "tracker did not report the vTorrent seeder" >&2
    cat "$WORK/seeder.log" >&2
    cat "$WORK/tracker.log" >&2
    exit 1
fi

echo "== start transmission leecher =="
docker rm -f "$CONTAINER" >/dev/null 2>&1 || true
docker run -d --name "$CONTAINER" \
    --network host \
    -e PUID="$(id -u)" -e PGID="$(id -g)" \
    -e USER=admin -e PASS=admin -e PEERPORT="$PEER_PORT" \
    -v "$WORK/config:/config" \
    -v "$WORK/leech:/downloads" \
    -v "$WORK/watch:/watch" \
    lscr.io/linuxserver/transmission:latest >/dev/null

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

docker exec "$CONTAINER" transmission-remote 127.0.0.1:9091 -n admin:admin -w /downloads >/dev/null
cp "$WORK/torrents/payload.torrent" "$WORK/watch/"

echo "waiting for Transmission to finish"
finished=0
for _ in $(seq 1 180); do
    info="$(docker exec "$CONTAINER" transmission-remote 127.0.0.1:9091 -n admin:admin -t 1 -i 2>/dev/null || true)"
    if grep -Eq 'Percent Done: 100%' <<<"$info"; then
        finished=1
        break
    fi
    sleep 1
done
if [[ "$finished" != "1" ]]; then
    echo "Transmission did not finish the download" >&2
    docker exec "$CONTAINER" transmission-remote 127.0.0.1:9091 -n admin:admin -l >&2 || true
    docker exec "$CONTAINER" transmission-remote 127.0.0.1:9091 -n admin:admin -t 1 -i >&2 || true
    docker exec "$CONTAINER" transmission-remote 127.0.0.1:9091 -n admin:admin -t 1 -it >&2 || true
    cat "$WORK/seeder.log" >&2
    cat "$WORK/tracker.log" >&2
    exit 1
fi

echo "== verify =="
downloaded="$(find "$WORK/leech" -name payload.bin -print -quit)"
if [[ -z "$downloaded" ]]; then
    echo "downloaded payload not found under $WORK/leech" >&2
    exit 1
fi
cmp "$WORK/seed/payload.bin" "$downloaded"
if ! grep -Eq 'encrypted.*true' "$WORK/seeder.log"; then
    echo "Transmission did not negotiate MSE with the vTorrent seeder" >&2
    tail -20 "$WORK/seeder.log" >&2
    exit 1
fi
echo "interop seed to Transmission: PASS (peer $ADVERTISE_IP, MSE)"
