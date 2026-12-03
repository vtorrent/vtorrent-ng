#!/usr/bin/env bash
# Refuse to package a desktop app around a stale frontend build.
#
# `tauri.conf.json` points `frontendDist` at `../vtorrent-ui/dist` and has an
# empty `beforeBuildCommand`, so `tauri build` embeds whatever is in `dist`
# right now. That directory is gitignored. On a clean checkout it does not
# exist; on a working tree it may be days old. Either way the bundle would ship
# a frontend that does not match the source, and nothing would say so.
#
# Run this immediately before packaging. It is cheap and read-only.
#
#   ./scripts/check-frontend-dist.sh
set -euo pipefail

cd "$(dirname "$0")/.."

dist="vtorrent-ui/dist"
src="vtorrent-ui/src"

if [ ! -f "$dist/index.html" ]; then
    echo "error: $dist/index.html is missing; run 'pnpm --dir vtorrent-ui build'" >&2
    exit 1
fi

# Newest source file, and the built entry point.
newest_src=$(find "$src" -type f -newer "$dist/index.html" | head -1 || true)
if [ -n "$newest_src" ]; then
    echo "error: $dist is older than $newest_src" >&2
    echo "       run 'pnpm --dir vtorrent-ui build' before packaging" >&2
    exit 1
fi

# The bundle must not contain sourcemaps: they were 1.5 MB of installer weight.
if compgen -G "$dist/assets/*.map" > /dev/null; then
    echo "error: $dist contains sourcemaps; rebuild with build.sourcemap disabled" >&2
    exit 1
fi

echo "frontend dist is current: $(find "$dist/assets" -name '*.js' | wc -l) js asset(s)"
