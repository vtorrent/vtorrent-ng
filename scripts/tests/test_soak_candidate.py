import json
import importlib.util
import contextlib
import io
import os
from pathlib import Path
import subprocess
import tempfile
import time
import unittest


SCRIPTS = Path(__file__).resolve().parents[1]


class CandidateTests(unittest.TestCase):
    def _fake_fleet(self, directory):
        root = Path(directory)
        scripts = root / 'scripts'
        scripts.mkdir()
        for script in ('soak-finalize.sh', 'soak-observe-candidate.sh'):
            (scripts / script).write_bytes((SCRIPTS / script).read_bytes())
            (scripts / script).chmod(0o700)
        for name, body in {
            'verify-release-image.sh': 'echo result=ok',
            'docker': '''case "$*" in
                *StartedAt*) echo 2020-01-01T00:00:00Z ;;
                *RestartCount*) echo 0 ;;
                *Image*node-2*) echo different ;;
                *stats*) echo 100MiB ;;
                *) echo expected ;;
            esac''',
            'curl': '''case "$*" in
                *btc/status*) echo '{"best_height":42,"synced":true}' ;;
                *staking/status*) echo '{"enabled":true}' ;;
                *info*) echo '{"block_height":10,"best_block_hash":"a","connections":1}' ;;
                *'up{'*'['*) cat "$SOAK_EVIDENCE/range.json" ;;
                *) cat "$SOAK_EVIDENCE/up.json" ;;
            esac''',
        }.items():
            path = scripts / name
            path.write_text('#!/bin/sh\n' + body + '\n')
            path.chmod(0o700)
        (scripts / 'soak-btc-health.py').write_text('')
        now = int(time.time())
        (root / 'key').write_text('test')
        (root / 'last-observation-epoch').write_text(str(now))
        rows = [{'metric': {'instance': f'candidate{i}:22525'}, 'value': [now, '1']}
                for i in (1, 2, 3)]
        (root / 'up.json').write_text(json.dumps({'data': {'result': rows}}))
        for i, row in enumerate(rows):
            row['values'] = [[now - 30 * j, '0' if i == 1 and j == 3 else '1'] for j in range(10)]
        (root / 'range.json').write_text(json.dumps({'data': {'result': rows}}))
        env = dict(PATH=f'{scripts}:{os.environ["PATH"]}', SOAK_NAME='node', SOAK_RPC_BASE='1000',
                   SOAK_API_KEY_FILE=str(root / 'key'), SOAK_EVIDENCE=directory,
                   SOAK_IMAGE='candidate', SOAK_WINDOW_START=str(now - 340),
                   PROM_URL='http://prometheus')
        return scripts, root, env, now

    def test_btc_transient_errors_are_not_stalls(self):
        spec = importlib.util.spec_from_file_location('health', SCRIPTS / 'soak-btc-health.py')
        health = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(health)
        metrics = dict(scan_lag_blocks=2, last_scanned_height=100, wallet_history_blocked=0,
                       scan_errors_total=1, auth_failures_total=1, scan_in_progress=0)
        minimum_lag = 0
        cursor_progress = 0

        def query(_, expression):
            if expression.startswith('min_over_time'):
                return [{'metric': {'instance': 'node'}, 'value': [0, str(minimum_lag)]}]
            if expression.startswith('delta('):
                return [{'metric': {'instance': 'node'}, 'value': [0, str(cursor_progress)]}]
            return [{'metric': {'instance': 'node', '__name__': 'vtorrent_btc_' + key},
                     'value': [0, str(value)]} for key, value in metrics.items()]

        health.query = query
        with contextlib.redirect_stdout(io.StringIO()) as report:
            self.assertTrue(health.health('', ['node'], 3600))
            self.assertIn('scanning=0 blocked=0', report.getvalue())
            self.assertIn('scan_errors=1 auth_failures=1', report.getvalue())
            minimum_lag = 1
            self.assertFalse(health.health('', ['node'], 3600))
            cursor_progress = 50
            metrics['scan_in_progress'] = 1
            self.assertTrue(health.health('', ['node'], 3600), 'a rescan that advances is not a stall')
            cursor_progress = 0
            self.assertFalse(health.health('', ['node'], 3600))
            minimum_lag = 0
            metrics['scan_in_progress'] = 0
            metrics['wallet_history_blocked'] = 1
            self.assertFalse(health.health('', ['node'], 3600))
            metrics['wallet_history_blocked'] = 0
            metrics['last_scanned_height'] = 0
            del metrics['scan_lag_blocks']
            self.assertTrue(health.health('', ['node'], 400))
            self.assertFalse(health.health('', ['node'], 3600))
            del metrics['auth_failures_total']
            with contextlib.redirect_stdout(io.StringIO()) as missing:
                self.assertFalse(health.health('', ['node'], 400))
            self.assertIn('metrics missing (auth_failures_total)', missing.getvalue())

    def test_replaced_nodes_cannot_pass_signoff(self):
        with tempfile.TemporaryDirectory() as directory:
            scripts, root, env, _ = self._fake_fleet(directory)
            env.update(SOAK_MIN_OBSERVATIONS='0', SOAK_ALLOW_EARLY='1')
            result = subprocess.run([scripts / 'soak-finalize.sh'], env=env, text=True, capture_output=True)
            self.assertEqual(result.returncode, 1, result.stderr)
            report = (root / 'signoff-dry-run.md').read_text()
            self.assertIn('node2 runs image different', report)
            self.assertIn('Prometheus down sample for candidate2:22525', (root / 'observations.md').read_text())
            self.assertFalse((root / 'signoff.md').exists())

    def test_repeated_observations_do_not_fake_a_stall(self):
        with tempfile.TemporaryDirectory() as directory:
            scripts, root, env, now = self._fake_fleet(directory)
            clean = [{'metric': {'instance': f'candidate{i}:22525'},
                      'values': [[now - 30 * j, '1'] for j in range(10)]} for i in (1, 2, 3)]
            (root / 'range.json').write_text(json.dumps({'data': {'result': clean}}))
            for name in ('chain-height', 'btc-height'):
                for i in (1, 2, 3):
                    (root / f'{name}-{i}').write_text(f'10 {now - 60}\n')
            first = subprocess.run([scripts / 'soak-observe-candidate.sh'], env=env, text=True,
                                   capture_output=True)
            self.assertEqual(first.returncode, 0, first.stderr + (root / 'observations.md').read_text())
            for name in ('chain-height', 'btc-height'):
                for i in (1, 2, 3):
                    (root / f'{name}-{i}').write_text(f'10 {now - 4 * 3600}\n')
            second = subprocess.run([scripts / 'soak-observe-candidate.sh'], env=env, text=True,
                                    capture_output=True)
            self.assertEqual(second.returncode, 1)
            self.assertIn('chain height has not advanced for 4h', (root / 'observations.md').read_text())


if __name__ == '__main__':
    unittest.main()
