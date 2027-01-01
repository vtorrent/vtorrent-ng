"""Negative controls for the isolated Linux discovery launcher."""

import json
import os
from pathlib import Path
import runpy
import select
import signal
import socket
import subprocess
import sys
import tempfile
import threading
import time
from types import SimpleNamespace
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[2]
ISOLATED = sys.platform == 'linux' and os.getpid() == 1 and __debug__
COMMAND = 'unshare -Urnpf --mount-proc --kill-child python3 -I scripts/tests/test_discovery_resilience.py'


@unittest.skipUnless(ISOLATED, COMMAND)
class Controls(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        assert list(Path('/proc').glob('[0-9]*')) == [Path('/proc/1')]
        assert socket.if_nameindex() == [(1, 'lo')]
        temp = tempfile.TemporaryDirectory()
        cls.addClassCleanup(temp.cleanup)
        cls.folder = Path(temp.name)
        env = {f'VTORRENT_E2E_{key}': temp.name for key in ('APP', 'COORDINATOR', 'STATE', 'SOCKDIR')}
        env['VTORRENT_E2E_APP'] = sys.executable
        with patch.dict(os.environ, env, VTORRENT_E2E_ROOT=str(ROOT)):
            cls.fixture = SimpleNamespace(**runpy.run_path(str(ROOT / 'scripts/discovery_resilience.py')))
        subprocess.run(['ip', 'link', 'set', 'lo', 'up'], check=True)
        subprocess.run(['ip', 'addr', 'add', cls.fixture.IP + '/32', 'dev', 'lo'], check=True)

    def test_dead_driver_with_a_live_descendant(self):
        stage = self.fixture.Stage('publisher')
        pidfile = stage.folder / 'pid'
        stage.launch('driver', [sys.executable, '-I', '-c', '''
import os, signal, sys
from pathlib import Path
child = os.fork()
if child == 0:
    signal.pause()
    os._exit(0)
Path(sys.argv[1]).write_text(str(child))
''', str(pidfile)])
        self.assertEqual(stage.processes['driver'].wait(timeout=3), 0)
        child = int(pidfile.read_text())
        exe = Path('/proc') / str(child) / 'exe'
        self.assertTrue(exe.exists())
        stage.cleanup()
        self.assertFalse(exe.exists(), 'driver exited, but its child survived cleanup')

    def test_status_must_keep_all_three_prepared_pids(self):
        stage = self.fixture.Stage('receiver', previous={'listing': {}})
        stage.pids.update(publisher=101, receiver=102, coordinator=103)
        stage.release('armed')
        for sequence, phase in enumerate(('active', 'complete'), 1):
            status = dict(phase=phase, sequence=sequence, scenario='recover', restoredFileBytes=16384,
                          publisherPid=101, receiverPid=102, coordinatorPid=103)
            stage.status.write_text(json.dumps(status))
            self.assertEqual(stage.observe(phase, lambda s: s['phase'] == phase, 1), status)
            stage.marker('armed')
            for role in ('publisher', 'receiver', 'coordinator'):
                with self.subTest(phase=phase, role=role):
                    stage.status.write_text(json.dumps({**status, role+'Pid': 104}))
                    with self.assertRaisesRegex(AssertionError, role):
                        stage.observe(phase, lambda s: s['phase'] == phase, 1)
                    with self.assertRaisesRegex(AssertionError, role):
                        stage.marker('armed')

    def test_status_cannot_reuse_or_regress_a_write_sequence(self):
        stage = self.fixture.Stage('publisher', previous={'listing': {}})
        status = dict(scenario='recover', phase='active', sequence=12, receiverBytes=16384, restoredFileBytes=16384)
        stage.status.write_text(json.dumps(status))
        self.assertEqual(stage.read_status('first piece'), status)
        self.assertEqual(stage.read_status('same observation'), status)
        for change in (dict(sequence=11), dict(receiverBytes=32768), dict(sequence=13, scenario='consent'),
                       dict(sequence=13, receiverBytes=32768, restoredFileBytes=32768)):
            with self.subTest(change=change):
                stage.status.write_text(json.dumps({**status, **change}))
                with self.assertRaises(AssertionError):
                    stage.read_status('transfer')
        status.update(sequence=14, receiverBytes=32768)
        stage.status.write_text(json.dumps(status))
        self.assertEqual(stage.read_status('second piece'), status)

    def test_shutdown_rejects_rollback_with_the_same_pids(self):
        for fault, phase in [('consent', 'complete'), ('lock', 'interrupted'), ('coordinator', 'active')]:
            stage = self.fixture.Stage(fault)
            stage.pids.update(publisher=101, receiver=102, coordinator=103)
            ready = dict(scenario=stage.phase, phase='ready', sequence=3, interrupted=None, restoredFileBytes=0,
                         publisherPid=101, receiverPid=102, coordinatorPid=103,
                         receiverBytes=0, paymentCount=0, settlementTxid=None)
            terminal = dict(ready, phase=phase, sequence=9, receiverBytes=16384)
            if fault == 'lock':
                terminal.update(interrupted='lock')
            elif fault == 'consent':
                terminal.update(receiverBytes=524288, paymentCount=1, settlementTxid='ab'*32)
            stage.status.write_text(json.dumps(terminal))
            self.assertEqual(stage.observe(phase, lambda s: s['phase'] == phase, 1), terminal)
            if fault == 'coordinator':
                stage.killed = 'coordinator'
            self.assertEqual(stage.read_status('shutdown'), terminal)
            for stale in (ready, dict(ready, sequence=10), dict(terminal, sequence=10, receiverBytes=0),
                          dict(terminal, sequence=10, paymentCount=2)):
                with self.subTest(fault=fault, stale=stale):
                    stage.status.write_text(json.dumps(stale))
                    with self.assertRaises(AssertionError):
                        stage.read_status('shutdown')

    def test_crash_waits_for_exit_even_after_proc_exe_is_gone(self):
        stage = self.fixture.Stage('receiver')
        home = stage.homes['receiver']
        env = dict(os.environ, HOME=str(home), XDG_DATA_HOME=str(home / '.local/share'),
                   VTORRENT_E2E_DISCOVERY_FIXTURE=str(stage.folder / 'receiver/config.json'))
        ready = stage.folder / 'ready'
        stage.launch('receiver-driver', [sys.executable, '-I', '-c', '''
import mmap, signal, socket, sys
from pathlib import Path
s = socket.socket(socket.AF_UNIX)
s.bind(chr(0) + 'fixture-exit')
s.listen()
# Linux detaches /proc/PID/exe before freeing mappings and closing files.
pages = [mmap.mmap(-1, 4096) for _ in range(4096)]
Path(sys.argv[1]).touch()
signal.pause()
''', str(ready)], env)
        child = stage.processes['receiver-driver']
        fd = os.pidfd_open(child.pid)
        send = signal.pidfd_send_signal

        def kill_then_yield(pidfd, sig):
            send(pidfd, sig)
            exe = Path(f'/proc/{child.pid}/exe')
            deadline = time.monotonic() + 2
            while exe.exists() and time.monotonic() < deadline:
                pass

        try:
            stage.wait('receiver listener', ready.exists, 5)
            stage.identity('receiver', child.pid)
            with patch.object(signal, 'pidfd_send_signal', kill_then_yield):
                stage.crash('receiver')
            self.assertTrue(select.select([fd], [], [], 0)[0], 'reported a crash before process exit')
            with socket.socket(socket.AF_UNIX) as probe, self.assertRaises(ConnectionRefusedError):
                probe.connect('\0fixture-exit')
            self.assertEqual(child.wait(timeout=3), -signal.SIGKILL)
        finally:
            os.close(fd)
            stage.cleanup()

    def test_launcher_cleanup_ignores_inherited_withdrawal_pids(self):
        script = (ROOT / 'scripts/desktop-discovery-multiprocess.sh').read_text()
        start = script.index('DRIVER_PIDS=()')
        trap = script[start:script.index('trap cleanup_inner EXIT', start)]
        for variable in ('W_PUB_PID', 'W_REC_PID'):
            with self.subTest(variable=variable):
                child = subprocess.Popen([sys.executable, '-I', '-c', '''
import signal
signal.pthread_sigmask(signal.SIG_BLOCK, [signal.SIGTERM])
print('ready', flush=True)
input()
print('signalled' if signal.SIGTERM in signal.sigpending() else 'untouched')
'''], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
                try:
                    self.assertEqual(child.stdout.readline(), 'ready\n')
                    env = {'PATH': os.environ['PATH'], 'SOCK_DIR': '', 'OPENBOX_PID': '',
                           'XVFB_PID': '', variable: str(child.pid)}
                    subprocess.run(['bash', '-euc', trap + 'trap cleanup_inner EXIT'],
                                   env=env, check=True, timeout=5)
                    result, _ = child.communicate('\n', timeout=3)
                    self.assertEqual(result, 'untouched\n')
                finally:
                    child.kill()
                    child.wait()

    def test_tcp_observer_counts_only_the_seed_connections(self):
        with self.fixture.Connections() as traffic, socket.socket() as server, socket.socket() as local:
            local.bind(('127.0.0.1', 0))
            local.listen()
            server.bind((self.fixture.IP, 0))
            server.listen()
            address = server.getsockname()
            with socket.create_connection(local.getsockname()), local.accept()[0]:
                traffic.verify(0, address[1])
            for i in range(1, 5):
                source = ('127.0.0.1', 0) if i == 4 else None
                with socket.create_connection(address, source_address=source) as client, server.accept()[0] as remote:
                    client.sendall(b'data')
                    self.assertEqual(remote.recv(4), b'data')
                traffic.verify(i, address[1])
            with self.assertRaises(AssertionError):
                traffic.verify(3, address[1])
            with self.assertRaises(AssertionError):
                traffic.verify(4, address[1] + 1)

    def test_no_connection_check_cannot_miss_a_queued_syn(self):
        resume = threading.Event()

        class DelayedReader(self.fixture.Connections):
            def observe(self):
                resume.wait(5)
                super().observe()

        with DelayedReader() as traffic, socket.socket() as server:
            try:
                server.bind((self.fixture.IP, 0))
                server.listen()
                address = server.getsockname()
                with socket.create_connection(address), server.accept()[0]:
                    with self.assertRaises(AssertionError):
                        traffic.verify(0, address[1])
                    traffic.verify(1, address[1])
            finally:
                resume.set()

    def test_disk_rejects_a_payment_intent_or_pending_debt(self):
        home = self.folder / 'home'
        folder = home / '.vtorrent/testnet'
        folder.mkdir(parents=True)
        sessions = [dict(discover_origin=False, source_type='file')]
        (folder / 'torrents.json').write_text(json.dumps(dict(sessions=sessions)))
        ledger = folder / 'incentive-ledger.json'
        intents = folder / 'incentive-payment-intents.json'
        debt = dict(unpaid_satoshis=0, pending_txid=None, pending_satoshis=0,
                    payment_in_flight=False, review_required=False)

        def save(**changes):
            book = dict(emitted_total=23651, reservations={}, debts=[{**debt, **changes}])
            ledger.write_text(json.dumps(book))

        save()
        intents.write_text('[]')
        self.assertEqual(self.fixture.check_disk(home, 23651), 'file')
        intents.write_text('[{"amount_satoshis": 23651}]')
        with self.assertRaises(AssertionError):
            self.fixture.check_disk(home, 23651)
        intents.write_text('[]')
        for changes in [dict(review_required=True), dict(pending_satoshis=23651), dict(payment_in_flight=True)]:
            save(**changes)
            with self.assertRaises(AssertionError):
                self.fixture.check_disk(home, 23651)

    def test_both_launchers_reject_hard_linked_payloads_and_markers(self):
        root = self.folder / 'linked'
        downloads = root / 'receiver-home/.vtorrent/testnet/downloads'
        downloads.mkdir(parents=True)
        payload = downloads / self.fixture.NAME
        payload.write_bytes(self.fixture.EXPECTED[:16384])
        marker = downloads / ('.vtorrent-torrent-' + self.fixture.INFO_HASH)
        marker.write_text(f'v1:{self.fixture.INFO_HASH}\n')
        status = root / 'fixture-receiver-1/status.json'
        status.parent.mkdir()
        status.write_text(json.dumps(dict(
            phase='active', receiverState='paused', sessionCount=1, receiverBytes=16384,
            seedUploadedBytes=16384, downloadFileBytes=16384, appDownloadDir=str(downloads),
            receiptObserved=False, settlementTxid=None, settlementConfirmed=False,
            settledBytes=0, ledgerEmittedTotal=0, expectedCharge=24414,
            listings=[dict(size=524288, infoHash=self.fixture.INFO_HASH)])))
        script = (ROOT / 'scripts/desktop-discovery-e2e.sh').read_text()
        check = script.split('"$STATE/fixture-receiver-1/status.json" <<\'PY\'\n', 1)[1].split('\nPY\n', 1)[0]

        def single_desktop():
            return subprocess.run([sys.executable, '-I', '-', str(status)], input=check,
                                  capture_output=True, text=True, timeout=5)

        for path in (payload, marker):
            alias = root / 'alias'
            alias.hardlink_to(path)
            try:
                with self.subTest(path=path.name, launcher='multiprocess'):
                    with self.assertRaises(AssertionError):
                        self.fixture.check_partial(downloads)
                with self.subTest(path=path.name, launcher='single'):
                    result = single_desktop()
                    self.assertNotEqual(result.returncode, 0)
                    self.assertIn('AssertionError', result.stderr)
            finally:
                alias.unlink()
            self.assertEqual(self.fixture.check_partial(downloads)['length'], 16384)
            self.assertEqual(single_desktop().returncode, 0)

    def test_partial_must_be_owned_and_match_exactly_one_piece(self):
        folder = self.folder / 'partial'
        folder.mkdir()
        target = folder / self.fixture.NAME
        info_hash = '41601dcc2da1dc60ada37e9bed38e03acf77e3e1'
        marker = folder / ('.vtorrent-torrent-' + info_hash)
        piece = self.fixture.EXPECTED[:16384]
        target.write_bytes(piece)
        with self.assertRaises(FileNotFoundError):
            self.fixture.check_partial(folder)
        marker.write_text('v1:' + info_hash + '\n')
        self.assertEqual(self.fixture.check_partial(folder)['sha256'],
                         '826e40c8c04af9c820cfb5f579234b0c8b83da955bc485ab54624bc74c3cf804')
        for path in (target, marker, folder):
            with self.subTest(link=path.name):
                other = path.rename(path.with_name('elsewhere'))
                path.symlink_to(other)
                try:
                    with self.assertRaises(AssertionError):
                        self.fixture.check_partial(folder)
                finally:
                    path.unlink()
                    other.rename(path)
        marker.write_bytes(f'v1:{info_hash}\r\n'.encode())
        with self.assertRaises(AssertionError):
            self.fixture.check_partial(folder)
        marker.write_bytes(f'v1:{info_hash}\n'.encode())
        for data in (b'', bytes(16384), piece[:-1], self.fixture.EXPECTED[:32768], piece + bytes([3]) * 16384):
            target.write_bytes(data)
            with self.assertRaises(AssertionError):
                self.fixture.check_partial(folder)


if __name__ == '__main__':
    if not ISOLATED:
        raise SystemExit(COMMAND)
    unittest.main(verbosity=2)
