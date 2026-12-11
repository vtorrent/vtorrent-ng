#!/usr/bin/env bash
# Observe an isolated release-candidate fleet for the exact-image soak.
#
#   SOAK_NAME=review-9533a2c SOAK_RPC_BASE=23950 \
#   SOAK_API_KEY_FILE=target/review-9533a2c-secrets/api-key \
#   SOAK_EVIDENCE="$PWD/target/release-9533a2c" \
#   SOAK_NTFY_URL=https://ntfy.sh/... SOAK_DEADMAN_URL=https://hc-ping.com/... \
#   scripts/soak-observe-candidate.sh [window_start_epoch]
#
# Read-only. Appends a markdown block to $SOAK_EVIDENCE/observations.md and
# exits non-zero if a node is down, tips disagree, or a container restarted.
#
# Prometheus coverage is checked per instance. SOAK_PROM_INSTANCES overrides the
# expected series labels (default: candidate1:22525 candidate2:22525
# candidate3:22525); each must have no `down` sample and at most 5% missing
# samples over the window.
set -euo pipefail

name="${SOAK_NAME:?set SOAK_NAME}"
rpc_base="${SOAK_RPC_BASE:?set SOAK_RPC_BASE}"
key_file="${SOAK_API_KEY_FILE:?set SOAK_API_KEY_FILE}"
evidence="${SOAK_EVIDENCE:?set SOAK_EVIDENCE}"
window_start="${1:-${SOAK_WINDOW_START:-}}"
if [[ -z "$window_start" ]]; then
    echo "set a window start epoch or pass it as the first argument" >&2
    exit 2
fi
api_key="$(cat "$key_file")"
prom="${PROM_URL:-http://127.0.0.1:23973}"

# Prometheus starts scraping after the fleet is up, so the first scrape of the
# window is later than window_start. Counting those minutes as "missing data"
# failed the very first observation of every new window.
startup_grace="${SOAK_STARTUP_GRACE:-300}"
range_start=$((window_start + startup_grace))

# The window must not start before the fleet did. A hand-entered start that is
# earlier than the containers makes the window look older than the image has
# actually run, which would allow a sign-off that has not been earned.
container_started=$(docker inspect "${name}-1" --format '{{.State.StartedAt}}' 2>/dev/null || true)
if [[ -n "$container_started" ]]; then
    started_epoch=$(date -u -d "$container_started" +%s 2>/dev/null || echo 0)
    if (( started_epoch > 0 && window_start < started_epoch - 60 )); then
        echo "error: window start $(date -u -d "@${window_start}" +%FT%TZ) precedes the fleet start $(date -u -d "@${started_epoch}" +%FT%TZ)" >&2
        echo "       use the created_at from deployment.txt; the window cannot be older than the image" >&2
        exit 3
    fi
fi

now_epoch=$(date +%s)
now_iso=$(date -u +%Y-%m-%dT%H:%M:%SZ)
since_iso=$(date -u -d "@${window_start}" +%Y-%m-%dT%H:%M:%SZ)
elapsed=$(( (now_epoch - window_start) / 3600 ))
elapsed_secs=$(( now_epoch - window_start ))

fail=0
declare -a heights=()
declare -a hashes=()
declare -a notes=()
out="$evidence/observations.md"
mkdir -p "$evidence"

{
    echo "## $(date -u +%Y-%m-%d) — candidate observation (${name}, +${elapsed}h)"
    echo
    echo "Read-only check at \`${now_iso}\` (window start \`${since_iso}\`)."
    echo
} >> "$out"

declare -a peers_arr=()
declare -a staking_arr=()
declare -a btc_height_arr=()
declare -a btc_synced_arr=()
declare -a rss_arr=()
declare -a restarts_arr=()

