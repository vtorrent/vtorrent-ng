#!/usr/bin/env bash
# Run the producer preflight and alert only on a stale/fork result.
#
# Exit 2 (producer RPC unavailable) is expected during a planned replay and is
# logged without an alert. Exit 1 (stale or fork) means the faucet could serve
# the wrong chain and must page.
#
# Install on the seed host:
#   /opt/vtorrent-public-testnet/preflight.sh
#   /opt/vtorrent-public-testnet/preflight-alert.sh
#   /etc/cron.d/vtr-testnet-preflight:
#     */10 * * * * root /opt/vtorrent-public-testnet/preflight-alert.sh
set -euo pipefail

PREFLIGHT="${PREFLIGHT:-/opt/vtorrent-public-testnet/preflight.sh}"
NTFY_URL="${NTFY_URL:-https://ntfy.sh/VTRSoakStatus}"
LOG="${LOG:-/var/log/vtr-testnet-preflight.log}"

{
    echo "== $(date -u +%FT%TZ) =="
    set +e
    "$PREFLIGHT"
    status=$?
    set -e
    echo "exit=$status"
    if [ "$status" -eq 1 ]; then
        message="vTorrent producer preflight failed (stale or fork) at $(date -u +%FT%TZ)"
        curl -fsS -m 10 \
            -H "Title: vTorrent producer preflight failed" \
            -H "Priority: high" \
            -H "Tags: warning" \
            -d "$message" \
            "$NTFY_URL" >/dev/null || true
    fi
    exit 0
} >> "$LOG" 2>&1
