#!/usr/bin/env bash
# Soak test status: height / peers / memory for the running docker fleet.
# Usage: scripts/soak-status.sh
#
# The fleet is discovered from docker by container-name prefix rather than being
# hardcoded, and the RPC port is read from each container. A stale port list is
# how an observation ends up reporting on the wrong fleet: the `vtr-node*`
# older runs are `vtr-node*` and `review-rc15*`; the release window is `review-rc22-*`.

set -euo pipefail

PREFIX="${SOAK_PREFIX:-review-rc22}"
# The release fleet reads its key from a file mounted at /run/vtr-api-key and
# exposed on the host under target/review-rc22-secrets. A wrong key returns 401
# with an empty body, which reads as "endpoint missing" in a summary line.
API_KEY="${VTORRENT_RPC_KEY:-${SOAK_API_KEY:-}}"
if [ -z "$API_KEY" ] && [ -r "${SOAK_KEY_FILE:-target/review-rc22-secrets/api-key}" ]; then
    API_KEY=$(cat "${SOAK_KEY_FILE:-target/review-rc22-secrets/api-key}")
fi
if [ -z "$API_KEY" ]; then
    echo "no API key: set VTORRENT_RPC_KEY or SOAK_KEY_FILE" >&2
    exit 1
fi

mapfile -t NAMES < <(
    docker ps --filter "name=^${PREFIX}-[0-9]+$" --format '{{.Names}}' | sort -V
)
if [ "${#NAMES[@]}" -eq 0 ]; then
    echo "no containers matching ${PREFIX}-N" >&2
    exit 1
fi

rpc_port() {
    docker inspect "$1" --format \
        '{{range $k,$v := .NetworkSettings.Ports}}{{if eq $k "'"${SOAK_RPC_PORT:-22525}"'/tcp"}}{{(index $v 0).HostPort}}{{end}}{{end}}'
}

for name in "${NAMES[@]}"; do
    port=$(rpc_port "$name")
    if [ -z "$port" ]; then
        echo "${name} :?  NO RPC PORT"
        continue
    fi
    info=$(curl -s --max-time 3 "http://127.0.0.1:${port}/api/v1/info" || true)
    if [ -z "$info" ]; then
        echo "${name} :${port}  DOWN"
        continue
    fi
    peers=$(curl -s --max-time 3 -H "X-Api-Key: ${API_KEY}" \
        "http://127.0.0.1:${port}/api/v1/peers" | grep -o '"count":[0-9]*' | cut -d: -f2 || true)
    height=$(echo "$info" | grep -o '"block_height":[0-9]*' | cut -d: -f2)
    conns=$(echo "$info" | grep -o '"connections":[0-9]*' | cut -d: -f2)
    mem=$(docker stats --no-stream --format '{{.MemUsage}}' "$name" 2>/dev/null | awk '{print $1}' || true)
    echo "${name} :${port}  height=${height}  connections=${conns}  peers_seen=${peers:-?}  mem=${mem:-?}"
done

echo "────"
docker ps --filter "name=^${PREFIX}-" --format '{{.Names}}: {{.Status}}'
