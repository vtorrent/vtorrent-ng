#!/usr/bin/env bash
# Run the local release gate and print the artifact summary.
#
# Usage:
#   scripts/release-check.sh
#   RUN_DESKTOP_E2E=1 IMAGE=vtorrent/node:release-<sha> scripts/release-check.sh
#
# The soak itself is separate; this validates the tree and artifacts.
set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
cd "$ROOT"

echo "== source =="
git rev-parse HEAD
git status --short

echo "== rust format/clippy =="
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features -- -D warnings

echo "== workspace tests =="
cargo test --workspace --all-features

echo "== frontend =="
(cd vtorrent-ui && pnpm lint && pnpm test)

if [[ -d "$ROOT/tools/torrent-tools" ]]; then
    echo "== torrent tools =="
    (cd "$ROOT/tools/torrent-tools" && cargo fmt --all -- --check && cargo clippy --all-targets -- -D warnings && cargo test)
fi

if [[ "${RUN_DESKTOP_E2E:-0}" == "1" ]]; then
    echo "== desktop WebDriver E2E =="
    "$ROOT/scripts/desktop-e2e.sh"
fi

if [[ -n "${IMAGE:-}" ]]; then
    echo "== release image content =="
    "$ROOT/scripts/verify-release-image.sh" "$IMAGE"
fi

echo "== artifacts =="
if [[ -f "$ROOT/target/release/bundle/deb/vTorrent_2.0.0_amd64.deb" ]]; then
    sha256sum "$ROOT/target/release/bundle/deb/vTorrent_2.0.0_amd64.deb"
fi
echo "result=ok"
