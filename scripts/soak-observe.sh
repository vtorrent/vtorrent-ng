#!/usr/bin/env bash
# Daily soak observation: read-only evidence collection for the 7-day window.
#
# Usage: scripts/soak-observe.sh [window_start_epoch]
#
# Prints a markdown block ready to append to docs/soak-log.md. Read-only: it
# never restarts, redeploys, or writes to the fleet. The window start defaults
# to 2026-09-21T01:58:13Z (the first post-recovery stake; see docs/soak-log.md).
#
# Evidence collected:
#   - per-node height, tip hash agreement, syncing, connections, mempool
#   - staking status and blocks staked in the window
#   - block cadence (min/median/max) within the window
#   - Prometheus scrape coverage and gaps >30s since the window start
#   - ERROR/panic/reorg/rollback counts and container restart counts
#   - memory RSS per node
#   - BTC SPV status
#
# Exit code is non-zero if any node is down or the fleet disagrees on the tip,
# so it can gate a cron job.

set -euo pipefail

WINDOW_START="${1:-1790140560}" # 2026-09-23T05:16:00Z (first post-redeploy stake)
# The fleet is discovered from docker rather than hardcoded. The `vtr-node*`
# older runs are `vtr-node*` and `review-rc15*`; the release window is `review-rc22-*`. Reporting
# on the wrong fleet is worse than reporting nothing, so this prefers discovery
# and fails loudly otherwise.
SOAK_PREFIX="${SOAK_PREFIX:-review-rc22}"
SOAK_RPC_PORT="${SOAK_RPC_PORT:-22525}"
mapfile -t SOAK_CONTAINERS < <(
    docker ps --filter "name=^${SOAK_PREFIX}-[0-9]+$" --format '{{.Names}}' | sort -V
)
if [ "${#SOAK_CONTAINERS[@]}" -eq 0 ]; then
    echo "no containers matching ${SOAK_PREFIX}-N; set SOAK_PREFIX" >&2
    exit 1
fi
NODES=()
for _name in "${SOAK_CONTAINERS[@]}"; do
    _port=$(docker inspect "$_name" --format \
        '{{range $k,$v := .NetworkSettings.Ports}}{{if eq $k "'"${SOAK_RPC_PORT}"'/tcp"}}{{(index $v 0).HostPort}}{{end}}{{end}}')
    NODES+=("${_port}:${_name}")
done
PRIMARY_PORT="${NODES[0]%%:*}"
PRIMARY_NAME="${SOAK_CONTAINERS[0]}"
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
PROM="${PROM_URL:-http://127.0.0.1:9090}"

now_epoch=$(date +%s)
now_iso=$(date -u +%Y-%m-%dT%H:%MZ)
window_hours=$(( (now_epoch - WINDOW_START) / 3600 ))
since_iso=$(date -u -d "@${WINDOW_START}" +%Y-%m-%dT%H:%M:%SZ)

fail=0
declare -A HEIGHTS
declare -A HASHES

echo "## $(date -u +%Y-%m-%d) — daily observation (window +${window_hours}h)"
echo
echo "Read-only check at \`${now_iso}\` (window start \`$(date -u -d "@${WINDOW_START}" +%Y-%m-%dT%H:%M:%SZ)\`)."
echo

