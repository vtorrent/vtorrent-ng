#!/bin/bash
# Restart the public-testnet producer seed when its height stops advancing.
#
# Run from cron every minute on the seed host:
#   * * * * * /path/to/vtorrent-ng/scripts/testnet-producer-watchdog.sh \
#     >> /var/log/vtr-testnet-watchdog.log 2>&1
#
# The container restarts; the chain data volume persists and the producer
# resumes. A restart is the safe failover: never start a second producer while
# the first may still be running.

set -euo pipefail

CONTAINER="${CONTAINER:-vtr-testnet-seed1}"
STATE_FILE="${STATE_FILE:-/var/lib/vtorrent-testnet-watchdog.state}"
MAX_STALL_SECS="${MAX_STALL_SECS:-180}"

mkdir -p "$(dirname "$STATE_FILE")"
exec 9>"${STATE_FILE}.lock"
flock -n 9 || exit 0

now=$(date +%s)
height=$(docker exec "$CONTAINER" sh -c \
    'curl -sf -H "X-Api-Key: $(cat /run/vtorrent/rpc-api-key)" http://127.0.0.1:22525/api/v1/info' \
    2>/dev/null | sed -n 's/.*"block_height":\([0-9]*\).*/\1/p' || true)

if [ -z "$height" ]; then
    echo "$(date -u +%FT%TZ) producer RPC unavailable; restarting $CONTAINER"
    docker restart "$CONTAINER" >/dev/null
    rm -f "$STATE_FILE"
    exit 0
fi

last_height=""
last_seen=""
if [ -f "$STATE_FILE" ]; then
    read -r last_height last_seen < "$STATE_FILE" || true
fi
if ! [[ "$last_height" =~ ^[0-9]+$ ]] || ! [[ "$last_seen" =~ ^[0-9]+$ ]]; then
    printf '%s %s\n' "$height" "$now" > "$STATE_FILE"
    exit 0
fi

if [ "$height" -gt "$last_height" ]; then
    printf '%s %s\n' "$height" "$now" > "$STATE_FILE"
    exit 0
fi

if (( now - last_seen >= MAX_STALL_SECS )); then
    echo "$(date -u +%FT%TZ) height stuck at $height for $((now - last_seen))s; restarting $CONTAINER"
    docker restart "$CONTAINER" >/dev/null
    printf '%s %s\n' "$height" "$now" > "$STATE_FILE"
fi
