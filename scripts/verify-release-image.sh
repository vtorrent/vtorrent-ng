#!/usr/bin/env bash
# Verify a release image by content, not by Docker image ID.
#
# Docker image IDs are not stable across image stores and save/load operations:
# the same binaries loaded on macOS received a different image ID while the
# daemon and btc-state-stage hashes matched exactly. This script checks the
# binaries, platform, entrypoint, and layout; compare the printed hashes with
# the release record.
#
# Usage:
#   EXPECTED_DAEMON_SHA256=<sha> EXPECTED_BTC_STAGE_SHA256=<sha> \
#     scripts/verify-release-image.sh vtorrent/node:release-<sha>
#
# Exits non-zero on a missing binary, wrong platform/entrypoint, or mismatch
# with an explicitly provided expected digest.
set -euo pipefail

IMAGE="${1:-${IMAGE:-}}"
if [[ -z "$IMAGE" ]]; then
    echo "usage: $0 <image>" >&2
    exit 2
fi
if ! docker image inspect "$IMAGE" >/dev/null 2>&1; then
    echo "error: image not found locally: $IMAGE" >&2
    exit 1
fi

expected_daemon="${EXPECTED_DAEMON_SHA256:-}"
expected_tool="${EXPECTED_BTC_STAGE_SHA256:-}"
fail=0

image_id="$(docker image inspect "$IMAGE" --format '{{.Id}}')"
arch="$(docker image inspect "$IMAGE" --format '{{.Architecture}}')"
os="$(docker image inspect "$IMAGE" --format '{{.Os}}')"
entrypoint="$(docker image inspect "$IMAGE" --format '{{json .Config.Entrypoint}}')"

echo "image=$IMAGE"
echo "image_id=$image_id (informational; not stable across stores)"
echo "platform=$os/$arch"
echo "entrypoint=$entrypoint"

if [[ "$os" != "linux" ]]; then
    echo "error: expected linux, got $os" >&2
    fail=1
fi
if [[ "$arch" != "amd64" && "$arch" != "arm64" ]]; then
    echo "error: unexpected architecture $arch" >&2
    fail=1
fi
if [[ "$entrypoint" != *vtorrent-daemon* ]]; then
    echo "error: entrypoint does not invoke vtorrent-daemon" >&2
    fail=1
fi

hashes="$(docker run --rm --entrypoint sha256sum "$IMAGE" \
    /usr/local/bin/vtorrent-daemon /usr/local/bin/btc-state-stage 2>/dev/null)" || {
    echo "error: could not hash the shipped binaries" >&2
    exit 1
}
daemon_sha="$(awk '/vtorrent-daemon$/ {print $1}' <<<"$hashes")"
tool_sha="$(awk '/btc-state-stage$/ {print $1}' <<<"$hashes")"
echo "daemon_sha256=${daemon_sha:-missing}"
echo "btc_state_stage_sha256=${tool_sha:-missing}"

if [[ -z "$daemon_sha" || -z "$tool_sha" ]]; then
    echo "error: one or more shipped binaries are missing" >&2
    fail=1
fi
if [[ -n "$expected_daemon" && "$daemon_sha" != "$expected_daemon" ]]; then
    echo "error: daemon digest mismatch (expected $expected_daemon)" >&2
    fail=1
fi
if [[ -n "$expected_tool" && "$tool_sha" != "$expected_tool" ]]; then
    echo "error: btc-state-stage digest mismatch (expected $expected_tool)" >&2
    fail=1
fi

if [[ "$fail" -ne 0 ]]; then
    exit 1
fi
echo "result=ok"
