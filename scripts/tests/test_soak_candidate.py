import json
import os
from pathlib import Path
import subprocess
import tempfile
import time
import unittest


SCRIPTS = Path(__file__).resolve().parents[1]


class CandidateTests(unittest.TestCase):
    def test_replaced_nodes_cannot_pass_signoff(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            scripts = root / 'scripts'
            scripts.mkdir()
            for script in ('soak-finalize.sh', 'soak-observe-candidate.sh'):
                (scripts / script).write_bytes((SCRIPTS / script).read_bytes())
                (scripts / script).chmod(0o700)
            for name, body in {
                'verify-release-image.sh': 'echo result=ok',
                'docker': '''case "$*" in
                    *StartedAt*node-3*|*node-3*StartedAt*) date -u +%FT%TZ ;;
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
                row['values'] = [[now - 30*j, '0' if i == 1 and j == 3 else '1'] for j in range(10)]
            (root / 'range.json').write_text(json.dumps({'data': {'result': rows}}))
            env = dict(PATH=f'{scripts}:{os.environ["PATH"]}', SOAK_NAME='node', SOAK_RPC_BASE='1000',
                       SOAK_API_KEY_FILE=str(root / 'key'), SOAK_EVIDENCE=directory, SOAK_IMAGE='candidate',
                       SOAK_WINDOW_START=str(now - 600), SOAK_MIN_OBSERVATIONS='0', SOAK_ALLOW_EARLY='1')
            result = subprocess.run([scripts / 'soak-finalize.sh'], env=env, text=True, capture_output=True)
            self.assertEqual(result.returncode, 1, result.stderr)
            report = (root / 'signoff-dry-run.md').read_text()
            self.assertIn('node2 runs image different', report)
            self.assertIn('node3 start time missing or after window start', report)
            self.assertIn('Prometheus down sample for candidate2:22525', (root / 'observations.md').read_text())
            self.assertFalse((root / 'signoff.md').exists())
