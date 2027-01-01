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
POINTS = ('forward', 'dispatch', 'candidate', 'confirmed', 'fallback', 'payload')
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
        except Exception as error:
            last = error
        time.sleep(interval)
    if last is not None:
        raise TimeoutError(f'{label}: {last}')
    raise TimeoutError(label)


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

    def count(self):
        with self.lock:
            assert self.thread.is_alive()
            self.drain()
            _, dropped = struct.unpack('II', self.socket.getsockopt(263, 6, 8))
            assert not dropped, 'dropped packet observations'
            return len(self.syns)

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
    assert sessions
    if amount:
        assert all(not row.get('discover_origin') and row['source_type'] == 'file'
                   for row in sessions)
    return sessions[0]['source_type']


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
        self.listing = None
        self.session = None
        self.last_status_bytes = {}
        self.last_status_sequences = {}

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
            if role != miner and role != self.killed and self.sockets[role].exists():
                self.accept(role, reply['block'])
        return reply

    def prepare_listing(self):
        reply = agent(self.sockets['publisher'], {
            'op': 'preparePublisherTorrent', 'name': NAME, 'size': SIZE,
        })
        assert reply['result'] == 'listing', reply
        listing = reply['listing']
        assert listing['name'] == NAME and listing['infoHash'] == INFO_HASH, listing
        self.observe('listing status', lambda: (lambda snap: snap if (
            snap['listing'] and snap['listing']['infoHash'] == INFO_HASH) else None)(
                self.snapshot('publisher')), 30)
        self.listing = listing
        self.release('listing.ready')
        return listing

    def replay_blocks(self):
        pub = self.snapshot('publisher')
        assert pub['chainHeight'] == 3 and self.previous, pub['chainHeight']
        blocks = []
        for height in (1, 2, 3):
            reply = agent(self.sockets['publisher'], {'op': 'replayBlock', 'height': height})
            assert reply['result'] == 'block', reply
            blocks.append(reply)
        for role in ROLES:
            snap = self.snapshot(role)
            for height, block in enumerate(blocks, 1):
                if snap['chainHeight'] < height:
                    self.accept(role, block['block'])
                    snap = self.snapshot(role)
            assert snap['chainHeight'] == 3, (role, snap['chainHeight'])
            assert snap['bestHash'] == pub['bestHash'], role
        self.proof['replayedBlocks'] = 3
        self.proof['blockHashes'] = [block['hash'] for block in blocks]

    def prepared(self, traffic):
        self.wait_links()
        snaps = self.wait_wallets()
        for role in ROLES:
            self.identity(role, snaps[role]['pid'])
        assert len(set(self.pids.values())) == 3, self.pids
        assert len({snaps[r]['nodeId'] for r in ROLES}) == 3
        assert len({snaps[r]['udpAddr'] for r in ROLES}) == 3
        assert all(snaps[r]['udpAddr'].startswith(IP + ':') for r in ROLES)
        assert snaps['publisher']['tcpAddr'].startswith(IP + ':')
        self.port = int(snaps['publisher']['tcpAddr'].split(':')[1])
        self.download = Path(snaps['receiver']['downloadDir'])
        self.seed = Path(snaps['publisher']['downloadDir'])
        wallets = [snaps[r]['walletAddress'] for r in ROLES]
        assert len(set(wallets)) == 3
        self.proof.update(pids=self.pids, wallets=wallets)
        if self.previous:
            self.replay_blocks()
            listing = self.prepare_listing()
            assert listing['infoHash'] == self.previous['listing']['infoHash']
            pub = self.snapshot('publisher')
            assert pub['bestHash'] == self.previous['listing']['blockHash']
            self.release('chain.ready')
            return
        pub_address = wallets[0]
        rec_address = wallets[2]
        self.mine_sync('publisher', pub_address, FUNDED, False)
        self.mine_sync('publisher', rec_address, RECEIVER_FUNDING, False)
        listing = self.prepare_listing()
        self.wait('publisher announcement', lambda: (
            (lambda raw: raw and raw.get('result') == 'snapshot'
             and raw['snapshot']['mempool'])(self.socket_status('publisher'))), 90)
        self.mine_sync('publisher', pub_address, COIN, True)
        pub = self.snapshot('publisher')
        seed = next(row for row in pub['seeds'] if row['listing']['infoHash'] == INFO_HASH)
        listing = dict(listing)
        listing.update(txid=seed['listing']['txid'], block_hash=seed['listing']['blockHash'],
                       block_height=pub['chainHeight'])
        self.listing = listing
        self.proof['listing'] = {
            'network': 'public-testnet', 'blockHash': listing['block_hash'],
            'txid': listing['txid'], 'infoHash': INFO_HASH,
        }
        for role in ROLES:
            snap = self.snapshot(role)
            assert snap['chainHeight'] == 3 and snap['bestHash'] == listing['block_hash'], role
        key = {'block': listing['block_hash'], 'tx': listing['txid'],
               'hash': INFO_HASH, 'size': SIZE}
        for role in ROLES:
            reply = agent(self.sockets[role], {'op': 'canonicalHas', 'key': key})
            assert reply['result'] == 'bool' and reply['value'] is True, (role, reply)
        check_unpaid(self.snapshot('receiver'))
        write_json(self.folder / 'listing.json', listing)
        self.release('chain.ready')

    def wait_roles(self, roles=ROLES):
        def ready():
            snaps = {role: self.snapshot(role) for role in roles}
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
        for role in roles:
            self.marker(role + '-ready')
        return snaps

    def wait_metadata(self, assert_no_intro=True):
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
        if assert_no_intro:
            assert pub['introductionAttempts'] == 0 and rec['introductionAttempts'] == 0
        self.proof['metadataBytes'] = pub['metadataSent']
        self.proof['metadataEdges'] = {
            'publisherSent': pub['sent'], 'neighborReceived': mid['received'],
            'neighborSent': mid['sent'], 'receiverReceived': rec['received'],
        }
        return pub, mid, rec

    def ready_settled(self, rec):
        if not any(row['infoHash'] == INFO_HASH and row['seeding']
                   and row['bytesDownloaded'] == SIZE for row in rec['sessions']):
            return None
        if rec['downloadFileBytes'] != SIZE:
            return None
        return rec

    def payment_in(self, rec, script, amount):
        for tx in rec['mempool']:
            paid = sum(o['value'] for o in tx['outputs'] if o['script'] == script)
            if paid == amount:
                return tx
        return None

    def account_matches(self, rec, amount, address, txid, sent):
        if rec['ledgerEmittedTotal'] != amount:
            return False
        for session in rec['sessions']:
            if session['infoHash'] != INFO_HASH:
                continue
            for account in session['incentiveAccounts']:
                if (account['address'] == address and account['lastConfirmedPayment'] == txid
                        and account['totalPaidSatoshis'] == amount
                        and account['unpaidSatoshis'] == 0
                        and not account['pendingPayment'] and not account['paymentInFlight']
                        and account['settledBytes'] == sent):
                    return True
        return False

    def settle(self, traffic, amount, sent, recover=False):
        done = self.observe('settled download', lambda: self.ready_settled(
            self.snapshot('receiver')), 180)
        assert owned_payload(self.download) == EXPECTED
        session = next(row for row in done['sessions'] if row['infoHash'] == INFO_HASH)
        session_id = session['id']
        if recover and getattr(self, 'restored_session', None):
            assert session_id == self.restored_session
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
        assert block['height'] == 4, block
        for _ in range(4):
            self.mine_sync('receiver', done['walletAddress'], COIN, False)
        time.sleep(6)
        self.mine_sync('receiver', done['walletAddress'], COIN, False)
        final = self.observe('confirmed settlement',
                             lambda: self.confirmed_ready(amount, address, txid, sent), 90)
        pub = self.snapshot('publisher')
        mid = self.snapshot('neighbor')
        assert pub['chainHeight'] == mid['chainHeight'] == final['chainHeight'] == 9
        assert pub['bestHash'] == mid['bestHash'] == final['bestHash']
        assert not pub['mempool'] and not mid['mempool'] and not final['mempool']
        retries = []
        for _ in range(2):
            reply = agent(self.sockets['receiver'], {
                'op': 'retrySettlement', 'session': session_id,
            })
            assert reply['result'] == 'ok', reply
            self.wait('settlement retry queue drained', lambda: (
                self.snapshot('receiver')['retryQueue'] == 0), 15)
            rec = self.snapshot('receiver')
            assert rec['ledgerEmittedTotal'] == amount and not rec['mempool']
            retries.append(rec['ledgerEmittedTotal'])
        deadline = time.monotonic() + 6
        while True:
            rec = self.snapshot('receiver')
            assert rec['ledgerEmittedTotal'] == amount and not rec['mempool']
            assert self.account_matches(rec, amount, address, txid, sent)
            if time.monotonic() >= deadline:
                break
            time.sleep(0.25)
        if self.kind == 'consent':
            self.assert_lookup_counts(rec, 7, 4, 10)
            final_pub = self.snapshot('publisher')
            assert final_pub['introductions'] == 4 and final_pub['consentDenials'] == 6, final_pub
        else:
            self.assert_lookup_counts(rec, 1, 1, 2)
            final_pub = self.snapshot('publisher')
            assert final_pub['introductions'] == 1, final_pub
        syns = self.expected_syns()
        traffic.check(syns, self.port)
        self.amount = amount
        self.proof.update(
            syns=syns, emitted=amount, served=sent, sha256=SHA256,
            settledBytes=sent, payee=address, settlement=txid, confirmations=6,
            retries=2, retryTotals=retries, payments=1, session=session_id,
        )
        print(f'  settled {amount} for {sent} served bytes, one payment after two retries')

    def complete_payment(self, rec, amount, sent):
        session = next(row for row in rec['sessions'] if row['infoHash'] == INFO_HASH)
        session_id = session['id']
        self.session = session_id
        pub = self.snapshot('publisher')
        address = pub['walletAddress']
        script = p2pkh_script(address)
        reply = agent(self.sockets['receiver'], {
            'op': 'retrySettlement', 'session': session_id,
        })
        assert reply['result'] == 'ok'
        payment = self.observe('payment transaction', lambda: self.payment_in(
            self.snapshot('receiver'), script, amount), 90)
        txid = payment['txid']
        block = self.mine_sync('receiver', rec['walletAddress'], COIN, True)
        assert block['height'] == 4
        for _ in range(4):
            self.mine_sync('receiver', rec['walletAddress'], COIN, False)
        time.sleep(6)
        self.mine_sync('receiver', rec['walletAddress'], COIN, False)
        final = self.observe('confirmed settlement',
                             lambda: self.confirmed_ready(amount, address, txid, sent), 90)
        assert final['chainHeight'] == 9
        self.assert_lookup_counts(rec, 1, 1, 2)
        self.assert_lookup_counts(final, 1, 1, 2)
        pub = self.snapshot('publisher')
        assert pub['introductions'] == 1, pub
        self.amount = amount
        self.proof.update(session=session_id, settlement=txid, confirmations=6, payments=1,
                          settledBytes=sent, payee=address, syns=self.expected_syns())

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

    def stabilize_status(self, quiet=0.4, timeout=8):
        deadline = time.monotonic() + timeout
        last = None
        since = time.monotonic()
        while time.monotonic() < deadline:
            current = {}
            for role in ROLES:
                path = self.status_paths[role]
                current[role] = path.read_bytes() if path.exists() else None
            if current == last:
                if time.monotonic() - since >= quiet:
                    return
            else:
                last = current
                since = time.monotonic()
            time.sleep(0.05)

    def check_status_stability(self):
        for role in ROLES:
            path = self.status_paths[role]
            if not path.exists():
                continue
            data = path.read_bytes()
            status = json.loads(data)
            assert isinstance(status['sequence'], int) and status['sequence'] > 0
            previous = self.last_status_bytes.get(role)
            if previous is not None:
                assert data == previous, f'{role} terminal status changed'
            self.last_status_bytes[role] = data
            self.last_status_sequences[role] = status['sequence']

    def finish(self, allow_killed=False):
        self.stabilize_status()
        self.check_status_stability()
        self.proof['statusSequences'] = dict(self.last_status_sequences)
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
            assert not (self.download / (INFO_HASH + '.vtorrent')).exists()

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
        self.wait_metadata(assert_no_intro=False)
        if fault == 'neighbor':
            traffic.check(0, self.port)
            target = self.snapshot('neighbor')['pid']
            self.release('neighbor-killed')
            self.kill_pid(target)
            self.killed = 'neighbor'
            self.marker('receiver-failed')
            rec = self.snapshot('receiver')
            assert rec['sessions'], rec
            row = rec['sessions'][0]
            assert row['state'] == 'paused' and row['bytesDownloaded'] == 0
            assert rec['introductions'] == 0 and rec['dialChecks'] == 0, rec
            traffic.check(0, self.port)
            self.proof.update(faultPid=target, syns=self.expected_syns(), emitted=0, interrupted=fault)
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
        self.assert_lookup_counts(active, 1, 1, 2)
        self.session = active['sessions'][0]['id']
        self.proof['session'] = self.session
        check_unpaid(self.snapshot('receiver'))
        traffic.check(2, self.port)
        if fault == 'publisher':
            target = self.snapshot('publisher')['pid']
            self.kill_pid(target)
            self.killed = 'publisher'
            self.proof['faultPid'] = target
            self.observe('receiver paused', self.receiver_paused_ready, 30)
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
            self.amount = 24414
            rec = self.observe('transfer after neighbor loss',
                               lambda: self.ready_settled(self.snapshot('receiver')), 120)
            assert owned_payload(self.download) == EXPECTED
            self.assert_lookup_counts(rec, 1, 1, 2)
            self.complete_payment(rec, 24414, SIZE)
            self.assert_lookup_counts(self.snapshot('receiver'), 1, 1, 2)
            pub = self.snapshot('publisher')
            assert pub['introductions'] == 1, pub
            syns = self.expected_syns()
            traffic.check(syns, self.port)
            self.proof.update(syns=syns, emitted=24414, served=SIZE,
                              interrupted=None)
            return
        else:
            target = self.snapshot('receiver')['pid']
            self.release('lock-wallet')
            self.marker('locked')
            assert not self.sockets['receiver'].exists()
            self.identity('receiver', target)
            self.killed = 'lock'
            self.proof['faultPid'] = target
            self.proof.update(syns=self.expected_syns(), interrupted=fault, emitted=0)
            self.release('unlock')
            self.marker('unlocked')
            rec = self.snapshot('receiver')
            assert any(row['infoHash'] == INFO_HASH and row['state'] == 'paused'
                       for row in rec['sessions']), rec
            assert not rec['settings']['find'] and not rec['verified']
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
        assert traffic.count() == 0
        self.proof.update(syns=0, emitted=0, withdrawCancelled=True,
                          publisherSent=pub['sent'], metadataSent=pub['metadataSent'])
        self.finish()

    def run_consent(self, traffic):
        self.wait_roles()
        self.wait_metadata()
        assert traffic.count() == 0
        self.proof['denials'] = []
        baseline = self.snapshot('publisher')['sent']
        self.proof['metadataBytes'] = self.snapshot('publisher')['metadataSent']
        self.marker('receiver-added')
        for attempt, (point, checks, syns) in enumerate([
                ('forward', 0, 0), ('dispatch', 0, 0), ('candidate', 0, 0),
                ('confirmed', 1, 0), ('fallback', 3, 1), ('payload', 6, 3)], 1):
            self.marker(point + '.paused')
            self.marker(point + '.shared')
            pub = self.snapshot('publisher')
            mid = self.snapshot('neighbor')
            rec = self.snapshot('receiver')
            row = rec['sessions'][0] if rec['sessions'] else None
            assert rec['introductionAttempts'] == attempt, (point, rec['introductionAttempts'])
            assert rec['introductions'] == max(0, attempt - 3), (point, rec['introductions'])
            assert rec['dialChecks'] == checks, (point, rec['dialChecks'], checks)
            assert row is not None and row['state'] == 'paused' and row['bytesDownloaded'] == 0, (point, row)
            self.session = self.session or row['id']
            assert row['id'] == self.session
            assert pub['consentDenials'] == attempt, (point, pub['consentDenials'], attempt)
            assert pub['introductions'] == max(0, attempt - 3), (point, pub['introductions'])
            if point in ('forward', 'dispatch'):
                assert pub['sent'] == baseline, (point, pub['sent'], baseline)
            traffic.check(syns, self.port)
            check_unpaid(rec)
            self.proof['denials'].append({
                'point': point, 'syns': syns, 'dialChecks': checks,
                'attempt': attempt, 'publisherSent': pub['sent'],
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
        self.wait_roles()
        rec = self.snapshot('receiver')
        paused = next((row for row in rec['sessions']
                       if row['infoHash'] == INFO_HASH and row['state'] == 'paused'), None)
        assert paused is not None, rec
        self.restored_session = paused['id']
        self.proof['restoredSession'] = paused['id']
        self.wait_metadata(assert_no_intro=False)
        self.marker('receiver-retry-clicked')
        amount = 24414 if self.kind == 'neighbor' else 23651
        served = SIZE if self.kind == 'neighbor' else SIZE - PIECE
        self.observe('retry transfer', self.retry_active_ready, 90)
        self.settle(traffic, amount, served, recover=True)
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
                    self.wait_metadata()
                    traffic.check(0, self.port)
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
                if self.proof.get('syns') is not None:
                    assert self.proof['syns'] == self.expected_syns()
                    traffic.check(self.expected_syns(), self.port)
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
