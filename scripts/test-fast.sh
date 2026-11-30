#!/usr/bin/env bash
# Fast feedback lane: unit tests plus the cheap integration suites.
#
# Excludes the four recovery scenario binaries (governance, reorg, swap,
# wallet). Those take about 17 minutes together and are not needed for
# every inner-loop iteration. Run the full suite before a push.
#
#   ./scripts/test-fast.sh
#
# Full suite (about 27 minutes):
#   cargo test --workspace --all-features
set -euo pipefail

cd "$(dirname "$0")/.."
export TMPDIR=${TMPDIR:-/mnt/temp/pass15-tests}
mkdir -p "$TMPDIR"

echo "== unit tests (all crates) =="
cargo test --workspace --all-features --lib

echo "== daemon integration (fast targets) =="
cargo test -p vtorrent-daemon --features test-util --test integration
cargo test -p vtorrent-daemon --features test-util --test btc_legacy_guard
cargo test -p vtorrent-daemon --features test-util --test btc_state_stage
cargo test -p vtorrent-daemon --features test-util --test torrent_incentive_e2e
cargo test -p vtorrent-daemon --features test-util --test torrent_seeder_e2e

echo "== crate integration tests =="
cargo test -p vtorrent-btc --tests

echo "== desktop backend =="
cargo test -p vtorrent-tauri --features test-util

echo "fast lane passed"
