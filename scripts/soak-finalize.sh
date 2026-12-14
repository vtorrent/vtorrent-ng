#!/usr/bin/env bash
# Finalize a 168-hour exact-image soak.
#
# Read-only. Requires the same environment as soak-observe-candidate.sh plus
# the window start:
#
#   SOAK_NAME=release-<sha> SOAK_RPC_BASE=25950 \
#   SOAK_API_KEY_FILE=target/release-<sha>-secrets/api-key \
#   SOAK_EVIDENCE="$PWD/target/release-<sha>" \
#   SOAK_WINDOW_START=<epoch> \
#   SOAK_IMAGE=vtorrent/node:release-<sha> \
#   PROM_URL=http://127.0.0.1:<prom-port> \
#   scripts/soak-finalize.sh
#
# Set SOAK_ALLOW_EARLY=1 to run the checks before the full 168 hours (useful
# for a dry run); also set SOAK_MIN_OBSERVATIONS=0, since the observation-count
# gate would otherwise fail an early run.
# Optional expected digests:
#   EXPECTED_DAEMON_SHA256=... EXPECTED_BTC_STAGE_SHA256=...
# Set SOAK_NTFY_URL to post PASS/FAIL/DRY RUN to a topic after the sign-off
# file is written; the message contains no paths or secrets.
set -euo pipefail

name="${SOAK_NAME:?set SOAK_NAME}"
rpc_base="${SOAK_RPC_BASE:?set SOAK_RPC_BASE}"
key_file="${SOAK_API_KEY_FILE:?set SOAK_API_KEY_FILE}"
evidence="${SOAK_EVIDENCE:?set SOAK_EVIDENCE}"
window_start="${SOAK_WINDOW_START:?set SOAK_WINDOW_START}"
image="${SOAK_IMAGE:?set SOAK_IMAGE}"
required="${SOAK_REQUIRED_SECS:-604800}"
min_observations="${SOAK_MIN_OBSERVATIONS:-150}"
max_observation_age="${SOAK_MAX_OBSERVATION_AGE:-7200}"
repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

# Require the fleet's Prometheus explicitly. The observer's fallback port is a
# different fleet's, so an omitted PROM_URL could sign off against metrics that
# do not belong to this window.
prom="${PROM_URL:?set PROM_URL to the Prometheus endpoint for this fleet}"
export PROM_URL="$prom"

now="$(date +%s)"
elapsed=$((now - window_start))
fail=0
early=0
declare -a notes=()

if (( elapsed < required )); then
    if [[ "${SOAK_ALLOW_EARLY:-0}" == "1" ]]; then
        early=1
        notes+=("early finalization allowed: ${elapsed}s elapsed of ${required}s")
    else
        notes+=("window is not complete: ${elapsed}s elapsed of ${required}s")
        fail=1
    fi
fi

if [[ -f "$evidence/last-observation-epoch" ]]; then
    last_obs="$(cat "$evidence/last-observation-epoch")"
    age=$((now - last_obs))
    if (( age > max_observation_age )); then
        notes+=("last observation is ${age}s old (max ${max_observation_age}s)")
        fail=1
    fi
else
    notes+=("no completed observation found at $evidence/last-observation-epoch")
    fail=1
fi

