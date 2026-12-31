#!/usr/bin/env bash
# Installed Linux desktop discovery acceptance in a loopback-only namespace.
set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
cd "$ROOT"
umask 077
export PATH="$HOME/.install-action/bin:$PATH"
export TMPDIR="$PWD/target/test-tmp" TMP="$PWD/target/test-tmp" TEMP="$PWD/target/test-tmp"
export CARGO_NET_OFFLINE=true CARGO_INCREMENTAL=0 CARGO_BUILD_JOBS=4 NO_COLOR=1
mkdir -p "$TMPDIR"
state=$(mktemp -d "$TMPDIR/desktop-discovery.XXXXXXXX")
KEEP_STATE="${KEEP_STATE:-0}"
cleanup_outer() {
    if [[ "$KEEP_STATE" != "1" ]]; then
        rm -rf "$state"
    fi
}
trap cleanup_outer EXIT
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

for tool in tauri-driver WebKitWebDriver Xvfb openbox dpkg-deb curl python3; do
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

# Export inputs for the namespace helper.
export VTORRENT_E2E_STATE="$state"
export VTORRENT_E2E_APP="$app"
export VTORRENT_E2E_ROOT="$ROOT"

cat >"$state/inside.sh" <<'INNER'
set -euo pipefail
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
APP="$VTORRENT_E2E_APP"
DISPLAY_NUM=107
export DISPLAY=":$DISPLAY_NUM"
export GDK_BACKEND=x11 XDG_SESSION_TYPE=x11
export WEBKIT_DISABLE_COMPOSITING_MODE=1 WEBKIT_DISABLE_DMABUF_RENDERER=1
unset WAYLAND_DISPLAY GNOME_SETUP_DISPLAY || true
Xvfb "$DISPLAY" -screen 0 1280x1024x24 >"$STATE/xvfb.log" 2>&1 &
XVFB_PID=$!
sleep 2
openbox --sm-disable >"$STATE/openbox.log" 2>&1 &
OPENBOX_PID=$!
sleep 1
DRIVER_PID=""
cleanup_inner() {
    if [[ -n "$DRIVER_PID" ]]; then
        kill "$DRIVER_PID" 2>/dev/null || true
        wait "$DRIVER_PID" 2>/dev/null || true
    fi
    kill "$OPENBOX_PID" 2>/dev/null || true
    kill "$XVFB_PID" 2>/dev/null || true
}
trap cleanup_inner EXIT

start_stage() {
    local label="$1" spec="$2" role="$3" stage="$4" slow="$5" port="$6" home="$7" fixture_root="$8"
    mkdir -p "$home/.config" "$home/.local/share" "$home/.cache"
    mkdir -m 700 "$fixture_root"
    local status="$fixture_root/status.json"
    python3 - "$role" "$stage" "$slow" "$status" "$fixture_root/config.json" <<'PY'
import json, sys
role, stage, slow, status, path = sys.argv[1:]
with open(path, 'w') as f:
    json.dump({"role": role, "stage": int(stage), "size": 524288,
               "slowUploadBps": int(slow), "status": status}, f)
PY
    chmod 600 "$fixture_root/config.json"
    rm -f "$status"
    local driver_log="$STATE/$label-driver.log"
    local totp="$STATE/$label-totp"
    local native_port=$((port + 100))
    mkdir -m 700 "$totp"
    env -u WAYLAND_DISPLAY -u GNOME_SETUP_DISPLAY \
        DISPLAY="$DISPLAY" GDK_BACKEND=x11 XDG_SESSION_TYPE=x11 \
        HOME="$home" XDG_CONFIG_HOME="$home/.config" XDG_DATA_HOME="$home/.local/share" \
        XDG_CACHE_HOME="$home/.cache" \
        WEBKIT_DISABLE_COMPOSITING_MODE=1 WEBKIT_DISABLE_DMABUF_RENDERER=1 \
        VTORRENT_E2E_DISCOVERY_FIXTURE="$fixture_root/config.json" \
        VTORRENT_TOTP_STATE_DIR="$totp" \
        NO_PROXY='*' no_proxy='*' \
        tauri-driver --port "$port" --native-port "$native_port" >"$driver_log" 2>&1 &
    DRIVER_PID=$!
    local ready=0
    for _ in $(seq 1 30); do
        if ! kill -0 "$DRIVER_PID" 2>/dev/null; then
            echo "error: $label driver exited before listening" >&2
            cat "$driver_log" >&2 || true
            DRIVER_PID=""
            return 1
        fi
        if curl -sf --max-time 1 "http://127.0.0.1:$port/status" >/dev/null 2>&1; then
            ready=1
            break
        fi
        sleep 1
    done
    if (( ready == 0 )); then
        echo "error: $label driver did not listen on port $port" >&2
        cat "$driver_log" >&2 || true
        pkill -TERM -P "$DRIVER_PID" 2>/dev/null || true
        kill "$DRIVER_PID" 2>/dev/null || true
        wait "$DRIVER_PID" 2>/dev/null || true
        DRIVER_PID=""
        return 1
    fi
    local rc=0
    (
        cd "$ROOT/vtorrent-ui"
        VTORRENT_E2E_SPEC="./e2e/$spec" \
        VTORRENT_E2E_FIXTURE_STATUS="$status" \
        VTORRENT_E2E_STAGE="$stage" \
        VTORRENT_DESKTOP_APP="$APP" \
        TAURI_DRIVER_PORT="$port" \
        VTORRENT_TOTP_STATE_DIR="$totp" \
        pnpm test:desktop
    ) || rc=$?
    if (( rc != 0 )); then
        echo "---- $label driver log ----" >&2
        tail -40 "$driver_log" >&2 || true
        local app_log
        app_log="$(ls -t "$home/.local/share/io.vtorrent.client"/vtorrent.log* 2>/dev/null | head -1 || true)"
        if [[ -n "$app_log" && -f "$app_log" ]]; then
            echo "---- $label app log ----" >&2
            tail -60 "$app_log" >&2 || true
        fi
        if [[ -f "$status" ]]; then
            echo "---- $label fixture status ----" >&2
            cat "$status" >&2 || true
        fi
    fi
    pkill -TERM -P "$DRIVER_PID" 2>/dev/null || true
    kill "$DRIVER_PID" 2>/dev/null || true
    wait "$DRIVER_PID" 2>/dev/null || true
    DRIVER_PID=""
    return "$rc"
}

