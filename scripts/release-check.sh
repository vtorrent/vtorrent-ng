#!/usr/bin/env bash
# Run the local release gate and print the artifact summary.
#
# Usage:
#   scripts/release-check.sh
#   FAST_GATE=1 scripts/release-check.sh
#   RUN_DESKTOP_E2E=1 IMAGE=vtorrent/node:release-<sha> scripts/release-check.sh
#   ALLOW_DIRTY=1 scripts/release-check.sh
#
# FAST_GATE=1 substitutes the fast test lane for the full workspace suite. Use
# it while iterating; record the final release only with the full gate.
#
# The soak itself is separate; this validates the tree and artifacts. A dirty
# tree (modified or untracked) fails before any check runs unless ALLOW_DIRTY=1
# is set. The dependency audit runs by default; RUN_AUDIT=0 is only for an
# unreachable advisory database.
set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
cd "$ROOT"

if [[ "${ALLOW_DIRTY:-0}" != "1" ]]; then
    dirty="$(git status --porcelain)"
    if [[ -n "$dirty" ]]; then
        echo "error: working tree is dirty; the release gate requires a clean tree" >&2
        echo "       commit or stash these paths, or re-run with ALLOW_DIRTY=1:" >&2
        printf '%s\n' "$dirty" | sed 's/^/         /' >&2
        exit 1
    fi
fi

echo "== source =="
git rev-parse HEAD
git status --short

echo "== rust format/clippy =="
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features -- -D warnings

if [[ "${RUN_AUDIT:-1}" == "1" ]]; then
    echo "== dependency audit =="
    "$ROOT/scripts/audit-deps.sh"
else
    echo "== dependency audit skipped (RUN_AUDIT=0) =="
fi

if [[ -d "$ROOT/vtorrent-ui/dist" ]]; then
    echo "== frontend dist =="
    "$ROOT/scripts/check-frontend-dist.sh"
fi

if [[ "${FAST_GATE:-0}" == "1" ]]; then
    echo "== workspace tests (fast lane) =="
    "$ROOT/scripts/test-fast.sh"
else
    echo "== workspace tests =="
    cargo test --workspace --all-features
fi

echo "== frontend =="
(cd vtorrent-ui && pnpm lint && pnpm test)

if [[ -d "$ROOT/tools/torrent-tools" ]]; then
    echo "== torrent tools =="
    (cd "$ROOT/tools/torrent-tools" && cargo fmt --all -- --check && cargo clippy --all-targets -- -D warnings && cargo test)
    if [[ "${RUN_AUDIT:-1}" == "1" ]]; then
        echo "== torrent tools dependency audit =="
        (cd "$ROOT/tools/torrent-tools" && cargo audit --file Cargo.lock)
    fi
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
deb="$ROOT/target/release/bundle/deb/vTorrent_2.0.0_amd64.deb"
if [[ -f "$deb" ]]; then
    "$ROOT/scripts/package-desktop.sh" --verify-only "$deb"
else
    echo "no .deb at $deb; package verification skipped"
fi
echo "result=ok"
