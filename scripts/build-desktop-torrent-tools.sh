#!/usr/bin/env bash
# Build the standalone torrent tools and stage them for the desktop bundle.
#
# The tool crate is deliberately outside the root workspace, so this only
# touches tools/torrent-tools/target and vtorrent-tauri/binaries. The daemon
# image, root Cargo.lock, and release artifacts are untouched.
set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
TOOLS="$ROOT/tools/torrent-tools"
DEST="$ROOT/vtorrent-tauri/binaries"

mkdir -p "$DEST"
(cd "$TOOLS" && cargo build --release --bins)

ext=""
case "$(uname -s)" in
    MINGW*|MSYS*|CYGWIN*) ext=".exe" ;;
esac

for bin in vtorrent-create-torrent vtorrent-tracker; do
    cp "$TOOLS/target/release/$bin$ext" "$DEST/$bin$ext"
    chmod 0755 "$DEST/$bin$ext" 2>/dev/null || true
done

echo "staged desktop torrent tools in $DEST"
