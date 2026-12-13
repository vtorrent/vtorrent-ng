#!/usr/bin/env bash
# Post a daily ntfy digest for the running soak window.
#
#   SOAK_NAME=release-aa52b27 SOAK_RPC_BASE=25950 \
#   SOAK_API_KEY_FILE=target/release-aa52b27-secrets/api-key \
#   SOAK_EVIDENCE=target/release-aa52b27 \
#   SOAK_WINDOW_START=1796906660 \
#   SOAK_NTFY_URL=https://ntfy.sh/VTRSoakStatus \
#   scripts/soak-digest.sh
#
# Read-only. Only aggregate diagnostics are sent, never raw logs or wallet data.
set -euo pipefail

name="${SOAK_NAME:?set SOAK_NAME}"
rpc_base="${SOAK_RPC_BASE:?set SOAK_RPC_BASE}"
key_file="${SOAK_API_KEY_FILE:?set SOAK_API_KEY_FILE}"
evidence="${SOAK_EVIDENCE:?set SOAK_EVIDENCE}"
window_start="${SOAK_WINDOW_START:?set SOAK_WINDOW_START}"
ntfy="${SOAK_NTFY_URL:?set SOAK_NTFY_URL}"
required="${SOAK_REQUIRED_SECS:-604800}"
api_key="$(cat "$key_file")"

now=$(date +%s)
elapsed=$((now - window_start))
end=$((window_start + required))
remaining=$((end - now))
(( remaining > 0 )) || remaining=0

obs=0
failures=0
last_text="never"
last_age=999999
if [[ -f "$evidence/last-observation-epoch" ]]; then
    last="$(cat "$evidence/last-observation-epoch")"
    if [[ "$last" =~ ^[0-9]+$ ]]; then
        last_age=$((now - last))
        last_text="$((last_age / 60))m"
    fi
fi
if [[ -f "$evidence/observations.md" ]]; then
    obs="$(grep -c "candidate observation (${name}," "$evidence/observations.md" || true)"
    failures="$(grep -cE '^- \*\*.*\*\*$|^- Tip agreement: \*\*NO\*\*|^- Prometheus range is incomplete' \
        "$evidence/observations.md" || true)"
fi
max_gap=0
if [[ -f "$evidence/observations.md" ]]; then
    max_gap="$(python3 -c '
import re, sys
from datetime import datetime

text = open(sys.argv[1], encoding="utf-8").read()
stamps = sorted(datetime.strptime(value, "%Y-%m-%dT%H:%M:%SZ") for value in re.findall(
    r"Read-only check at `(\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}Z)`", text))
gaps = [(b - a).total_seconds() / 60 for a, b in zip(stamps, stamps[1:])]
print(int(max(gaps, default=0)))
' "$evidence/observations.md" 2>/dev/null || echo 0)"
fi
[[ "$max_gap" =~ ^[0-9]+$ ]] || max_gap=0

declare -a heights=()
declare -a btcs=()
declare -a restarts=()
synced_ok=0

for i in 1 2 3; do
    port=$((rpc_base + i))
    info="$(curl -s --max-time 5 -H "X-Api-Key: ${api_key}" \
        "http://127.0.0.1:${port}/api/v1/info" || true)"
    height="$(echo "$info" | grep -o '"block_height":[0-9]*' | cut -d: -f2 || true)"
    btc="$(curl -s --max-time 5 -H "X-Api-Key: ${api_key}" \
        "http://127.0.0.1:${port}/api/v1/btc/status" || true)"
    btc_height="$(echo "$btc" | grep -o '"best_height":[0-9]*' | cut -d: -f2 || true)"
    btc_synced="$(echo "$btc" | grep -o '"synced":[a-z]*' | cut -d: -f2 || true)"
    restart="$(docker inspect -f '{{.RestartCount}}' "${name}-${i}" 2>/dev/null || true)"

    heights+=("${height:-?}")
    btcs+=("${btc_height:-?}")
    restarts+=("${restart:-?}")
    [[ "$btc_synced" == "true" ]] && synced_ok=$((synced_ok + 1))
done

height_list="${heights[0]},${heights[1]},${heights[2]}"
btc_list="${btcs[0]},${btcs[1]},${btcs[2]}"
restart_list="${restarts[0]},${restarts[1]},${restarts[2]}"

attention=0
btc_health="$(python3 "$(dirname "$0")/soak-btc-health.py" "${PROM_URL:-http://127.0.0.1:23973}" \
    "${SOAK_PROM_INSTANCES:-candidate1:22525 candidate2:22525 candidate3:22525}" "$elapsed")" || attention=1
btc_health="$(sed -E 's/^- BTC [^ ]+: //' <<<"$btc_health" | paste -sd ';')"
since=$((now - 86400))
(( since >= window_start )) || since=$window_start
diagnostics=()
for i in 1 2 3; do
    if counts=$(docker logs --since "$since" "${name}-${i}" 2>&1 | awk '
        /vtorrent_p2p/ && /WARN/ {warn++}
        /Reorg: fork point at height/ {reorg++}
        END {printf "%d/%d",warn,reorg}'); then
        diagnostics+=("$counts")
    else
        diagnostics+=("?/?")
        attention=1
    fi
done
[[ "$failures" != "0" ]] && attention=1
(( obs == 0 )) && attention=1
(( last_age > 7200 )) && attention=1
(( max_gap > 120 )) && attention=1
[[ "$synced_ok" != "3" ]] && attention=1
[[ "$restart_list" != "0,0,0" ]] && attention=1
for value in "${heights[@]}" "${btcs[@]}"; do
    [[ "$value" == "?" ]] && attention=1
done

if (( attention == 0 )); then
    status="OK"
    priority="default"
    tags="white_check_mark"
else
    status="ATTENTION"
    priority="high"
    tags="warning"
fi

body="candidate=${name} status=${status} elapsed=$((elapsed / 3600))h/$((required / 3600))h remaining=$((remaining / 3600))h heights=${height_list} btc=${btc_list} synced=${synced_ok}/3 observations=${obs} failures=${failures} last_obs=${last_text} max_gap=${max_gap}m restarts=${restart_list} window_end=$(date -u -d "@${end}" +%Y-%m-%dT%H:%M:%SZ)"
body+=" btc_health=[${btc_health:-unavailable}] p2p_warnings/reorgs_24h=${diagnostics[*]}"
echo "$body"
curl -fsS -m 10 \
    -H "Title: vTorrent soak daily: ${name} (${status})" \
    -H "Priority: ${priority}" \
    -H "Tags: ${tags}" \
    -d "$body" \
    "$ntfy" >/dev/null
