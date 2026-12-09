#!/usr/bin/env bash
# Inventory and optionally remove stale vTorrent test fleets.
#
# Usage:
#   scripts/cleanup-stale-fleets.sh                 # dry run, 48h threshold
#   scripts/cleanup-stale-fleets.sh --apply         # remove matches
#   scripts/cleanup-stale-fleets.sh --max-age-hours 0 --apply
#
# Matches containers carrying the vtorrent.test label or named release-*,
# review-*, vtr-node*, vtr-client*, or *-prom. The production/public-testnet
# containers do not match. Networks are reported, never removed automatically.
set -euo pipefail

apply=0
max_age_hours="${MAX_AGE_HOURS:-168}"
keep="${KEEP_FLEET:-}"
while (($# > 0)); do
    case "$1" in
        --apply) apply=1 ;;
        --max-age-hours) max_age_hours="${2:?missing value}"; shift ;;
        --keep) keep="${2:?missing value}"; shift ;;
        -h|--help) sed -n '2,12p' "$0"; exit 0 ;;
        *) echo "unknown argument: $1" >&2; exit 2 ;;
    esac
    shift
done

now="$(date +%s)"
matches=0
remove=()
while IFS='|' read -r id name label; do
    [[ -n "$id" ]] || continue
    if [[ -n "$keep" && ( "$name" == "$keep" || "$name" == "$keep"-* ) ]]; then
        continue
    fi
    match=0
    [[ "$label" == "soak" || "$label" == "batch" ]] && match=1
    [[ "$name" =~ ^(release-|review-|vtr-node|vtr-client) ]] && match=1
    [[ "$name" =~ -prom$ ]] && match=1
    (( match == 1 )) || continue
    created="$(docker inspect -f '{{.Created}}' "$id" 2>/dev/null || true)"
    created_epoch="$(date -u -d "$created" +%s 2>/dev/null || echo "$now")"
    age_h=$(( (now - created_epoch) / 3600 ))
    (( age_h >= max_age_hours )) || continue
    matches=$((matches + 1))
    printf '%s  %-32s age=%sh label=%s\n' "$id" "$name" "${age_h}" "${label:-none}"
    remove+=("$id")
done < <(docker ps -a --format '{{.ID}}|{{.Names}}|{{.Label "vtorrent.test"}}')

if (( matches == 0 )); then
    echo "no stale test fleets older than ${max_age_hours}h"
    exit 0
fi
if (( apply == 0 )); then
    echo
    echo "dry run: re-run with --apply to remove the ${matches} container(s)"
    exit 0
fi
docker rm -f "${remove[@]}"
echo "removed ${matches} container(s); inspect networks with: docker network ls"