observations=0
if [[ -f "$evidence/observations.md" ]]; then
    observations="$(grep -c "candidate observation (${name}," "$evidence/observations.md" || true)"
fi
if (( observations < min_observations )); then
    notes+=("only ${observations} observations recorded (min ${min_observations})")
    fail=1
fi

# An hourly observation that failed is still appended to observations.md, and
# a later recovery would otherwise let the sign-off ignore it. Count every
# failure finding ever written for this window: the 168 hours must be
# continuously clean, not merely clean at the end.
failures=0
if [[ -f "$evidence/observations.md" ]]; then
    failures="$(grep -cE '^- \*\*.*\*\*$|^- Tip agreement: \*\*NO\*\*|^- Prometheus range is incomplete' \
        "$evidence/observations.md" || true)"
fi
if (( failures > 0 )); then
    notes+=("${failures} failure finding(s) recorded in observations.md; this window had an unhealthy hour")
    fail=1
fi

# Counting blocks alone tolerates a dead cron: 150 blocks over 168 hours would
# pass even with an 18-hour hole. Measure the actual spacing between the
# `Read-only check at` stamps and allow at most one missed hourly run.
gap_max=0
if [[ -f "$evidence/observations.md" ]]; then
    gap_max="$(python3 -c '
import re, sys
from datetime import datetime

text = open(sys.argv[1], encoding="utf-8").read()
stamps = sorted(datetime.strptime(value, "%Y-%m-%dT%H:%M:%SZ") for value in re.findall(
    r"Read-only check at `(\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}Z)`", text))
gaps = [(b - a).total_seconds() / 60 for a, b in zip(stamps, stamps[1:])]
print(int(max(gaps, default=0)))
' "$evidence/observations.md" 2>/dev/null || echo 0)"
fi
[[ "$gap_max" =~ ^[0-9]+$ ]] || gap_max=0
max_gap_hours="${SOAK_MAX_GAP_HOURS:-2}"
if (( gap_max > max_gap_hours * 60 )); then
    notes+=("longest observation gap is ${gap_max}m (max ${max_gap_hours}h)")
    fail=1
fi

restarts_ok=1
for i in 1 2 3; do
    restarts="$(docker inspect -f '{{.RestartCount}}' "${name}-${i}" 2>/dev/null || echo missing)"
    if [[ "$restarts" != "0" ]]; then
        notes+=("${name}-${i} restarts=${restarts}")
        restarts_ok=0
        fail=1
    fi
done

image_block=""
if ! image_block="$("$repo_root/scripts/verify-release-image.sh" "$image" 2>&1)"; then
    notes+=("image content verification failed for $image")
    fail=1
fi
expected_image="$(docker image inspect "$image" --format '{{.Id}}' 2>/dev/null || echo missing)"
for i in 1 2 3; do
    running_image="$(docker inspect -f '{{.Image}}' "${name}-${i}" 2>/dev/null || echo missing)"
    started="$(docker inspect -f '{{.State.StartedAt}}' "${name}-${i}" 2>/dev/null || echo missing)"
    started_epoch=$(date -u -d "${started:-invalid}" +%s 2>/dev/null || echo 0)
    image_block+=$'\n'"node${i} image=$running_image started=$started"
    if (( started_epoch <= 0 || started_epoch > window_start )); then
        notes+=("fleet node${i} start time missing or after window start: ${started}")
        fail=1
    fi
    if [[ "$running_image" != "$expected_image" || "$expected_image" == missing ]]; then
        notes+=("fleet node${i} runs image ${running_image}, expected ${expected_image}")
        fail=1
    fi
done

# Run the final observation last so its appended block reflects the end state.
if ! "$repo_root/scripts/soak-observe-candidate.sh" "$window_start"; then
    notes+=("final observation failed")
    fail=1
fi

mkdir -p "$evidence"
if [[ "$early" == "1" ]]; then
    signoff="$evidence/signoff-dry-run.md"
else
    signoff="$evidence/signoff.md"
fi
{
    echo "# Soak sign-off — ${name}"
    echo
    echo "- Window start: \`$(date -u -d "@${window_start}" +%Y-%m-%dT%H:%M:%SZ)\`"
    echo "- Finalized at: \`$(date -u -d "@${now}" +%Y-%m-%dT%H:%M:%SZ)\`"
    echo "- Elapsed: $((elapsed / 3600))h"
    echo "- Observations: ${observations}"
    echo "- Longest observation gap: ${gap_max}m"
    echo "- Restarts: $([[ "$restarts_ok" == 1 ]] && echo 0 || echo failed)"
    echo "- Image: ${image:-not recorded}"
    if [[ -n "$image_block" ]]; then
        echo
        echo '```'
        echo "$image_block"
        echo '```'
    fi
    echo
    if (( ${#notes[@]} > 0 )); then
        echo "## Findings"
        echo
        for note in "${notes[@]}"; do
            echo "- ${note}"
        done
        echo
    fi
    if [[ "$fail" -eq 0 && "$early" == "1" ]]; then
        echo "**Result: DRY RUN PASS.** All current checks pass, but the window is"
        echo "not complete; this file is not a soak sign-off."
    elif [[ "$fail" -eq 0 ]]; then
        echo "**Result: PASS.** The exact image ran for the required window with"
        echo "continuous observation, no restarts, agreed tips, and verified content."
    else
        echo "**Result: FAIL.** Do not sign off this window."
    fi
} > "$signoff"

if [[ -n "${SOAK_NTFY_URL:-}" ]]; then
    if [[ "$fail" -ne 0 ]]; then
        result="FAIL"
        priority="high"
        tags="warning"
    elif [[ "$early" == "1" ]]; then
        result="DRY RUN PASS"
        priority="default"
        tags="test_tube"
    else
        result="PASS"
        priority="default"
        tags="white_check_mark"
    fi
    restart_text=$([[ "$restarts_ok" == 1 ]] && echo 0 || echo failed)
    curl -fsS -m 10 \
        -H "Title: vTorrent soak sign-off: ${name} (${result})" \
        -H "Priority: ${priority}" \
        -H "Tags: ${tags}" \
        -d "candidate=${name} result=${result} elapsed=$((elapsed / 3600))h observations=${observations} failures=${failures} findings=${#notes[@]} gap=${gap_max}m restarts=${restart_text} window_start=$(date -u -d "@${window_start}" +%Y-%m-%dT%H:%M:%SZ) window_end=$(date -u -d "@$((window_start + required))" +%Y-%m-%dT%H:%M:%SZ); check the local signoff file" \
        "$SOAK_NTFY_URL" >/dev/null || true
fi

cat "$signoff"
exit "$fail"
