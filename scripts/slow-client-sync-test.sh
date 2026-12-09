#!/usr/bin/env bash
# Sync a client through a throttled Docker veth and assert it reaches the tip.
#
# This reproduces the class of failure found on macOS: a slow client must not
# ban its seeds or stall on the eager-fetch path. Requires sudo for `tc` on the
# host-side veth. Read-only against the public testnet.
#
# Usage:
#   IMAGE=vtorrent/node:release-<sha> scripts/slow-client-sync-test.sh
#
# Environment:
#   IMAGE       image to test (required)
#   RATE        tbf rate (default 256kbit)
#   TIMEOUT     seconds to wait for full sync (default 900)
set -euo pipefail

IMAGE="${IMAGE:?set IMAGE to the image under test}"
RATE="${RATE:-256kbit}"
BURST="${BURST:-256kbit}"
LATENCY="${LATENCY:-100ms}"
TIMEOUT="${TIMEOUT:-900}"
NAME="vtr-slow-$$"
NET="vtr-slow-net-$$"
PORT="${PORT:-27625}"
KEYDIR="$PWD/target/$NAME-key"
mkdir -p "$KEYDIR"
head -c 32 /dev/urandom | od -An -tx1 | tr -d ' \n' > "$KEYDIR/api-key"
chmod 600 "$KEYDIR/api-key"
chmod 755 "$KEYDIR"

cleanup() {
    if [[ -n "${veth:-}" ]]; then
        sudo -n tc qdisc del dev "$veth" root >/dev/null 2>&1 || true
    fi
    docker rm -f "$NAME" >/dev/null 2>&1 || true
    docker network rm "$NET" >/dev/null 2>&1 || true
    rm -rf "$KEYDIR"
}
trap cleanup EXIT

docker network create "$NET" >/dev/null
docker run -d --name "$NAME" --network "$NET" --user 0:0 \
    -p "127.0.0.1:${PORT}:22525" \
    -v "$KEYDIR:/key:ro" \
    "$IMAGE" \
    --public-testnet \
    --seed seed3.vtorrent.org:23526 \
    --seed seed3.vtorrent.org:23527 \
    --seed seed3.vtorrent.org:23528 \
    --listen 0.0.0.0:22526 \
    --rpc-addr 0.0.0.0:22525 \
    --rpc-api-key-file /key/api-key \
    --data-dir /data --log-level info >/dev/null

iflink="$(docker exec "$NAME" cat /sys/class/net/eth0/iflink | tr -d '\r')"
veth="$(ip -o link | awk -F': ' -v n="$iflink" '$1+0==n {print $2}' | cut -d@ -f1)"
if [[ -z "$veth" ]]; then
    echo "error: could not find host veth for iflink $iflink" >&2
    exit 1
fi
echo "client=$NAME veth=$veth rate=$RATE burst=$BURST latency=$LATENCY"
sudo -n tc qdisc add dev "$veth" root tbf rate "$RATE" burst "$BURST" latency "$LATENCY"

key="$(cat "$KEYDIR/api-key")"
start="$(date +%s)"
result=""
while (( $(date +%s) - start < TIMEOUT )); do
    info="$(curl -sf --max-time 5 -H "X-Api-Key: $key" "http://127.0.0.1:${PORT}/api/v1/info" || true)"
    if [[ -n "$info" ]]; then
        read -r height syncing < <(python3 -c '
import json, sys
d = json.load(sys.stdin)
print(d.get("block_height", 0), d.get("syncing", True))
' <<<"$info")
        echo "t=$(( $(date +%s) - start ))s height=$height syncing=$syncing"
        if [[ "$syncing" == "False" || "$syncing" == "false" ]]; then
            result="synced"
            break
        fi
    fi
    sleep 5
done

bans="$(docker logs "$NAME" 2>&1 | grep -c "banned for misbehaviour" || true)"
exceeded="$(docker logs "$NAME" 2>&1 | grep -c "exceeded" || true)"
orphans="$(docker logs "$NAME" 2>&1 | grep -c "Block parent unknown" || true)"
echo "bans=$bans exceeded=$exceeded orphans=$orphans"
sudo -n tc -s qdisc show dev "$veth" 2>/dev/null | grep -E "dropped|overlimits" || true

if [[ "$result" != "synced" ]]; then
    echo "error: client did not reach the tip within ${TIMEOUT}s" >&2
    docker logs --tail 40 "$NAME" 2>&1 || true
    exit 1
fi
if [[ "$bans" != "0" || "$exceeded" != "0" ]]; then
    echo "error: slow client tripped a ban/budget path" >&2
    exit 1
fi
echo "result=ok"
