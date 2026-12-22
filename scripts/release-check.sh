#!/usr/bin/env bash
# Run the local release gate and print the artifact summary.
#
# Usage:
#   scripts/release-check.sh
#   FAST_GATE=1 scripts/release-check.sh
#   RUN_DESKTOP_E2E=1 IMAGE=vtorrent/node:release-<sha> scripts/release-check.sh
#   RUN_AUDIT=0 scripts/release-check.sh
#   RUN_PACKAGE=1 scripts/release-check.sh
#   ALLOW_DIRTY=1 scripts/release-check.sh
#
# FAST_GATE=1 substitutes the fast test lane for the full workspace suite. Use
# it while iterating; record the final release only with the full gate.
#
# RUN_DESKTOP_E2E=1 or RUN_PACKAGE=1 builds the desktop package and verifies
# the result. Without either flag, an existing package is only verified, so a
# stale file can pass a non-release check.
#
# The soak itself is separate; this validates the tree and artifacts. A dirty
# tree (modified or untracked) fails before any check runs unless ALLOW_DIRTY=1
# is set. The dependency audit runs by default; RUN_AUDIT=0 is only for an
# unreachable advisory database.
set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
cd "$ROOT"
# shellcheck source=scripts/find-python.sh
source "$ROOT/scripts/find-python.sh"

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

if [[ ! -e Cargo.lock ]]; then
    cp release/Cargo.lock Cargo.lock
fi
if [[ ! -f "$ROOT/tools/torrent-tools/Cargo.lock" ]]; then
    echo "error: tools/torrent-tools/Cargo.lock is missing; restore the reviewed lockfile" >&2
    exit 1
fi
if ! cmp -s release/Cargo.lock Cargo.lock; then
    echo "error: Cargo.lock differs from release/Cargo.lock; review the diff before running the release check" >&2
    exit 1
fi

echo "== release packaging configuration =="
"$PYTHON" "$ROOT/scripts/tests/test_release_packaging.py"

echo "== rust format/clippy =="
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets --all-features -- -D warnings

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
    cargo test --locked --workspace --all-features
fi

echo "== frontend =="
(cd vtorrent-ui && pnpm lint && pnpm test)

if [[ -d "$ROOT/tools/torrent-tools" ]]; then
    echo "== torrent tools =="
    if [[ ! -f "$ROOT/tools/torrent-tools/Cargo.lock" ]]; then
        echo "error: tools/torrent-tools/Cargo.lock is missing; restore the reviewed lockfile" >&2
        exit 1
    fi
    (cd "$ROOT/tools/torrent-tools" && cargo fmt --all -- --check && cargo clippy --locked --all-targets -- -D warnings && cargo test --locked)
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
TARGET_DIR="${CARGO_TARGET_DIR:-$ROOT/target}"
case "$TARGET_DIR" in
    /*) ;;
    *) TARGET_DIR="$ROOT/$TARGET_DIR" ;;
esac
TARGET="${CARGO_BUILD_TARGET:-$(rustc -vV | sed -n 's/^host: //p')}"
TARGET_SUBDIR=""
if [[ -n "${CARGO_BUILD_TARGET:-}" ]]; then
    TARGET_SUBDIR="$CARGO_BUILD_TARGET/"
fi
DEB_DIR="$TARGET_DIR/${TARGET_SUBDIR}release/bundle/deb"
latest_deb() {
    ls -1t "$DEB_DIR"/vTorrent_*.deb 2>/dev/null | head -1 || true
}
if [[ "${RUN_DESKTOP_E2E:-0}" == "1" || "${RUN_PACKAGE:-0}" == "1" ]]; then
    # Build from the current tree. Verifying a pre-existing .deb lets a stale
    # package pass the gate after the frontend or daemon changed.
    "$ROOT/scripts/package-desktop.sh"
else
    deb="$(latest_deb)"
    if [[ -n "$deb" ]]; then
        "$ROOT/scripts/package-desktop.sh" --verify-only "$deb"
    else
        echo "no .deb at $DEB_DIR; package build skipped (set RUN_PACKAGE=1 or RUN_DESKTOP_E2E=1)"
    fi
fi
echo "result=ok"
