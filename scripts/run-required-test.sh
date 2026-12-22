#!/usr/bin/env bash
# Run a cargo test command and fail if the required test did not execute and pass.
#
# Usage:
#   scripts/run-required-test.sh <label> <test-name-regex> -- <cargo args...>
#
# Cargo exits 0 when a test filter matches zero tests. Nightly workflows use
# this wrapper so a renamed or misfiled ignored test fails the job instead of
# silently passing with no coverage.
set -euo pipefail

if (( $# < 4 )) || [[ "$3" != "--" ]]; then
    echo "usage: $0 <label> <test-name-regex> -- <cargo args...>" >&2
    exit 2
fi
label="$1"
pattern="$2"
shift 3

temp_root="${RUNNER_TEMP:-${TMPDIR:-/tmp}}"
mkdir -p "$temp_root"
temp_dir="$(mktemp -d "$temp_root/vtorrent-${label}.XXXXXX")"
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
    if [[ -n "${TEST_LOG:-}" ]]; then
        rm -rf "$temp_dir"
    fi
    echo "error: required test command failed with status $status (log: $log)" >&2
    exit "$status"
fi
escape="$(printf '\033')"
sed -e "s/${escape}\\[[0-9;]*[A-Za-z]//g" -e 's/\r$//' "$log" > "$scan_log"
if ! grep -Eq "^test .*(${pattern}).* \.\.\. ok$" "$scan_log"; then
    if [[ -n "${TEST_LOG:-}" ]]; then
        rm -rf "$temp_dir"
    fi
    echo "error: required test pattern '$pattern' did not execute and pass (log: $log)" >&2
    tail -30 "$log" >&2
    exit 1
fi
if [[ -n "${TEST_LOG:-}" || -z "${KEEP_TEST_LOG:-}" ]]; then
    rm -rf "$temp_dir"
else
    rm -f "$scan_log"
fi
echo "required test passed: $label ($pattern)"