for i in 1 2 3; do
    port=$((rpc_base + i))
    container="${name}-${i}"
    info="$(curl -fsS --max-time 10 -H "X-Api-Key: $api_key" \
        "http://127.0.0.1:${port}/api/v1/info")" || { fail=1; info='{}'; }
    height="$(python3 -c 'import json,sys; print(json.load(sys.stdin).get("block_height","?"))' <<<"$info")"
    peers="$(python3 -c 'import json,sys; print(json.load(sys.stdin).get("connections","?"))' <<<"$info")"
    hash="$(python3 -c 'import json,sys; print(json.load(sys.stdin).get("best_block_hash",""))' <<<"$info")"
    heights+=("$height")
    hashes+=("$hash")
    peers_arr+=("$peers")

    staking="$(curl -fsS --max-time 10 -H "X-Api-Key: $api_key" \
        "http://127.0.0.1:${port}/api/v1/staking/status")" || { fail=1; staking='{}'; }
    staking_state="$(python3 -c 'import json,sys; d=json.load(sys.stdin); print("on" if d.get("enabled") else "off")' <<<"$staking")"
    staking_arr+=("$staking_state")
    btc="$(curl -fsS --max-time 10 -H "X-Api-Key: $api_key" \
        "http://127.0.0.1:${port}/api/v1/btc/status")" || { fail=1; btc='{}'; }
    btc_height="$(python3 -c 'import json,sys; print(json.load(sys.stdin).get("best_height","?"))' <<<"$btc")"
    btc_synced="$(python3 -c 'import json,sys; print(json.load(sys.stdin).get("synced","?"))' <<<"$btc")"
    btc_height_arr+=("$btc_height")
    btc_synced_arr+=("$btc_synced")
    rss="$(docker stats --no-stream --format '{{.MemUsage}}' "$container" 2>/dev/null | cut -d/ -f1 | tr -d ' ' || echo '?')"
    restarts="$(docker inspect -f '{{.RestartCount}}' "$container" 2>/dev/null || echo '?')"
    rss_arr+=("$rss")
    restarts_arr+=("$restarts")
    [[ "$restarts" == "0" ]] || fail=1

    if [[ "$height" == "?" || -z "$height" ]]; then
        notes+=("$container did not report a block height")
        fail=1
    fi
    if [[ "$peers" == "?" || -z "$peers" ]]; then
        notes+=("$container did not report its peer count")
        fail=1
    elif [[ "$peers" == "0" ]] && (( elapsed_secs > startup_grace )); then
        notes+=("$container has 0 peers after ${elapsed_secs}s")
        fail=1
    fi
    if [[ "$btc_synced" != "True" && "$btc_synced" != "true" ]] && (( elapsed_secs > 900 )); then
        notes+=("$container BTC SPV is not synced after ${elapsed_secs}s")
        fail=1
    fi
    if [[ "$btc_height" == "?" || -z "$btc_height" ]]; then
        notes+=("$container did not report a BTC height")
        fail=1
    fi

    # Tip agreement alone does not prove the chain is advancing: a stalled
    # staking set leaves every node on the same frozen tip. The regtest fleet
    # targets a block per minute, so three unchanged hourly readings mean the
    # chain has stopped producing.
    if [[ "$height" =~ ^[0-9]+$ ]]; then
        state="$evidence/chain-height-${i}"
        chain_prev=-1
        chain_stall=0
        if [[ -f "$state" ]]; then
            read -r chain_prev chain_stall < "$state" || true
            [[ "$chain_prev" =~ ^[0-9]+$ ]] || chain_prev=-1
            [[ "$chain_stall" =~ ^[0-9]+$ ]] || chain_stall=0
        fi
        if [[ "$chain_prev" == "$height" ]]; then
            chain_stall=$((chain_stall + 1))
        else
            chain_stall=0
        fi
        printf '%s %s\n' "$height" "$chain_stall" > "$state"
        if (( chain_stall >= 3 )); then
            notes+=("$container chain height has not advanced for ${chain_stall} observations (still ${height})")
            fail=1
        fi
    fi

    # `synced` can stay true while the header tip is frozen: the client still
    # believes it has the best header it ever saw. Track the height per node;
    # an hourly observation should always see a new Bitcoin block, so three
    # unchanged readings in a row mean peer refresh is broken again.
    if [[ "$btc_height" =~ ^[0-9]+$ ]]; then
        state="$evidence/btc-height-${i}"
        prev_height=-1
        stall_count=0
        if [[ -f "$state" ]]; then
            read -r prev_height stall_count < "$state" || true
            [[ "$prev_height" =~ ^[0-9]+$ ]] || prev_height=-1
            [[ "$stall_count" =~ ^[0-9]+$ ]] || stall_count=0
        fi
        if [[ "$prev_height" == "$btc_height" ]]; then
            stall_count=$((stall_count + 1))
        else
            stall_count=0
        fi
        printf '%s %s\n' "$btc_height" "$stall_count" > "$state"
        if (( stall_count >= 3 )); then
            notes+=("$container BTC height has not advanced for ${stall_count} observations (still ${btc_height})")
            fail=1
        fi
    fi

    # Rows are written after the tip settle below so the table and the
    # agreement line cannot disagree about the same observation.
done

# A block can be staked while the per-node reads are in flight; a one-block
# difference is propagation, not a split. Re-read the tips once after a short
# settle before recording a disagreement.
if [[ "${heights[0]}" != "${heights[1]}" || "${heights[1]}" != "${heights[2]}" \
    || "${hashes[0]}" != "${hashes[1]}" || "${hashes[1]}" != "${hashes[2]}" ]]; then
    sleep 3
    for i in 1 2 3; do
        info="$(curl -fsS --max-time 10 -H "X-Api-Key: $api_key" \
            "http://127.0.0.1:$((rpc_base + i))/api/v1/info")" || continue
        height="$(python3 -c 'import json,sys; print(json.load(sys.stdin).get("block_height","?"))' <<<"$info")"
        hash="$(python3 -c 'import json,sys; print(json.load(sys.stdin).get("best_block_hash",""))' <<<"$info")"
        if [[ "$height" =~ ^[0-9]+$ ]]; then
            heights[$((i - 1))]="$height"
            hashes[$((i - 1))]="$hash"
        fi
    done
