"""Check the policy task without contacting FOSSA."""

import os
from pathlib import Path
import subprocess
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[2]
TASK = ROOT / '.config/mise/tasks/github/workflows/ci-fossa/test'
BASE = 'a' * 40


class FossaPolicyTest(unittest.TestCase):
    def test_one_root_scan_and_policy_check(self):
        workflow = (ROOT / '.github/workflows/ci-fossa.yml').read_text()
        self.assertEqual(workflow.count('github:workflows:ci-fossa:analyze'), 1)
        self.assertEqual(workflow.count('github:workflows:ci-fossa:test'), 1)
        self.assertNotIn('matrix:', workflow)
        self.assertNotIn('working-directory:', workflow)
        self.assertNotIn('FOSSA_PROJECT', workflow)

    def policy(self, event, base='', status=0):
        with tempfile.TemporaryDirectory() as directory:
            stub = Path(directory) / 'fossa'
            stub.write_text('#!/bin/sh\necho "$@"\nexit "$STATUS"\n')
            stub.chmod(0o700)
            return subprocess.run(
                [TASK], cwd=directory, text=True, capture_output=True,
                env={'PATH': directory + os.pathsep + os.environ['PATH'], 'GITHUB_EVENT_NAME': event,
                     'FOSSA_DIFF_REVISION': base, 'STATUS': str(status)},
            )

    def test_main_checks_the_whole_project(self):
        result = self.policy('push')
        self.assertEqual(result.returncode, 0)
        self.assertEqual(result.stdout, 'test --timeout 600\n')

    def test_pr_requires_an_exact_base(self):
        for base in ('', 'main', BASE[:7]):
            with self.subTest(base=base):
                result = self.policy('pull_request', base)
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(result.stdout, '')

    def test_failed_diff_keeps_the_base_without_fallback(self):
        result = self.policy('pull_request', BASE, status=17)
        self.assertEqual(result.returncode, 17)
        self.assertEqual(result.stdout, f'test --timeout 600 --diff {BASE}\n')
        self.assertIn(BASE, result.stderr)
        self.assertIn('rerun', result.stderr)