# ── Per-node state ───────────────────────────────────────────────────────────
for entry in "${NODES[@]}"; do
    port="${entry%%:*}"
    name="${entry##*:}"
    info=$(curl -s --max-time 3 "http://127.0.0.1:${port}/api/v1/info" || true)
    if [[ -z "$info" ]]; then
        echo "- **${name} DOWN** (no response on :${port})"
        fail=1
        continue
    fi
    height=$(echo "$info" | grep -o '"block_height":[0-9]*' | cut -d: -f2)
    hash=$(echo "$info" | grep -o '"best_block_hash":"[0-9a-f]*"' | cut -d: -f2 | tr -d '"')
    conns=$(echo "$info" | grep -o '"connections":[0-9]*' | cut -d: -f2)
    syncing=$(echo "$info" | grep -o '"syncing":[a-z]*' | cut -d: -f2)
    mempool=$(echo "$info" | grep -o '"mempool_size":[0-9]*' | cut -d: -f2)
    HEIGHTS[$name]=$height
    HASHES[$name]=$hash
    mem=$(docker stats --no-stream --format '{{.MemUsage}}' "$name" 2>/dev/null | awk '{print $1}' || echo "?")
    echo "- ${name}: height **${height}**, hash \`${hash:0:16}…\`, syncing=${syncing}, connections=${conns}, mempool=${mempool}, container_mem=${mem}"
    if [[ "$mem" != "?" ]]; then
        mem_mib=$(echo "$mem" | awk '{ v=$1; if (v ~ /GiB$/) { sub(/GiB$/,"",v); print v*1024 } else if (v ~ /MiB$/) { sub(/MiB$/,"",v); print v } else if (v ~ /KiB$/) { sub(/KiB$/,"",v); print v/1024 } else { print 0 } }')
        if awk -v m="$mem_mib" 'BEGIN{exit !(m>220)}'; then
            echo "  - **${name} container memory ${mem} exceeds the 220 MiB soak budget**"
            fail=1
        fi
    fi
done
echo

# ── Tip agreement ────────────────────────────────────────────────────────────
# The nodes are queried sequentially, so a block propagating between two
# requests can show a transient one-height disagreement. Re-read once before
# declaring a real disagreement.
if [[ "$(printf '%s\n' "${HEIGHTS[@]}" | sort -u | wc -l)" -ne 1 ]]; then
    sleep 5
    for entry in "${NODES[@]}"; do
        port="${entry%%:*}"
        name="${entry##*:}"
        info=$(curl -s --max-time 3 "http://127.0.0.1:${port}/api/v1/info" || true)
        [[ -z "$info" ]] && continue
        HEIGHTS[$name]=$(echo "$info" | grep -o '"block_height":[0-9]*' | cut -d: -f2)
        HASHES[$name]=$(echo "$info" | grep -o '"best_block_hash":"[0-9a-f]*"' | cut -d: -f2 | tr -d '"')
    done
    # The per-node lines above are from the first read; report the re-read so the
    # displayed heights match the verdict.
    echo "- (re-read after a transient lag: $(for n in "${!HEIGHTS[@]}"; do printf '%s=%s ' "$n" "${HEIGHTS[$n]}"; done))"
fi
unique_heights=$(printf '%s\n' "${HEIGHTS[@]}" | sort -u | wc -l)
unique_hashes=$(printf '%s\n' "${HASHES[@]}" | sort -u | wc -l)
if [[ "$unique_heights" -eq 1 && "$unique_hashes" -eq 1 ]]; then
    echo "All three nodes agree on height and tip hash."
else
    echo "**DISAGREEMENT**: ${unique_heights} distinct heights, ${unique_hashes} distinct hashes."
    fail=1
fi
echo

# ── Staking ──────────────────────────────────────────────────────────────────
# Staking runs on whichever node holds the wallet, so report every node rather
# than sampling one: a single sample of the non-staking node reads as "staking
# disabled" on a healthy fleet.
staking_active=0
for entry in "${NODES[@]}"; do
    port="${entry%%:*}"
    name="${entry##*:}"
    staking=$(curl -s --max-time 3 -H "X-Api-Key: ${API_KEY}" \
        "http://127.0.0.1:${port}/api/v1/staking/status" || true)
    if [[ -z "$staking" ]]; then
        echo "- ${name}: **staking status unavailable**"
        fail=1
        continue
    fi
    enabled=$(echo "$staking" | grep -o '"enabled":[a-z]*' | cut -d: -f2)
    owned=$(echo "$staking" | grep -o '"owned":[a-z]*' | cut -d: -f2)
    utxos=$(echo "$staking" | grep -o '"eligible_utxos":[0-9]*' | cut -d: -f2)
    staked=$(echo "$staking" | grep -o '"blocks_staked":[0-9]*' | cut -d: -f2)
    echo "- ${name}: staking enabled=${enabled}, owned=${owned}, eligible UTXOs=${utxos}, blocks staked this run=${staked}."
    if [[ "$enabled" == "true" ]]; then staking_active=$((staking_active + 1)); fi
