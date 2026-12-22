#!/usr/bin/env bash
# Run the Tauri/WebKitWebDriver desktop journey.
#
# This drives the real release binary through the DOM (not Xvfb clicks):
# create a testnet wallet, wait for the dashboard card, and exercise the
# faucet button. Requires tauri-driver and WebKitWebDriver on PATH.
set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
# shellcheck source=scripts/ensure-release-lock.sh
source "$ROOT/scripts/ensure-release-lock.sh"
DISPLAY_NUM="${DISPLAY_NUM:-105}"
PORT="${TAURI_DRIVER_PORT:-4444}"
HOME_DIR="$ROOT/target/desktop-e2e-home"
LOG_DIR="$ROOT/target/desktop-e2e"
FAUCET_FIXTURE="${FAUCET_FIXTURE:-0}"
mkdir -p "$LOG_DIR"

if [[ "${SKIP_BUILD:-0}" != "1" ]]; then
    (cd "$ROOT/vtorrent-ui" && pnpm build >/dev/null)
    # Use the Tauri CLI so the production frontendDist is embedded (a plain
    # cargo build resolves devUrl and tries to reach localhost:3000).
    if [[ "$FAUCET_FIXTURE" == "1" ]]; then
        (cd "$ROOT/vtorrent-tauri" && "$ROOT/vtorrent-ui/node_modules/.bin/tauri" build --no-bundle --features e2e-faucet-fixture -- --locked >/dev/null)
    else
        (cd "$ROOT/vtorrent-tauri" && "$ROOT/vtorrent-ui/node_modules/.bin/tauri" build --no-bundle -- --locked >/dev/null)
    fi
fi

if ss -ltn 2>/dev/null | grep -q ':22526 '; then
    echo "error: port 22526 is already in use; stop the other node first" >&2
    exit 1
fi

for tool in tauri-driver WebKitWebDriver; do
    if ! command -v "$tool" >/dev/null 2>&1; then
        echo "error: $tool not found on PATH" >&2
        echo "       install: apt-get install webkitgtk-webdriver; cargo install tauri-driver --locked" >&2
        exit 1
    fi
done

rm -rf "$HOME_DIR"
mkdir -p "$HOME_DIR/.config" "$HOME_DIR/.local/share" "$HOME_DIR/.cache"
XVFB_PID=""
OPENBOX_PID=""
DRIVER_PID=""
cleanup() {
    [[ -n "$DRIVER_PID" ]] && kill "$DRIVER_PID" 2>/dev/null || true
    [[ -n "$OPENBOX_PID" ]] && kill "$OPENBOX_PID" 2>/dev/null || true
    [[ -n "$XVFB_PID" ]] && kill "$XVFB_PID" 2>/dev/null || true
    if [[ "${KEEP_E2E_HOME:-0}" != "1" ]]; then
        rm -rf "$HOME_DIR"
    fi
}
trap cleanup EXIT

Xvfb ":$DISPLAY_NUM" -screen 0 1280x1024x24 >"$LOG_DIR/xvfb.log" 2>&1 &
XVFB_PID=$!
sleep 2
DISPLAY=":$DISPLAY_NUM" openbox --sm-disable >"$LOG_DIR/openbox.log" 2>&1 &
OPENBOX_PID=$!
sleep 1

fixture_env=()
if [[ "$FAUCET_FIXTURE" == "1" ]]; then
    fixture_env+=(VTORRENT_E2E_FAUCET_FIXTURE=1)
fi
env -u WAYLAND_DISPLAY -u GNOME_SETUP_DISPLAY \
    DISPLAY=":$DISPLAY_NUM" GDK_BACKEND=x11 XDG_SESSION_TYPE=x11 \
    HOME="$HOME_DIR" \
    XDG_CONFIG_HOME="$HOME_DIR/.config" \
    XDG_DATA_HOME="$HOME_DIR/.local/share" \
    XDG_CACHE_HOME="$HOME_DIR/.cache" \
    WEBKIT_DISABLE_COMPOSITING_MODE=1 WEBKIT_DISABLE_DMABUF_RENDERER=1 \
    "${fixture_env[@]}" \
    tauri-driver --port "$PORT" >"$LOG_DIR/tauri-driver.log" 2>&1 &
DRIVER_PID=$!

for _ in $(seq 1 30); do
    if curl -sf --max-time 1 "http://127.0.0.1:${PORT}/status" >/dev/null 2>&1; then
        break
    fi
    sleep 1
done

set +e
if [[ "$FAUCET_FIXTURE" == "1" ]]; then
    (cd "$ROOT/vtorrent-ui" && VTORRENT_E2E_SPEC=./e2e/desktop-faucet-fixture.spec.js pnpm test:desktop)
else
    (cd "$ROOT/vtorrent-ui" && pnpm test:desktop)
fi
status=$?
set -e

if (( status != 0 )); then
    echo "---- tauri-driver log ----" >&2
    tail -30 "$LOG_DIR/tauri-driver.log" >&2 || true
    app_log="$(ls -t "$HOME_DIR/.local/share/io.vtorrent.client"/vtorrent.log* 2>/dev/null | head -1 || true)"
    if [[ -n "$app_log" && -f "$app_log" ]]; then
        echo "---- app log ----" >&2
        tail -40 "$app_log" >&2
    fi
fi
exit "$status"
