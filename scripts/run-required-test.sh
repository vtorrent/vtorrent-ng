#!/usr/bin/env bash
# Run a cargo test command and fail if the required tests did not execute and pass.
#
# Usage:
#   REQUIRED_TEST_COUNT=1 scripts/run-required-test.sh <label> <test-name-regex> -- <cargo args...>
#
# Cargo exits 0 when a test filter matches zero tests. Nightly workflows use
# this wrapper so renamed or misfiled ignored tests fail the job instead of
# silently passing with no coverage.
set -euo pipefail

if (( $# < 4 )) || [[ "$3" != "--" ]]; then
    echo "usage: $0 <label> <test-name-regex> -- <cargo args...>" >&2
    exit 2
fi
label="$1"
pattern="$2"
required_count="${REQUIRED_TEST_COUNT:-1}"
if ! [[ "$required_count" =~ ^[1-9][0-9]*$ ]]; then
    echo "error: REQUIRED_TEST_COUNT must be a positive integer" >&2
    exit 2
fi
shift 3

temp_root="${RUNNER_TEMP:-${TMPDIR:-/tmp}}"
mkdir -p "$temp_root"
temp_dir="$(mktemp -d "$temp_root/vtorrent-${label}.XXXXXX")"
cleanup() {
    if [[ -n "${TEST_LOG:-}" || -z "${KEEP_TEST_LOG:-}" ]]; then
        rm -rf "$temp_dir"
    fi
}
trap cleanup EXIT
if [[ -n "${TEST_LOG:-}" ]]; then
    log="$TEST_LOG"
    : > "$log"
else
    log="$temp_dir/result.log"
fi
scan_log="$temp_dir/scan.log"

export CARGO_TERM_COLOR=never
set +e
cargo "$@" 2>&1 | tee "$log"
status=${PIPESTATUS[0]}
set -e
if (( status != 0 )); then
    if [[ -n "${KEEP_TEST_LOG:-}" || -n "${TEST_LOG:-}" ]]; then
        echo "error: required test command failed with status $status (log: $log)" >&2
    else
        echo "error: required test command failed with status $status" >&2
    fi
    exit "$status"
fi
escape="$(printf '\033')"
sed -e "s/${escape}\\[[0-9;]*[A-Za-z]//g" -e 's/\r$//' "$log" > "$scan_log"
if ! awk -v pattern="$pattern" -v required="$required_count" '
function record(name) {
    if (name ~ pattern && !seen[name]++) count++
}
BEGIN { count = 0; pending = "" }
{
    line = $0
    if (line ~ /^test .+ \.\.\. ok$/) {
        name = line
        sub(/^test /, "", name)
        sub(/ \.\.\. ok$/, "", name)
        record(name)
        pending = ""
        next
    }
    if (line ~ /^test .+ \.\.\. /) {
        pending = line
        sub(/^test /, "", pending)
        sub(/ \.\.\. .*$/, "", pending)
        next
    }
    if (line == "ok") {
        if (pending != "") {
            record(pending)
            pending = ""
        }
        next
    }
    if (line ~ /^test result: (FAILED|ok\.)/) pending = ""
}
END { exit(count >= required ? 0 : 1) }
' "$scan_log"; then
    if [[ -n "${KEEP_TEST_LOG:-}" || -n "${TEST_LOG:-}" ]]; then
        echo "error: required test pattern '$pattern' did not execute and pass (expected at least $required_count; log: $log)" >&2
    else
        echo "error: required test pattern '$pattern' did not execute and pass (expected at least $required_count)" >&2
    fi
    tail -30 "$scan_log" >&2
    exit 1
fi
echo "required test passed: $label ($required_count matched: $pattern)"
