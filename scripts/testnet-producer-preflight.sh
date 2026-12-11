#!/usr/bin/env bash
# Refuse to trust a producer seed whose chain store is far behind a follower.
#
# The public testnet upgrade on 2026-12-11 brought seed1 up on a stale 6.9k
# volume while the followers were at 40,148 blocks. The producer kept replaying
# (so the progress watchdog left it alone) and the faucet served a fork until
# the store was replaced by hand. Run this check after starting the producer
# and before declaring the faucet ready.
#
# On the seed host the RPC listens inside each container, so the default mode
# reads it with `docker exec`. Both endpoints can be overridden with HTTP URLs
# for a host-local or test deployment:
#
#   scripts/testnet-producer-preflight.sh
#   PRODUCER_RPC=http://127.0.0.1:25951 FOLLOWER_RPC=http://127.0.0.1:25952 \
#     API_KEY_FILE=target/release-6db444ae-secrets/api-key \
#     scripts/testnet-producer-preflight.sh
#
# Exit codes: 0 in sync, 1 stale or forked, 2 unreachable/unreadable.
set -euo pipefail

PRODUCER_CONTAINER="${PRODUCER_CONTAINER:-vtr-testnet-seed1}"
FOLLOWER_CONTAINER="${FOLLOWER_CONTAINER:-vtr-testnet-seed2}"
RPC_PORT="${RPC_PORT:-22525}"
RPC_KEY_PATH="${RPC_KEY_PATH:-/run/vtorrent/rpc-api-key}"
PRODUCER_RPC="${PRODUCER_RPC:-}"
FOLLOWER_RPC="${FOLLOWER_RPC:-}"
MAX_GAP="${MAX_GAP:-100}"
API_KEY="${API_KEY:-${VTORRENT_RPC_KEY:-}}"
API_KEY_FILE="${API_KEY_FILE:-}"

if ! [[ "$MAX_GAP" =~ ^[0-9]+$ ]]; then
    echo "MAX_GAP must be a non-negative integer" >&2
    exit 2
fi
if [ -n "$API_KEY_FILE" ] && [ -r "$API_KEY_FILE" ]; then
    API_KEY=$(cat "$API_KEY_FILE")
fi

fetch_info() {
    local label=$1 container=$2 rpc=$3
    if [ -n "$rpc" ]; then
        if [ -z "$API_KEY" ]; then
            echo "no API key: set API_KEY or API_KEY_FILE for HTTP mode" >&2
            return 1
        fi
        curl -fsS --max-time 10 -H "X-Api-Key: $API_KEY" "$rpc/api/v1/info"
        return
    fi
    docker exec "$container" sh -c \
        "curl -fsS -H 'X-Api-Key: \$(cat $RPC_KEY_PATH)' http://127.0.0.1:$RPC_PORT/api/v1/info" \
        2>/dev/null || {
        echo "$label RPC unavailable in $container" >&2
        return 1
    }
}

read_field() {
    python3 -c 'import json,sys; d=json.load(sys.stdin); print(d.get(sys.argv[1], ""))' "$1"
}

producer_json=$(fetch_info producer "$PRODUCER_CONTAINER" "$PRODUCER_RPC") || exit 2
follower_json=$(fetch_info follower "$FOLLOWER_CONTAINER" "$FOLLOWER_RPC") || exit 2

producer_height=$(read_field block_height <<<"$producer_json")
follower_height=$(read_field block_height <<<"$follower_json")
producer_hash=$(read_field best_block_hash <<<"$producer_json")
follower_hash=$(read_field best_block_hash <<<"$follower_json")
producer_syncing=$(read_field syncing <<<"$producer_json")
follower_syncing=$(read_field syncing <<<"$follower_json")

if ! [[ "$producer_height" =~ ^[0-9]+$ ]] || ! [[ "$follower_height" =~ ^[0-9]+$ ]]; then
    echo "could not read a numeric block height (producer=${producer_height:-?} follower=${follower_height:-?})" >&2
    exit 2
fi

echo "producer=$producer_height (syncing=$producer_syncing) follower=$follower_height (syncing=$follower_syncing) max_gap=$MAX_GAP"

if [ "$producer_height" -lt $((follower_height - MAX_GAP)) ]; then
    echo "STALE: producer is $((follower_height - producer_height)) blocks behind the follower" >&2
    echo "stop the producer and restore its chain store from the follower before enabling the faucet" >&2
    exit 1
fi

if [ "$producer_height" -eq "$follower_height" ] && [ "$producer_hash" != "$follower_hash" ]; then
    echo "FORK: tips disagree at height $producer_height ($producer_hash vs $follower_hash)" >&2
    exit 1
fi

echo "OK: producer is within $MAX_GAP blocks of the follower"
