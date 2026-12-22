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
#   5. verify package metadata, AppStream metadata, target/arch, modes, and
#      staged-vs-packaged tool hashes;
#   6. print the package SHA-256 and size.
#
# Usage:
#   scripts/package-desktop.sh
#   scripts/package-desktop.sh --verify-only [path/to/package.deb]
#
# SKIP_FRONTEND=1 reuses `vtorrent-ui/dist`; it is still checked against the
# source, so a stale tree still fails. SKIP_TOOLS=1 reuses the staged tools;
# they are still checked for existence, target format, modes, and hashes.
set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
cd "$ROOT"
# shellcheck source=scripts/find-python.sh
source "$ROOT/scripts/find-python.sh"
# shellcheck source=scripts/ensure-release-lock.sh
source "$ROOT/scripts/ensure-release-lock.sh"

if [[ -n "${CARGO_TARGET_DIR:-}" ]]; then
    TARGET_DIR="$CARGO_TARGET_DIR"
    if [[ "$TARGET_DIR" != /* ]]; then
        TARGET_DIR="$ROOT/$TARGET_DIR"
    fi
    export CARGO_TARGET_DIR="$TARGET_DIR"
else
    TARGET_DIR="$ROOT/target"
fi
TARGET="${CARGO_BUILD_TARGET:-$(rustc -vV | sed -n 's/^host: //p')}"
if [[ -z "$TARGET" ]]; then
    echo "error: could not determine the package target triple" >&2
    exit 1
fi
TARGET_SUBDIR=""
if [[ -n "${CARGO_BUILD_TARGET:-}" ]]; then
    TARGET_SUBDIR="$CARGO_BUILD_TARGET/"
fi
DEB_DIR="$TARGET_DIR/${TARGET_SUBDIR}release/bundle/deb"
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
    local listing line mode bin sha bytes package version arch
    local expected_version metadata_rel desktop_rel tmp expected_arch target_arch
    if [[ ! -f "$deb" ]]; then
        echo "error: package not found: $deb" >&2
        return 1
    fi
    if ! command -v dpkg-deb >/dev/null 2>&1; then
        echo "error: dpkg-deb not found; install dpkg to verify the package" >&2
        return 1
    fi
    target_arch="${TARGET%%-*}"
    case "$target_arch" in
        x86_64) expected_arch="amd64" ;;
        aarch64) expected_arch="arm64" ;;
        i686) expected_arch="i386" ;;
        armv7*) expected_arch="armhf" ;;
        arm*) expected_arch="armel" ;;
        riscv64*) expected_arch="riscv64" ;;
        *)
            echo "error: unsupported package target architecture: $TARGET" >&2
            return 1
            ;;
    esac
    expected_version="$("$PYTHON" -c 'import json,sys; print(json.load(open(sys.argv[1]))["version"])' "$ROOT/vtorrent-tauri/tauri.conf.json")"
    package="$(dpkg-deb -f "$deb" Package)"
    version="$(dpkg-deb -f "$deb" Version)"
    arch="$(dpkg-deb -f "$deb" Architecture)"
    if [[ "$version" != "$expected_version" ]]; then
        echo "error: package version '$version' does not match Tauri version '$expected_version'" >&2
        return 1
    fi
    if [[ "$arch" != "$expected_arch" ]]; then
        echo "error: package architecture '$arch' does not match target '$TARGET' ($expected_arch)" >&2
        return 1
    fi
    if [[ "$(basename "$deb")" != "vTorrent_${version}_${arch}.deb" ]]; then
        echo "error: package filename does not match package/version/architecture metadata" >&2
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
        if [[ "$mode" != "-rwxr-xr-x" ]]; then
            echo "error: usr/lib/vTorrent/binaries/$bin must be regular mode 0755 (found $mode)" >&2
            return 1
        fi
    done
    line="$(awk -v p="usr/bin/vtorrent-tauri" \
        '$NF == p || $NF == ("./" p) { print; exit }' <<<"$listing")"
    if [[ -z "$line" || "${line%% *}" != "-rwxr-xr-x" ]]; then
        echo "error: $deb is missing regular executable mode 0755 usr/bin/vtorrent-tauri" >&2
        return 1
    fi
    tmp="$(mktemp -d "${TMPDIR:-/tmp}/vtorrent-deb-verify.XXXXXX")"
    if ! dpkg-deb -x "$deb" "$tmp"; then
        rm -rf "$tmp"
        echo "error: could not extract $deb for verification" >&2
        return 1
    fi
    if ! "$PYTHON" "$ROOT/scripts/verify-desktop-tools.py" \
        --dir "$TOOLS_DEST" --target "$TARGET" \
        --match "$tmp/usr/lib/vTorrent/binaries"; then
        rm -rf "$tmp"
        return 1
    fi
    metadata_rel="usr/share/metainfo/io.vtorrent.client.metainfo.xml"
    if [[ ! -f "$tmp/$metadata_rel" || -L "$tmp/$metadata_rel" ]]; then
        echo "error: $deb is missing $metadata_rel" >&2
        rm -rf "$tmp"
        return 1
    fi
    if ! cmp -s "$ROOT/vtorrent-tauri/linux/io.vtorrent.client.metainfo.xml" "$tmp/$metadata_rel"; then
        echo "error: packaged AppStream metadata differs from the source file" >&2
        rm -rf "$tmp"
        return 1
    fi
    if ! command -v appstreamcli >/dev/null 2>&1; then
        echo "error: appstreamcli not found; install appstream to verify AppStream metadata" >&2
        rm -rf "$tmp"
        return 1
    fi
    if ! appstreamcli validate --no-net --strict "$tmp/$metadata_rel"; then
        rm -rf "$tmp"
        return 1
    fi
    desktop_rel="usr/share/applications/vTorrent.desktop"
    if [[ ! -f "$tmp/$desktop_rel" || -L "$tmp/$desktop_rel" ]]; then
        echo "error: $deb is missing $desktop_rel" >&2
        rm -rf "$tmp"
        return 1
    fi
    if ! command -v desktop-file-validate >/dev/null 2>&1; then
        echo "error: desktop-file-validate not found; install desktop-file-utils to verify the package" >&2
        rm -rf "$tmp"
        return 1
    fi
    if ! desktop-file-validate --no-hints "$tmp/$desktop_rel"; then
        rm -rf "$tmp"
        return 1
    fi
    local main_sha
    main_sha="$(sha256sum "$tmp/usr/bin/vtorrent-tauri" | cut -d' ' -f1)"
    rm -rf "$tmp"
    for bin in vtorrent-create-torrent vtorrent-tracker vtorrent-adopt-torrent; do
        echo "verified: usr/lib/vTorrent/binaries/$bin (package/version $package/$version, $arch)"
    done
    echo "verified: usr/bin/vtorrent-tauri (sha256=$main_sha)"
    echo "verified: $metadata_rel (AppStream metadata matches source)"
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
tauri_args=(build --bundles deb)
if [[ -n "${CARGO_BUILD_TARGET:-}" ]]; then
    tauri_args+=(--target "$CARGO_BUILD_TARGET")
fi
(cd "$ROOT/vtorrent-tauri" && "$TAURI" "${tauri_args[@]}" -- --locked)

deb="$(latest_deb)"
if [[ -z "$deb" ]]; then
    echo "error: the bundle finished but no vTorrent_*.deb is under $DEB_DIR" >&2
    exit 1
fi

echo "== package verification =="
verify_deb "$deb"