receiver_home="$STATE/receiver-home"
mkdir -m 700 "$receiver_home"
start_stage receiver-1 desktop-discovery-receiver.spec.js receiver 1 32768 4444 \
    "$receiver_home" "$STATE/fixture-receiver-1"
python3 - "$STATE/fixture-receiver-1/status.json" <<'PY'
import json, sys
with open(sys.argv[1]) as f:
    status = json.load(f)
assert status['phase'] == 'active', status
assert status['receiverState'] == 'paused', status
assert status['receiverBytes'] > 0, status
assert status['sessionCount'] == 1, status
assert status['expectedCharge'] == 24414, status
assert 0 < status['downloadFileBytes'] < status['listings'][0]['size'], status
print('receiver stage 1 paused at', status['receiverBytes'], 'bytes')
PY

start_stage receiver-2 desktop-discovery-receiver.spec.js receiver 2 0 4445 \
    "$receiver_home" "$STATE/fixture-receiver-2"
python3 - "$STATE/fixture-receiver-1/status.json" "$STATE/fixture-receiver-2/status.json" <<'PY'
import json, sys
with open(sys.argv[1]) as f:
    first = json.load(f)
with open(sys.argv[2]) as f:
    status = json.load(f)
assert status['phase'] == 'complete', status
assert status['receiverExact'] and status['receiverSeeding'], status
assert status['settlementConfirmed'] and status['settlementTxid'], status
assert status['expectedCharge'] == 24414, status
assert status['ledgerEmittedTotal'] == status['expectedCharge'], status
assert status['sessionCount'] == 1, status
assert status['inboundSeeding'], status
assert status['restoredChainHeight'] == first['chainHeight'], (first, status)
assert status['restoredFileBytes'] >= first['downloadFileBytes'] and status['restoredFileBytes'] > 0, (first, status)
print('receiver stage 2 settled', status['settlementTxid'], 'ledger', status['ledgerEmittedTotal'])
PY

publisher_home="$STATE/publisher-home"
mkdir -m 700 "$publisher_home"
start_stage publisher desktop-discovery-publisher.spec.js publisher 1 0 4446 \
    "$publisher_home" "$STATE/fixture-publisher"
python3 - "$STATE/fixture-publisher/status.json" <<'PY'
import json, sys
with open(sys.argv[1]) as f:
    status = json.load(f)
assert status['phase'] == 'complete', status
assert status['roundDone'] and status['receiverExact'] and status['receiverSeeding'], status
assert status['sharedSeeds'] == 1, status
assert status['sessionCount'] == 1, status
print('publisher served', status['expectedFile'], 'to', status['receiverSessionId'])
PY

echo "desktop discovery acceptance passed"
INNER

unshare -Urn bash "$state/inside.sh"
