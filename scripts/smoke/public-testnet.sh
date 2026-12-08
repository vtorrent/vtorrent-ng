#!/bin/bash
# Two-node public-testnet smoke: VTRP profile, faucet, producer, and a send.
#
# Starts a faucet/producer seed and a follower, claims a drip on the seed, syncs
# it to the follower, imports the funded test wallet, sends from the follower,
# and waits for the producer to confirm the send.

set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
DAEMON_BIN="${DAEMON_BIN:-$REPO_ROOT/target/debug/vtorrent-daemon}"
WORK="$(mktemp -d /tmp/opencode/vtr-public-testnet.XXXXXX)"
SEED_DIR="$WORK/seed"
FOLLOWER_DIR="$WORK/follower"
SEED_RPC=26951
SEED_P2P=26952
FOLLOWER_RPC=26953
FOLLOWER_P2P=26954
WIF="WKDp3QTHd1wVakAcMe3MgHo4zz791x3x34awrvUpY5ojoqPWdFfS"
ADDRESS="VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k"
Q_ADDRESS="QhcsVJb6dbxxYNMdropi6b1r1oktLpANrG"
DEST="VQ2BZDB3MzX5CEKVCoFJpzqw4eisdEMJHh"
PASS="smoke-pass"

pids=()
cleanup() {
    for pid in "${pids[@]:-}"; do kill -9 "$pid" 2>/dev/null || true; done
    rm -rf "$WORK"
}
trap cleanup EXIT

if [ ! -x "$DAEMON_BIN" ]; then
    echo "FAIL: daemon not built at $DAEMON_BIN" >&2
    exit 1
fi

mkdir -p "$SEED_DIR" "$FOLLOWER_DIR"

"$DAEMON_BIN" \
    --public-testnet \
    --testnet-faucet \
    --testnet-producer \
    --testnet-producer-address "$ADDRESS" \
    --listen "127.0.0.1:$SEED_P2P" \
    --rpc-addr "127.0.0.1:$SEED_RPC" \
    --data-dir "$SEED_DIR" \
    --log-level info > "$SEED_DIR/daemon.log" 2>&1 &
pids+=("$!")

wait_rpc() {
    local port="$1" name="$2"
    for _ in $(seq 1 60); do
        if curl -sf "http://127.0.0.1:$port/api/v1/info" >/dev/null 2>&1; then return 0; fi
        sleep 1
    done
    echo "FAIL: $name RPC did not start" >&2
    tail -40 "$WORK/$name.log" 2>/dev/null || true
    return 1
}

wait_rpc "$SEED_RPC" seed

"$DAEMON_BIN" \
    --public-testnet \
    --seed "127.0.0.1:$SEED_P2P" \
    --listen "127.0.0.1:$FOLLOWER_P2P" \
    --rpc-addr "127.0.0.1:$FOLLOWER_RPC" \
    --data-dir "$FOLLOWER_DIR" \
    --log-level info > "$FOLLOWER_DIR/daemon.log" 2>&1 &
pids+=("$!")

wait_rpc "$FOLLOWER_RPC" follower

height() { curl -sf "http://127.0.0.1:$1/api/v1/info" | sed -n 's/.*"block_height":\([0-9]*\).*/\1/p'; }

faucet=$(curl -sf -X POST "http://127.0.0.1:$SEED_RPC/api/v1/testnet/faucet" \
    -H 'content-type: application/json' \
    -d "{\"address\":\"$ADDRESS\"}")
mint_height=$(printf '%s' "$faucet" | sed -n 's/.*"block_height":\([0-9]*\).*/\1/p')
[ -n "$mint_height" ] || { echo "FAIL: faucet response: $faucet" >&2; exit 1; }
echo "faucet minted at height $mint_height"

for _ in $(seq 1 30); do
    [ "$(height "$FOLLOWER_RPC")" -ge "$mint_height" ] && break
    sleep 1
done
[ "$(height "$FOLLOWER_RPC")" -ge "$mint_height" ] || { echo "FAIL: follower did not sync the faucet block" >&2; exit 1; }

q_faucet=$(curl -sf -X POST "http://127.0.0.1:$SEED_RPC/api/v1/testnet/faucet" \
    -H 'content-type: application/json' \
    -d "{\"address\":\"$Q_ADDRESS\"}")
q_mint_height=$(printf '%s' "$q_faucet" | sed -n 's/.*"block_height":\([0-9]*\).*/\1/p')
[ -n "$q_mint_height" ] || { echo "FAIL: Q faucet response: $q_faucet" >&2; exit 1; }
echo "faucet minted a Q drip at height $q_mint_height"

for _ in $(seq 1 30); do
    [ "$(height "$FOLLOWER_RPC")" -ge "$q_mint_height" ] && break
    sleep 1
done
[ "$(height "$FOLLOWER_RPC")" -ge "$q_mint_height" ] || { echo "FAIL: follower did not sync the Q faucet block" >&2; exit 1; }

curl -sf -X POST "http://127.0.0.1:$FOLLOWER_RPC/api/v1/wallet/import" \
    -H 'content-type: application/json' \
    -d "{\"wif\":\"$WIF\",\"passphrase\":\"$PASS\",\"overwrite\":true}" >/dev/null
curl -sf -X POST "http://127.0.0.1:$FOLLOWER_RPC/api/v1/wallet/unlock" \
    -H 'content-type: application/json' \
    -d "{\"passphrase\":\"$PASS\",\"timeout_secs\":600}" >/dev/null

addresses=$(curl -sf "http://127.0.0.1:$FOLLOWER_RPC/api/v1/wallet/addresses")
if ! printf '%s' "$addresses" | grep -q "\"address\":\"$Q_ADDRESS\".*\"balance\":10000000000"; then
    echo "FAIL: Q balance missing after the faucet claim: $addresses" >&2
    exit 1
fi

# 150 VTR cannot be covered by either 100 VTR drip alone, so the send must
# spend the V P2PKH output and the Q P2PQH output together.
sent=$(curl -sf -X POST "http://127.0.0.1:$FOLLOWER_RPC/api/v1/wallet/send" \
    -H 'content-type: application/json' \
    -d "{\"to_address\":\"$DEST\",\"amount_satoshis\":150000000,\"passphrase\":\"$PASS\"}")
send_txid=$(printf '%s' "$sent" | sed -n 's/.*"txid":"\([0-9a-f]*\)".*/\1/p')
[ -n "$send_txid" ] || { echo "FAIL: send response: $sent" >&2; exit 1; }
echo "follower sent $send_txid"

for _ in $(seq 1 30); do
    tx=$(curl -sf "http://127.0.0.1:$SEED_RPC/api/v1/blockchain/tx/$send_txid" || true)
    if printf '%s' "$tx" | grep -q '"block_height":[0-9]'; then
        echo "PASS: public testnet faucet, sync, and producer send confirmed"
        exit 0
    fi
    sleep 1
done

echo "FAIL: producer did not confirm the follower send" >&2
tail -40 "$SEED_DIR/daemon.log" >&2 || true
tail -40 "$FOLLOWER_DIR/daemon.log" >&2 || true
exit 1
