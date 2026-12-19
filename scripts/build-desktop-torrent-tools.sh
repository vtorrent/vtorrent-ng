#!/usr/bin/env bash
# Build the standalone torrent tools and stage them for the desktop bundle.
#
# The tool crate is deliberately outside the root workspace, so the first build
# only touches tools/torrent-tools/target. The adopt CLI lives in the workspace
# `vtorrent-torrent` crate, so its release build writes to the root target
# directory. Nothing here modifies the daemon image or its release artifacts.
set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
TOOLS="$ROOT/tools/torrent-tools"
DEST="$ROOT/vtorrent-tauri/binaries"

mkdir -p "$DEST"
(cd "$TOOLS" && cargo build --release --bins)
(cd "$ROOT" && cargo build --release -p vtorrent-torrent --bin vtorrent-adopt-torrent)

release_dir="target/${CARGO_BUILD_TARGET:+$CARGO_BUILD_TARGET/}release"
ext=""
case "${CARGO_BUILD_TARGET:-$(uname -s)}" in
    *-windows-*|MINGW*|MSYS*|CYGWIN*) ext=".exe" ;;
esac

for bin in vtorrent-create-torrent vtorrent-tracker; do
    cp "$TOOLS/$release_dir/$bin$ext" "$DEST/$bin$ext"
    chmod 0755 "$DEST/$bin$ext" 2>/dev/null || true
done

cp "$ROOT/$release_dir/vtorrent-adopt-torrent$ext" "$DEST/vtorrent-adopt-torrent$ext"
chmod 0755 "$DEST/vtorrent-adopt-torrent$ext" 2>/dev/null || true

echo "staged desktop torrent tools in $DEST"
