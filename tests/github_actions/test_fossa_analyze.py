"""Exercise the scan gate without uploading to FOSSA."""

import os
from pathlib import Path
import subprocess
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[2]
TASK = ROOT / '.config/mise/tasks/github/workflows/ci-fossa/analyze'
SUCCESS = '1 projects scanned;  0 skipped,  1 succeeded,  0 failed,  0 analysis warnings'


class FossaAnalyzeTest(unittest.TestCase):
    def analyze(self, summary, status=0, head_ref=''):
        with tempfile.TemporaryDirectory() as directory:
            stub = Path(directory) / 'fossa'
            stub.write_text("""#!/bin/sh
printf '%s\\n' "$@"
echo "$SUMMARY" >&2
echo "View FOSSA Report: https://example.org/report"
exit "$STATUS"
""")
            stub.chmod(0o700)
            result = subprocess.run(
                [TASK], cwd=directory, text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                env={'PATH': directory + os.pathsep + os.environ['PATH'], 'MISE_PROJECT_ROOT': str(ROOT),
                     'SUMMARY': summary, 'STATUS': str(status), 'GITHUB_HEAD_REF': head_ref},
            )
            if head_ref:
                self.assertIn('--branch\n' + head_ref + '\n', result.stdout)
            self.assertIn(summary, result.stdout)
            self.assertIn('https://example.org/report', result.stdout)
            return result.returncode

    def test_detached_pr_checkout_uses_source_branch(self):
        self.assertEqual(self.analyze(SUCCESS, head_ref='feature/sdk'), 0)

    def test_rejects_partial_upload_even_when_cli_succeeds(self):
        self.assertNotEqual(self.analyze('14 projects scanned;  0 skipped,  13 succeeded,  1 failed,  1 analysis warning'), 0)

    def test_rejects_missing_or_empty_analysis(self):
        self.assertNotEqual(self.analyze(''), 0)
        self.assertNotEqual(self.analyze('1 projects scanned;  1 skipped,  0 succeeded,  0 failed,  0 analysis warnings'), 0)

    def test_accepts_nested_workspace_and_warnings(self):
        self.assertEqual(self.analyze(SUCCESS), 0)
        self.assertEqual(self.analyze('14 projects scanned;  1 skipped,  13 succeeded,  0 failed,  1 analysis warning'), 0)

    def test_preserves_cli_failure(self):
        self.assertEqual(self.analyze(SUCCESS, status=17), 17)
        self.assertEqual(self.analyze('', status=23), 23)