fi

{
    echo "| Node | Height | Peers | Staking | BTC height | BTC synced | RSS | Restarts |"
    echo "|---|---|---|---|---|---|---|---|"
    for i in 1 2 3; do
        printf '| %s-%s | %s | %s | %s | %s | %s | %s | %s |\n' \
            "$name" "$i" "${heights[$((i - 1))]}" "${peers_arr[$((i - 1))]}" \
            "${staking_arr[$((i - 1))]}" "${btc_height_arr[$((i - 1))]}" \
            "${btc_synced_arr[$((i - 1))]}" "${rss_arr[$((i - 1))]}" \
            "${restarts_arr[$((i - 1))]}"
    done
} >> "$out"

{
    echo
    for note in "${notes[@]}"; do
        echo "- **$note**"
    done
    if [[ "${heights[0]}" == "${heights[1]}" && "${heights[1]}" == "${heights[2]}" \
        && "${hashes[0]}" == "${hashes[1]}" && "${hashes[1]}" == "${hashes[2]}" \
        && -n "${hashes[0]}" ]]; then
        echo "- Tip agreement: **yes** at height \`${heights[0]}\`."
    else
        echo "- Tip agreement: **NO** (heights ${heights[*]})."
        fail=1
    fi
    # Per-instance target check: a count of 3 can hide one series replacing
    # another (an old environment still scraped while a new target is down).
    expected_instances="${SOAK_PROM_INSTANCES:-candidate1:22525 candidate2:22525 candidate3:22525}"
    expected_count=$(wc -w <<<"$expected_instances" | tr -d '[:space:]')
    up_json="$(curl -fsS --max-time 10 --get --data-urlencode 'query=up{job="vtorrent-daemon"}' \
        "${prom}/api/v1/query" 2>/dev/null)" || up_json='{"data":{"result":[]}}'
    up_report="$(python3 -c '
import json, sys
expected = sys.argv[1].split()
result = json.load(sys.stdin)["data"]["result"]
seen = {s.get("metric", {}).get("instance", "?"): s["value"][1] for s in result}
missing = [i for i in expected if i not in seen]
down = [i for i in expected if i in seen and seen[i] != "1"]
extra = [i for i in seen if i not in expected]
print(len(expected) - len(missing) - len(down))
for i in missing:
    print("MISSING", i)
for i in down:
    print("DOWN", i)
for i in extra:
    print("EXTRA", i)
' "$expected_instances" <<<"$up_json" 2>/dev/null || printf '0\n')"
    up_ok="$(sed -n '1p' <<<"$up_report")"
    echo "- Prometheus targets up: \`${up_ok:-0}/${expected_count}\`."
    if [[ "${up_ok:-0}" != "$expected_count" ]]; then
        fail=1
        if ! grep -qE '^(MISSING|DOWN|EXTRA) ' <<<"$up_report"; then
            echo "- **Prometheus target check failed**"
        fi
    fi
    while read -r kind instance; do
        case "$kind" in
            MISSING)
                echo "- **Prometheus target ${instance} is missing**"
                fail=1
                ;;
            DOWN)
                echo "- **Prometheus target ${instance} is down**"
                fail=1
                ;;
            EXTRA)
                echo "- **Unexpected Prometheus target ${instance}** (expected ${expected_instances// /, })"
                fail=1
                ;;
        esac
    done < <(tail -n +2 <<<"$up_report")

    # A daily point-in-time sample cannot see a node that was down between
    # runs. Query the whole window at 5-minute resolution and check every
    # expected instance separately: an aggregate count lets one node's gap hide
    # behind the other two nodes' samples.
    range_json="$(curl -fsS --max-time 20 --get \
        --data-urlencode 'query=up{job="vtorrent-daemon"}' \
        --data-urlencode "start=${range_start}" \
        --data-urlencode "end=${now_epoch}" \
        --data-urlencode 'step=300' \
        "${prom}/api/v1/query_range" 2>/dev/null)" || range_json='{"data":{"result":[]}}'
    # The first sample is whatever Prometheus actually captured, not a guessed
    # constant: image pulls and scrape alignment have pushed the first sample
    # ten minutes into a window. Coverage is therefore measured from the first
    # real sample, and a window with no samples at all is reported separately.
    range_report="$(python3 -c '
