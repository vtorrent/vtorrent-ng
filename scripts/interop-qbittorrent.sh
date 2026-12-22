#!/usr/bin/env bash
# Manual interoperability test against qBittorrent.
#
# Reverse: qBittorrent downloads from the vTorrent seeder. qBittorrent is set
# to "Require encryption" so it initiates MSE.
# Forward: vTorrent downloads from the qBittorrent seeder.
#
# Not part of the release gate. Requires Docker and network access to pull the
# LinuxServer qBittorrent image. Ports differ from the Transmission harness so
# the two can run side by side.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# shellcheck source=scripts/find-python.sh
source "$ROOT/scripts/find-python.sh"
# shellcheck source=scripts/ensure-release-lock.sh
source "$ROOT/scripts/ensure-release-lock.sh"
WORK="$ROOT/target/interop-qbittorrent"
TOOLS="$ROOT/tools/torrent-tools/target/release"
IMAGE="${QBITTORRENT_IMAGE:-lscr.io/linuxserver/qbittorrent:latest}"
TRACKER_PORT="${TRACKER_PORT:-26910}"
SEEDER_PORT="${SEEDER_PORT:-26916}"
PEER_PORT="${PEER_PORT:-26914}"
WEBUI_PORT="${WEBUI_PORT:-8090}"
CONTAINER="vtr-interop-qbittorrent"
TRACKER_PID=""
SEEDER_PID=""

# qBittorrent only initiates MSE in "Require encryption" mode; its "Prefer
# encryption" accepts plaintext on outbound connections. Advertise the LAN
# address because some clients avoid loopback peers.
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

wait_for_port() {
    local host="$1" port="$2" label="$3"
    for _ in $(seq 1 100); do
        if (exec 3<>"/dev/tcp/$host/$port") 2>/dev/null; then
            exec 3>&-
            return 0
        fi
        sleep 0.1
    done
    echo "$label did not become reachable at $host:$port" >&2
    return 1
}

wait_for_scrape() {
    local expected="$1"
    for _ in $(seq 1 60); do
        local body
        body="$(curl -fsS "http://$ADVERTISE_IP:$TRACKER_PORT/scrape?info_hash=$raw_hash" 2>/dev/null || true)"
        if [[ "$body" == *"completei${expected}e"* ]]; then
            return 0
        fi
        sleep 0.5
    done
    echo "tracker did not report $expected complete peer(s)" >&2
    return 1
}

qbt_get() {
    curl -fsS -b "$WORK/cookies.txt" "http://127.0.0.1:$WEBUI_PORT$1"
}

qbt_post() {
    curl -fsS -b "$WORK/cookies.txt" -X POST "$@" >/dev/null
}

rm -rf "$WORK"
mkdir -p "$WORK/seed" "$WORK/leech" "$WORK/leech-vtr" "$WORK/config"

"$PYTHON" - "$WORK/seed/reverse.bin" <<'PY'
import sys
path = sys.argv[1]
data = bytes((i * 7 + 3) % 256 for i in range(4 * 1024 * 1024))
with open(path, "wb") as file:
    file.write(data)
PY

echo "== build tools =="
cargo build --release --locked --manifest-path "$ROOT/tools/torrent-tools/Cargo.toml" --bins
cargo build --locked -p vtorrent-torrent --example interop_seed --example interop_download

echo "== create torrent =="
torrent_json="$("$TOOLS/vtorrent-create-torrent" "$WORK/seed/reverse.bin" \
    --announce "http://$ADVERTISE_IP:$TRACKER_PORT/announce" \
    --piece-length 262144 \
    --output "$WORK/reverse.torrent" \
    --json)"
echo "$torrent_json"
info_hash="$("$PYTHON" -c 'import json,sys; print(json.load(sys.stdin)["info_hash"])' <<<"$torrent_json")"
raw_hash="$("$PYTHON" -c 'import sys; print("".join(f"%{b:02X}" for b in bytes.fromhex(sys.argv[1])))' "$info_hash")"

echo "== start tracker and vTorrent seeder =="
"$TOOLS/vtorrent-tracker" --listen "$ADVERTISE_IP:$TRACKER_PORT" >"$WORK/tracker.log" 2>&1 &
TRACKER_PID=$!
wait_for_port "$ADVERTISE_IP" "$TRACKER_PORT" "tracker"

"$ROOT/target/debug/examples/interop_seed" "$WORK/reverse.torrent" "$WORK/seed" \
    "$SEEDER_PORT" "$ADVERTISE_IP" >"$WORK/seeder.log" 2>&1 &
SEEDER_PID=$!
wait_for_port "$ADVERTISE_IP" "$SEEDER_PORT" "vTorrent seeder"
wait_for_scrape 1

