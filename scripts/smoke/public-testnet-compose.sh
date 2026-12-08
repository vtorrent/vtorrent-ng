#!/bin/bash
# Three-container public-testnet smoke: compose seed1/seed2/seed3 + Caddy.
#
# Proves the deployable bundle: the proxy allowlist, faucet mint, cross-container
# sync, and a follower send confirmed by the producer.

set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
BUNDLE="$REPO_ROOT/docker/testnet/public"
IMAGE="${TESTNET_IMAGE:-vtorrent/node:testnet-f13c233}"
PROJECT="${PROJECT:-vtr-testnet-smoke}"
mkdir -p "$REPO_ROOT/target"
WORK="$(mktemp -d "$REPO_ROOT/target/vtr-testnet-compose.XXXXXX")"
FAUCET_PORT="${FAUCET_PORT:-18080}"
PROM_PORT="${PROM_PORT:-19090}"
SEED1_P2P_PORT="${SEED1_P2P_PORT:-23526}"
SEED2_P2P_PORT="${SEED2_P2P_PORT:-23527}"
SEED3_P2P_PORT="${SEED3_P2P_PORT:-23528}"
WIF="WKDp3QTHd1wVakAcMe3MgHo4zz791x3x34awrvUpY5ojoqPWdFfS"
ADDRESS="VDR9EJdwPbfqER4L8rSQ85bpyYAtn7Q41k"
Q_ADDRESS="QhcsVJb6dbxxYNMdropi6b1r1oktLpANrG"
PASS="smoke-pass"

cp "$BUNDLE/docker-compose.yml" "$BUNDLE/Caddyfile" "$BUNDLE/prometheus.yml" "$BUNDLE/alerts.yml" "$WORK/"
mkdir -p "$WORK/secrets" "$WORK/data/seed1" "$WORK/data/seed2" "$WORK/data/seed3"
head -c 32 /dev/urandom | od -An -tx1 | tr -d ' \n' > "$WORK/secrets/rpc-api-key"
chmod 600 "$WORK/secrets/rpc-api-key"
API_KEY="$(cat "$WORK/secrets/rpc-api-key")"

export TESTNET_IMAGE="$IMAGE"
export PUBLIC_IP="${PUBLIC_IP:-127.0.0.1}"
export PUBLIC_HOST="${PUBLIC_HOST:-127.0.0.1}"
export PRODUCER_ADDRESS="${PRODUCER_ADDRESS:-$ADDRESS}"
export SEED1_P2P_PORT SEED2_P2P_PORT SEED3_P2P_PORT
export P2P_BIND="${P2P_BIND:-127.0.0.1}"
export FAUCET_BIND="${FAUCET_BIND:-127.0.0.1}"
export FAUCET_PORT
export PROM_BIND="${PROM_BIND:-127.0.0.1}"
export PROM_PORT
export LOG_LEVEL="${LOG_LEVEL:-info}"

compose() {
    docker compose -p "$PROJECT" -f "$WORK/docker-compose.yml" "$@"
}

cleanup() {
    compose down -v --remove-orphans >/dev/null 2>&1 || true
    rm -rf "$WORK"
}
trap cleanup EXIT

if ! docker image inspect "$IMAGE" >/dev/null 2>&1; then
    echo "image $IMAGE not found; build it with:" >&2
    echo "  git archive HEAD | docker build -f docker/Dockerfile -t $IMAGE -" >&2
    exit 1
fi

compose up -d

rpc() {
    local service="$1" path="$2"
    compose exec -T "$service" curl -sf \
        -H "X-Api-Key: $API_KEY" \
        "http://127.0.0.1:22525$path"
}

rpc_post() {
    local service="$1" path="$2" body="$3"
    compose exec -T "$service" curl -sf \
        -H "X-Api-Key: $API_KEY" \
        -H 'content-type: application/json' \
        -d "$body" \
        "http://127.0.0.1:22525$path"
}

wait_for() {
    local description="$1" timeout="$2"
    shift 2
    local deadline=$((SECONDS + timeout))
    while (( SECONDS < deadline )); do
        if "$@" >/dev/null 2>&1; then return 0; fi
        sleep 1
    done
    echo "FAIL: timed out waiting for $description" >&2
    compose logs --tail 50 >&2 || true
    return 1
}

wait_for "seed1 RPC" 90 rpc seed1 /api/v1/info
wait_for "seed2 RPC" 90 rpc seed2 /api/v1/info
wait_for "faucet proxy" 60 curl -sf "http://127.0.0.1:${FAUCET_PORT}/api/v1/testnet/faucet"
wait_for "prometheus" 60 curl -sf "http://127.0.0.1:${PROM_PORT}/-/ready"