import json, sys
start, end, step = int(sys.argv[1]), int(sys.argv[2]), int(sys.argv[3])
expected = sys.argv[4].split()
result = json.load(sys.stdin)["data"]["result"]
by_instance = {}
for series in result:
    by_instance[series.get("metric", {}).get("instance", "?")] = series

firsts = [float(t) for series in result if series.get("metric", {}).get("instance") in expected
         for t, _ in series.get("values", [])]
coverage_start = max(start, int(min(firsts))) if firsts else start
expected_samples = (end - coverage_start) // step + 1 if firsts else 0
print(f"S|{len(result)}|{coverage_start}|{expected_samples}")
for instance in expected:
    series = by_instance.pop(instance, None)
    if series is None:
        print(f"{instance}|0|{expected_samples}|{expected_samples}|0|absent")
        continue
    values = [v for _, v in series.get("values", [])]
    down = sum(1 for v in values if v == "0")
    got = len(values)
    print(f"{instance}|{got}|{expected_samples}|{max(0, expected_samples - got)}|{down}|present")
for instance in by_instance:
    values = [v for _, v in by_instance[instance].get("values", [])]
    down = sum(1 for v in values if v == "0")
    got = len(values)
    print(f"{instance}|{got}|{expected_samples}|{max(0, expected_samples - got)}|{down}|unexpected")
' "$range_start" "$now_epoch" 300 "$expected_instances" <<<"$range_json" 2>/dev/null \
        || printf 'S|0|%s|0\n' "$range_start")"
    range_summary="$(sed -n '1p' <<<"$range_report")"
    IFS='|' read -r range_tag series coverage_start expected_samples <<<"$range_summary"
    if [[ "${range_tag:-}" != "S" ]]; then
        echo "- **Prometheus range query failed**"
        fail=1
        series=0
        coverage_start="$range_start"
        expected_samples=0
    fi
    if [[ "$coverage_start" =~ ^[0-9]+$ ]] && (( coverage_start > 0 )); then
        coverage_from=$(date -u -d "@${coverage_start}" +%Y-%m-%dT%H:%M:%SZ)
        observed_grace=$(( coverage_start - window_start ))
    else
        coverage_from="never"
        observed_grace=$(( startup_grace ))
    fi
    echo "- Prometheus range (\`${since_iso}\` to \`${now_iso}\`, 5 min step): series \`${series}\`, coverage from \`${coverage_from}\` (+${observed_grace}s after deploy), expected \`${expected_samples}\` sample(s) per series."
    if [[ "$series" != "$expected_count" ]]; then
        echo "- **Prometheus range has ${series} series; expected ${expected_count}**"
        fail=1
    fi
    if (( expected_samples == 0 )); then
        echo "- **No Prometheus samples in the window yet**"
        fail=1
    fi
    while IFS='|' read -r instance got expected missing down state; do
        [[ -z "$instance" ]] && continue
        if [[ "$state" == "unexpected" ]]; then
            echo "- **Unexpected Prometheus series ${instance}** (expected ${expected_instances// /, })"
            fail=1
            continue
        fi
        if [[ "$state" == "absent" ]]; then
            if (( expected_samples > 0 )); then
                echo "- **Prometheus series ${instance} is absent from the range**"
            fi
            fail=1
            continue
        fi
        echo "- Series \`${instance}\`: samples \`${got}/${expected}\`, missing \`${missing}\`, down \`${down}\`."
        if (( down > 0 )); then
            echo "- **Prometheus down sample for ${instance}**"
            fail=1
        fi
        if (( expected > 0 && missing * 20 > expected )); then
            echo "- **Prometheus coverage gap for ${instance} exceeds 5% (${missing}/${expected} missing)**"
            fail=1
        fi
    done < <(tail -n +2 <<<"$range_report")
    echo "- Container restarts must all be \`0\`; any nonzero exits this check."
} >> "$out"

if [[ "$fail" -ne 0 ]]; then
    if [[ -n "${SOAK_NTFY_URL:-}" ]]; then
        curl -fsS -m 10 \
            -H "Title: vTorrent candidate soak observation failed" \
            -H "Priority: high" \
            -H "Tags: warning" \
            -d "candidate=${name}; observation failed; check the host evidence log" \
            "$SOAK_NTFY_URL" >/dev/null || true
    fi
else
    date +%s > "$evidence/last-observation-epoch"
    if [[ -n "${SOAK_DEADMAN_URL:-}" ]]; then
        # A successful run pings the external dead-man check. If the cron stops
        # running, the missing ping is what raises the alert.
        curl -fsS -m 10 "$SOAK_DEADMAN_URL" >/dev/null || true
    fi
fi

sed -n "/candidate observation (${name}, +${elapsed}h)/,\$p" "$out" | tail -20
exit "$fail"
