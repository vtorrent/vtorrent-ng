#!/usr/bin/env bash
# Coordinator-free three-desktop discovery proof in a loopback-only namespace.
set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
cd "$ROOT"
umask 077
if [[ $# -gt 2 || ($# -ge 2 && $1 != --resilience) ||
      ($# -eq 2 && ! $2 =~ ^(consent|publisher|receiver|lock|neighbor|neighbor-transfer)$) ]]; then
    echo 'usage: desktop-discovery-multiprocess.sh [--resilience [consent|publisher|receiver|lock|neighbor|neighbor-transfer]]' >&2
    exit 2
fi
export PATH="$HOME/.install-action/bin:$PATH"
export TMPDIR="$PWD/target/test-tmp" TMP="$PWD/target/test-tmp" TEMP="$PWD/target/test-tmp"
export CARGO_NET_OFFLINE=true CARGO_INCREMENTAL=0 CARGO_BUILD_JOBS=4 NO_COLOR=1
KEEP_STATE="${KEEP_STATE:-0}"
state=""
cleanup_outer() {
    if [[ "$KEEP_STATE" != "1" && -n "$state" ]]; then
        rm -rf "$state"
    fi
}
trap cleanup_outer EXIT
if [[ ! -d /tmp/opencode ]]; then
    mkdir -m 700 /tmp/opencode
fi
state=$(mktemp -d /tmp/opencode/dm.XXXXXXXX)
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

for tool in tauri-driver WebKitWebDriver Xvfb openbox dpkg-deb curl python3 cargo setsid pgrep; do
    if ! command -v "$tool" >/dev/null 2>&1; then
        echo "error: $tool not found on PATH" >&2
        exit 1
    fi
done

if [[ "${SKIP_BUILD:-0}" != "1" ]]; then
    pnpm --dir vtorrent-ui build >/dev/null
    scripts/check-frontend-dist.sh >/dev/null
    if [[ "${SKIP_TOOLS:-0}" != "1" ]]; then
        missing_tool=0
        for bin in vtorrent-create-torrent vtorrent-tracker vtorrent-adopt-torrent; do
            if [[ ! -x "$ROOT/vtorrent-tauri/binaries/$bin" ]]; then
                missing_tool=1
            fi
        done
        if (( missing_tool == 1 )); then
            scripts/build-desktop-torrent-tools.sh >/dev/null
        fi
    fi
    tauri_args=(build --bundles deb --features e2e-discovery-fixture)
    if [[ -n "${CARGO_BUILD_TARGET:-}" ]]; then
        tauri_args+=(--target "$CARGO_BUILD_TARGET")
    fi
    (
        cd vtorrent-tauri
        ../vtorrent-ui/node_modules/.bin/tauri "${tauri_args[@]}" \
            -- --offline --locked >/dev/null
    )
fi

deb=""
if [[ -d "$DEB_DIR" ]]; then
    deb="$(find "$DEB_DIR" -maxdepth 1 -type f -name 'vTorrent_*.deb' -printf '%T@ %p\n' \
        2>/dev/null | sort -n | tail -n 1 | cut -d' ' -f2- || true)"
fi
if [[ -z "$deb" || ! -f "$deb" ]]; then
    echo "error: packaged desktop binary not found under $DEB_DIR" >&2
    exit 1
fi
copy="$state/$(basename "$deb")"
cp "$deb" "$copy"
scripts/package-desktop.sh --verify-only "$copy" >/dev/null
dpkg-deb -x "$copy" "$state/root"
app="$state/root/usr/bin/vtorrent-tauri"
test -x "$app"
printf 'artifact sha256 %s\n' "$(sha256sum "$copy" | cut -d' ' -f1)"
printf 'binary  sha256 %s\n' "$(sha256sum "$app" | cut -d' ' -f1)"

export VTORRENT_E2E_STATE="$state"
export VTORRENT_E2E_APP="$app"
export VTORRENT_E2E_ROOT="$ROOT"

cat >"$state/inside.sh" <<'INNER'
set -euo pipefail
ulimit -c 0 || true
ip link set lo up
ip addr add 9.9.9.9/32 dev lo
if ip route show default | grep -q .; then
    echo "error: namespace has a default IPv4 route" >&2
    exit 1
fi
if ip -6 route show default 2>/dev/null | grep -q .; then
    echo "error: namespace has a default IPv6 route" >&2
    exit 1
fi
unset HTTP_PROXY HTTPS_PROXY ALL_PROXY http_proxy https_proxy all_proxy
export NO_PROXY='*' no_proxy='*'
ROOT="$VTORRENT_E2E_ROOT"
STATE="$VTORRENT_E2E_STATE"
export GDK_BACKEND=x11 XDG_SESSION_TYPE=x11
export WEBKIT_DISABLE_COMPOSITING_MODE=1 WEBKIT_DISABLE_DMABUF_RENDERER=1
unset WAYLAND_DISPLAY GNOME_SETUP_DISPLAY || true
display_file="$STATE/xvfb.display"
Xvfb -displayfd 3 -screen 0 1280x1024x24 3>"$display_file" >"$STATE/xvfb.log" 2>&1 &
XVFB_PID=$!
for _ in $(seq 1 50); do
    if [[ -s "$display_file" ]]; then
        break
    fi
    sleep 0.1
done
DISPLAY_NUM=$(head -n1 "$display_file" 2>/dev/null | tr -d '[:space:]')
if [[ -z "$DISPLAY_NUM" ]]; then
    echo "error: Xvfb did not publish a display" >&2
    cat "$STATE/xvfb.log" >&2 || true
    exit 1
fi
export DISPLAY=":$DISPLAY_NUM"
for _ in $(seq 1 50); do
    if [[ -S "/tmp/.X11-unix/X$DISPLAY_NUM" ]]; then
        break
    fi
    sleep 0.1
done
if [[ ! -S "/tmp/.X11-unix/X$DISPLAY_NUM" ]]; then
    echo "error: Xvfb display socket did not appear" >&2
    cat "$STATE/xvfb.log" >&2 || true
    exit 1
fi
openbox --sm-disable >"$STATE/openbox.log" 2>&1 &
OPENBOX_PID=$!
sleep 0.5
cleanup_inner() {
    kill "$OPENBOX_PID" 2>/dev/null || true
    kill "$XVFB_PID" 2>/dev/null || true
    wait "$OPENBOX_PID" 2>/dev/null || true
    wait "$XVFB_PID" 2>/dev/null || true
}
trap cleanup_inner EXIT
if [[ ${1:-} == --resilience ]]; then
    shift
    unshare --pid --fork --mount-proc --kill-child python3 -I -u "$ROOT/scripts/discovery_resilience.py" resilience "$@"
else
    unshare --pid --fork --mount-proc --kill-child python3 -I -u "$ROOT/scripts/discovery_resilience.py" "${1:-default}"
fi
INNER

unshare -Urn bash "$state/inside.sh" "$@"