prom_all_up() {
    local targets
    targets=$(curl -sf "http://127.0.0.1:${PROM_PORT}/api/v1/targets?state=active") || return 1
    [ "$(printf '%s' "$targets" | grep -o '\"health\":\"up\"' | wc -l)" -eq 3 ]
}
wait_for "prometheus targets" 90 prom_all_up

status=$(curl -sf "http://127.0.0.1:${FAUCET_PORT}/api/v1/testnet/faucet")
echo "$status" | grep -q '"enabled":true' || { echo "FAIL: faucet status: $status" >&2; exit 1; }
if curl -sf "http://127.0.0.1:${FAUCET_PORT}/api/v1/info" >/dev/null 2>&1; then
    echo "FAIL: the proxy exposed a non-faucet RPC path" >&2
    exit 1
fi

faucet=$(curl -sf -X POST "http://127.0.0.1:${FAUCET_PORT}/api/v1/testnet/faucet" \
    -H 'content-type: application/json' \
    -d "{\"address\":\"$ADDRESS\"}")
mint_height=$(printf '%s' "$faucet" | sed -n 's/.*"block_height":\([0-9]*\).*/\1/p')
[ -n "$mint_height" ] || { echo "FAIL: faucet response: $faucet" >&2; exit 1; }
echo "faucet minted at height $mint_height"

follower_height() {
    rpc seed2 /api/v1/info | sed -n 's/.*"block_height":\([0-9]*\).*/\1/p'
}
for _ in $(seq 1 60); do
    h=$(rpc seed2 /api/v1/info | sed -n 's/.*"block_height":\([0-9]*\).*/\1/p' || true)
    if [ -n "$h" ] && [ "$h" -ge "$mint_height" ]; then break; fi
    sleep 1
done
if [ -z "${h:-}" ] || [ "$h" -lt "$mint_height" ]; then
    echo "FAIL: follower did not sync the faucet block (height ${h:-?}, need $mint_height)" >&2
    compose logs --tail 50 >&2
    exit 1
fi

q_faucet=$(curl -sf -X POST "http://127.0.0.1:${FAUCET_PORT}/api/v1/testnet/faucet" \
    -H 'content-type: application/json' \
    -d "{\"address\":\"$Q_ADDRESS\"}")
q_mint_height=$(printf '%s' "$q_faucet" | sed -n 's/.*"block_height":\([0-9]*\).*/\1/p')
[ -n "$q_mint_height" ] || { echo "FAIL: Q faucet response: $q_faucet" >&2; exit 1; }
echo "faucet minted a Q drip at height $q_mint_height"

for _ in $(seq 1 60); do
    h=$(rpc seed2 /api/v1/info | sed -n 's/.*"block_height":\([0-9]*\).*/\1/p' || true)
    if [ -n "$h" ] && [ "$h" -ge "$q_mint_height" ]; then break; fi
    sleep 1
done
if [ -z "${h:-}" ] || [ "$h" -lt "$q_mint_height" ]; then
    echo "FAIL: follower did not sync the Q faucet block (height ${h:-?}, need $q_mint_height)" >&2
    compose logs --tail 50 >&2
    exit 1
fi

rpc_post seed2 /api/v1/wallet/import \
    "{\"wif\":\"$WIF\",\"passphrase\":\"$PASS\",\"overwrite\":true}"
rpc_post seed2 /api/v1/wallet/unlock \
    "{\"passphrase\":\"$PASS\",\"timeout_secs\":600}"

addresses=$(rpc seed2 /api/v1/wallet/addresses)
if ! printf '%s' "$addresses" | grep -q "\"address\":\"$Q_ADDRESS\".*\"balance\":10000000000"; then
    echo "FAIL: Q balance missing after the faucet claim: $addresses" >&2
    exit 1
fi

# 150 VTR cannot be covered by either 100 VTR drip alone, so the send must
# spend the V P2PKH output and the Q P2PQH output together.
sent=$(rpc_post seed2 /api/v1/wallet/send \
    "{\"to_address\":\"VQ2BZDB3MzX5CEKVCoFJpzqw4eisdEMJHh\",\"amount_satoshis\":150000000,\"passphrase\":\"$PASS\"}")
send_txid=$(printf '%s' "$sent" | sed -n 's/.*"txid":"\([0-9a-f]*\)".*/\1/p')
[ -n "$send_txid" ] || { echo "FAIL: send response: $sent" >&2; exit 1; }
echo "follower sent $send_txid"

confirmed=0
for _ in $(seq 1 60); do
    tx=$(rpc seed1 "/api/v1/blockchain/tx/$send_txid" || true)
    if printf '%s' "$tx" | grep -q '"block_height":[0-9]'; then confirmed=1; break; fi
    sleep 1
done
[ "$confirmed" = "1" ] || { echo "FAIL: producer did not confirm the follower send" >&2; compose logs --tail 50 >&2; exit 1; }
echo "PASS: compose public testnet faucet, proxy allowlist, sync, and send"