echo "== start qBittorrent =="
docker rm -f "$CONTAINER" >/dev/null 2>&1 || true
docker run -d --name "$CONTAINER" --network host \
    -e PUID="$(id -u)" -e PGID="$(id -g)" \
    -e WEBUI_PORT="$WEBUI_PORT" -e TORRENTING_PORT="$PEER_PORT" \
    -v "$WORK/config:/config" \
    -v "$WORK/leech:/downloads" \
    "$IMAGE" >/dev/null

ready=0
for _ in $(seq 1 180); do
    if docker logs "$CONTAINER" 2>&1 | grep -q 'ls.io-init.*done'; then
        ready=1
        break
    fi
    sleep 1
done
if [[ "$ready" != "1" ]]; then
    echo "qBittorrent did not start" >&2
    docker logs "$CONTAINER" >&2 || true
    exit 1
fi
sleep 3

password="$(docker logs "$CONTAINER" 2>&1 \
    | sed -n 's/.*temporary password is provided for this session: \([^ ]*\).*/\1/p' \
    | tail -1)"
if [[ -z "$password" ]]; then
    echo "could not read the qBittorrent temporary password" >&2
    docker logs "$CONTAINER" >&2 || true
    exit 1
fi
login_code="$(curl -s -o /dev/null -w '%{http_code}' -c "$WORK/cookies.txt" \
    --data-urlencode 'username=admin' \
    --data-urlencode "password=$password" \
    "http://127.0.0.1:$WEBUI_PORT/api/v2/auth/login")"
if [[ "$login_code" != "200" && "$login_code" != "204" ]]; then
    echo "qBittorrent login failed (HTTP $login_code)" >&2
    exit 1
fi
version="$(qbt_get /api/v2/app/version)"
if [[ -z "$version" ]]; then
    echo "qBittorrent API is not authenticated" >&2
    exit 1
fi
echo "qBittorrent version: $version"

# qBittorrent's "Require encryption" is the mode that initiates MSE.
qbt_post -d 'json={"encryption":1}' "http://127.0.0.1:$WEBUI_PORT/api/v2/app/setPreferences"
qbt_post -F "torrents=@$WORK/reverse.torrent" -F 'savepath=/downloads' \
    "http://127.0.0.1:$WEBUI_PORT/api/v2/torrents/add"

echo "== qBittorrent downloads from vTorrent =="
finished=0
for _ in $(seq 1 120); do
    info="$(qbt_get /api/v2/torrents/info)"
    progress="$("$PYTHON" -c 'import json,sys; t=json.load(sys.stdin); print(t[0]["progress"] if t else 0)' <<<"$info")"
    if [[ "$progress" == "1" ]]; then
        finished=1
        break
    fi
    sleep 1
done
if [[ "$finished" != "1" ]]; then
    echo "qBittorrent did not finish the download" >&2
    qbt_get /api/v2/torrents/info >&2 || true
    tail -20 "$WORK/seeder.log" >&2
    exit 1
fi
cmp "$WORK/seed/reverse.bin" "$WORK/leech/reverse.bin"
if ! grep -Eq 'encrypted.*true' "$WORK/seeder.log"; then
    echo "qBittorrent did not negotiate MSE with the vTorrent seeder" >&2
    tail -20 "$WORK/seeder.log" >&2
    exit 1
fi
echo "qBittorrent -> vTorrent: PASS (MSE)"

echo "== vTorrent downloads from qBittorrent =="
# Stop the vTorrent seeder and reset the tracker so qBittorrent is the only
# advertised peer.
kill "$SEEDER_PID" >/dev/null 2>&1 || true
wait "$SEEDER_PID" 2>/dev/null || true
SEEDER_PID=""
kill "$TRACKER_PID" >/dev/null 2>&1 || true
wait "$TRACKER_PID" 2>/dev/null || true
TRACKER_PID=""
"$TOOLS/vtorrent-tracker" --listen "$ADVERTISE_IP:$TRACKER_PORT" >"$WORK/tracker-forward.log" 2>&1 &
TRACKER_PID=$!
wait_for_port "$ADVERTISE_IP" "$TRACKER_PORT" "tracker"
qbt_post -d "hashes=$info_hash" "http://127.0.0.1:$WEBUI_PORT/api/v2/torrents/reannounce"
wait_for_scrape 1

"$ROOT/target/debug/examples/interop_download" "$WORK/reverse.torrent" "$WORK/leech-vtr" \
    >"$WORK/download.log" 2>&1
cmp "$WORK/seed/reverse.bin" "$WORK/leech-vtr/reverse.bin"
if ! grep -Eq 'encrypted.*true' "$WORK/download.log"; then
    echo "vTorrent did not negotiate MSE with qBittorrent" >&2
    tail -20 "$WORK/download.log" >&2
    exit 1
fi
echo "vTorrent -> qBittorrent: PASS (MSE)"
echo "qBittorrent interoperability: PASS (peer $ADVERTISE_IP)"
