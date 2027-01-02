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
        env = {f'VTORRENT_E2E_{key}': temp.name for key in ('APP', 'STATE')}
        env['VTORRENT_E2E_APP'] = sys.executable
        env['VTORRENT_E2E_ROOT'] = str(ROOT)
        with patch.dict(os.environ, env):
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

    def status_stage(self):
        stage = self.fixture.Stage(self._testMethodName)
        for pid, role in enumerate(self.fixture.ROLES, 10):
            stage.pids[role] = pid
            stage.fixtures[role].mkdir(mode=0o700)
            self.fixture.write_json(stage.status_paths[role], dict(sequence=3, role=role, pid=pid))
        return stage

    def test_terminal_status_change_is_rejected(self):
        stage = self.status_stage()
        stage.check_status_stability()
        stage.check_status_stability()
        stage.status_paths['receiver'].write_text(json.dumps(dict(sequence=4, role='receiver', pid=12)))
        with self.assertRaisesRegex(AssertionError, 'receiver terminal status changed'):
            stage.check_status_stability()

    def test_missing_terminal_status_is_rejected(self):
        stage = self.status_stage()
        stage.status_paths['neighbor'].unlink()
        with self.assertRaises(AssertionError):
            stage.check_status_stability()

    def test_stale_status_or_reused_sequence_is_rejected(self):
        stage = self.status_stage()
        stage.read_status('receiver')
        for change in [dict(sequence=2), dict(pid=11), dict(extra=True), dict(role='publisher')]:
            status = dict(sequence=3, role='receiver', pid=12)
            status.update(change)
            self.fixture.write_json(stage.status_paths['receiver'], status)
            with self.subTest(change=change), self.assertRaises(AssertionError):
                stage.read_status('receiver')

    def test_status_sequence_must_be_positive_integer(self):
        stage = self.status_stage()
        for sequence in [True, 0, -1, 1.1]:
            self.fixture.write_json(stage.status_paths['receiver'], dict(sequence=sequence, role='receiver', pid=12))
            with self.subTest(sequence=sequence), self.assertRaises(AssertionError):
                stage.check_status_stability()

    def test_identity_rejects_an_unrelated_process(self):
        stage = self.fixture.Stage('publisher')
        stage.check_identity = lambda role, pid: None
        with self.assertRaises(AssertionError):
            stage.identity('publisher', os.getpid())

    def test_kill_waits_for_exit_and_known_pid(self):
        stage = self.fixture.Stage('receiver')
        home = stage.homes['receiver']
        fixture = stage.fixtures['receiver']
        fixture.mkdir(parents=True, exist_ok=True)
        home.mkdir(parents=True, exist_ok=True)
        env = dict(
            os.environ, HOME=str(home), XDG_DATA_HOME=str(home / '.local/share'),
            VTORRENT_E2E_DISCOVERY_FIXTURE=str(fixture / 'config.json'))
        ready = stage.folder / 'ready'
        stage.launch('receiver-driver', [sys.executable, '-I', '-c', '''
import mmap, signal, socket, sys
from pathlib import Path
s = socket.socket(socket.AF_UNIX)
s.bind(chr(0) + 'fixture-exit')
s.listen()
pages = [mmap.mmap(-1, 4096) for _ in range(4096)]
Path(sys.argv[1]).touch()
signal.pause()
''', str(ready)], env)
        child = stage.processes['receiver-driver']
        stage.pids['receiver'] = child.pid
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
                stage.kill_pid(child.pid)
            self.assertTrue(select.select([fd], [], [], 0)[0], 'reported a crash before process exit')
            with socket.socket(socket.AF_UNIX) as probe, self.assertRaises(ConnectionRefusedError):
                probe.connect('\0fixture-exit')
            self.assertEqual(child.wait(timeout=3), -signal.SIGKILL)
        finally:
            os.close(fd)
            stage.cleanup()

    def test_tcp_observer_counts_only_the_seed_connections(self):
        with self.fixture.Connections() as traffic, socket.socket() as server, socket.socket() as local:
            local.bind(('127.0.0.1', 0))
            local.listen()
            server.bind((self.fixture.IP, 0))
            server.listen()
            address = server.getsockname()
            with socket.create_connection(local.getsockname()), local.accept()[0]:
                traffic.check(0, address[1])
            for i in range(1, 5):
                source = ('127.0.0.1', 0) if i == 4 else None
                with socket.create_connection(address, source_address=source) as client, server.accept()[0] as remote:
                    client.sendall(b'data')
                    self.assertEqual(remote.recv(4), b'data')
                traffic.check(i, address[1])
            with self.assertRaises(AssertionError):
                traffic.check(3, address[1])
            with self.assertRaises(AssertionError):
                traffic.check(4, address[1] + 1)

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
                        traffic.check(0, address[1])
                    traffic.check(1, address[1])
            finally:
                resume.set()

    def test_expected_syns_and_lookup_counts_are_independent(self):
        stage = self.fixture.Stage
        for kind, previous, expected in [
            ('consent', None, 7), ('withdraw', None, 0), ('neighbor', None, 0),
            ('neighbor', {'listing': {}}, 2), ('publisher', None, 2),
            ('neighbor-transfer', None, 2),
        ]:
            self.assertEqual(
                stage.expected_syns(SimpleNamespace(kind=kind, previous=previous)), expected)
        snap = dict(introductionAttempts=1, introductions=1, dialChecks=2)
        stage.assert_lookup_counts(None, snap, 1, 1, 2)
        with self.assertRaises(AssertionError):
            stage.assert_lookup_counts(None, dict(snap, dialChecks=3), 1, 1, 2)
        with self.assertRaises(AssertionError):
            stage.assert_lookup_counts(None, dict(snap, introductions=2), 1, 1, 2)

    def test_duplicate_payment_or_extra_mempool_transaction_is_rejected(self):
        stage = self.fixture.Stage('neighbor-transfer')
        payment = dict(txid='a' * 64, outputs=[dict(value=24414, script='recipient')])
        self.assertIs(stage.payment_in(dict(mempool=[payment]), 'recipient', 24414), payment)
        with self.assertRaises(AssertionError):
            stage.payment_in(dict(mempool=[payment, dict(payment, txid='b' * 64)]), 'recipient', 24414)

    def test_neighbor_outage_only_releases_add_after_exit(self):
        stage = self.fixture.Stage('neighbor')
        killed = []
        stage.wait_roles = lambda: None
        stage.wait_metadata = lambda *args, **kw: None
        stage.snapshot = lambda role: dict(pid=17, sessions=[dict(state='paused', id='paused',
            bytesDownloaded=0, seeding=False, incentiveAccounts=[])], introductions=0, dialChecks=0,
            mempool=[], ledgerEmittedTotal=0, downloadFileBytes=0)
        stage.kill_pid = lambda pid: killed.append(pid)
        stage.marker = lambda name: None
        stage.download = self.folder / 'missing'
        def release(name):
            if name == 'neighbor-killed':
                self.assertEqual(killed, [17])
                raise StopIteration
        stage.release = release
        with self.fixture.Connections() as traffic, self.assertRaises(StopIteration):
            stage.interrupt(traffic, 'neighbor')

    def test_only_zero_piece_checkpoint_is_allowed_after_payload_denial(self):
        stage = self.fixture.Stage(self._testMethodName)
        stage.download = stage.folder
        checkpoint = stage.download / (self.fixture.INFO_HASH + '.vtorrent')
        checkpoint.write_bytes(bytes(4))
        stage.assert_no_payload(empty_checkpoint=True)
        with self.assertRaises(AssertionError):
            stage.assert_no_payload()
        checkpoint.write_bytes(b'\x80\x00\x00\x00')
        with self.assertRaises(AssertionError):
            stage.assert_no_payload(empty_checkpoint=True)

    def test_recovery_refuses_missing_or_divergent_saved_tips_before_replay(self):
        hashes = ['1' * 64, '2' * 64, '3' * 64]
        previous = dict(blockHashes=hashes, listing={'txid': '4' * 64})
        stage = self.fixture.Stage(self._testMethodName, previous)
        for role in self.fixture.ROLES:
            for height, tip in ((0, ''), (2, hashes[1]), (3, '5' * 64)):
                stage.snapshot = lambda who: dict(chainHeight=height if role == who else 3,
                    bestHash=tip if role == who else hashes[-1], mempool=[])
                with self.subTest(role=role, height=height), patch.dict(stage.replay_blocks.__globals__,
                        agent=lambda *_: self.fail('requested a block before validation')):
                    with self.assertRaisesRegex(AssertionError, 'saved tip'):
                        stage.replay_blocks()

    def test_retry_cannot_reuse_the_metadata_from_a_denied_dial(self):
        stage = self.fixture.Stage('consent')
        stage.prior_metadata = 42
        with patch.dict(stage.check_metadata_fetch.__globals__, metadata_version=lambda _: 42):
            with self.assertRaises(AssertionError):
                stage.check_metadata_fetch()
        with patch.dict(stage.check_metadata_fetch.__globals__, metadata_version=lambda _: 43):
            stage.check_metadata_fetch()
            self.assertTrue(stage.proof['freshMetadata'])

    def test_normal_exit_check_does_not_kill_or_ignore_a_live_app(self):
        stage = self.fixture.Stage(self._testMethodName)
        stage.pids['receiver'] = os.getpid()
        with self.assertRaises(TimeoutError):
            stage.wait_for_app_exit(seconds=0.01)

    def test_released_endpoints_reject_a_retained_udp_or_tcp_listener(self):
        for kind in (socket.SOCK_STREAM, socket.SOCK_DGRAM):
            with socket.socket(type=kind) as sock:
                sock.bind((self.fixture.IP, 0))
                if kind == socket.SOCK_STREAM:
                    sock.listen()
                port = sock.getsockname()[1]
                with self.assertRaises(AssertionError):
                    self.fixture.assert_released(kind, port)
            self.fixture.assert_released(kind, port)

    def test_paid_stage_requires_two_drained_retries_and_stability(self):
        stage = self.fixture.Stage('neighbor-transfer')
        stage.amount = 24414
        good = dict(retries=2, retryQueues=[0, 0], retryTotals=[24414, 24414], stableSeconds=6)
        stage.proof.update(good)
        stage.check_retries()
        for change in [dict(retries=1), dict(retryQueues=[0, 1]), dict(retryTotals=[24414]),
                       dict(retryTotals=[24414, 48828]), dict(stableSeconds=5)]:
            stage.proof.update({**good, **change})
            with self.subTest(change=change), self.assertRaises(AssertionError):
                stage.check_retries()

    def test_interrupted_disk_state_requires_a_paused_discover_session(self):
        home = self.folder / 'interrupted'
        folder = home / '.vtorrent/testnet'
        folder.mkdir(parents=True)
        path = folder / 'torrents.json'
        row = dict(paused=True, waiting=False, discover_origin=True, source_type='magnet',
                   source='magnet:?xt=urn:btih:41601dcc2da1dc60ada37e9bed38e03acf77e3e1')
        self.fixture.write_json(path, dict(sessions=[row]))
        self.assertEqual(self.fixture.check_disk(home, 0), 'magnet')
        for change in [dict(paused=False), dict(waiting=True), dict(discover_origin=False), dict(source='other')]:
            self.fixture.write_json(path, dict(sessions=[{**row, **change}]))
            with self.subTest(change=change), self.assertRaises(AssertionError):
                self.fixture.check_disk(home, 0)
        (folder / 'downloads').mkdir()
        (folder / 'downloads' / (self.fixture.INFO_HASH + '.vtorrent')).touch()
        with self.assertRaises(AssertionError):
            self.fixture.check_disk(home, 0)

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
