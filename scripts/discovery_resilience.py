"""Run inside desktop-discovery-multiprocess.sh's private Linux namespace."""

import contextlib
import hashlib
import json
import os
from pathlib import Path
import select
import signal
import socket
import struct
import subprocess
import sys
import threading
import time
import urllib.request


CASES = ('consent', 'publisher', 'receiver', 'lock', 'coordinator')
ROLES = ('publisher', 'receiver')
IP = '9.9.9.9'
PIECE = 16384
SIZE = 524288
NAME = 'desktop-discovery-one.bin'
INFO_HASH = '41601dcc2da1dc60ada37e9bed38e03acf77e3e1'
EXPECTED = bytes((i // PIECE + i % 251) % 241 for i in range(SIZE))
SHA256 = hashlib.sha256(EXPECTED).hexdigest()
ROOT = Path(os.environ['VTORRENT_E2E_ROOT'])
APP = Path(os.environ['VTORRENT_E2E_APP'])
COORD = Path(os.environ['VTORRENT_E2E_COORDINATOR'])
STATE = Path(os.environ['VTORRENT_E2E_STATE']) / 'resilience'
SOCKETS = Path(os.environ['VTORRENT_E2E_SOCKDIR'])


def write_json(path, data):
    with path.open('x') as stream:
        json.dump(data, stream, indent=2, sort_keys=True)
        stream.write('\n')


def read_json(path):
    return json.loads(path.read_bytes())


def wait_for(label, predicate, seconds=60):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        result = predicate()
        if result:
            return result
        time.sleep(0.05)
    raise TimeoutError(label)


def ports():
    with contextlib.ExitStack() as stack:
        listeners = [stack.enter_context(socket.socket()) for _ in range(4)]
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
    # PID 1 in this private namespace adopts WebKit children if their driver dies first.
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
    """Count initial TCP SYNs on the namespace's loopback. Read only header bytes."""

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

    def verify(self, count, port):
        with self.lock:
            assert self.thread.is_alive()
            self.drain()
            # Linux SOL_PACKET, PACKET_STATISTICS: reset the drop count on each read.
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
        sock.settimeout(5)
        sock.connect(str(path))
        sock.sendall(json.dumps(request).encode() + b'\n')
        with sock.makefile('rb') as stream:
            return json.loads(stream.readline(1024 * 1024))


def owned_payload(directory):
    payload = directory / NAME
    marker = directory / f'.vtorrent-torrent-{INFO_HASH}'
    for path in (payload, marker):
        assert path.resolve(strict=True) == path and path.is_file(), f'expected regular file: {path.name}'
        assert path.stat().st_nlink == 1, f'additional hard link: {path.name}'
    assert marker.read_bytes() == f'v1:{INFO_HASH}\n'.encode()
    return payload.read_bytes()


def check_partial(directory):
    data = owned_payload(directory)
    assert data == EXPECTED[:PIECE], 'expected only the first verified piece'
    return {'piece': 0, 'length': len(data), 'sha256': hashlib.sha256(data).hexdigest()}


def check_unpaid(snapshot):
    assert snapshot['ledgerEmittedTotal'] == 0 and not snapshot['mempool']
    for session in snapshot['sessions']:
        assert not session['seeding']
        for account in session['incentiveAccounts']:
            assert not account['receiptObserved'] and not account['lastConfirmedPayment']
            assert not account['pendingPayment'] and not account['paymentInFlight']
            assert account['unpaidSatoshis'] == account['totalPaidSatoshis'] == 0


def check_disk(home, amount):
    directory = home / '.vtorrent/testnet'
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
    return row['source_type']


class Stage:
    def __init__(self, fault, previous=None):
        self.fault = fault
        self.previous = previous
        self.phase = 'recover' if previous else 'consent' if fault == 'consent' else 'interrupt'
        self.folder = STATE / fault / self.phase
        self.folder.mkdir(parents=True, mode=0o700)
        self.homes = {role: self.folder.parent / f'{role}-home' for role in ROLES}
        self.sockets = {role: SOCKETS / f'{fault}-{self.phase}-{role}.sock'
                        for role in (*ROLES, 'coordinator')}
        self.status = self.folder / 'status.json'
        self.last_status = None
        self.processes = {}
        self.pids = {}
        self.proof = {'case': fault, 'stage': self.phase}
        self.amount = 0
        self.killed = None

    def launch(self, name, command, env=None, cwd=ROOT):
        with (self.folder / f'{name}.log').open('xb') as log:
            self.processes[name] = subprocess.Popen(command, start_new_session=True,
                cwd=cwd, env=env, stdout=log, stderr=subprocess.STDOUT)

    def read_status(self, label):
        status = read_json(self.status)
        for role, pid in self.pids.items():
            assert status.get(role+'Pid') == pid, f'{role} PID changed during {label}'
        if status.get('error'):
            raise RuntimeError(f'coordinator failed during {label}')
        assert status['scenario'] == self.phase, f'wrong scenario during {label}'
        if status['phase'] != 'starting':
            assert status['restoredFileBytes'] == (PIECE if self.previous else 0), f'wrong restored length during {label}'
        sequence = status['sequence']
        assert type(sequence) is int and sequence > 0
        previous = self.last_status
        if previous is not None and status != previous:
            assert sequence > previous['sequence'], f'stale coordinator status during {label}'
            if previous['phase'] in ('complete', 'interrupted') or self.killed == 'coordinator':
                assert status == dict(previous, sequence=sequence), f'terminal status changed during {label}'
        self.last_status = status
        return status

    def _wait(self, label, predicate, seconds):
        def checked():
            for name, child in self.processes.items():
                if child.poll() is not None:
                    if self.killed and name in ('coordinator', self.killed + '-driver'):
                        continue
                    raise RuntimeError(f'{name} exited early ({child.returncode}) during {label}')
            status = self.read_status(label) if self.pids or self.status.exists() else None
            return predicate(status)
        return wait_for(label, checked, seconds)

    def wait(self, label, predicate, seconds=60):
        return self._wait(label, lambda _: predicate(), seconds)

    def marker(self, name):
        self.wait(name, (self.folder / name).is_file)

    def release(self, name):
        (self.folder / name).touch(mode=0o600, exist_ok=False)

    def observe(self, label, predicate, seconds=60):
        def current(status):
            if status is not None and predicate(status):
                return status
        return self._wait(label, current, seconds)

    def start(self):
        config = self.folder / 'config.json'
        scenario = self.phase
        if self.previous:
            scenario = {'recover': self.previous['listing']}
        elif self.phase == 'interrupt':
            scenario = {'interrupt': self.fault}
        write_json(config, dict(scenario=scenario, size=SIZE, status=str(self.status),
                               **{k+'Socket': str(v) for k, v in self.sockets.items()}))
        self.launch('coordinator', [COORD, config])
        self.wait('coordinator listener', self.sockets['coordinator'].is_socket, 30)
        allocated = ports()
        for role, home in self.homes.items():
            if not self.previous:
                for folder in ['.config', '.local/share', '.cache']:
                    (home / folder).mkdir(mode=0o700, parents=True)
            fixture = self.folder / role
            fixture.mkdir(mode=0o700)
            (fixture / 'totp').mkdir(mode=0o700)
            speed = {'consent': 65536, 'interrupt': 512, 'recover': 0}[self.phase]
            write_json(fixture / 'config.json', dict(role=role, stage=2 if self.previous else 1,
                size=SIZE, slowUploadBps=speed if role == 'publisher' else 0,
                status=str(fixture / 'status.json'), multi=dict(agentSocket=str(self.sockets[role]),
                    coordinatorSocket=str(self.sockets['coordinator']))))
            encryption = 'off' if role == 'publisher' and self.phase == 'consent' else 'prefer'
            env = dict(os.environ, HOME=str(home), XDG_CONFIG_HOME=str(home / '.config'),
                       XDG_DATA_HOME=str(home / '.local/share'), XDG_CACHE_HOME=str(home / '.cache'),
                       VTORRENT_TOTP_STATE_DIR=str(fixture / 'totp'), VTR_TORRENT_ENCRYPTION=encryption,
                       VTORRENT_E2E_DISCOVERY_FIXTURE=str(fixture / 'config.json'))
            port = allocated.pop()
            self.launch(role+'-driver', ['tauri-driver', '--port', str(port),
                        '--native-port', str(allocated.pop())], env)
            self.wait(role+' driver', lambda: driver_ready(port), 30)
            spec_env = dict(os.environ, TAURI_DRIVER_PORT=str(port), VTORRENT_DESKTOP_APP=str(APP),
                VTORRENT_E2E_SPEC='./e2e/desktop-discovery-multiprocess-resilience.spec.js',
                VTORRENT_E2E_FIXTURE_STATUS=str(self.status), VTORRENT_E2E_ROLE=role,
                VTORRENT_E2E_FAULT=self.fault, VTORRENT_E2E_STAGE=self.phase,
                VTORRENT_E2E_PROOF_RELEASE=str(self.folder / 'proof.release'))
            self.launch(role+'-spec', ['pnpm', 'test:desktop'], spec_env, ROOT / 'vtorrent-ui')

    def identity(self, role, pid):
        proc = Path('/proc') / str(pid)
        binary = COORD if role == 'coordinator' else APP
        assert pid > 1 and (proc / 'exe').samefile(binary)
        assert (proc / 'ns/net').samefile('/proc/self/ns/net')
        assert os.fsencode(binary) in (proc / 'cmdline').read_bytes().split(b'\0')
        if role == 'coordinator':
            assert pid == self.processes['coordinator'].pid
        else:
            assert os.getsid(pid) == self.processes[role+'-driver'].pid
            env = (proc / 'environ').read_bytes().split(b'\0')
            assert os.fsencode(f'HOME={self.homes[role]}') in env
            assert os.fsencode(f'XDG_DATA_HOME={self.homes[role]}/.local/share') in env
            assert os.fsencode(f'VTORRENT_E2E_DISCOVERY_FIXTURE={self.folder}/{role}/config.json') in env
        assert self.pids.setdefault(role, pid) == pid

    def snapshot(self, role):
        reply = agent(self.sockets[role], {'op': 'snapshot', 'fileName': NAME})
        assert reply['result'] == 'snapshot'
        snap = reply['snapshot']
        assert snap['role'] == role and snap['walletUnlocked'] and snap['available'] and not snap['suspended']
        self.identity(role, snap['pid'])
        assert Path(snap['downloadDir']).resolve() == self.homes[role] / '.vtorrent/testnet/downloads'
        return snap

    def prepared(self, traffic):
        status = self.observe('ready desktops', lambda s: s['listings'] and s['appDownloadDir'], 120)
        for role in self.sockets:
            self.identity(role, status[role+'Pid'])
        assert len(set(self.pids.values())) == 3
        assert len({status[role+'NodeId'] for role in self.sockets}) == 3
        addresses = {status[role+'UdpAddr'] for role in self.sockets}
        assert len(addresses) == 3 and all(addr.startswith(IP+':') for addr in addresses)
        assert status['publisherTcpAddr'].startswith(IP+':')
        self.port = int(status['publisherTcpAddr'].split(':')[1])
        self.download = Path(status['appDownloadDir'])
        self.seed = Path(status['publisherDownloadDir'])
        pub, rec = [self.snapshot(role) for role in ROLES]
        assert self.download == Path(rec['downloadDir']) and self.seed == Path(pub['downloadDir'])
        assert owned_payload(self.seed) == EXPECTED
        assert pub['walletAddress'] != rec['walletAddress']
        assert status['introductionAttempts'] == status['dialChecks'] == 0
        self.proof.update(pids=self.pids, wallets=[pub['walletAddress'], rec['walletAddress']])
        for snap in (pub, rec):
            assert snap['settings'] == {'share': False, 'help': False, 'find': False, 'kib': 8}
            assert not snap['verified'] and snap['sent'] == snap['received'] == 0
            assert not any(seed['enabled'] for seed in snap['seeds'])
        check_unpaid(rec)
        if self.previous:
            assert self.proof['wallets'] == self.previous['wallets']
            assert set(self.pids.values()).isdisjoint(self.previous['pids'].values())
            self.restored(rec)
            assert pub['bestHash'] == rec['bestHash'] == self.previous['listing']['blockHash']
            assert status['replayedBlocks'] == 3
            self.proof['restored'] = check_partial(self.download)
        else:
            assert pub['chainHeight'] == rec['chainHeight'] == 2 and not rec['sessions']
        traffic.verify(0, self.port)
        self.release('opt-in')
        self.marker('publisher-ready')
        self.marker('receiver-ready')
        ready = self.read_status('metadata round')
        listing, = ready['listings']
        assert listing['infoHash'] == INFO_HASH and listing['expectedSha256'] == SHA256
        assert ready['metadataRoundCompleted'] and ready['metadataHops'] == 2
        assert ready['verifiedTxids'] == [listing['txid']] and ready['sharedSeeds'] == 1
        assert ready['introductionAttempts'] == ready['dialChecks'] == 0
        assert ready['publisherSettingsShare'] and ready['receiverSettingsFind']
        assert ready['inboundSeeding'] and ready['publisherInboundSeeding']
        assert min(ready[k] for k in ['publisherSent', 'middleReceived', 'middleSent', 'received']) > 0
        self.published_bytes = ready['publisherSent']
        pub, rec = [self.snapshot(role) for role in ROLES]
        assert pub['chainHeight'] == rec['chainHeight'] == 3
        assert pub['bestHash'] == rec['bestHash'] == listing['blockHash']
        verified, = rec['verified']
        assert verified == dict(network='public-testnet', **{key: listing[key] for key in ('infoHash', 'blockHash', 'txid')})
        self.proof['listing'] = verified
        if self.previous:
            assert self.proof['listing'] == self.previous['listing']
            self.restored(rec)
        else:
            assert not rec['sessions']
        traffic.verify(0, self.port)
        self.release('start')

    def restored(self, snap):
        row, = snap['sessions']
        assert row['state'] == 'paused' and row['infoHash'] == INFO_HASH
        assert self.proof.setdefault('restoredSession', row['id']) == row['id']
        assert check_partial(self.download) == (self.previous or self.proof)['partial']
        assert snap['chainHeight'] == 3 and snap['bestHash'] == (self.previous or self.proof)['listing']['blockHash']
        # Startup reconciles the catalog under a temporary suspension.
        assert snap['lastFailure'] in (None, 'catalog lag') and not snap['drops']
        check_unpaid(snap)

    def consent(self, traffic):
        self.proof['denials'] = []
        self.proof['metadataBytes'] = self.published_bytes
        for attempt, (point, checks, syns) in enumerate([
                ('forward', 0, 0), ('dispatch', 0, 0),
                ('candidate', 0, 0), ('confirmed', 1, 0), ('fallback', 3, 1), ('payload', 6, 3)], 1):
            self.marker(point+'.release')
            paused = self.observe(point, lambda s: s['introductionAttempts'] == attempt
                                  and (s['receiverState'] == 'paused' or s['dialChecks'] > checks))
            assert paused['receiverState'] == 'paused', f'{point}: renewed approval allowed a dial'
            if point in ('forward', 'dispatch'):
                assert paused['publisherSent'] == self.published_bytes, f'{point}: stale candidate sent'
            assert paused['consentDenials'] == attempt and paused['introductions'] == max(0, attempt-3)
            assert paused['dialChecks'] == checks
            assert paused['sharedSeeds'] == int(point != 'confirmed')
            assert self.proof.setdefault('session', paused['receiverSessionId']) == paused['receiverSessionId']
            self.release(point+'.paused')
            self.marker(point+'.shared')
            self.marker(point+'.ready')
            shared = self.observe('re-share', lambda s: s['sharedSeeds'] == 1)
            assert shared['receiverState'] == 'paused' and shared['sessionCount'] == 1
            assert shared['introductionAttempts'] == attempt and shared['dialChecks'] == checks
            assert shared['receiverBytes'] == shared['seedUploadedBytes'] == shared['downloadFileBytes'] == 0
            publisher_sent = self.snapshot('publisher')['sent']
            assert publisher_sent == shared['publisherSent']
            if point in ('forward', 'dispatch'):
                assert publisher_sent == self.published_bytes, f'{point}: stale candidate sent'
            else:
                assert publisher_sent > self.published_bytes
            check_unpaid(self.snapshot('receiver'))
            traffic.verify(syns, self.port)
            self.proof['denials'].append(dict(point=point, syns=syns, dialChecks=checks,
                                              attempt=attempt, publisherSent=publisher_sent))
            print(f'  {point}: paused, TCP attempts {syns}, no charge')
            self.release(point+'.retry')
        self.marker('withdrawn-in-flight')
        active = self.read_status('withdrawal during transfer')
        assert 0 < active['receiverBytes'] < SIZE and active['sharedSeeds'] == 0
        assert active['receiverSessionId'] == self.proof['session']
        traffic.verify(7, self.port)
        self.proof['withdrawnAtBytes'] = active['receiverBytes']

    def crash(self, role):
        pid = self.pids[role]
        fd = os.pidfd_open(pid)
        try:
            self.identity(role, pid)
            signal.pidfd_send_signal(fd, signal.SIGKILL)
            if not select.select([fd], [], [], 10)[0]:
                raise TimeoutError('crashed process exit')
        finally:
            os.close(fd)
        self.killed = role
        if role == 'coordinator':
            assert self.processes[role].wait(timeout=5) == -signal.SIGKILL

    def interrupt(self, traffic):
        for role in ROLES:
            self.marker(role+'-armed')
        active = self.observe('first verified piece', lambda s: s['receiverBytes'] == PIECE
                              and s['seedUploadedBytes'] == PIECE)
        assert active['phase'] == 'active' and active['interrupted'] is None
        assert active['receiverSessionId'] and active['sessionCount'] == 1
        assert active['chainHeight'] == 3 and active['downloadFileBytes'] == PIECE
        assert active['paymentCount'] == active['ledgerEmittedTotal'] == active['settlementConfirmations'] == 0
        assert not active['settlementConfirmed'] and not active['settlementTxid']
        assert active['introductionConfirmed'] and active['directLinkObserved']
        assert active['introductionAttempts'] == active['introductions'] == 1 and active['dialChecks'] == 2
        traffic.verify(2, self.port)
        self.proof['partial'] = check_partial(self.download)
        check_unpaid(self.snapshot('receiver'))
        self.proof['session'] = active['receiverSessionId']
        target = 'receiver' if self.fault == 'lock' else self.fault
        barrier = f'{self.fault}-{self.pids[target]}'
        if self.fault != 'coordinator':
            self.marker(barrier+'.waiting')
        if self.fault != 'lock':
            self.crash(self.fault)
        self.release('interrupted')
        if self.fault == 'lock':
            self.killed = 'lock'
            self.marker('locked')
            self.identity('receiver', self.pids['receiver'])
            assert not self.sockets['receiver'].exists()
        if self.fault != 'coordinator':
            self.release(barrier+'.release')
            stopped = self.observe('confirmed interruption', lambda s: s['phase'] == 'interrupted', 10)
            assert stopped == dict(active, sequence=stopped['sequence'], phase='interrupted', interrupted=self.fault)
        self.proof['faultPid'] = self.pids[target]
        if self.fault == 'lock':
            self.release('unlock')
            self.marker('unlocked')
            rec = self.snapshot('receiver')
            self.restored(rec)
            assert not rec['settings']['find'] and rec['sent'] == rec['received'] == 0 and not rec['verified']
            self.proof['unlockedPid'] = rec['pid']
        elif self.fault in ('publisher', 'coordinator'):
            self.marker('publisher-lost' if self.fault == 'publisher' else 'retry-rejected')
            rec = self.snapshot('receiver')
            row, = rec['sessions']
            assert row['id'] == self.proof['session'] and row['state'] == 'paused'
            assert row['bytesDownloaded'] == PIECE
            if self.fault == 'coordinator':
                assert rec['lastFailure'] == 'introduction failed' and row['error'] == 'Discovery exchange failed'
                self.proof['retryError'] = row['error']
            check_unpaid(rec)
        if self.fault != 'receiver':
            self.proof['afterFault'] = rec['sessions'][0]['state']
        if self.fault != 'publisher':
            pub = self.snapshot('publisher')
            assert pub['sessions'][0]['bytesUploaded'] == PIECE
        assert check_partial(self.download) == self.proof['partial']
        traffic.verify(2, self.port)
        self.proof.update(syns=2, interrupted=self.fault, emitted=0)
        print(f'  {self.fault}: interrupted after one verified piece, no charge')

    def settlement(self, traffic):
        done = self.observe('settled download', lambda s: s['phase'] == 'complete', 165)
        sent = SIZE - PIECE if self.previous else SIZE
        self.amount = 23651 if self.previous else 24414
        assert done['settlementConfirmed'] and done['settlementTxid']
        assert done['expectedCharge'] == done['ledgerEmittedTotal'] == self.amount
        assert done['receiverBytes'] == SIZE and done['seedUploadedBytes'] == sent
        assert done['receiverExact'] and done['receiverSeeding'] and done['sessionCount'] == 1
        assert done['directLinkObserved'] and done['introductionConfirmed']
        assert done['introductions'] == (1 if self.previous else 4)
        assert done['introductionAttempts'] == (1 if self.previous else 7)
        assert done['dialChecks'] == (2 if self.previous else 10)
        assert done['paymentCount'] == 1 and done['settlementConfirmations'] == 6
        assert owned_payload(self.download) == owned_payload(self.seed) == EXPECTED
        if self.previous:
            assert done['receiverSessionId'] == self.proof['restoredSession']
        else:
            assert done['receiverSessionId'] == self.proof['session'] and not done['sharedSeeds']
        receiver = self.sockets['receiver']
        assert agent(receiver, {'op': 'retrySettlement', 'session': 'missing'})['result'] == 'error'
        assert self.snapshot('receiver')['retryQueue'] == 0
        retries = []
        for _ in range(2):
            reply = agent(receiver, {'op': 'retrySettlement', 'session': done['receiverSessionId']})
            assert reply['result'] == 'ok'
            self.wait('settlement retry queue drained', lambda: self.snapshot('receiver')['retryQueue'] == 0, 15)
            rec = self.snapshot('receiver')
            assert rec['ledgerEmittedTotal'] == self.amount and not rec['mempool']
            assert rec['bestHash'] == done['bestHash']
            retries.append(rec['ledgerEmittedTotal'])
        deadline = time.monotonic() + 6
        while True:
            rec = self.snapshot('receiver')
            assert rec['ledgerEmittedTotal'] == self.amount and not rec['mempool']
            account, = rec['sessions'][0]['incentiveAccounts']
            assert account['receiptObserved'] and account['lastConfirmedPayment'] == done['settlementTxid']
            assert account['totalPaidSatoshis'] == self.amount and account['unpaidSatoshis'] == 0
            assert not account['pendingPayment'] and not account['paymentInFlight']
            assert account['address'] == done['publisherWalletAddress'] and account['settledBytes'] == sent
            if time.monotonic() >= deadline:
                break
            time.sleep(0.25)
        pub = self.snapshot('publisher')
        assert not pub['mempool'] and pub['bestHash'] == rec['bestHash'] == done['bestHash']
        assert pub['chainHeight'] == rec['chainHeight'] == 9
        syns = 2 if self.previous else 7
        traffic.verify(syns, self.port)
        self.proof.update(syns=syns, emitted=self.amount, served=sent, sha256=SHA256,
                          settledBytes=account['settledBytes'], payee=account['address'],
                          settlement=done['settlementTxid'], confirmations=done['settlementConfirmations'],
                          retries=len(retries), retryTotals=retries, payments=done['paymentCount'])
        print(f'  settled {self.amount} for {sent} served bytes, one payment after two retries')

    def finish(self):
        for role in ROLES:
            self.marker(role+'-observed')
        self.release('proof.release')
        for role in ROLES:
            child = self.processes[role+'-spec']
            assert child.wait(timeout=90) == 0, role+' WebDriver failure'
            assert (self.folder / (role+'-finished')).exists()
        if self.killed != 'coordinator':
            assert self.processes['coordinator'].wait(timeout=15) == 0
        final = self.read_status('shutdown')
        if self.phase == 'interrupt':
            assert final['phase'] == ('active' if self.fault == 'coordinator' else 'interrupted')
        else:
            assert final['phase'] == 'complete'
        self.proof['statusSequence'] = final['sequence']
        for role, path in self.sockets.items():
            if role == self.killed and path.is_socket():
                path.unlink()
            assert not path.exists(), f'{role} did not close its socket'
        self.proof['source'] = check_disk(self.homes['receiver'], self.amount)
        if self.phase == 'interrupt':
            assert check_partial(self.download) == self.proof['partial']
            if self.fault == 'receiver':
                assert self.proof['source'] == 'magnet' and not (self.download / (INFO_HASH+'.vtorrent')).exists()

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

    def run(self):
        print(f'{self.fault}: {self.phase}')
        try:
            with Connections() as traffic:
                self.start()
                self.prepared(traffic)
                if self.phase == 'interrupt':
                    self.interrupt(traffic)
                else:
                    if self.phase == 'consent':
                        self.consent(traffic)
                    self.settlement(traffic)
                self.finish()
                traffic.verify(self.proof['syns'], self.port)
        finally:
            self.cleanup()
        for pid in self.pids.values():
            assert not Path(f'/proc/{pid}/exe').exists(), 'fixture process still running'
        write_json(self.folder / 'proof.json', self.proof)
        return self.proof


def main(args):
    if not __debug__ or (args and (len(args) != 1 or args[0] not in CASES)):
        raise SystemExit('expected an optional resilience case, with Python assertions enabled')
    os.umask(0o077)
    assert os.getpid() == 1 and list(Path('/proc').glob('[0-9]*')) == [Path('/proc/1')]
    assert socket.if_nameindex() == [(1, 'lo')]
    assert all(line.split()[7] != '00000000' for line in Path('/proc/net/route').read_text().splitlines()[1:])
    assert not (SOCKETS.stat().st_mode & 0o077) and not any(SOCKETS.iterdir())
    for fault in args or CASES:
        interrupted = Stage(fault).run()
        if fault != 'consent':
            Stage(fault, interrupted).run()
    assert not any(SOCKETS.iterdir())
    print('desktop multi-process resilience passed:', ', '.join(args or CASES))


if __name__ == '__main__':
    main(sys.argv[1:])
