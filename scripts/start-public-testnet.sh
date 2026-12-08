#!/bin/bash
# Start one public-testnet node (VTRP, regtest fast-stake, worthless coins).
#
# Run this on each seed host. The faucet/producer seed runs with FAUCET=1 and
# PRODUCER_ADDRESS set; follower seeds run with SEEDS pointed at seed1.
#
# Environment:
#   DAEMON_BIN        default target/release/vtorrent-daemon
#   DATA_DIR          default /var/lib/vtorrent-testnet
#   LISTEN            default 0.0.0.0:22526
#   RPC_ADDR          default 127.0.0.1:22525 (keep private; proxy the faucet)
#   SEEDS             comma-separated host:port P2P seeds
#   FAUCET            "1" to expose the testnet faucet
#   PRODUCER_ADDRESS  V... coinbase address; required with FAUCET=1
#   TRUST_PROXY       "1" to trust X-Forwarded-For for the per-IP faucet cap
#   RPC_API_KEY_FILE  optional file containing the RPC API key
#   LOG_LEVEL         default info

set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
DAEMON_BIN="${DAEMON_BIN:-$REPO_ROOT/target/release/vtorrent-daemon}"
DATA_DIR="${DATA_DIR:-/var/lib/vtorrent-testnet}"
LISTEN="${LISTEN:-0.0.0.0:22526}"
RPC_ADDR="${RPC_ADDR:-127.0.0.1:22525}"
SEEDS="${SEEDS:-}"
FAUCET="${FAUCET:-0}"
PRODUCER_ADDRESS="${PRODUCER_ADDRESS:-}"
TRUST_PROXY="${TRUST_PROXY:-0}"
RPC_API_KEY_FILE="${RPC_API_KEY_FILE:-}"
LOG_LEVEL="${LOG_LEVEL:-info}"

if [ ! -x "$DAEMON_BIN" ]; then
    echo "daemon not found or not executable: $DAEMON_BIN" >&2
    exit 1
fi
if [ "$FAUCET" = "1" ] && [ -z "$PRODUCER_ADDRESS" ]; then
    echo "FAUCET=1 requires PRODUCER_ADDRESS=V..." >&2
    exit 1
fi

args=(
    --public-testnet
    --listen "$LISTEN"
    --rpc-addr "$RPC_ADDR"
    --data-dir "$DATA_DIR"
    --log-level "$LOG_LEVEL"
)
if [ -n "$RPC_API_KEY_FILE" ]; then
    args+=(--rpc-api-key-file "$RPC_API_KEY_FILE")
fi
if [ -n "$SEEDS" ]; then
    IFS=',' read -r -a seed_list <<< "$SEEDS"
    for seed in "${seed_list[@]}"; do
        args+=(--seed "$seed")
    done
fi
if [ "$FAUCET" = "1" ]; then
    args+=(--testnet-faucet --testnet-producer --testnet-producer-address "$PRODUCER_ADDRESS")
    if [ "$TRUST_PROXY" = "1" ]; then
        args+=(--testnet-faucet-trust-proxy)
    fi
fi

exec "$DAEMON_BIN" "${args[@]}"