done
if [[ "$staking_active" -eq 0 ]]; then
    echo "- **No node reports staking enabled**"
    fail=1
fi
echo

# ── Block cadence within the window ──────────────────────────────────────────
cadence=$(docker logs --since "$since_iso" "$PRIMARY_NAME" 2>&1 \
    | sed 's/\x1b\[[0-9;]*m//g' \
    | grep 'Block accepted' \
    | sed -E 's/.*height=([0-9]+).*timestamp=([0-9]+).*/\1 \2/' \
    | sort -n -k1 -u \
    | python3 -c "
import sys, statistics
rows=[l.split() for l in sys.stdin if l.strip()]
seen={}
for h,t in rows: seen[int(h)]=int(t)
ws=${WINDOW_START}
hs=[h for h in sorted(seen) if seen[h]>=ws]
ts=[seen[h] for h in hs]
diffs=[ts[i+1]-ts[i] for i in range(len(ts)-1)]
if diffs:
    slow=sum(1 for d in diffs if d>120)
    print(f'n={len(diffs)} min={min(diffs)} median={statistics.median(diffs)} max={max(diffs)} mean={round(statistics.mean(diffs),1)} slow(>120s)={slow}')
else:
    print('no blocks in window')
" 2>/dev/null || echo "unavailable")
echo "- Block cadence within the window: ${cadence}."
median=$(echo "$cadence" | grep -o 'median=[0-9.]*' | cut -d= -f2 || true)
max_interval=$(echo "$cadence" | grep -o 'max=[0-9.]*' | cut -d= -f2 || true)
if [[ -n "$median" ]] && awk -v m="$median" 'BEGIN{exit !(m>90)}'; then
    echo "- **Median cadence ${median}s exceeds 90s**"
    fail=1
fi
if [[ -n "$max_interval" ]] && awk -v m="$max_interval" 'BEGIN{exit !(m>300)}'; then
    echo "- **Maximum cadence ${max_interval}s exceeds 300s**"
    fail=1
fi
if [[ "$cadence" == *"no blocks in window"* ]] && [[ "$window_hours" -ge 1 ]]; then
    echo "- **No blocks in the soak window**"
    fail=1
fi
echo

# ── Prometheus coverage ──────────────────────────────────────────────────────
# Give the fleet an explicit two-minute startup grace. The first post-upgrade
# stake can land while a node's healthcheck is still settling; that is not an
# in-window outage. Coverage starts after the grace, and the grace is reported.
STARTUP_GRACE=120
coverage_start=$(( WINDOW_START + STARTUP_GRACE ))
grace_active=0
if [[ "$now_epoch" -lt "$coverage_start" ]]; then
    grace_active=1
fi
# Prometheus caps a query at 11,000 points per series, so widen the step as the
# window grows (15 s for short windows, coarser for multi-day ones).
prom_step=$(( (now_epoch - coverage_start) / 10000 ))
[[ "$prom_step" -lt 15 ]] && prom_step=15
if [[ "$grace_active" -eq 1 ]]; then
    coverage="  - startup grace: Prometheus coverage begins at $(date -u -d "@${coverage_start}" +%Y-%m-%dT%H:%M:%SZ)"
else
    coverage=$(curl -s --max-time 10 "${PROM}/api/v1/query_range?query=up%7Bjob%3D%22vtorrent-nodes%22%7D&start=${coverage_start}&end=${now_epoch}&step=${prom_step}s" \
        | python3 -c "
import json,sys
d=json.load(sys.stdin)
expected=(${now_epoch}-${coverage_start})//${prom_step}+1
for r in d['data']['result']:
    vals=r['values']
    downs=sum(1 for _,v in vals if float(v)==0)
    gaps=0; prev=None
    for ts,_ in vals:
        if prev is not None and float(ts)-prev>2*${prom_step}: gaps+=1
        prev=float(ts)
    print(f\"  - {r['metric']['instance']}: {len(vals)}/{expected} samples, down={downs}, gaps>30s={gaps}\")
" 2>/dev/null || echo "  - Prometheus unavailable")
fi
echo "- Prometheus since window start (after ${STARTUP_GRACE}s startup grace):"
echo "$coverage"
if [[ "$grace_active" -eq 0 ]]; then
    down_total=$(echo "$coverage" | grep -o 'down=[0-9]*' | cut -d= -f2 | awk '{s+=$1} END{print s+0}' || true)
    gaps_total=$(echo "$coverage" | grep -o 'gaps>[0-9]*s=[0-9]*' | cut -d= -f2 | awk '{s+=$1} END{print s+0}' || true)
    if [[ "${down_total:-0}" -gt 0 ]]; then
        echo "- **Prometheus down samples: ${down_total}**"
        fail=1
    fi
    if [[ "${gaps_total:-0}" -gt 0 ]]; then
        echo "- **Prometheus scrape gaps: ${gaps_total}**"
        fail=1
    fi
    series_count=$(echo "$coverage" | grep -c '^  - ' || true)
    if [[ "$series_count" -ne 3 ]]; then
        echo "- **Prometheus evidence incomplete: ${series_count}/3 node series**"
        fail=1
    fi
fi
echo

# ── Errors and restarts ──────────────────────────────────────────────────────
echo "- Errors since window start:"
for entry in "${NODES[@]}"; do
    name="${entry##*:}"
    # Errors only. Depth-1 reorgs are routine at one-second block times and are
    # logged at WARN/INFO; counting them made a healthy fleet look broken. A
    # deep reorg or an actual ERROR/panic still fails the check.
    errs=$(docker logs --since "$since_iso" "$name" 2>&1 \
        | sed 's/\x1b\[[0-9;]*m//g' \
        | grep -cE ' ERROR |panic' || true)
    deep_reorgs=$(docker logs --since "$since_iso" "$name" 2>&1 \
        | sed 's/\x1b\[[0-9;]*m//g' \
        | grep -oE 'Reorg depth [0-9]+' | grep -oE '[0-9]+$' \
        | awk '$1 > 2' | wc -l || true)
    total_reorgs=$(docker logs --since "$since_iso" "$name" 2>&1 \
        | sed 's/\x1b\[[0-9;]*m//g' \
        | grep -cE 'Reorg: fork point' || true)
    restarts=$(docker inspect "$name" --format '{{.RestartCount}}' 2>/dev/null || echo "?")
    echo "  - ${name}: errors=${errs}, panics/deep-reorgs=${deep_reorgs}, reorgs=${total_reorgs}, restarts=${restarts}"
    if [[ "$errs" =~ ^[0-9]+$ ]] && [[ "$errs" -gt 0 ]]; then fail=1; fi
    if [[ "$deep_reorgs" =~ ^[0-9]+$ ]] && [[ "$deep_reorgs" -gt 0 ]]; then fail=1; fi
    if [[ "$restarts" =~ ^[0-9]+$ ]] && [[ "$restarts" -gt 0 ]]; then fail=1; fi
done
echo

# ── BTC SPV ──────────────────────────────────────────────────────────────────
btc=$(curl -s --max-time 3 -H "X-Api-Key: ${API_KEY}" \
    "http://127.0.0.1:${PRIMARY_PORT}/api/v1/btc/status" || true)
if [[ -n "$btc" ]]; then
    btc_height=$(echo "$btc" | grep -o '"best_height":[0-9]*' | cut -d: -f2)
    btc_synced=$(echo "$btc" | grep -o '"synced":[a-z]*' | cut -d: -f2)
    btc_initialized=$(echo "$btc" | grep -o '"initialized":[a-z]*' | cut -d: -f2 || true)
    echo "- BTC SPV: height=${btc_height}, synced=${btc_synced}, initialized=${btc_initialized}."
    if [[ "$btc_initialized" == "true" && "$btc_synced" != "true" ]]; then
        echo "- **BTC SPV is initialized but not synced**"
        fail=1
    fi
fi
echo
signoff=$(date -u -d "@$(( WINDOW_START + 604800 ))" +%Y-%m-%dT%H:%MZ)
echo "Earliest sign-off: **${signoff}** (window start + 7 days). Next daily observation due $(date -u -d 'tomorrow' +%Y-%m-%d)."

exit "$fail"
