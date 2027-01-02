"""Coordinator-free three-desktop discovery and resilience fixture driver."""

import contextlib
import hashlib
import json
import os
from pathlib import Path
import select
import shutil
import signal
import socket
import struct
import subprocess
import sys
import threading
import time
import urllib.request

ROLES = ('publisher', 'neighbor', 'receiver')
CASES = ('consent', 'publisher', 'receiver', 'lock', 'neighbor', 'neighbor-transfer')
MODES = ('default', 'withdraw')
IP = '9.9.9.9'
PIECE = 16384
SIZE = 524288
NAME = 'desktop-discovery-one.bin'
INFO_HASH = '41601dcc2da1dc60ada37e9bed38e03acf77e3e1'
EXPECTED = bytes((i // PIECE + i % 251) % 241 for i in range(SIZE))
SHA256 = hashlib.sha256(EXPECTED).hexdigest()
ROOT = Path(os.environ['VTORRENT_E2E_ROOT'])
APP = Path(os.environ['VTORRENT_E2E_APP'])
STATE = Path(os.environ['VTORRENT_E2E_STATE']) / 'proofs'
STATE.mkdir(mode=0o700, parents=True, exist_ok=True)
COIN = 100_000_000
FUNDED = 150 * COIN
RECEIVER_FUNDING = 100 * COIN


def write_json(path, data, mode=0o600):
    path = Path(path)
    tmp = path.with_name(path.name + f'.tmp-{os.getpid()}')
    with tmp.open('w') as stream:
        json.dump(data, stream, indent=2, sort_keys=True)
        stream.write('\n')
    os.chmod(tmp, mode)
    os.replace(tmp, path)


def read_json(path):
    return json.loads(Path(path).read_bytes())


def wait_for(label, predicate, seconds=60, interval=0.05):
    deadline = time.monotonic() + seconds
    last = None
    while time.monotonic() < deadline:
        try:
            result = predicate()
            if result:
                return result
        except (OSError, json.JSONDecodeError) as error:
            last = error
        time.sleep(interval)
    if last is not None:
        raise TimeoutError(f'{label}: {last}')
    raise TimeoutError(label)


def endpoint_released(kind, port):
    with socket.socket(type=kind) as sock:
        if kind == socket.SOCK_STREAM:
            sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        try:
            sock.bind((IP, port))
        except OSError:
            return False
    return True


def assert_released(kind, port):
    assert endpoint_released(kind, port), f'fixture endpoint still bound: {port}'


def alloc_ports(count):
    with contextlib.ExitStack() as stack:
        listeners = [stack.enter_context(socket.socket()) for _ in range(count)]
        for listener in listeners:
            listener.bind(('127.0.0.1', 0))
        return [listener.getsockname()[1] for listener in listeners]


def driver_ready(port):
    try:
        with urllib.request.urlopen(f'http://127.0.0.1:{port}/status', timeout=1) as response:
            return response.status == 200
    except OSError:
        return False


def reap_descendants():
    assert os.getpid() == 1
    try:
        while os.waitpid(-1, os.WNOHANG)[0]:
            pass
    except ChildProcessError:
        return True
    for pid in Path('/proc/thread-self/children').read_text().split():
        with contextlib.suppress(ProcessLookupError):
            os.kill(int(pid), signal.SIGKILL)
    return False


class Connections:
    def __init__(self):
        self.syns = []
        self.lock = threading.Lock()
        self.stop = threading.Event()
        self.thread = threading.Thread(target=self.observe)
        self.socket = socket.socket(socket.AF_PACKET, socket.SOCK_DGRAM, socket.htons(0x0800))
        self.socket.bind(('lo', 0x0800))
        self.socket.setblocking(False)

    def observe(self):
        while not self.stop.is_set():
            if select.select([self.socket], [], [], 0.1)[0]:
                with self.lock:
                    self.drain()

    def drain(self):
        destination = socket.inet_aton(IP)
        while not self.stop.is_set():
            try:
                ip = self.socket.recv(20, socket.MSG_PEEK)
            except BlockingIOError:
                return
            if ip[9] != 6 or ip[16:20] != destination:
                self.socket.recv(1)
                continue
            header = self.socket.recv(34)
            assert len(header) == 34 and header[0] == 0x45, 'unexpected TCP header'
            if header[33] & 0x12 == 2:
                self.syns.append(int.from_bytes(header[22:24], 'big'))

    def check(self, count, port):
        with self.lock:
            assert self.thread.is_alive()
            self.drain()
            _, dropped = struct.unpack('II', self.socket.getsockopt(263, 6, 8))
            assert not dropped, 'dropped packet observations'
            assert self.syns == [port] * count, (self.syns, count, port)

    def __enter__(self):
        self.thread.start()
        return self

    def __exit__(self, *_):
        self.stop.set()
        self.thread.join()
        self.socket.close()


def agent(path, request):
    with socket.socket(socket.AF_UNIX) as sock:
        sock.settimeout(8)
        sock.connect(str(path))
        sock.sendall(json.dumps(request).encode() + b'\n')
        with sock.makefile('rb') as stream:
            return json.loads(stream.readline(1024 * 1024))


def owned_payload(directory):
    payload = Path(directory) / NAME
    marker = Path(directory) / f'.vtorrent-torrent-{INFO_HASH}'
    for path in (payload, marker):
        assert path.resolve(strict=True) == path and path.is_file(), f'expected regular file: {path.name}'
        assert path.stat().st_nlink == 1, f'additional hard link: {path.name}'
    assert marker.read_bytes() == f'v1:{INFO_HASH}\n'.encode()
    return payload.read_bytes()


def check_partial(directory, length=PIECE):
    data = owned_payload(directory)
    assert data == EXPECTED[:length], f'expected {length} verified bytes'
    return {'piece': 0, 'length': len(data), 'sha256': hashlib.sha256(data).hexdigest()}


def metadata_version(download):
    path = download.parent / 'torrents' / f'{INFO_HASH}.torrent'
    if not os.path.lexists(path):
        return None
    assert path.is_file() and path.resolve() == path and path.stat().st_nlink == 1
    data = path.read_bytes()
    assert data.startswith(b'd4:infod') and data.endswith(b'ee')
    assert hashlib.sha1(data[7:-1]).hexdigest() == INFO_HASH
    return path.stat().st_ino


def check_unpaid(snapshot):
    assert snapshot['ledgerEmittedTotal'] == 0, snapshot
    assert not snapshot['mempool'], snapshot
    for session in snapshot['sessions']:
        assert not session['seeding'], snapshot
        for account in session['incentiveAccounts']:
            assert not account['receiptObserved'] and not account['lastConfirmedPayment'], snapshot
            assert not account['pendingPayment'] and not account['paymentInFlight'], snapshot
            assert account['unpaidSatoshis'] == account['totalPaidSatoshis'] == 0, snapshot


def check_disk(home, amount):
    directory = Path(home) / '.vtorrent' / 'testnet'
    intents = directory / 'incentive-payment-intents.json'
    if amount or intents.exists():
        assert read_json(intents) == [], 'unresolved payment intent'
    ledger = directory / 'incentive-ledger.json'
    if amount or ledger.exists():
        book = read_json(ledger)
        assert book['emitted_total'] == amount and not book.get('reservations')
        for debt in book['debts']:
            assert not (debt['unpaid_satoshis'] or debt['pending_txid'] or debt['pending_satoshis']
                        or debt['payment_in_flight'] or debt['review_required'])
    sessions = read_json(directory / 'torrents.json')['sessions']
    assert len(sessions) == 1
    row = sessions[0]
    if amount:
        assert not row.get('discover_origin') and row['source_type'] == 'file'
    else:
        assert row['discover_origin'] and row['paused'] and not row['waiting']
        assert row['source_type'] in ('magnet', 'file')
        if row['source_type'] == 'magnet':
            assert row['source'] == f'magnet:?xt=urn:btih:{INFO_HASH}'
            assert not os.path.lexists(directory / 'downloads' / f'{INFO_HASH}.vtorrent')
    return row['source_type']


def p2pkh_script(address):
    alphabet = '123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz'
    num = 0
    for char in address:
        num = num * 58 + alphabet.index(char)
    raw = num.to_bytes(25, 'big')
    assert len(raw) == 25 and raw[0] == 70
    assert hashlib.sha256(hashlib.sha256(raw[:-4]).digest()).digest()[:4] == raw[-4:]
    return '76a914' + raw[1:21].hex() + '88ac'


class Stage:
    def __init__(self, kind, previous=None):
        self.kind = kind
        self.previous = previous
        self.phase = 'recover' if previous else 'run'
        self.base = STATE / kind
        self.folder = self.base / self.phase
        self.folder.mkdir(parents=True, mode=0o700, exist_ok=True)
        self.homes = {role: self.base / f'{role}-home' for role in ROLES}
        self.fixtures = {role: self.folder / role for role in ROLES}
        self.status_paths = {role: self.fixtures[role] / 'status.json' for role in ROLES}
        self.sockets = {role: self.fixtures[role] / 'agent.sock' for role in ROLES}
        self.barriers = {role: self.fixtures[role] / 'barrier' for role in ROLES}
        self.processes = {}
        self.pids = {}
        self.proof = {'case': kind, 'stage': self.phase}
        self.amount = 0
        self.killed = None
        self.download = None
        self.seed = None
        self.port = 0
        self.udp_ports = {}
        self.session = None
        self.last_status_bytes = {}
        self.last_status_sequences = {}
        self.terminal_status = {}

    def expected_syns(self):
        if self.previous:
            return 2
        if self.kind in ('withdraw', 'neighbor'):
            return 0
        if self.kind == 'consent':
            return 7
        return 2

    def assert_lookup_counts(self, snapshot, attempts, introductions, checks):
        assert snapshot['introductionAttempts'] == attempts, snapshot
        assert snapshot['introductions'] == introductions, snapshot
        assert snapshot['dialChecks'] == checks, snapshot

    def launch(self, name, command, env=None, cwd=ROOT):
        with (self.folder / f'{name}.log').open('xb') as log:
            self.processes[name] = subprocess.Popen(
                command, start_new_session=True, cwd=cwd, env=env,
                stdout=log, stderr=subprocess.STDOUT)

    def release(self, name):
        path = self.folder / name
        if not path.exists():
            path.touch(mode=0o600)

    def marker(self, name, seconds=60):
        wait_for(name, lambda: (self.folder / name).is_file(), seconds)

    def _wait(self, label, predicate, seconds=60, interval=0.05):
        def checked():
            for name, child in self.processes.items():
                if child.poll() is not None:
                    if self.killed and name in (
                            self.killed + '-driver', self.killed + '-spec'):
                        continue
                    raise RuntimeError(f'{name} exited early ({child.returncode}) during {label}')
            return predicate()
        return wait_for(label, checked, seconds, interval)

    def wait(self, label, predicate, seconds=60):
        return self._wait(label, lambda: predicate(), seconds)

    def observe(self, label, predicate, seconds=60, interval=0.05):
        return self._wait(label, predicate, seconds, interval)

    def identity(self, role, pid):
        proc = Path('/proc') / str(pid)
        assert pid > 1 and (proc / 'exe').samefile(APP)
        assert (proc / 'ns/net').samefile('/proc/self/ns/net')
        assert os.fsencode(APP) in (proc / 'cmdline').read_bytes().split(b'\0')
        env = (proc / 'environ').read_bytes().split(b'\0')
        assert os.fsencode(f'HOME={self.homes[role]}') in env
        assert os.fsencode(f'XDG_DATA_HOME={self.homes[role]}/.local/share') in env
        assert os.fsencode(
            f'VTORRENT_E2E_DISCOVERY_FIXTURE={self.fixtures[role]}/config.json') in env
        if role in self.pids:
            assert self.pids[role] == pid
        self.pids[role] = pid
        return pid

    def snapshot(self, role, require_wallet=True):
        reply = agent(self.sockets[role], {'op': 'snapshot', 'fileName': NAME})
        assert reply['result'] == 'snapshot', reply
        snap = reply['snapshot']
        assert snap['role'] == role, snap['role']
        if require_wallet:
            assert snap['walletUnlocked'] and snap['available'] and not snap['suspended'], snap
            assert Path(snap['downloadDir']).resolve() == self.homes[role] / '.vtorrent/testnet/downloads'
        self.identity(role, snap['pid'])
        if 'initialSequences' in self.proof:
            self.read_status(role)
        return snap

    def start(self):
        for role, home in self.homes.items():
            if not self.previous:
                for folder in ('.config', '.local/share', '.cache'):
                    (home / folder).mkdir(mode=0o700, parents=True, exist_ok=True)
            for folder in (home, home / '.config', home / '.local/share', home / '.cache'):
                os.chmod(folder, 0o700)
            with contextlib.suppress(FileNotFoundError):
                shutil.rmtree(self.fixtures[role])
            self.fixtures[role].mkdir(mode=0o700, parents=True)
            self.barriers[role].mkdir(mode=0o700)
            (self.fixtures[role] / 'totp').mkdir(mode=0o700)
        for role in ROLES:
            speed = 0
            if role == 'publisher' and not self.previous:
                if self.kind == 'consent':
                    speed = 65536
                elif self.kind in ('publisher', 'receiver', 'lock'):
                    speed = 512
                elif self.kind == 'neighbor-transfer':
                    speed = 200000
            write_json(self.fixtures[role] / 'config.json', {
                'role': role,
                'stage': 2 if self.previous else 1,
                'size': SIZE,
                'slowUploadBps': speed,
                'status': str(self.status_paths[role]),
                'multi': {
                    'agentSocket': str(self.sockets[role]),
                    'identityFile': str(self.fixtures[role] / 'identity.json'),
                    'enrollmentFile': str(self.fixtures[role] / 'enrollment.json'),
                    'barrierDir': str(self.barriers[role]),
                },
            })
        allocated = alloc_ports(6)
        for index, role in enumerate(ROLES):
            port = allocated[index * 2]
            native = allocated[index * 2 + 1]
            home = self.homes[role]
            driver_env = dict(
                os.environ, HOME=str(home), XDG_CONFIG_HOME=str(home / '.config'),
                XDG_DATA_HOME=str(home / '.local/share'), XDG_CACHE_HOME=str(home / '.cache'),
                VTORRENT_TOTP_STATE_DIR=str(self.fixtures[role] / 'totp'),
                VTORRENT_E2E_DISCOVERY_FIXTURE=str(self.fixtures[role] / 'config.json'),
                VTR_TORRENT_ENCRYPTION='off' if role == 'publisher' and self.kind == 'consent' else 'prefer',
            )
            self.launch(role + '-driver', [
                'tauri-driver', '--port', str(port), '--native-port', str(native),
            ], driver_env)
            self.wait(role + ' driver', lambda p=port: driver_ready(p), 30)
            spec_env = dict(
                os.environ,
                VTORRENT_TOTP_STATE_DIR=str(self.fixtures[role] / 'totp'),
                VTORRENT_E2E_FIXTURE_STATUS=str(self.status_paths[role]),
                VTORRENT_E2E_STAGE_DIR=str(self.folder),
                VTORRENT_E2E_ROLE=role, VTORRENT_E2E_FAULT=self.kind,
                VTORRENT_E2E_STAGE=self.phase,
                VTORRENT_E2E_PROOF_RELEASE=str(self.folder / 'proof.release'),
                VTORRENT_DESKTOP_APP=str(APP), TAURI_DRIVER_PORT=str(port),
                VTORRENT_E2E_SPEC=f'./e2e/{self.spec_for(role)}',
            )
            self.launch(role + '-spec', ['pnpm', 'test:desktop'], spec_env, ROOT / 'vtorrent-ui')
        identities = {}
        for role in ROLES:
            path = self.fixtures[role] / 'identity.json'

            def read_identity(p=path):
                if not p.is_file():
                    return None
                try:
                    value = json.loads(p.read_bytes())
                except json.JSONDecodeError:
                    return None
                if not value.get('nodeId') or not value.get('udpAddr'):
                    return None
                return value
            identities[role] = wait_for(role + ' identity', read_identity, 120)
        ids = {role: identities[role]['nodeId'] for role in ROLES}
        entry = lambda role: {
            'nodeId': identities[role]['nodeId'],
            'udpAddr': identities[role]['udpAddr'],
            'tcpAddr': identities[role].get('tcpAddr'),
        }
        enrollments = {
            'publisher': {
                'peers': [entry('neighbor'), entry('receiver')],
                'topology': {
                    'initialLinks': [ids['neighbor']], 'metadataTarget': ids['neighbor'],
                    'metadataSource': None, 'forwardFrom': None, 'forwardTo': None,
                    'introduceVia': None, 'introduceFrom': ids['neighbor'], 'introduceTo': None,
                },
            },
            'neighbor': {
                'peers': [entry('publisher'), entry('receiver')],
                'topology': {
                    'initialLinks': [], 'metadataTarget': None, 'metadataSource': None,
                    'forwardFrom': ids['publisher'], 'forwardTo': ids['receiver'],
                    'introduceVia': None, 'introduceFrom': ids['receiver'],
                    'introduceTo': ids['publisher'],
                },
            },
            'receiver': {
                'peers': [entry('publisher'), entry('neighbor')],
                'topology': {
                    'initialLinks': [ids['neighbor']], 'metadataTarget': None,
                    'metadataSource': ids['neighbor'], 'forwardFrom': None, 'forwardTo': None,
                    'introduceVia': ids['neighbor'], 'introduceFrom': None, 'introduceTo': None,
                },
            },
        }
        for role in ROLES:
            write_json(self.fixtures[role] / 'enrollment.json', enrollments[role])
        if self.kind == 'withdraw':
            write_json(self.barriers['publisher'] / 'withdraw-round.arm', 'arm')
        if self.kind == 'consent':
            write_json(self.barriers['neighbor'] / 'forward.arm', 'arm')
            write_json(self.barriers['publisher'] / 'dispatch.arm', 'arm')
            for point in ('candidate', 'confirmed', 'fallback', 'payload'):
                write_json(self.barriers['receiver'] / f'{point}.arm', 'arm')

    def spec_for(self, role):
        if self.kind == 'default':
            return f'desktop-discovery-multiprocess-{role}.spec.js'
        if self.kind == 'withdraw':
            return f'desktop-discovery-multiprocess-withdraw-{role}.spec.js'
        return 'desktop-discovery-multiprocess-resilience.spec.js'

    def wait_links(self):
        def ready():
            snaps = {}
            for role in ROLES:
                raw = self.socket_status(role)
                if not raw or raw.get('result') != 'snapshot':
                    return None
                snaps[role] = raw['snapshot']
            if (len(snaps['publisher']['links']) == 1 and len(snaps['neighbor']['links']) == 2
                    and len(snaps['receiver']['links']) == 1):
                return snaps
            return None
        return self.observe('initial links', ready, 30)

    def socket_status(self, role):
        try:
            return agent(self.sockets[role], {'op': 'snapshot', 'fileName': NAME})
        except OSError:
            return None

    def wait_wallets(self):
        def ready():
            snaps = {}
            for role in ROLES:
                raw = self.socket_status(role)
                if not raw or raw.get('result') != 'snapshot':
                    return None
                snap = raw['snapshot']
                if not (snap.get('available') and snap.get('walletUnlocked')
                        and snap.get('walletAddress')):
                    return None
                snaps[role] = snap
            return snaps
        return self.observe('ready desktops', ready, 120)

    def mine(self, role, reward, amount, include):
        reply = agent(self.sockets[role], {
            'op': 'mine', 'rewardAddress': reward, 'amount': amount, 'includeMempool': include,
        })
        assert reply['result'] == 'block', reply
        return reply

    def accept(self, role, block):
        reply = agent(self.sockets[role], {'op': 'acceptBlock', 'block': block})
        assert reply['result'] == 'ok', reply

    def mine_sync(self, miner, reward, amount, include):
        reply = self.mine(miner, reward, amount, include)
        for role in ROLES:
            if role != miner and role != self.killed:
                self.accept(role, reply['block'])
        return reply

    def prepare_listing(self):
        reply = agent(self.sockets['publisher'], {
            'op': 'preparePublisherTorrent', 'name': NAME, 'size': SIZE,
        })
        assert reply['result'] == 'listing', reply
        listing = reply['listing']
        assert listing['name'] == NAME and listing['infoHash'] == INFO_HASH
        assert listing['size'] == SIZE and listing['expectedSha256'] == SHA256
        assert owned_payload(self.seed) == EXPECTED
        self.observe('listing status', lambda: (lambda snap: snap if (
            snap['listing'] and snap['listing']['infoHash'] == INFO_HASH) else None)(
                self.snapshot('publisher')), 30)
        self.release('listing.ready')

    def replay_blocks(self):
        saved = self.previous['blockHashes']
        assert len(saved) == 3
        for role in ROLES:
            snap = self.snapshot(role)
            assert (snap['chainHeight'] == 3 and snap['bestHash'] == saved[-1]
                    and not snap['mempool']), f'{role} did not retain its saved tip'
        blocks = []
        for height in (1, 2, 3):
            reply = agent(self.sockets['publisher'], {'op': 'replayBlock', 'height': height})
            assert reply['result'] == 'block' and reply['height'] == height
            assert reply['hash'] == saved[height - 1]
            expected = [self.previous['listing']['txid']] if height == 3 else []
            assert reply['txids'][1:] == expected
            blocks.append(reply)
        for role in ROLES:
            snap = self.snapshot(role)
            assert snap['chainHeight'] == 3 and snap['bestHash'] == saved[-1], role
            assert not snap['mempool'], role
        self.proof['replayedBlocks'] = len(blocks)
        self.proof['blockHashes'] = [block['hash'] for block in blocks]

    def prepared(self, traffic):
        self.wait_links()
        snaps = self.wait_wallets()
        for role in ROLES:
            self.identity(role, snaps[role]['pid'])
            self.wait(role + ' initial status', self.status_paths[role].is_file, 10)
            self.read_status(role)
            snap = snaps[role]
            assert Path(snap['downloadDir']) == self.homes[role] / '.vtorrent/testnet/downloads'
            assert snap['settings'] == dict(share=False, help=False, find=False, kib=8)
            assert not snap['verified'] and not any(seed['enabled'] for seed in snap['seeds'])
            assert snap['sent'] == snap['received'] == 0
            self.assert_lookup_counts(snap, 0, 0, 0)
        self.proof['initialSequences'] = dict(self.last_status_sequences)
        assert len(set(self.pids.values())) == 3, self.pids
        apps = set()
        for proc in Path('/proc').glob('[0-9]*'):
            with contextlib.suppress(FileNotFoundError, ProcessLookupError):
                exe = (proc / 'exe').readlink()
                assert 'discovery-coordinator' not in exe.name
                if exe == APP:
                    apps.add(int(proc.name))
        assert apps == set(self.pids.values())
        assert 'coordinator' not in Path('/proc/net/unix').read_text()
        assert not list(self.folder.rglob('*coordinator*'))
        self.proof['packagedProcesses'] = len(apps)
        ids = {r: snaps[r]['nodeId'] for r in ROLES}
        assert len(set(ids.values())) == 3
        assert snaps['publisher']['links'] == snaps['receiver']['links'] == [ids['neighbor']]
        assert set(snaps['neighbor']['links']) == {ids['publisher'], ids['receiver']}
        assert len({snaps[r]['udpAddr'] for r in ROLES}) == 3
        assert all(snaps[r]['udpAddr'].startswith(IP + ':') for r in ROLES)
        assert snaps['publisher']['tcpAddr'].startswith(IP + ':')
        self.udp_ports = {r: int(snaps[r]['udpAddr'].rsplit(':', 1)[1]) for r in ROLES}
        self.port = int(snaps['publisher']['tcpAddr'].split(':')[1])
        self.download = Path(snaps['receiver']['downloadDir'])
        self.seed = Path(snaps['publisher']['downloadDir'])
        wallets = [snaps[r]['walletAddress'] for r in ROLES]
        assert len(set(wallets)) == 3
        self.proof.update(pids=self.pids, wallets=wallets, nodeIds=ids)
        check_unpaid(snaps['receiver'])
        traffic.check(0, self.port)
        if self.previous:
            assert wallets == self.previous['wallets'] and ids == self.previous['nodeIds']
            assert set(self.pids.values()).isdisjoint(self.previous['pids'].values())
            self.replay_blocks()
            self.prepare_listing()
            txid = self.previous['listing']['txid']
        else:
            assert not snaps['receiver']['sessions']
            assert all(snap['chainHeight'] == 0 for snap in snaps.values())
            first = self.mine_sync('publisher', wallets[0], FUNDED, False)
            second = self.mine_sync('publisher', wallets[2], RECEIVER_FUNDING, False)
            self.prepare_listing()
            self.wait('publisher announcement', lambda: self.snapshot('publisher')['mempool'], 90)
            third = self.mine_sync('publisher', wallets[0], COIN, True)
            assert [first['height'], second['height'], third['height']] == [1, 2, 3]
            assert len(first['txids']) == len(second['txids']) == 1
            _, txid = third['txids']
            self.proof['blockHashes'] = [first['hash'], second['hash'], third['hash']]
        pub = self.snapshot('publisher')
        block_hash = self.proof['blockHashes'][-1]
        listing = dict(network='public-testnet', blockHash=block_hash, txid=txid, infoHash=INFO_HASH)
        assert [seed['listing'] for seed in pub['seeds']] == [listing]
        if self.previous:
            assert listing == self.previous['listing']
        self.proof['listing'] = listing
        key = dict(block=block_hash, tx=txid, hash=INFO_HASH, size=SIZE)
        for role in ROLES:
            snap = self.snapshot(role)
            assert snap['chainHeight'] == 3 and snap['bestHash'] == block_hash, role
            assert not snap['mempool']
            reply = agent(self.sockets[role], {'op': 'canonicalHas', 'key': key})
            assert reply['result'] == 'bool' and reply['value'] is True, (role, reply)
        check_unpaid(self.snapshot('receiver'))
        self.release('chain.ready')

    def wait_roles(self):
        def ready():
            snaps = {role: self.snapshot(role) for role in ROLES}
            if not snaps['publisher']['settings']['share']:
                return None
            if not any(seed['enabled'] for seed in snaps['publisher']['seeds']):
                return None
            if not snaps['neighbor']['settings']['help']:
                return None
            if not snaps['receiver']['settings']['find'] or not snaps['receiver']['inboundSeeding']:
                return None
            return snaps
        snaps = self.observe('role opt-ins', ready, 90)
        for role, opt_in in zip(ROLES, ('share', 'help', 'find')):
            settings = snaps[role]['settings']
            assert [key for key in ('share', 'help', 'find') if settings[key]] == [opt_in]
            self.marker(role + '-ready')
        return snaps

    def wait_metadata(self, traffic):
        def verified():
            pub = self.snapshot('publisher')
            mid = self.snapshot('neighbor')
            rec = self.snapshot('receiver')
            if (pub['roundDone'] and not pub['roundCancelled'] and pub['metadataSent'] > 0
                    and mid['metadataReceived'] > 0 and mid['metadataForwarded'] > 0
                    and rec['metadataReceived'] > 0
                    and any(row['infoHash'] == INFO_HASH for row in rec['verified'])):
                return pub, mid, rec
            return None
        pub, mid, rec = self.observe('metadata round', verified, 120)
        assert rec['verified'] == [self.proof['listing']]
        assert not mid['verified'] and not mid['sessions']
        for snap in (pub, mid, rec):
            self.assert_lookup_counts(snap, 0, 0, 0)
        if self.previous:
            row, = rec['sessions']
            assert row['state'] == 'paused' and row['id'] == self.proof['restoredSession']
        else:
            assert not rec['sessions']
        check_unpaid(rec)
        self.proof['metadataBytes'] = pub['metadataSent']
        self.proof['metadataEdges'] = {
            'publisherSent': pub['metadataSent'], 'neighborReceived': mid['metadataReceived'],
            'neighborSent': mid['metadataForwarded'], 'receiverReceived': rec['metadataReceived'],
        }
        self.prior_metadata = metadata_version(self.download)
        assert (self.prior_metadata is not None) == bool(self.previous and self.kind != 'neighbor')
        traffic.check(0, self.port)
        self.proof['beforeLookup'] = dict(attempts=rec['introductionAttempts'], syns=0,
                                          dialChecks=rec['dialChecks'], introductions=rec['introductions'])
        if self.kind != 'neighbor' or self.previous:
            self.release('lookup-ready')

    def check_metadata_fetch(self):
        current = metadata_version(self.download)
        assert current is not None and current != self.prior_metadata
        self.proof['freshMetadata'] = True

    def ready_settled(self, rec):
        if not any(row['infoHash'] == INFO_HASH and row['seeding']
                   and row['bytesDownloaded'] == SIZE for row in rec['sessions']):
            return None
        if rec['downloadFileBytes'] != SIZE:
            return None
        return rec

    def payment_in(self, rec, script, amount):
        if not rec['mempool']:
            return None
        assert len(rec['mempool']) == 1, 'unexpected transaction count'
        tx = rec['mempool'][0]
        assert [o['value'] for o in tx['outputs'] if o['script'] == script] == [amount]
        return tx

    def account_matches(self, rec, amount, address, txid, sent):
        if rec['ledgerEmittedTotal'] != amount or len(rec['sessions']) != 1:
            return False
        row = rec['sessions'][0]
        if (row['infoHash'] != INFO_HASH or row['id'] != self.session or not row['seeding']
                or len(row['incentiveAccounts']) != 1):
            return False
        account = row['incentiveAccounts'][0]
        return (account['address'] == address and account['lastConfirmedPayment'] == txid
                and account['receiptObserved'] and account['totalPaidSatoshis'] == amount
                and account['unpaidSatoshis'] == 0 and account['settledBytes'] == sent
                and not account['pendingPayment'] and not account['paymentInFlight'])

    def settle(self, traffic, amount, sent):
        done = self.observe('settled download', lambda: self.ready_settled(
            self.snapshot('receiver')), 180)
        assert owned_payload(self.download) == owned_payload(self.seed) == EXPECTED
        self.check_metadata_fetch()
        session, = done['sessions']
        session_id = session['id']
        if self.session is not None:
            assert session_id == self.session
        self.session = session_id
        pub = self.snapshot('publisher')
        seed_row = next(row for row in pub['sessions'] if row['infoHash'] == INFO_HASH)
        assert seed_row['bytesUploaded'] == sent, seed_row
        reply = agent(self.sockets['receiver'], {
            'op': 'retrySettlement', 'session': session_id,
        })
        assert reply['result'] == 'ok', reply
        address = pub['walletAddress']
        script = p2pkh_script(address)
        payment = self.observe('payment transaction', lambda: self.payment_in(
            self.snapshot('receiver'), script, amount), 90)
        txid = payment['txid']
        assert len(txid) == 64
        block = self.mine_sync('receiver', done['walletAddress'], COIN, True)
        assert block['height'] == 4 and block['txids'][1:] == [txid]
        for height in range(5, 9):
            next_block = self.mine_sync('receiver', done['walletAddress'], COIN, False)
            assert next_block['height'] == height and len(next_block['txids']) == 1
        time.sleep(6)
        assert not self.confirmed_ready(amount, address, txid, sent), 'premature payment confirmation'
        tip = self.mine_sync('receiver', done['walletAddress'], COIN, False)
        assert tip['height'] == 9 and len(tip['txids']) == 1
        final = self.observe('confirmed settlement',
                             lambda: self.confirmed_ready(amount, address, txid, sent), 90)
        assert not final['retryQueue']

        def stable():
            for role in ROLES:
                if role == self.killed:
                    continue
                snap = self.snapshot(role)
                assert snap['chainHeight'] == tip['height'] and snap['bestHash'] == tip['hash']
                assert not snap['mempool'] and not snap['retryQueue']
                if role == 'receiver':
                    assert self.account_matches(snap, amount, address, txid, sent)
                    rec = snap
            return rec

        stable()
        bad = agent(self.sockets['receiver'], {'op': 'retrySettlement', 'session': 'missing'})
        assert bad['result'] == 'error' and self.snapshot('receiver')['retryQueue'] == 0
        retries = []
        drains = []
        for _ in range(2):
            reply = agent(self.sockets['receiver'], {
                'op': 'retrySettlement', 'session': session_id,
            })
            assert reply['result'] == 'ok', reply
            self.wait('settlement retry queue drained', lambda: (
                self.snapshot('receiver')['retryQueue'] == 0), 15)
            rec = stable()
            drains.append(rec['retryQueue'])
            retries.append(rec['ledgerEmittedTotal'])
        start = time.monotonic()
        while True:
            rec = stable()
            if time.monotonic() - start >= 6:
                break
            time.sleep(0.25)
        final_pub = self.snapshot('publisher')
        assert rec['directLinkObserved'] and final_pub['directLinkObserved']
        if self.kind == 'consent':
            self.assert_lookup_counts(rec, 7, 4, 10)
            assert final_pub['introductions'] == 4 and final_pub['consentDenials'] == 6, final_pub
        else:
            self.assert_lookup_counts(rec, 1, 1, 2)
            assert final_pub['introductions'] == 1, final_pub
        syns = self.expected_syns()
        traffic.check(syns, self.port)
        self.amount = amount
        self.proof.update(
            syns=syns, emitted=amount, served=sent, sha256=SHA256,
            settledBytes=sent, payee=address, settlement=txid, tip=tip['hash'],
            confirmations=tip['height'] - block['height'] + 1,
            retries=len(retries), retryTotals=retries, retryQueues=drains,
            stableSeconds=int(time.monotonic() - start), payments=len(block['txids']) - 1,
            session=session_id, directLinkObserved=rec['directLinkObserved'],
            introductions=rec['introductions'], dialChecks=rec['dialChecks'],
            introductionAttempts=rec['introductionAttempts'],
        )
        print(f'  settled {amount} for {sent} served bytes, one payment after two retries')

    def confirmed_ready(self, amount, address, txid, sent):
        rec = self.snapshot('receiver')
        return rec if self.account_matches(rec, amount, address, txid, sent) else None

    def first_piece_ready(self):
        rec = self.snapshot('receiver')
        pub = self.snapshot('publisher')
        if not (rec['sessions'] and rec['sessions'][0]['infoHash'] == INFO_HASH
                and pub['sessions'] and pub['sessions'][0]['infoHash'] == INFO_HASH):
            return None
        down = rec['sessions'][0]['bytesDownloaded']
        up = pub['sessions'][0]['bytesUploaded']
        if self.kind == 'neighbor-transfer':
            if PIECE <= down < SIZE and PIECE <= up < SIZE:
                return rec
        elif down == PIECE and up == PIECE:
            return rec
        return None

    def receiver_paused_ready(self):
        rec = self.snapshot('receiver')
        if (rec['sessions'] and rec['sessions'][0]['state'] == 'paused'
                and rec['sessions'][0]['bytesDownloaded'] == PIECE
                and not rec['sessions'][0]['seeding']):
            check_unpaid(rec)
            return rec
        return None

    def withdraw_cancelled_ready(self):
        pub = self.snapshot('publisher')
        if (pub['roundCancelled'] and pub['roundDone']
                and all(not seed['enabled'] for seed in pub['seeds'])):
            return pub
        return None

    def withdrawn_active_ready(self):
        rec = self.snapshot('receiver')
        pub = self.snapshot('publisher')
        if (rec['sessions'] and 0 < rec['sessions'][0]['bytesDownloaded'] < SIZE
                and all(not seed['enabled'] for seed in pub['seeds'])):
            return rec
        return None

    def retry_active_ready(self):
        rec = self.snapshot('receiver')
        threshold = 0 if self.kind == 'neighbor' else PIECE
        if rec['sessions'] and rec['sessions'][0]['bytesDownloaded'] > threshold:
            return rec
        return None

    def download_active_ready(self):
        rec = self.snapshot('receiver')
        if rec['sessions'] and rec['sessions'][0]['bytesDownloaded'] > 0:
            return rec
        return None

    def read_status(self, role):
        path = self.status_paths[role]
        assert path.is_file() and path.resolve() == path, f'{role} missing or unsafe status'
        metadata = path.stat()
        assert metadata.st_uid == os.getuid() and metadata.st_nlink == 1
        assert metadata.st_mode & 0o777 == 0o600
        data = path.read_bytes()
        status = json.loads(data)
        assert status['role'] == role and status['pid'] == self.pids[role]
        assert not status.get('error'), f'{role} fixture failed'
        sequence = status['sequence']
        assert type(sequence) is int and sequence > 0
        previous = self.last_status_sequences.get(role, 0)
        assert sequence >= previous, f'{role} status sequence regressed'
        if sequence == previous:
            assert self.last_status_bytes[role] == data, f'{role} status sequence reused'
        self.last_status_sequences[role] = sequence
        self.last_status_bytes[role] = data
        return status

    def stabilize_status(self, quiet=0.4, timeout=8):
        deadline = time.monotonic() + timeout
        last = None
        since = time.monotonic()
        while time.monotonic() < deadline:
            current = {role: self.read_status(role)['sequence'] for role in ROLES}
            if current == last:
                if time.monotonic() - since >= quiet:
                    return
            else:
                last = current
                since = time.monotonic()
            time.sleep(0.05)
        raise TimeoutError('per-app status did not stabilize')

    def check_status_stability(self):
        for role in ROLES:
            status = self.read_status(role)
            data = self.last_status_bytes[role]
            previous = self.terminal_status.setdefault(role, data)
            if previous != data:
                before = json.loads(previous)
                changed = sorted(k for k in status if before.get(k) != status[k])
                raise AssertionError(f'{role} terminal status changed: {changed}')

    def check_retries(self):
        assert self.proof['retries'] == 2 and self.proof['retryQueues'] == [0, 0]
        assert self.proof['retryTotals'] == [self.amount, self.amount]
        assert self.proof['stableSeconds'] >= 6

    def wait_for_app_exit(self, seconds=15):
        wait_for('fixture apps exit', lambda: all(
            not Path(f'/proc/{pid}/exe').exists() for pid in self.pids.values()), seconds)

    def finish(self, allow_killed=False):
        for role in ROLES:
            if role != self.killed:
                assert not self.read_status(role).get('terminal')
                (self.barriers[role] / 'terminal.request').touch(mode=0o600, exist_ok=False)
        for role in ROLES:
            if role != self.killed:
                self.wait(role + ' terminal record', lambda r=role: self.read_status(r)['terminal'], 10)
        self.stabilize_status()
        self.check_status_stability()
        self.proof['statusSequences'] = dict(self.last_status_sequences)
        self.proof['statusDigests'] = {r: hashlib.sha256(b).hexdigest()
                                       for r, b in self.terminal_status.items()}
        for role in ROLES:
            status = self.read_status(role)
            assert status['sequence'] > self.proof['initialSequences'][role]
            assert status['nodeId'] == self.proof['nodeIds'][role]
            if role != self.killed:
                live = self.snapshot(role)
                for key in ('chainHeight', 'bestHash', 'ledgerEmittedTotal', 'dialChecks',
                            'introductions', 'introductionAttempts', 'settings', 'downloadFileBytes'):
                    assert live[key] == status[key], (role, key, 'stale status')
        self.release('proof.release')
        for role in ROLES:
            child = self.processes[role + '-spec']
            try:
                rc = child.wait(timeout=90)
            except subprocess.TimeoutExpired:
                child.kill()
                rc = child.wait()
            if rc != 0 and not (allow_killed and role == self.killed):
                raise AssertionError(f'{role} WebDriver failed ({rc})')
            if rc == 0:
                wait_for(role + ' finished',
                         lambda r=role: (self.folder / (r + '-finished')).exists(), 15)
        self.wait_for_app_exit()
        for role, port in self.udp_ports.items():
            assert_released(socket.SOCK_DGRAM, port)
        assert_released(socket.SOCK_STREAM, self.port)
        self.proof['appsExited'] = len(self.pids)
        self.proof['endpointsReleased'] = len(self.udp_ports) + 1
        self.stabilize_status()
        self.check_status_stability()
        for role in ROLES:
            path = self.sockets[role]
            if role == self.killed and path.is_socket():
                path.unlink()
            assert not path.exists(), f'{role} did not close its socket'
        if self.kind == 'withdraw' and not self.previous:
            self.proof['source'] = None
        else:
            self.proof['source'] = check_disk(self.homes['receiver'], self.amount)
        if self.kind == 'receiver' and not self.previous:
            assert self.proof['source'] == 'magnet'
            assert not os.path.lexists(self.download / (INFO_HASH + '.vtorrent'))
        if self.amount:
            self.check_retries()
            assert owned_payload(self.download) == EXPECTED and metadata_version(self.download)
        elif 'partial' in self.proof:
            assert check_partial(self.download) == self.proof['partial']
        else:
            self.assert_no_payload()
            assert metadata_version(self.download) is None

    def assert_no_payload(self, empty_checkpoint=False):
        for name in (NAME, f'.vtorrent-torrent-{INFO_HASH}'):
            assert not os.path.lexists(self.download / name), 'unexpected receiver file'
        checkpoint = self.download / f'{INFO_HASH}.vtorrent'
        if empty_checkpoint:
            assert checkpoint.resolve() == checkpoint and checkpoint.is_file()
            assert checkpoint.stat().st_nlink == 1 and checkpoint.read_bytes() == bytes(4)
        else:
            assert not os.path.lexists(checkpoint)

    def cleanup(self):
        for child in reversed(list(self.processes.values())):
            if child.poll() is None:
                with contextlib.suppress(ProcessLookupError):
                    os.killpg(child.pid, signal.SIGTERM)
                try:
                    child.wait(timeout=8)
                except subprocess.TimeoutExpired:
                    with contextlib.suppress(ProcessLookupError):
                        os.killpg(child.pid, signal.SIGKILL)
                    child.wait(timeout=5)
        wait_for('reap remaining fixture descendants', reap_descendants, 5)

    def kill_pid(self, pid):
        fd = os.pidfd_open(pid)
        try:
            role = next((r for r, known in self.pids.items() if known == pid), None)
            assert role is not None
            self.identity(role, pid)
            signal.pidfd_send_signal(fd, signal.SIGKILL)
            if not select.select([fd], [], [], 10)[0]:
                raise TimeoutError('crashed process exit')
        finally:
            os.close(fd)

    def interrupt(self, traffic, fault):
        self.proof['fault'] = fault
        self.wait_roles()
        self.wait_metadata(traffic)
        if fault == 'neighbor':
            traffic.check(0, self.port)
            target = self.snapshot('neighbor')['pid']
            self.kill_pid(target)
            self.killed = 'neighbor'
            self.release('neighbor-killed')
            self.marker('receiver-failed')
            rec = self.snapshot('receiver')
            assert rec['sessions'], rec
            row = rec['sessions'][0]
            assert row['state'] == 'paused' and row['bytesDownloaded'] == 0
            assert rec['introductions'] == 0 and rec['dialChecks'] == 0, rec
            check_unpaid(rec)
            self.assert_no_payload()
            traffic.check(0, self.port)
            self.proof.update(faultPid=target, syns=self.expected_syns(), emitted=0, interrupted=fault,
                              session=row['id'], afterFault=row['state'])
            print('  neighbor: outage before Add failed closed')
            return
        active = self.observe('first verified piece', self.first_piece_ready, 120,
                              interval=0.01)
        if fault == 'neighbor-transfer':
            data = owned_payload(self.download)
            assert PIECE <= len(data) < SIZE and EXPECTED.startswith(data)
            self.proof['killedAfterBytes'] = len(data)
        else:
            self.proof['partial'] = check_partial(self.download)
            self.observe('Rust status records first piece', lambda: (
                self.read_status('receiver')['downloadFileBytes'] == PIECE and
                self.read_status('publisher')['sessions'][0]['bytesUploaded'] == PIECE), 10)
        self.assert_lookup_counts(active, 1, 1, 2)
        assert active['directLinkObserved']
        self.proof.update(introductionAttempts=active['introductionAttempts'],
                          introductions=active['introductions'], dialChecks=active['dialChecks'],
                          directLinkObserved=active['directLinkObserved'])
        self.check_metadata_fetch()
        self.session = active['sessions'][0]['id']
        self.proof['session'] = self.session
        check_unpaid(self.snapshot('receiver'))
        traffic.check(2, self.port)
        if fault == 'publisher':
            target = self.snapshot('publisher')['pid']
            self.kill_pid(target)
            self.killed = 'publisher'
            self.proof['faultPid'] = target
            rec = self.observe('receiver paused', self.receiver_paused_ready, 30)
            assert rec['sessions'][0]['id'] == self.session
            self.proof['afterFault'] = rec['sessions'][0]['state']
        elif fault == 'receiver':
            target = self.snapshot('receiver')['pid']
            self.kill_pid(target)
            self.killed = 'receiver'
            self.proof['faultPid'] = target
        elif fault == 'neighbor-transfer':
            target = self.snapshot('neighbor')['pid']
            self.kill_pid(target)
            self.killed = 'neighbor'
            self.proof['faultPid'] = target
            remaining = self.snapshot('receiver')['sessions'][0]
            assert remaining['id'] == self.session and remaining['bytesDownloaded'] < SIZE
            self.proof.update(interrupted=None, bytesAfterExit=remaining['bytesDownloaded'])
            self.settle(traffic, 24414, SIZE)
            return
        else:
            target = self.snapshot('receiver')['pid']
            self.proof['beforeLockSequence'] = self.read_status('receiver')['sequence']
            self.release('lock-wallet')
            self.marker('locked')
            assert not self.sockets['receiver'].exists()
            self.wait('locked receiver overlay released', lambda: endpoint_released(
                socket.SOCK_DGRAM, self.udp_ports['receiver']), 10)
            assert_released(socket.SOCK_DGRAM, self.udp_ports['receiver'])
            self.proof['lockEndpointReleased'] = True
            self.identity('receiver', target)
            self.proof['faultPid'] = target
            self.proof.update(syns=self.expected_syns(), interrupted=fault, emitted=0)
            self.release('unlock')
            self.marker('unlocked')
            rec = self.snapshot('receiver')
            assert any(row['infoHash'] == INFO_HASH and row['state'] == 'paused'
                       for row in rec['sessions']), rec
            assert not rec['settings']['find'] and not rec['verified']
            self.assert_lookup_counts(rec, 0, 0, 0)
            check_unpaid(rec)
            self.observe('new status after unlock', lambda: (
                self.read_status('receiver')['sequence'] > self.proof['beforeLockSequence']), 10)
            self.proof['unlockedPid'] = rec['pid']
            print('  lock: agent stopped and wallet reopened without authority')
            return
        self.amount = 0
        self.proof.update(syns=self.expected_syns(), interrupted=fault, emitted=0)
        print(f'  {fault}: interrupted after one verified piece, no charge')

    def run_withdraw(self, traffic):
        self.wait_roles()
        self.marker('withdraw-stopped')
        pub = self.observe('withdraw cancelled round', self.withdraw_cancelled_ready, 60)
        assert pub['metadataSent'] == 0, pub
        rec = self.snapshot('receiver')
        assert rec['verified'] == [] and rec['sessions'] == []
        assert rec['metadataReceived'] == 0 and rec['dialChecks'] == 0
        self.marker('receiver-withdraw-reviewed')
        check_unpaid(self.snapshot('receiver'))
        traffic.check(0, self.port)
        self.proof.update(syns=0, emitted=0, withdrawCancelled=True,
                          publisherSent=pub['sent'], metadataSent=pub['metadataSent'])
        self.finish()

    def run_consent(self, traffic):
        self.wait_roles()
        self.wait_metadata(traffic)
        self.proof['denials'] = []
        baseline = self.proof['metadataBytes']
        self.marker('receiver-added')
        for attempt, (point, checks, syns) in enumerate([
                ('forward', 0, 0), ('dispatch', 0, 0), ('candidate', 0, 0),
                ('confirmed', 1, 0), ('fallback', 3, 1), ('payload', 6, 3)], 1):
            self.marker(point + '.paused')
            self.marker(point + '.shared')
            pub = self.snapshot('publisher')
            rec = self.snapshot('receiver')
            row, = rec['sessions']
            assert rec['introductionAttempts'] == attempt, (point, rec['introductionAttempts'])
            assert rec['introductions'] == max(0, attempt - 3), (point, rec['introductions'])
            assert rec['dialChecks'] == checks, (point, rec['dialChecks'], checks)
            assert row['state'] == 'paused' and row['bytesDownloaded'] == 0, (point, row)
            assert rec['downloadFileBytes'] == pub['sessions'][0]['bytesUploaded'] == 0
            self.assert_no_payload(empty_checkpoint=point == 'payload')
            version = metadata_version(self.download)
            assert (version is not None) == (point == 'payload')
            if point == 'payload':
                self.prior_metadata = version
                self.proof['metadataDenied'] = True
            assert any(seed['enabled'] for seed in pub['seeds'])
            self.session = self.session or row['id']
            assert row['id'] == self.session
            assert pub['consentDenials'] == attempt, (point, pub['consentDenials'], attempt)
            assert pub['introductions'] == max(0, attempt - 3), (point, pub['introductions'])
            if point in ('forward', 'dispatch'):
                assert pub['sent'] == baseline, (point, pub['sent'], baseline)
            else:
                assert pub['sent'] > baseline
            traffic.check(syns, self.port)
            check_unpaid(rec)
            self.proof['denials'].append({
                'point': point, 'syns': syns, 'dialChecks': checks,
                'attempt': attempt, 'publisherSent': pub['sent'], 'denials': pub['consentDenials'],
                'introductions': rec['introductions'], 'state': row['state'],
            })
            self.release(point + '.checked')
            print(f'  {point}: paused, TCP attempts {syns}, no charge')
        self.marker('withdrawn-in-flight')
        active = self.observe('withdrawal during transfer', self.withdrawn_active_ready, 90)
        self.proof['withdrawnAtBytes'] = active['sessions'][0]['bytesDownloaded']
        self.settle(traffic, 24414, SIZE)
        self.proof['withdrawnDuringTransfer'] = True
        self.finish()

    def run_recovery(self, traffic):
        initial = self.snapshot('receiver')
        self.assert_lookup_counts(initial, 0, 0, 0)
        self.proof['restoredFileBytes'] = initial['downloadFileBytes']
        if self.kind == 'neighbor':
            assert initial['downloadFileBytes'] == 0
            assert not (self.download / NAME).exists()
        else:
            assert initial['downloadFileBytes'] == PIECE
            assert check_partial(self.download) == self.previous['partial']
        self.proof['restored'] = check_partial(self.download) if self.kind != 'neighbor' else None
        paused, = initial['sessions']
        assert paused['infoHash'] == INFO_HASH and paused['state'] == 'paused'
        self.session = paused['id']
        self.proof['restoredSession'] = paused['id']
        self.wait_roles()
        self.wait_metadata(traffic)
        self.marker('receiver-retry-clicked')
        amount = 24414 if self.kind == 'neighbor' else 23651
        served = SIZE if self.kind == 'neighbor' else SIZE - PIECE
        self.observe('retry transfer', self.retry_active_ready, 90)
        self.settle(traffic, amount, served)
        self.finish()

    def run(self):
        print(f'{self.kind}: {self.phase}')
        try:
            with Connections() as traffic:
                self.start()
                self.prepared(traffic)
                if self.previous:
                    self.run_recovery(traffic)
                elif self.kind == 'default':
                    self.wait_roles()
                    self.wait_metadata(traffic)
                    self.marker('receiver-added')
                    self.observe('active download', self.download_active_ready, 60)
                    rec = self.snapshot('receiver')
                    self.proof['introductions'] = rec['introductions']
                    self.proof['directLinkObserved'] = rec['directLinkObserved']
                    self.assert_lookup_counts(rec, 1, 1, 2)
                    assert rec['introductions'] == 1 and rec['directLinkObserved']
                    self.settle(traffic, 24414, SIZE)
                    self.finish()
                elif self.kind == 'withdraw':
                    self.run_withdraw(traffic)
                elif self.kind == 'consent':
                    self.run_consent(traffic)
                elif self.kind == 'neighbor-transfer':
                    self.interrupt(traffic, 'neighbor-transfer')
                    self.finish(allow_killed=True)
                else:
                    self.interrupt(traffic, self.kind)
                    self.finish(allow_killed=True)
                self.check_status_stability()
                assert self.proof['syns'] == self.expected_syns()
                traffic.check(self.expected_syns(), self.port)
                self.proof['observedSyns'] = len(traffic.syns)
        finally:
            self.cleanup()
        for pid in self.pids.values():
            assert not Path(f'/proc/{pid}/exe').exists(), pid
        write_json(self.folder / 'proof.json', self.proof)
        return self.proof


def main(args):
    if not __debug__:
        raise SystemExit('Python assertions must be enabled')
    os.umask(0o077)
    assert os.getpid() == 1 and list(Path('/proc').glob('[0-9]*')) == [Path('/proc/1')]
    assert socket.if_nameindex() == [(1, 'lo')]
    assert all(line.split()[7] != '00000000'
               for line in Path('/proc/net/route').read_text().splitlines()[1:])
    mode = 'default'
    if args and args[0] == 'resilience':
        mode = 'resilience'
        args = args[1:]
    elif args and args[0] in MODES:
        mode = args[0]
        args = args[1:]
    if mode == 'resilience':
        if len(args) > 1 or (args and args[0] not in CASES):
            raise SystemExit('expected an optional resilience case')
        cases = args or CASES
        for fault in cases:
            interrupted = Stage(fault).run()
            if fault not in ('consent', 'neighbor-transfer'):
                Stage(fault, interrupted).run()
        print('desktop multi-process resilience passed:', ', '.join(cases))
    else:
        stages = ['default', 'withdraw'] if mode == 'default' else ['withdraw']
        for kind in stages:
            Stage(kind).run()
        print('desktop multi-process discovery passed:', ', '.join(stages))


if __name__ == '__main__':
    main(sys.argv[1:])
