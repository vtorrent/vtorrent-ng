#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
umask 077
export PATH="$HOME/.install-action/bin:$PATH"
export TMPDIR="$PWD/target/test-tmp" TMP="$PWD/target/test-tmp" TEMP="$PWD/target/test-tmp"
mkdir -p "$TMPDIR"
state=$(mktemp -d "$TMPDIR/discovery.XXXXXXXX")
trap 'rm -f "$state/result"; rmdir "$state" 2>/dev/null || true' EXIT
export VTORRENT_TOTP_STATE_DIR="$state"
cmp release/Cargo.lock Cargo.lock
unset HTTP_PROXY HTTPS_PROXY ALL_PROXY http_proxy https_proxy all_proxy
export NO_PROXY='*' no_proxy='*'
case ${1:-} in
    '') test_name=publish_discover_and_recover ;;
    --introduction|--batches|--hosts|--fallback)
        # The debug test drives three overlay handshakes and the RPC journey on one thread.
        export RUST_MIN_STACK=16777216
        test_name=introduction::three_nodes
        if [[ $1 == --batches ]]; then test_name=introduction::public_batches; fi
        if [[ $1 == --hosts ]]; then test_name=hosts::integrated; fi
        if [[ $1 == --fallback ]]; then test_name=hosts::fallback; fi ;;
    *) exit 2 ;;
esac
# A literal address on lo exercises the public tracker policy without an uplink.
unshare -Urn bash -ec '
    ip link set lo up
    ip addr add 9.9.9.9/32 dev lo
    test -z "$(ip route show default)"
    features=()
    if [[ $1 == hosts::* ]]; then features=(--features discovery-lab); fi
    exec cargo test --offline --locked -p vtorrent-rpc "${features[@]}" --lib -- \
        --ignored --exact "server::server_tests::discovery::$1" --show-output
' _ "$test_name" | tee "$state/result"
grep -q '^test result: ok. 1 passed; 0 failed;' "$state/result"
