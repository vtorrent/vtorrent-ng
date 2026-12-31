#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
umask 077
export PATH="$HOME/.install-action/bin:$PATH"
export TMPDIR="$PWD/target/test-tmp" TMP="$PWD/target/test-tmp" TEMP="$PWD/target/test-tmp"
mkdir -p "$TMPDIR"
state=$(mktemp -d "$TMPDIR/torrent-hosts.XXXXXXXX")
trap 'rm -f "$state/result"; rmdir "$state" 2>/dev/null || true' EXIT
export VTORRENT_TOTP_STATE_DIR="$state" RUST_MIN_STACK=16777216
cmp release/Cargo.lock Cargo.lock
unset HTTP_PROXY HTTPS_PROXY ALL_PROXY http_proxy https_proxy all_proxy
export NO_PROXY='*' no_proxy='*'
unshare -Urn bash -ec '
    ip link set lo up
    ip addr add 9.9.9.9/32 dev lo
    test "$(ip -o link show | wc -l)" = 1
    test -z "$(ip route show default)"
    test -z "$(ip -6 route show default)"
    exec cargo test --offline --locked -p vtorrent-tauri --features discovery-lab \
        --test torrent_hosts -- --ignored --exact cross_host_transfers
' | tee "$state/result"
grep -q '^test result: ok. 1 passed; 0 failed;' "$state/result"
