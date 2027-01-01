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
    local scenario="${9:-default}" slots="${10:-}" crash="${11:-}" size="${12:-524288}"
    local expected_sessions="${13:-}"
    local expect_failure=0
    if [[ "$label" == crash-1 ]]; then
        expect_failure=1
    fi
    mkdir -p "$home/.config" "$home/.local/share" "$home/.cache"
    mkdir -m 700 "$fixture_root"
    local status="$fixture_root/status.json"
    python3 - "$role" "$stage" "$slow" "$status" "$fixture_root/config.json" \
        "$scenario" "$slots" "$crash" "$size" <<'PY'
import json, sys
role, stage, slow, status, path, scenario, slots, crash, size = sys.argv[1:]
cfg = {"role": role, "stage": int(stage), "scenario": scenario, "size": int(size),
       "slowUploadBps": int(slow), "status": status}
if slots:
    cfg["maxActiveDownloads"] = int(slots)
if crash:
    cfg["crashAfterBytes"] = int(crash)
with open(path, 'w') as f:
    json.dump(cfg, f)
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
        VTORRENT_E2E_EXPECTED_SESSIONS="$expected_sessions" \
        VTORRENT_DESKTOP_APP="$APP" \
        TAURI_DRIVER_PORT="$port" \
        VTORRENT_TOTP_STATE_DIR="$totp" \
        pnpm test:desktop
    ) || rc=$?
    if (( rc != 0 && expect_failure == 1 )); then
        echo "$label exited as expected after fixture hard kill (rc=$rc)"
        rc=0
    elif (( rc != 0 )); then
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
# The metadata budget must fit both 809-byte records before the first piece stalls the seed.
start_stage receiver-1 desktop-discovery-receiver.spec.js receiver 1 1024 4444 \
    "$receiver_home" "$STATE/fixture-receiver-1"
python3 -I - "$STATE/fixture-receiver-1/status.json" <<'PY'
import hashlib, json, sys
from pathlib import Path
with open(sys.argv[1]) as f:
    status = json.load(f)
assert status['phase'] == 'active', status
assert status['receiverState'] == 'paused', status
assert status['receiverBytes'] == status['seedUploadedBytes'] == status['downloadFileBytes'] == 16384, status
assert status['sessionCount'] == 1, status
assert not status['receiptObserved'] and not status['settlementTxid'] and not status['settlementConfirmed'], status
assert status['settledBytes'] == status['ledgerEmittedTotal'] == 0, status
listing = status['listings'][0]
assert status['expectedCharge'] == 24414 and listing['size'] == 524288, status
downloads = Path(sys.argv[1]).parents[1] / 'receiver-home/.vtorrent/testnet/downloads'
assert downloads == Path(status['appDownloadDir'])
partial = downloads / 'desktop-discovery-one.bin'
assert partial.resolve() == partial and partial.is_file() and partial.stat().st_nlink == 1
assert hashlib.sha256(partial.read_bytes()).hexdigest() == '826e40c8c04af9c820cfb5f579234b0c8b83da955bc485ab54624bc74c3cf804'
info = listing['infoHash']
assert info == '41601dcc2da1dc60ada37e9bed38e03acf77e3e1'
marker = downloads / f'.vtorrent-torrent-{info}'
assert marker.resolve() == marker and marker.is_file() and marker.stat().st_nlink == 1
assert marker.read_bytes() == f'v1:{info}\n'.encode()
print('receiver stage 1 paused at', status['receiverBytes'], 'bytes')
PY
cp -a "$receiver_home" "$STATE/fallback-home"
fallback_downloads="$STATE/fallback-home/.vtorrent/testnet/downloads"
python3 - "$STATE/fallback-home/.vtorrent/testnet/torrents.json" "$fallback_downloads" <<'PY'
import json, sys
path, downloads = sys.argv[1:]
with open(path) as f:
    state = json.load(f)
state['download_dir'] = downloads
for session in state.get('sessions', []):
    session['download_dir'] = downloads
with open(path, 'w') as f:
    json.dump(state, f, indent=2)
PY
chmod 600 "$STATE/fallback-home/.vtorrent/testnet/torrents.json"

start_stage receiver-2 desktop-discovery-receiver.spec.js receiver 2 0 4445 \
    "$receiver_home" "$STATE/fixture-receiver-2"
python3 -I - "$STATE/fixture-receiver-1/status.json" "$STATE/fixture-receiver-2/status.json" <<'PY'
import json, sys
with open(sys.argv[1]) as f:
    first = json.load(f)
with open(sys.argv[2]) as f:
    status = json.load(f)
