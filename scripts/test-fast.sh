#!/usr/bin/env bash
# Fast feedback lane: unit tests plus the cheap integration suites.
#
# Excludes the four heavy recovery scenario binaries (governance, reorg, swap,
# wallet). Those take about 17 minutes together and are not needed for every
# inner-loop iteration. Run the full suite before a push.
#
#   ./scripts/test-fast.sh
#
# Full suite (about 27 minutes):
#   cargo test --locked --workspace --all-features
set -euo pipefail

cd "$(dirname "$0")/.."

if [[ ! -f Cargo.lock ]]; then
    cp release/Cargo.lock Cargo.lock
fi
if ! cmp -s release/Cargo.lock Cargo.lock; then
    echo "error: Cargo.lock differs from release/Cargo.lock; review the diff before testing" >&2
    exit 1
fi

# /mnt/temp is the large scratch volume on the development host, where /tmp is
# a small tmpfs. Everywhere else use the platform default so the lane works on
# macOS and CI.
if [ -z "${TMPDIR:-}" ]; then
  if [ -d /mnt/temp ]; then
    export TMPDIR=/mnt/temp/pass15-tests
  else
    TMPDIR="$(mktemp -d)"
    export TMPDIR
  fi
fi
mkdir -p "$TMPDIR"

echo "== unit tests (lib targets) =="
cargo test --locked --workspace --all-features --lib

echo "== unit tests (binary targets) =="
cargo test --locked -p vtorrent-daemon --features test-util --bins
cargo test --locked -p vtorrent-cli --bins

echo "== daemon integration (fast targets) =="
cargo test --locked -p vtorrent-daemon --features test-util --test process_recovery
cargo test --locked -p vtorrent-daemon --features test-util --test integration
cargo test --locked -p vtorrent-daemon --features test-util --test btc_legacy_guard
cargo test --locked -p vtorrent-daemon --features test-util --test btc_state_stage
cargo test --locked -p vtorrent-daemon --features test-util --test torrent_incentive_e2e
cargo test --locked -p vtorrent-daemon --features test-util --test torrent_seeder_e2e

echo "== crate integration tests =="
cargo test --locked -p vtorrent-btc --tests

# The cold-stake attestation E2E and the smoke tests spawn the daemon binary,
# and the smoke tests mine, so this must be the test-util build.
cargo build --locked -p vtorrent-daemon --features test-util
cargo test --locked -p vtorrent-cli --tests

echo "== regtest smoke =="
bash scripts/smoke/two-node.sh
bash scripts/smoke/vtr-swap.sh

echo "fast lane passed"
