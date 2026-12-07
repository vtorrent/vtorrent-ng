# Two-node overlay discovery smoke test.
#
# Proves the full discovery path on a private Docker network:
#   1. node-b dials node-a over P2P (`--seed`),
#   2. both exchange `overlayaddr` PEX messages after the P2P handshake,
#   3. node-b punches node-a's advertised overlay endpoint over UDP 22526,
#   4. both sides complete the hybrid X25519 + ML-KEM handshake.
#
# STUN is bypassed with `--overlay-addr` so the result does not depend on a
# public STUN server or host NAT. Public bootstrap is disabled; the only
# candidate source is the explicit seed plus PEX, so a pass is attributable to
# the discovery code and not to GitHub/DHT.
#
# Usage:
#   ./scripts/smoke/overlay-discovery.sh
#
# Requires Docker and the `vtorrent/node:pq-overlay` image (override with
# VTORRENT_OVERLAY_IMAGE).

set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
COMPOSE_FILE="$REPO_ROOT/docker/testnet/docker-compose.overlay-smoke.yml"
PROJECT="vtr-overlay-smoke"
IMAGE="${VTORRENT_OVERLAY_IMAGE:-vtorrent/node:pq-overlay}"

compose() {
    VTORRENT_OVERLAY_IMAGE="$IMAGE" docker compose -p "$PROJECT" -f "$COMPOSE_FILE" "$@"
}

cleanup() {
    compose down -v --remove-orphans >/dev/null 2>&1 || true
}
trap cleanup EXIT

if ! docker image inspect "$IMAGE" >/dev/null 2>&1; then
    echo "FAIL: image $IMAGE not found; build it with:" >&2
    echo "  git archive HEAD | docker build -f docker/Dockerfile -t $IMAGE -" >&2
    exit 1
fi

cleanup
compose up -d

rpc_ready() {
    local service="$1"
    compose exec -T "$service" \
        curl -sf http://127.0.0.1:22525/api/v1/info >/dev/null 2>&1
}

wait_for() {
    local description="$1" timeout="$2"
    shift 2
    local deadline=$((SECONDS + timeout))
    while (( SECONDS < deadline )); do
        if "$@" >/dev/null 2>&1; then
            return 0
        fi
        sleep 2
    done
    echo "FAIL: timed out waiting for $description" >&2
    echo "=== node-a log tail ===" >&2
    compose logs --tail 60 node-a >&2 || true
    echo "=== node-b log tail ===" >&2
    compose logs --tail 60 node-b >&2 || true
    return 1
}

wait_for "node-a RPC" 90 rpc_ready node-a
wait_for "node-b RPC" 90 rpc_ready node-b

log_has() {
    local logs
    logs=$(compose logs --no-color node-a node-b 2>&1 || true)
    grep -q "$1" <<<"$logs"
}

both_connected() {
    local count
    count=$(compose logs --no-color node-a node-b 2>&1 | grep -c "Overlay: peer connected" || true)
    test "$count" -ge 2
}

wait_for "node-b overlay handshake" 120 log_has "Hole punch succeeded"
wait_for "node-a accepted the punch" 60 log_has "Authenticated hole punch established"
wait_for "both sides report a connected overlay peer" 60 both_connected

if ! log_has "Overlay advertised address"; then
    echo "FAIL: --overlay-addr did not reach the overlay" >&2
    compose logs --tail 60 >&2
    exit 1
fi

if ! log_has "Received overlayaddr"; then
    echo "FAIL: no PEX overlayaddr exchange observed" >&2
    compose logs --tail 60 >&2
    exit 1
fi

if log_has "GitHub bootstrap" || log_has "91.98.80.38"; then
    echo "FAIL: public bootstrap ran despite --no-bootstrap" >&2
    compose logs --tail 60 >&2
    exit 1
fi

echo "PASS: PEX discovery and hybrid overlay handshake completed in both directions"