assert status['phase'] == 'complete', status
assert status['receiverExact'] and status['receiverSeeding'], status
assert status['settlementConfirmed'] and status['settlementTxid'], status
assert status['listings'][0]['infoHash'] == first['listings'][0]['infoHash'], status
assert status['receiverBytes'] == status['downloadFileBytes'] == status['listings'][0]['size'] == 524288, status
assert status['restoredFileBytes'] == first['downloadFileBytes'] == 16384, status
served = status['receiverBytes'] - status['restoredFileBytes']
assert status['receiptObserved'] and status['settledBytes'] == status['seedUploadedBytes'] == served == 507904, status
assert status['ledgerEmittedTotal'] == status['expectedCharge'] == served * 50000000 // (1 << 30) == 23651, status
assert status['sessionCount'] == 1, status
assert status['inboundSeeding'], status
assert status['restoredChainHeight'] == first['chainHeight'], (first, status)
print('receiver stage 2 settled', status['settlementTxid'], 'ledger', status['ledgerEmittedTotal'], 'served', served)
PY

start_stage receiver-fallback desktop-discovery-fallback.spec.js receiver 2 0 4447 \
    "$STATE/fallback-home" "$STATE/fixture-receiver-fallback" fallback
python3 - "$STATE/fixture-receiver-fallback/status.json" \
    "$STATE/fallback-home/.vtorrent/testnet/torrents.json" <<'PY'
import json, sys
with open(sys.argv[1]) as f:
    status = json.load(f)
with open(sys.argv[2]) as f:
    saved = json.load(f)
assert status['phase'] == 'complete', status
assert status['receiverExact'] and status['receiverSeeding'], status
assert status['sessionCount'] == 1, status
assert status['roundDone'] is False and status['verifiedTxids'] == [], status
assert status['trackerRequests'] >= 1, status
size = status['listings'][0]['size']
assert 0 < status['restoredFileBytes'] < size, status
assert status['seedUploadedBytes'] > 0, status
assert status['seedUploadedBytes'] + status['restoredFileBytes'] >= size, status
sessions = saved['sessions']
assert len(sessions) == 1, saved
assert not any(row.get('discover_origin') for row in sessions), saved
assert not sessions[0].get('paused'), saved
print('receiver fallback completed through', status['trackerUrl'])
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

withdraw_home="$STATE/withdraw-home"
mkdir -m 700 "$withdraw_home"
start_stage publisher-withdraw desktop-discovery-withdraw.spec.js publisher 1 0 4448 \
    "$withdraw_home" "$STATE/fixture-withdraw" withdraw "" "" 1048576
python3 - "$STATE/fixture-withdraw/status.json" <<'PY'
import json, sys
with open(sys.argv[1]) as f:
    status = json.load(f)
assert status['phase'] == 'withdrawn', status
assert status['roundCancelled'] and status['withdrawalVerified'], status
assert status['sharedSeeds'] == 0 and status['sessionCount'] == 0, status
assert status['settingsKib'] == 1, status
print('publisher withdrawal cancelled pending round without evidence or session')
PY

missing_home="$STATE/missing-home"
mkdir -m 700 "$missing_home"
start_stage missing desktop-discovery-missing.spec.js receiver 1 0 4449 \
    "$missing_home" "$STATE/fixture-missing" missing
python3 - "$STATE/fixture-missing/status.json" <<'PY'
import json, sys
with open(sys.argv[1]) as f:
    status = json.load(f)
assert status['phase'] == 'ready', status
assert status['roundDone'] is False and status['verifiedTxids'] == [], status
assert status['sessionCount'] == 0 and status['sent'] == 0 and status['received'] == 0, status
print('missing evidence failed closed with zero discovery traffic')
PY

replace_home="$STATE/replace-home"
mkdir -m 700 "$replace_home"
start_stage replace desktop-discovery-invalidated.spec.js receiver 1 0 4450 \
    "$replace_home" "$STATE/fixture-replace" replace
python3 - "$STATE/fixture-replace/status.json" <<'PY'
import json, sys
with open(sys.argv[1]) as f:
    status = json.load(f)
assert status['replacementTxid'] and not status['evidenceExpired'], status
assert status['roundDone'], status
assert status['listings'][0]['txid'] not in status['verifiedTxids'], status
assert status['replacementTxid'] not in status['verifiedTxids'], status
assert status['sessionCount'] == 0, status
print('replacement invalidated evidence', status['replacementTxid'])
PY

