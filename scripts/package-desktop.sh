#!/usr/bin/env bash
# Build and verify the Linux desktop package in one step.
#
# The Tauri config embeds `vtorrent-ui/dist` verbatim (`beforeBuildCommand` is
# empty), and the torrent tools are bundle resources staged from
# `vtorrent-tauri/binaries`. Building either by hand in the wrong order ships
# stale bits silently, so release day uses this one path:
#
#   1. rebuild the frontend;
#   2. prove `dist` is current and sourcemap-free;
#   3. rebuild and stage `vtorrent-create-torrent` / `vtorrent-tracker`;
#   4. build the `.deb` bundle;
#   5. verify both tools are executable inside the package;
#   6. print the package SHA-256 and size.
#
# Usage:
#   scripts/package-desktop.sh
#   scripts/package-desktop.sh --verify-only [path/to/package.deb]
#
# SKIP_FRONTEND=1 reuses `vtorrent-ui/dist`; it is still checked against the
# source, so a stale tree still fails. SKIP_TOOLS=1 reuses the staged tools;
# they are still checked for existence and the executable bit.
set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
cd "$ROOT"

DEB_DIR="$ROOT/target/release/bundle/deb"
TOOLS_DEST="$ROOT/vtorrent-tauri/binaries"
TAURI="$ROOT/vtorrent-ui/node_modules/.bin/tauri"

mode="package"
explicit_deb=""
case "${1:-}" in
    "")
        ;;
    --verify-only)
        mode="verify"
        explicit_deb="${2:-}"
        if (( $# > 2 )); then
            echo "usage: scripts/package-desktop.sh --verify-only [path/to/package.deb]" >&2
            exit 2
        fi
        ;;
    -h|--help)
        sed -n '2,22p' "$0"
        exit 0
        ;;
    *)
        echo "usage: scripts/package-desktop.sh [--verify-only [path/to/package.deb]]" >&2
        exit 2
        ;;
esac

latest_deb() {
    [[ -d "$DEB_DIR" ]] || return 0
    find "$DEB_DIR" -maxdepth 1 -type f -name 'vTorrent_*.deb' -printf '%T@ %p\n' 2>/dev/null \
        | sort -n \
        | tail -n 1 \
        | cut -d' ' -f2-
}

verify_deb() {
    local deb="$1"
    local listing line mode bin sha bytes
    if [[ ! -f "$deb" ]]; then
        echo "error: package not found: $deb" >&2
        return 1
    fi
    if ! command -v dpkg-deb >/dev/null 2>&1; then
        echo "error: dpkg-deb not found; install dpkg to verify the package" >&2
        return 1
    fi
    if ! listing="$(dpkg-deb -c "$deb")"; then
        echo "error: dpkg-deb could not read $deb" >&2
        return 1
    fi
    for bin in vtorrent-create-torrent vtorrent-tracker vtorrent-adopt-torrent; do
        line="$(awk -v p="usr/lib/vTorrent/binaries/$bin" \
            '$NF == p || $NF == ("./" p) { print; exit }' <<<"$listing")"
        if [[ -z "$line" ]]; then
            echo "error: $deb is missing usr/lib/vTorrent/binaries/$bin" >&2
            return 1
        fi
        mode="${line%% *}"
        if [[ "${mode:0:1}" != "-" ]]; then
            echo "error: usr/lib/vTorrent/binaries/$bin is not a regular file (mode $mode)" >&2
            return 1
        fi
        if [[ "${mode:3:1}" != "x" ]]; then
            echo "error: usr/lib/vTorrent/binaries/$bin is not executable (mode $mode)" >&2
            return 1
        fi
        echo "verified: usr/lib/vTorrent/binaries/$bin (mode $mode)"
    done
    sha="$(sha256sum "$deb" | cut -d' ' -f1)"
    bytes="$(wc -c < "$deb" | tr -d '[:space:]')"
    echo "package: $deb"
    awk -v b="$bytes" 'BEGIN { printf "size: %d bytes (%.2f MiB)\n", b, b / 1048576 }'
    echo "sha256: $sha"
}

if [[ "$mode" == "verify" ]]; then
    deb="${explicit_deb:-$(latest_deb)}"
    if [[ -z "$deb" ]]; then
        echo "error: no vTorrent_*.deb found under $DEB_DIR" >&2
        exit 1
    fi
    verify_deb "$deb"
    exit 0
fi

if [[ "${SKIP_FRONTEND:-0}" == "1" ]]; then
    echo "== frontend build skipped (SKIP_FRONTEND=1) =="
else
    echo "== frontend build =="
    pnpm --dir vtorrent-ui build
fi

echo "== frontend dist check =="
"$ROOT/scripts/check-frontend-dist.sh"

if [[ "${SKIP_TOOLS:-0}" == "1" ]]; then
    echo "== torrent tools build skipped (SKIP_TOOLS=1) =="
    for bin in vtorrent-create-torrent vtorrent-tracker vtorrent-adopt-torrent; do
        if [[ ! -x "$TOOLS_DEST/$bin" ]]; then
            echo "error: $TOOLS_DEST/$bin is missing or not executable; rerun without SKIP_TOOLS=1" >&2
            exit 1
        fi
    done
else
    echo "== torrent tools build =="
    "$ROOT/scripts/build-desktop-torrent-tools.sh"
fi

echo "== tauri deb bundle =="
if [[ ! -x "$TAURI" ]]; then
    echo "error: Tauri CLI not found at $TAURI; run 'pnpm --dir vtorrent-ui install'" >&2
    exit 1
fi
(cd "$ROOT/vtorrent-tauri" && "$TAURI" build --bundles deb)

deb="$(latest_deb)"
if [[ -z "$deb" ]]; then
    echo "error: the bundle finished but no vTorrent_*.deb is under $DEB_DIR" >&2
    exit 1
fi

echo "== package verification =="
verify_deb "$deb"
