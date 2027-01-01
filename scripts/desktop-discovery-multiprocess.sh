#!/usr/bin/env bash
# Multi-process installed Linux desktop discovery proof in a loopback-only namespace.
set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
cd "$ROOT"
umask 077
if [[ $# -gt 2 || ($# -ge 1 && $1 != --resilience) ||
      ($# -eq 2 && ! $2 =~ ^(consent|publisher|receiver|lock|coordinator)$) ]]; then
    echo 'usage: desktop-discovery-multiprocess.sh [--resilience [consent|publisher|receiver|lock|coordinator]]' >&2
    exit 2
fi
export PATH="$HOME/.install-action/bin:$PATH"
export TMPDIR="$PWD/target/test-tmp" TMP="$PWD/target/test-tmp" TEMP="$PWD/target/test-tmp"
export CARGO_NET_OFFLINE=true CARGO_INCREMENTAL=0 CARGO_BUILD_JOBS=4 NO_COLOR=1
KEEP_STATE="${KEEP_STATE:-0}"
state=""
socket_dir=""
cleanup_outer() {
    if [[ -n "$socket_dir" ]]; then
        rm -rf "$socket_dir"
    fi
    if [[ "$KEEP_STATE" != "1" && -n "$state" ]]; then
        rm -rf "$state"
    fi
}
trap cleanup_outer EXIT
mkdir -p "$TMPDIR"
state=$(mktemp -d "$TMPDIR/desktop-multiprocess.XXXXXXXX")
if [[ ! -d /tmp/opencode ]]; then
    mkdir -m 700 /tmp/opencode
fi
socket_dir=$(mktemp -d /tmp/opencode/vt-mp.XXXXXXXX)
chmod 700 "$socket_dir"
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
coordinator_args=(build -p vtorrent-rpc --features discovery-lab --bin vtorrent-discovery-coordinator)
if [[ -n "${CARGO_BUILD_TARGET:-}" ]]; then
    coordinator_args+=(--target "$CARGO_BUILD_TARGET")
fi
cargo "${coordinator_args[@]}" --offline --locked >/dev/null
coord_bin="$TARGET_DIR/${TARGET_SUBDIR}debug/vtorrent-discovery-coordinator"
test -x "$coord_bin"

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
printf 'coord   sha256 %s\n' "$(sha256sum "$coord_bin" | cut -d' ' -f1)"

export VTORRENT_E2E_STATE="$state"
export VTORRENT_E2E_SOCKDIR="$socket_dir"
export VTORRENT_E2E_APP="$app"
export VTORRENT_E2E_ROOT="$ROOT"
export VTORRENT_E2E_COORDINATOR="$coord_bin"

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
COORD="$VTORRENT_E2E_COORDINATOR"
SOCK_DIR="$VTORRENT_E2E_SOCKDIR"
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
DRIVER_PIDS=()
COORD_PID=""
PUB_SPEC_PID=""
REC_SPEC_PID=""
W_PUB_PID=""
W_REC_PID=""
stop_group() {
    local pid="$1"
    if [[ -z "$pid" ]]; then
        return 0
    fi
    kill -TERM -- "-$pid" 2>/dev/null || kill -TERM "$pid" 2>/dev/null || true
    for _ in $(seq 1 50); do
        if ! kill -0 -- "-$pid" 2>/dev/null; then
            break
        fi
        sleep 0.1
    done
    if kill -0 -- "-$pid" 2>/dev/null; then
        kill -KILL -- "-$pid" 2>/dev/null || true
    fi
    wait "$pid" 2>/dev/null || true
}
kill_tree() {
    local pid="$1"
    if [[ -z "$pid" ]]; then
        return 0
    fi
    local child
    for child in $(pgrep -P "$pid" 2>/dev/null || true); do
        kill_tree "$child"
    done
    kill -TERM "$pid" 2>/dev/null || true
}
cleanup_inner() {
    if [[ -n "${PUB_SPEC_PID:-}" ]]; then
        kill_tree "$PUB_SPEC_PID"
    fi
    if [[ -n "${REC_SPEC_PID:-}" ]]; then
        kill_tree "$REC_SPEC_PID"
    fi
    if [[ -n "${W_PUB_PID:-}" ]]; then
        kill_tree "$W_PUB_PID"
    fi
    if [[ -n "${W_REC_PID:-}" ]]; then
        kill_tree "$W_REC_PID"
    fi
    for pid in "${DRIVER_PIDS[@]:-}"; do
        if [[ -n "$pid" ]]; then
            stop_group "$pid"
        fi
    done
    if [[ -n "$COORD_PID" ]]; then
        kill -TERM "$COORD_PID" 2>/dev/null || true
        wait "$COORD_PID" 2>/dev/null || true
    fi
    kill "$OPENBOX_PID" 2>/dev/null || true
    kill "$XVFB_PID" 2>/dev/null || true
    wait "$OPENBOX_PID" 2>/dev/null || true
    wait "$XVFB_PID" 2>/dev/null || true
    if [[ -n "$SOCK_DIR" ]]; then
        rm -rf "$SOCK_DIR" 2>/dev/null || true
    fi
}
trap cleanup_inner EXIT

if [[ ${1:-} == --resilience ]]; then
    shift
    unshare --pid --fork --mount-proc --kill-child python3 -I -u "$ROOT/scripts/discovery_resilience.py" "$@"
    exit 0
fi

MP="$STATE/mp"
mkdir -p -m 700 "$MP" "$MP/coord" "$MP/fixture-publisher" "$MP/fixture-receiver"
publisher_home="$STATE/publisher-home"
receiver_home="$STATE/receiver-home"
for home in "$publisher_home" "$receiver_home"; do
    mkdir -p -m 700 "$home/.config" "$home/.local/share" "$home/.cache"
done
read -r -a PORTS <<<"$(python3 - <<'PYPORTS'
import socket
socks = []
ports = []
for _ in range(8):
    s = socket.socket()
    s.bind(('127.0.0.1', 0))
    ports.append(str(s.getsockname()[1]))
    socks.append(s)
print(' '.join(ports))
PYPORTS
)"
if [[ ${#PORTS[@]} -ne 8 ]]; then
    echo "error: could not allocate fixture driver ports" >&2
    exit 1
fi
coord_socket="$SOCK_DIR/c.sock"
publisher_socket="$SOCK_DIR/p.sock"
receiver_socket="$SOCK_DIR/r.sock"
coord_status="$MP/coord/status.json"
python3 - "$MP" "$coord_socket" "$coord_status" "$publisher_socket" "$receiver_socket" <<'PY'
import json, os, sys
mp, coord_socket, coord_status, publisher_socket, receiver_socket = sys.argv[1:]
def write(path, value):
    with open(path, 'w') as f:
        json.dump(value, f)
    os.chmod(path, 0o600)
write(os.path.join(mp, 'coord', 'config.json'), {
    'publisherSocket': publisher_socket,
    'receiverSocket': receiver_socket,
    'coordinatorSocket': coord_socket,
    'status': coord_status,
    'size': 524288,
    'scenario': 'default',
})
for role, root, socket in [('publisher', 'fixture-publisher', publisher_socket), ('receiver', 'fixture-receiver', receiver_socket)]:
    fixture_root = os.path.join(mp, root)
    write(os.path.join(fixture_root, 'config.json'), {
        'role': role,
        'stage': 1,
        'scenario': 'default',
        'size': 524288,
        'slowUploadBps': 0,
        'multi': {
            'agentSocket': socket,
            'coordinatorSocket': coord_socket,
        },
        'status': os.path.join(fixture_root, 'status.json'),
    })
PY
chmod 700 "$MP/coord" "$MP/fixture-publisher" "$MP/fixture-receiver"

env -u WAYLAND_DISPLAY -u GNOME_SETUP_DISPLAY NO_PROXY='*' no_proxy='*' \
    "$COORD" "$MP/coord/config.json" >"$STATE/coordinator.log" 2>&1 &
COORD_PID=$!
for _ in $(seq 1 30); do
    if ! kill -0 "$COORD_PID" 2>/dev/null; then
        echo "error: coordinator exited before listening" >&2
        cat "$STATE/coordinator.log" >&2 || true
        exit 1
    fi
    if [[ -S "$coord_socket" ]]; then
        break
    fi
    sleep 1
done
if [[ ! -S "$coord_socket" ]]; then
    echo "error: coordinator socket did not appear" >&2
    cat "$STATE/coordinator.log" >&2 || true
    exit 1
fi

start_driver() {
    local label="$1" role="$2" home="$3" fixture_root="$4" port="$5" native_port="$6"
    local driver_log="$STATE/$label-driver.log"
    local totp="$STATE/$label-totp"
    mkdir -m 700 "$totp"
    env -u WAYLAND_DISPLAY -u GNOME_SETUP_DISPLAY \
        DISPLAY="$DISPLAY" GDK_BACKEND=x11 XDG_SESSION_TYPE=x11 \
        HOME="$home" XDG_CONFIG_HOME="$home/.config" XDG_DATA_HOME="$home/.local/share" \
        XDG_CACHE_HOME="$home/.cache" \
        WEBKIT_DISABLE_COMPOSITING_MODE=1 WEBKIT_DISABLE_DMABUF_RENDERER=1 \
        VTORRENT_E2E_DISCOVERY_FIXTURE="$fixture_root/config.json" \
        VTORRENT_TOTP_STATE_DIR="$totp" \
        NO_PROXY='*' no_proxy='*' \
        setsid tauri-driver --port "$port" --native-port "$native_port" >"$driver_log" 2>&1 &
    local driver_pid=$!
    DRIVER_PIDS+=("$driver_pid")
    local ready=0
    for _ in $(seq 1 30); do
        if ! kill -0 "$driver_pid" 2>/dev/null; then
            echo "error: $label driver exited before listening" >&2
            cat "$driver_log" >&2 || true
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
        return 1
    fi
}

show_failure() {
    local label="$1"
    local coord_log="$STATE/coordinator.log"
    local homes=("$publisher_home" "$receiver_home")
    if [[ "${spec_prefix:-}" == "withdraw-" ]]; then
        coord_log="$STATE/withdraw-coordinator.log"
        homes=("${wp_home:-}" "${wr_home:-}")
    fi
    echo "---- $label coordinator log ----" >&2
    tail -80 "$coord_log" >&2 || true
    echo "---- $label coordinator status ----" >&2
    cat "$coord_status" >&2 || true
    echo "---- publisher driver log ----" >&2
    tail -40 "$STATE/${spec_prefix:-}publisher-driver.log" >&2 || true
    echo "---- receiver driver log ----" >&2
    tail -40 "$STATE/${spec_prefix:-}receiver-driver.log" >&2 || true
    for home in "${homes[@]}"; do
        if [[ -z "$home" ]]; then
            continue
        fi
        local app_log
        app_log="$(ls -t "$home/.local/share/io.vtorrent.client"/vtorrent.log* 2>/dev/null | head -1 || true)"
        if [[ -n "$app_log" && -f "$app_log" ]]; then
            echo "---- app log $app_log ----" >&2
            tail -80 "$app_log" >&2 || true
        fi
    done
    echo "---- publisher spec log ----" >&2
    tail -60 "$STATE/${spec_prefix:-}publisher-spec.log" >&2 || true
    echo "---- receiver spec log ----" >&2
    tail -60 "$STATE/${spec_prefix:-}receiver-spec.log" >&2 || true
}

start_driver publisher publisher "$publisher_home" "$MP/fixture-publisher" "${PORTS[0]}" "${PORTS[1]}"
start_driver receiver receiver "$receiver_home" "$MP/fixture-receiver" "${PORTS[2]}" "${PORTS[3]}"

run_spec() {
    local label="$1" spec="$2" port="$3" home="$4"
    (
        cd "$ROOT/vtorrent-ui"
        env \
            VTORRENT_E2E_SPEC="./e2e/$spec" \
            VTORRENT_E2E_FIXTURE_STATUS="$coord_status" \
            VTORRENT_E2E_PROOF_RELEASE="${proof_release:-$MP/coord/proof.release}" \
            VTORRENT_DESKTOP_APP="$APP" \
            TAURI_DRIVER_PORT="$port" \
            VTORRENT_TOTP_STATE_DIR="$STATE/$label-totp" \
            pnpm test:desktop
    ) >"$STATE/$label-spec.log" 2>&1
}
proof_release="$MP/coord/proof.release"
run_spec publisher desktop-discovery-multiprocess-publisher.spec.js "${PORTS[0]}" "$publisher_home" &
PUB_SPEC_PID=$!
run_spec receiver desktop-discovery-multiprocess-receiver.spec.js "${PORTS[2]}" "$receiver_home" &
REC_SPEC_PID=$!
proof_ok=0
for _ in $(seq 1 1800); do
    if ! kill -0 "$PUB_SPEC_PID" 2>/dev/null || ! kill -0 "$REC_SPEC_PID" 2>/dev/null; then
        break
    fi
    if [[ -f "$coord_status" ]] && python3 - "$coord_status" <<'PYCHECK'
import json, sys
try:
    with open(sys.argv[1]) as f:
        s = json.load(f)
    raise SystemExit(0 if s.get('phase') == 'complete' and s.get('settlementConfirmed') else 1)
except Exception:
    raise SystemExit(1)
PYCHECK
    then
        if python3 - "$coord_status" "$APP" "$COORD" "$STATE" <<'PY'
import json, os, sys
status_path, app, coord, state = sys.argv[1:]
with open(status_path) as f:
    status = json.load(f)
assert status['phase'] == 'complete', status
assert status['metadataRoundCompleted'] and status['metadataHops'] == 2, status
assert status['introductionConfirmed'] and status['directLinkObserved'], status
assert status['roundDone'] and not status['roundCancelled'], status
assert status['receiverExact'] and status['receiverSeeding'], status
assert status['sessionCount'] == 1 and len(status['sessions']) == 1, status
assert status['expectedCharge'] == 24414, status
assert status['settlementConfirmed'] and status['settlementTxid'], status
assert status['ledgerEmittedTotal'] == status['expectedCharge'], status
assert status['verifiedTxids'] == [status['listings'][0]['txid']], status
assert status['listings'][0]['txid'] and status['listings'][0]['blockHash'], status
assert status['downloadFileBytes'] == status['listings'][0]['size'], status
assert status['restoredFileBytes'] == 0, status
assert status['seedUploadedBytes'] == status['downloadFileBytes'], status
assert status['sent'] > 0 and status['received'] > 0, status
assert status['publisherSent'] > 0 and status['publisherReceived'] > 0, status
assert status['middleSent'] > 0 and status['middleReceived'] > 0, status
assert status['publisherChainHeight'] == status['receiverChainHeight'] == status['chainHeight'], status
assert status['publisherWalletAddress'] and status['receiverWalletAddress'], status
assert status['publisherWalletAddress'] != status['receiverWalletAddress'], status
assert status['publisherDownloadDir'] and status['appDownloadDir'], status
assert status['publisherDownloadDir'] != status['appDownloadDir'], status
udps = [status['publisherUdpAddr'], status['receiverUdpAddr'], status['coordinatorUdpAddr']]
assert len(set(udps)) == 3 and all(addr.startswith('9.9.9.9:') for addr in udps), udps
nodes = [status['publisherNodeId'], status['receiverNodeId'], status['coordinatorNodeId']]
assert len(set(nodes)) == 3 and all(nodes), nodes
assert status['publisherTcpAddr'] and status['publisherTcpAddr'].startswith('9.9.9.9:'), status
marker = os.path.join(os.path.dirname(status_path), 'status.round-active')
assert not os.path.exists(marker), marker
pids = [status['publisherPid'], status['receiverPid'], status['coordinatorPid']]
assert len(set(pids)) == 3 and all(pid > 0 for pid in pids), pids
for pid in pids:
    assert os.path.exists(f'/proc/{pid}'), pid
publisher_exe = os.path.realpath(f"/proc/{status['publisherPid']}/exe")
receiver_exe = os.path.realpath(f"/proc/{status['receiverPid']}/exe")
coord_exe = os.path.realpath(f"/proc/{status['coordinatorPid']}/exe")
assert publisher_exe == os.path.realpath(app), (publisher_exe, app)
assert receiver_exe == os.path.realpath(app), (receiver_exe, app)
assert coord_exe == os.path.realpath(coord), (coord_exe, coord)
assert app in open(f"/proc/{status['publisherPid']}/cmdline", 'rb').read().decode(errors='replace')
assert app in open(f"/proc/{status['receiverPid']}/cmdline", 'rb').read().decode(errors='replace')
assert coord in open(f"/proc/{status['coordinatorPid']}/cmdline", 'rb').read().decode(errors='replace')
def env_of(pid):
    data = open(f'/proc/{pid}/environ', 'rb').read().split(b'\0')
    out = {}
    for entry in data:
        if b'=' in entry:
            k, v = entry.split(b'=', 1)
            out[k.decode(errors='replace')] = v.decode(errors='replace')
    return out
pub_env = env_of(status['publisherPid'])
rec_env = env_of(status['receiverPid'])
assert pub_env.get('HOME') and rec_env.get('HOME'), (pub_env.get('HOME'), rec_env.get('HOME'))
assert pub_env['HOME'] != rec_env['HOME'], (pub_env['HOME'], rec_env['HOME'])
assert pub_env['HOME'].startswith(state) and rec_env['HOME'].startswith(state), (pub_env['HOME'], rec_env['HOME'])
assert pub_env.get('XDG_DATA_HOME') != rec_env.get('XDG_DATA_HOME'), (pub_env.get('XDG_DATA_HOME'), rec_env.get('XDG_DATA_HOME'))
print('multi-process proof:', status['publisherPid'], status['receiverPid'], status['coordinatorPid'])
print('metadata hops', status['metadataHops'], 'introduction', status['introductionConfirmed'],
      'direct', status['directLinkObserved'])
print('edges', status['publisherSent'], status['middleReceived'], status['middleSent'], status['received'])
print('settled', status['settlementTxid'], 'ledger', status['ledgerEmittedTotal'])
PY
        then
            proof_ok=1
            touch "$MP/coord/proof.release"
            break
        else
            touch "$MP/coord/proof.release" 2>/dev/null || true
            proof_ok=0
            break
        fi
    fi
    sleep 0.1
done
if (( proof_ok == 0 )); then
    touch "${proof_release:-$MP/coord/proof.release}" 2>/dev/null || true
    kill_tree "$PUB_SPEC_PID"
    kill_tree "$REC_SPEC_PID"
fi
publisher_rc=0
receiver_rc=0
wait "$PUB_SPEC_PID" || publisher_rc=$?
wait "$REC_SPEC_PID" || receiver_rc=$?
PUB_SPEC_PID=""
REC_SPEC_PID=""
if (( publisher_rc != 0 || receiver_rc != 0 || proof_ok == 0 )); then
    show_failure spec
    exit 1
fi
for pid in "${DRIVER_PIDS[@]}"; do
    stop_group "$pid"
done
DRIVER_PIDS=()
coord_rc=0
kill -TERM "$COORD_PID" 2>/dev/null || true
wait "$COORD_PID" || coord_rc=$?
COORD_PID=""
if (( coord_rc != 0 )); then
    echo "error: coordinator exited with status $coord_rc" >&2
    tail -80 "$STATE/coordinator.log" >&2 || true
    exit 1
fi

MP2="$STATE/mp-withdraw"
mkdir -p -m 700 "$MP2" "$MP2/coord" "$MP2/fixture-publisher" "$MP2/fixture-receiver"
wp_home="$STATE/withdraw-publisher-home"
wr_home="$STATE/withdraw-receiver-home"
for home in "$wp_home" "$wr_home"; do
    mkdir -p -m 700 "$home/.config" "$home/.local/share" "$home/.cache"
done
wp_socket="$SOCK_DIR/pw.sock"
wr_socket="$SOCK_DIR/rw.sock"
wc_socket="$SOCK_DIR/cw.sock"
coord_status="$MP2/coord/status.json"
python3 - "$MP2" "$wc_socket" "$coord_status" "$wp_socket" "$wr_socket" <<'PYCFG'
import json, os, sys
mp, coord_socket, coord_status, publisher_socket, receiver_socket = sys.argv[1:]
def write(path, value):
    with open(path, 'w') as f:
        json.dump(value, f)
    os.chmod(path, 0o600)
write(os.path.join(mp, 'coord', 'config.json'), {
    'publisherSocket': publisher_socket,
    'receiverSocket': receiver_socket,
    'coordinatorSocket': coord_socket,
    'status': coord_status,
    'size': 2097152,
    'scenario': 'withdraw',
})
for role, root, socket in [('publisher', 'fixture-publisher', publisher_socket), ('receiver', 'fixture-receiver', receiver_socket)]:
    fixture_root = os.path.join(mp, root)
    write(os.path.join(fixture_root, 'config.json'), {
        'role': role,
        'stage': 1,
        'scenario': 'withdraw',
        'size': 2097152,
        'slowUploadBps': 0,
        'multi': {
            'agentSocket': socket,
            'coordinatorSocket': coord_socket,
        },
        'status': os.path.join(fixture_root, 'status.json'),
    })
PYCFG
chmod 700 "$MP2/coord" "$MP2/fixture-publisher" "$MP2/fixture-receiver"
env -u WAYLAND_DISPLAY -u GNOME_SETUP_DISPLAY NO_PROXY='*' no_proxy='*' \
    "$COORD" "$MP2/coord/config.json" >"$STATE/withdraw-coordinator.log" 2>&1 &
COORD_PID=$!
for _ in $(seq 1 30); do
    if ! kill -0 "$COORD_PID" 2>/dev/null; then
        echo "error: withdrawal coordinator exited before listening" >&2
        cat "$STATE/withdraw-coordinator.log" >&2 || true
        exit 1
    fi
    if [[ -S "$wc_socket" ]]; then
        break
    fi
    sleep 1
done
if [[ ! -S "$wc_socket" ]]; then
    echo "error: withdrawal coordinator socket did not appear" >&2
    cat "$STATE/withdraw-coordinator.log" >&2 || true
    exit 1
fi
spec_prefix="withdraw-"
proof_release="$MP2/coord/proof.release"
start_driver withdraw-publisher publisher "$wp_home" "$MP2/fixture-publisher" "${PORTS[4]}" "${PORTS[5]}"
start_driver withdraw-receiver receiver "$wr_home" "$MP2/fixture-receiver" "${PORTS[6]}" "${PORTS[7]}"
run_spec withdraw-publisher desktop-discovery-multiprocess-withdraw-publisher.spec.js "${PORTS[4]}" "$wp_home" &
W_PUB_PID=$!
run_spec withdraw-receiver desktop-discovery-multiprocess-withdraw-receiver.spec.js "${PORTS[6]}" "$wr_home" &
W_REC_PID=$!
w_proof_ok=0
for _ in $(seq 1 900); do
    if ! kill -0 "$W_PUB_PID" 2>/dev/null || ! kill -0 "$W_REC_PID" 2>/dev/null; then
        break
    fi
    if [[ -f "$coord_status" ]] && python3 - "$coord_status" <<'PYWCHECK'
import json, sys
try:
    with open(sys.argv[1]) as f:
        s = json.load(f)
    raise SystemExit(0 if s.get('phase') == 'withdrawn' and s.get('withdrawalVerified') and s.get('roundCancelled') else 1)
except Exception:
    raise SystemExit(1)
PYWCHECK
    then
        if python3 - "$coord_status" "$APP" "$COORD" "$STATE" <<'PYW'
import json, os, sys
status_path, app, coord, state = sys.argv[1:]
with open(status_path) as f:
    status = json.load(f)
assert status['phase'] == 'withdrawn', status
assert status['roundCancelled'] and status['withdrawalVerified'], status
assert status['roundDone'] and not status['metadataRoundCompleted'], status
assert status['sharedSeeds'] == 0 and status['sessionCount'] == 0, status
assert status['receiverSessionId'] is None and status['verifiedTxids'] == [], status
assert status['publisherSettingsKib'] == 1, status
assert status['publisherSettingsShare'] and status['receiverSettingsFind'], status
assert status['listings'][0]['txid'] and status['listings'][0]['blockHash'], status
assert status['publisherWalletAddress'] and status['receiverWalletAddress'], status
assert status['publisherWalletAddress'] != status['receiverWalletAddress'], status
assert status['publisherDownloadDir'] and status['appDownloadDir'], status
assert status['publisherDownloadDir'] != status['appDownloadDir'], status
assert status['publisherTcpAddr'] and status['publisherTcpAddr'].startswith('9.9.9.9:'), status
udps = [status['publisherUdpAddr'], status['receiverUdpAddr'], status['coordinatorUdpAddr']]
assert len(set(udps)) == 3 and all(addr.startswith('9.9.9.9:') for addr in udps), udps
nodes = [status['publisherNodeId'], status['receiverNodeId'], status['coordinatorNodeId']]
assert len(set(nodes)) == 3 and all(nodes), nodes
pids = [status['publisherPid'], status['receiverPid'], status['coordinatorPid']]
assert len(set(pids)) == 3 and all(pid > 0 for pid in pids), pids
for pid in pids:
    assert os.path.exists(f'/proc/{pid}'), pid
assert os.path.realpath(f"/proc/{status['publisherPid']}/exe") == os.path.realpath(app)
assert os.path.realpath(f"/proc/{status['receiverPid']}/exe") == os.path.realpath(app)
assert os.path.realpath(f"/proc/{status['coordinatorPid']}/exe") == os.path.realpath(coord)
assert app in open(f"/proc/{status['publisherPid']}/cmdline", 'rb').read().decode(errors='replace')
assert app in open(f"/proc/{status['receiverPid']}/cmdline", 'rb').read().decode(errors='replace')
assert coord in open(f"/proc/{status['coordinatorPid']}/cmdline", 'rb').read().decode(errors='replace')
def env_of(pid):
    out = {}
    for entry in open(f'/proc/{pid}/environ', 'rb').read().split(b'\0'):
        if b'=' in entry:
            k, v = entry.split(b'=', 1)
            out[k.decode(errors='replace')] = v.decode(errors='replace')
    return out
pub_env = env_of(status['publisherPid'])
rec_env = env_of(status['receiverPid'])
assert pub_env.get('HOME') and rec_env.get('HOME')
assert pub_env['HOME'] != rec_env['HOME']
assert pub_env['HOME'].startswith(state) and rec_env['HOME'].startswith(state)
assert pub_env.get('XDG_DATA_HOME') and rec_env.get('XDG_DATA_HOME')
assert pub_env['XDG_DATA_HOME'] != rec_env['XDG_DATA_HOME']
print('withdrawal proof:', status['phase'], 'publisher kib', status['publisherSettingsKib'])
PYW
        then
            w_proof_ok=1
            touch "$MP2/coord/proof.release"
            break
        else
            touch "$MP2/coord/proof.release" 2>/dev/null || true
            w_proof_ok=0
            break
        fi
    fi
    sleep 0.1
done
if (( w_proof_ok == 0 )); then
    touch "$MP2/coord/proof.release" 2>/dev/null || true
    kill_tree "$W_PUB_PID"
    kill_tree "$W_REC_PID"
fi
wp_rc=0
wr_rc=0
wait "$W_PUB_PID" || wp_rc=$?
wait "$W_REC_PID" || wr_rc=$?
W_PUB_PID=""
W_REC_PID=""
if (( wp_rc != 0 || wr_rc != 0 || w_proof_ok == 0 )); then
    echo "---- withdrawal coordinator log ----" >&2
    tail -80 "$STATE/withdraw-coordinator.log" >&2 || true
    show_failure withdraw
    exit 1
fi
for pid in "${DRIVER_PIDS[@]}"; do
    stop_group "$pid"
done
DRIVER_PIDS=()
coord_rc=0
kill -TERM "$COORD_PID" 2>/dev/null || true
wait "$COORD_PID" || coord_rc=$?
COORD_PID=""
if (( coord_rc != 0 )); then
    echo "error: withdrawal coordinator exited with status $coord_rc" >&2
    tail -80 "$STATE/withdraw-coordinator.log" >&2 || true
    exit 1
fi
echo "desktop multi-process discovery proof passed"
INNER

unshare -Urn bash "$state/inside.sh" "$@"
