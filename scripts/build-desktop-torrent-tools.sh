#!/usr/bin/env bash
# Build the standalone torrent tools and stage them for the desktop bundle.
#
# The tool crate is deliberately outside the root workspace, so the first build
# only touches tools/torrent-tools/target unless CARGO_TARGET_DIR is set. The
# adopt CLI lives in the workspace `vtorrent-torrent` crate. Both workspaces use
# their reviewed lockfiles and the staged bytes, modes, target format, and
# hashes are verified before packaging. Nothing here modifies the daemon image
# or its release artifacts.
set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
TOOLS="$ROOT/tools/torrent-tools"
DEST="$ROOT/vtorrent-tauri/binaries"

if [[ ! -f "$TOOLS/Cargo.lock" ]]; then
    echo "error: tools/torrent-tools/Cargo.lock is missing; restore the reviewed lockfile" >&2
    exit 1
fi
if [[ ! -f "$ROOT/Cargo.lock" ]]; then
    cp "$ROOT/release/Cargo.lock" "$ROOT/Cargo.lock"
fi
if ! cmp -s "$ROOT/release/Cargo.lock" "$ROOT/Cargo.lock"; then
    echo "error: Cargo.lock differs from release/Cargo.lock; review the diff before packaging" >&2
    exit 1
fi

TARGET="${CARGO_BUILD_TARGET:-$(rustc -vV | sed -n 's/^host: //p')}"
if [[ -z "$TARGET" ]]; then
    echo "error: could not determine the target triple (set CARGO_BUILD_TARGET)" >&2
    exit 1
fi
target_subdir=""
if [[ -n "${CARGO_BUILD_TARGET:-}" ]]; then
    target_subdir="$CARGO_BUILD_TARGET/"
fi

resolve_target_dir() {
    local value="$1" base="$2"
    if [[ "$value" = /* ]]; then
        printf '%s\n' "$value"
    else
        printf '%s\n' "$base/$value"
    fi
}

if [[ -n "${CARGO_TARGET_DIR:-}" ]]; then
    TOOLS_TARGET=$(resolve_target_dir "$CARGO_TARGET_DIR" "$TOOLS")
    ROOT_TARGET=$(resolve_target_dir "$CARGO_TARGET_DIR" "$ROOT")
else
    TOOLS_TARGET="$TOOLS/target"
    ROOT_TARGET="$ROOT/target"
fi

mkdir -p "$DEST"
(cd "$TOOLS" && cargo build --release --locked --target-dir "$TOOLS_TARGET" --bins)
(cd "$ROOT" && cargo build --release --locked --target-dir "$ROOT_TARGET" -p vtorrent-torrent --bin vtorrent-adopt-torrent)

ext=""
case "$TARGET" in
    *-windows-*) ext=".exe" ;;
esac

stage() {
    local src="$1" dest="$2"
    if [[ ! -f "$src" ]]; then
        echo "error: built tool not found: $src" >&2
        exit 1
    fi
    if [[ "$ext" != ".exe" && ! -x "$src" ]]; then
        echo "error: built tool is not executable: $src" >&2
        exit 1
    fi
    cp "$src" "$dest"
    chmod 0755 "$dest" 2>/dev/null || true
    if ! cmp -s "$src" "$dest"; then
        echo "error: staged tool differs from the built file: $dest" >&2
        exit 1
    fi
}

for bin in vtorrent-create-torrent vtorrent-tracker; do
    stage "$TOOLS_TARGET/${target_subdir}release/$bin$ext" "$DEST/$bin$ext"
done
stage "$ROOT_TARGET/${target_subdir}release/vtorrent-adopt-torrent$ext" "$DEST/vtorrent-adopt-torrent$ext"

PYTHON="${PYTHON:-}"
if [[ -z "$PYTHON" ]]; then
    if command -v python3 >/dev/null 2>&1; then
        PYTHON=python3
    elif command -v python >/dev/null 2>&1; then
        PYTHON=python
    else
        echo "error: Python 3 is required to verify staged desktop tools" >&2
        exit 1
    fi
fi
"$PYTHON" "$ROOT/scripts/verify-desktop-tools.py" --dir "$DEST" --target "$TARGET"

echo "staged desktop torrent tools for $TARGET in $DEST"
