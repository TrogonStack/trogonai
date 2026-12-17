"""Exercise the scan gate without uploading to FOSSA."""

import os
from pathlib import Path
import subprocess
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[2]
TASK = ROOT / '.config/mise/tasks/github/workflows/ci-fossa/analyze'
SUCCESS = '3 projects scanned;  0 skipped,  3 succeeded,  0 failed,  0 analysis warnings'
CARGO = ('rsworkspace', 'fossa-cargo/trogonai-harness-fuzz', 'fossa-cargo/trogonai-harness-script-sandbox')


class FossaAnalyzeTest(unittest.TestCase):
    def test_installs_workspace_toolchain_before_parallel_analysis(self):
        workflow = (ROOT / '.github/workflows/ci-fossa.yml').read_text()
        before_upload = workflow.split('github:workflows:ci-fossa:analyze')[0]
        self.assertIn('github:workflows:ci-fossa:prepare-rust', before_upload)
        with tempfile.TemporaryDirectory() as directory:
            stub = Path(directory) / 'rustup'
            stub.write_text('#!/bin/sh\npwd\necho "$@"\n')
            stub.chmod(0o700)
            result = subprocess.run(
                [TASK.with_name('prepare-rust')], cwd=ROOT, text=True, capture_output=True, check=True,
                env={'PATH': directory + os.pathsep + os.environ['PATH']},
            )
            self.assertEqual(result.stdout.splitlines(), [str(ROOT / 'rsworkspace'), 'toolchain install --no-self-update'])

    def analyze(self, summary, status=0, head_ref='', cargo=CARGO):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            for path in ('fuzz/trogonai-harness-fuzz', 'standalone/trogonai-harness-script-sandbox'):
                workspace = root / 'rsworkspace' / path
                workspace.mkdir(parents=True)
                (workspace / 'Cargo.toml').touch()
            stub = root / 'fossa'
            stub.write_text("""#!/bin/sh
printf '%s\\n' "$@"
echo "$SUMMARY" >&2
for path in $CARGO_PATHS; do
  if [ -f "$path/Cargo.toml" ] || [ "$path" = rsworkspace ]; then
    echo "* cargo project in \\"$PWD/$path/\\": succeeded" >&2
  fi
done
echo "View FOSSA Report: https://example.org/report"
exit "$STATUS"
""")
            stub.chmod(0o700)
            result = subprocess.run(
                [TASK], cwd=directory, text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                env={'PATH': directory + os.pathsep + os.environ['PATH'], 'MISE_PROJECT_ROOT': directory, 'CARGO_PATHS': ' '.join(cargo),
                     'SUMMARY': summary, 'STATUS': str(status), 'GITHUB_HEAD_REF': head_ref},
            )
            self.assertFalse((root / 'fossa-cargo').exists())
            self.assertEqual(result.stdout.splitlines().count('analyze'), 1)
            self.assertNotIn('--project', result.stdout)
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

    def test_rejects_a_silently_missing_cargo_workspace(self):
        for missing in CARGO:
            with self.subTest(missing=missing):
                self.assertNotEqual(self.analyze(SUCCESS, cargo=[p for p in CARGO if p != missing]), 0)

    def test_preserves_cli_failure(self):
        self.assertEqual(self.analyze(SUCCESS, status=17), 17)
        self.assertEqual(self.analyze('', status=23), 23)