expire_home="$STATE/expire-home"
mkdir -m 700 "$expire_home"
start_stage expire desktop-discovery-invalidated.spec.js receiver 1 0 4451 \
    "$expire_home" "$STATE/fixture-expire" expire
python3 - "$STATE/fixture-expire/status.json" <<'PY'
import json, sys
with open(sys.argv[1]) as f:
    status = json.load(f)
assert status['evidenceExpired'] and not status['replacementTxid'], status
assert status['roundDone'] and status['verifiedTxids'] == [], status
assert status['sessionCount'] == 0, status
print('expired evidence cleared verification without a session')
PY

queue_home="$STATE/queue-home"
mkdir -m 700 "$queue_home"
start_stage queue desktop-discovery-queue.spec.js receiver 1 8192 4452 \
    "$queue_home" "$STATE/fixture-queue" queue 1
python3 - "$STATE/fixture-queue/status.json" <<'PY'
import json, sys
with open(sys.argv[1]) as f:
    status = json.load(f)
assert status['phase'] == 'active', status
assert status['roundDone'] and len(status['verifiedTxids']) == 2, status
assert status['sessionCount'] == 2 and len(status['sessions']) == 2, status
waiting = [row for row in status['sessions'] if row['state'] == 'waiting' and row['bytes'] == 0]
assert len(waiting) == 1, status
assert any(row['bytes'] > 0 for row in status['sessions']), status
assert status['settingsKib'] == 32 and status['effectiveDownloadRate'] == 32768, status
assert status['effectiveUploadRate'] == 32768, status
assert status['downloadFileBytes'] > 0, status
print('queue held one waiting session while one slot was occupied')
PY

start_stage queue-restore desktop-discovery-restore.spec.js receiver 2 0 4453 \
    "$queue_home" "$STATE/fixture-queue-restore" restore 1 "" 524288 2
python3 - "$STATE/fixture-queue/status.json" "$STATE/fixture-queue-restore/status.json" <<'PY'
import json, sys
with open(sys.argv[1]) as f:
    before = json.load(f)
with open(sys.argv[2]) as f:
    status = json.load(f)
assert status['sessionCount'] == 2 and len(status['sessions']) == 2, status
assert all(row['state'] == 'paused' for row in status['sessions']), status
listing_hashes = {row['infoHash'] for row in status['listings']}
assert {row['infoHash'] for row in status['sessions']} <= listing_hashes, status
assert status['roundDone'] is False and status['verifiedTxids'] == [], status
assert status['sent'] == 0 and status['received'] == 0 and not status['receiverSeeding'], status
assert status['restoredChainHeight'] == before['chainHeight'], (before, status)
assert status['restoredFileBytes'] >= before['downloadFileBytes'] > 0, (before, status)
print('wallet lock restore kept two paused sessions with no automatic lookup')
PY

crash_home="$STATE/crash-home"
mkdir -m 700 "$crash_home"
start_stage crash-1 desktop-discovery-crash.spec.js receiver 1 32768 4454 \
    "$crash_home" "$STATE/fixture-crash" crash "" 65536
python3 - "$STATE/fixture-crash/status.json" <<'PY'
import json, sys
with open(sys.argv[1]) as f:
    status = json.load(f)
assert status['phase'] == 'crashed' and status['crashed'], status
assert status['downloadFileBytes'] >= 65536, status
assert status['receiverSessionId'], status
print('hard-killed app at', status['downloadFileBytes'], 'bytes')
PY

start_stage crash-restore desktop-discovery-restore.spec.js receiver 2 0 4455 \
    "$crash_home" "$STATE/fixture-crash-restore" restore "" "" 524288 1
python3 - "$STATE/fixture-crash/status.json" "$STATE/fixture-crash-restore/status.json" <<'PY'
import json, sys
with open(sys.argv[1]) as f:
    before = json.load(f)
with open(sys.argv[2]) as f:
    status = json.load(f)
assert status['sessionCount'] == 1 and len(status['sessions']) == 1, status
assert status['sessions'][0]['state'] == 'paused', status
assert status['sessions'][0]['infoHash'] == status['listings'][0]['infoHash'], status
assert status['roundDone'] is False and status['verifiedTxids'] == [], status
assert status['sent'] == 0 and status['received'] == 0 and not status['receiverSeeding'], status
assert status['restoredChainHeight'] == before['chainHeight'], (before, status)
assert status['restoredFileBytes'] >= before['downloadFileBytes'] >= 65536, (before, status)
print('hard-kill restore kept the paused session without automatic overlay retry')
PY

echo "desktop discovery acceptance passed"
INNER

unshare -Urn bash "$state/inside.sh"
