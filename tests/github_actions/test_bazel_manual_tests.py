"""Exercise the Cargo fallback parser against the BUILD shapes it must run."""

import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[2]
TASK = ROOT / '.config/mise/tasks/github/workflows/ci-cargo/bazel-manual-tests'

FAKE_CARGO = r'''
import json
import os
from pathlib import Path
import sys

with Path(os.environ['CARGO_LOG']).open('a', encoding='utf-8') as log:
    log.write(json.dumps(sys.argv[1:]) + '\n')

if '--test' in sys.argv:
    target = sys.argv[sys.argv.index('--test') + 1]
    if target == 'nested_live_stack':
        print('test result: ok. 0 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out')
    else:
        print('test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out')
else:
    print('test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out')
'''


class BazelManualTestsTest(unittest.TestCase):
    def test_nested_integration_test_entries_keep_their_manual_tags(self):
        with tempfile.TemporaryDirectory(prefix='bazel-manual-tests-') as temporary:
            root = Path(temporary)
            package = root / 'rsworkspace/crates/example'
            package.mkdir(parents=True)
            (package / 'Cargo.toml').write_text('[package]\nname = "example"\nversion = "0.0.1"\n', encoding='utf-8')
            (package / 'BUILD.bazel').write_text(
                '''load("//.config/bazel:rust.bzl", "workspace_crate")

workspace_crate(
    integration_tests = {
        "plain": {"tags": ["manual"]},
        "nested": {
            "data": glob(["tests/fixtures/*.json"]),
            "rustc_env": {"CARGO_MANIFEST_DIR": "{package}"},
            "tags": ["manual"],
        },
        "nested_live_stack": {
            "data": glob(["tests/fixtures/*.json"]),
            "rustc_env": {"CARGO_MANIFEST_DIR": "{package}"},
            "tags": ["manual", "live-stack", "requires-network"],
        },
    },
)
''',
                encoding='utf-8',
            )
            subprocess.run(['git', 'init', '-q'], cwd=root, check=True)
            subprocess.run(['git', 'add', 'rsworkspace'], cwd=root, check=True)

            binary = root / 'bin'
            binary.mkdir()
            cargo = binary / 'cargo'
            cargo.write_text(f'#!{sys.executable}\n{FAKE_CARGO}', encoding='utf-8')
            cargo.chmod(0o700)
            log = root / 'cargo.jsonl'
            environment = {
                **os.environ,
                'PATH': str(binary) + os.pathsep + os.defpath,
                'CARGO_LOG': str(log),
            }

            completed = subprocess.run(
                [sys.executable, str(TASK)],
                cwd=root,
                env=environment,
                stdin=subprocess.DEVNULL,
                capture_output=True,
                text=True,
                timeout=30,
            )

            self.assertEqual(completed.returncode, 0, completed.stdout + completed.stderr)
            calls = [json.loads(line) for line in log.read_text(encoding='utf-8').splitlines()]
            self.assertEqual(
                [call[call.index('--test') + 1] for call in calls],
                ['plain', 'nested', 'nested_live_stack'],
            )

    def test_pty_thread_limit_follows_the_existing_cargo_separator(self):
        with tempfile.TemporaryDirectory(prefix='bazel-manual-tests-') as temporary:
            root = Path(temporary)
            package = root / 'rsworkspace/crates/example'
            package.mkdir(parents=True)
            (package / 'Cargo.toml').write_text('[package]\nname = "example"\nversion = "0.0.1"\n', encoding='utf-8')
            (package / 'BUILD.bazel').write_text(
                '''load("//.config/bazel:rust.bzl", "workspace_crate")

workspace_crate(
    unit_test_args = ["--skip", "terminal_session_pty_tests"],
)
''',
                encoding='utf-8',
            )
            subprocess.run(['git', 'init', '-q'], cwd=root, check=True)
            subprocess.run(['git', 'add', 'rsworkspace'], cwd=root, check=True)

            binary = root / 'bin'
            binary.mkdir()
            cargo = binary / 'cargo'
            cargo.write_text(f'#!{sys.executable}\n{FAKE_CARGO}', encoding='utf-8')
            cargo.chmod(0o700)
            log = root / 'cargo.jsonl'
            environment = {
                **os.environ,
                'PATH': str(binary) + os.pathsep + os.defpath,
                'CARGO_LOG': str(log),
            }

            completed = subprocess.run(
                [sys.executable, str(TASK)],
                cwd=root,
                env=environment,
                stdin=subprocess.DEVNULL,
                capture_output=True,
                text=True,
                timeout=30,
            )

            self.assertEqual(completed.returncode, 0, completed.stdout + completed.stderr)
            calls = [json.loads(line) for line in log.read_text(encoding='utf-8').splitlines()]
            self.assertEqual(
                calls,
                [['test', '-p', 'example', '--all-features', '--lib', '--', '--test-threads=1', 'terminal_session_pty_tests']],
            )

    def run_task(self, builds, shard=None):
        with tempfile.TemporaryDirectory(prefix='bazel-manual-tests-') as temporary:
            root = Path(temporary)
            for name, build in builds.items():
                package = root / 'rsworkspace/crates' / name
                package.mkdir(parents=True)
                (package / 'Cargo.toml').write_text(f'[package]\nname = "{name}"\nversion = "0.0.1"\n', encoding='utf-8')
                (package / 'BUILD.bazel').write_text(f'load("//.config/bazel:rust.bzl", "workspace_crate")\n\nworkspace_crate(\n    {build},\n)\n', encoding='utf-8')
            subprocess.run(['git', 'init', '-q'], cwd=root, check=True)
            subprocess.run(['git', 'add', 'rsworkspace'], cwd=root, check=True)
            binary = root / 'bin'
            binary.mkdir()
            cargo = binary / 'cargo'
            cargo.write_text(f'#!{sys.executable}\n{FAKE_CARGO}', encoding='utf-8')
            cargo.chmod(0o700)
            log = root / 'cargo.jsonl'
            completed = subprocess.run(
                [sys.executable, str(TASK)],
                cwd=root,
                env={
                    **{key: value for key, value in os.environ.items() if key != 'CARGO_ONLY_SHARD'},
                    'PATH': str(binary) + os.pathsep + os.defpath,
                    'CARGO_LOG': str(log),
                    **({'CARGO_ONLY_SHARD': shard} if shard is not None else {}),
                },
                stdin=subprocess.DEVNULL,
                capture_output=True,
                text=True,
                timeout=30,
            )
            calls = [json.loads(line) for line in log.read_text(encoding='utf-8').splitlines()] if log.exists() else []
            return completed, calls

    def test_flags_beside_skip_pairs_name_no_test_to_rerun(self):
        completed, calls = self.run_task({
            'flag_only': 'unit_test_args = ["--include-ignored"]',
            'mixed': 'unit_test_args = ["--include-ignored", "--skip", "slow_a", "--skip", "slow_b", "--skip=slow_c", "--nocapture"]',
        })

        self.assertEqual(completed.returncode, 0, completed.stdout + completed.stderr)
        self.assertEqual(
            [call[call.index('--') + 1] for call in calls],
            ['slow_a', 'slow_b', 'slow_c'],
        )
        self.assertEqual({call[2] for call in calls}, {'mixed'})

    def test_a_bare_value_no_skip_claims_fails_the_task(self):
        completed, calls = self.run_task({
            'stray': 'unit_test_args = ["--test-threads", "1", "--skip", "slow_a"]',
        })

        self.assertNotEqual(completed.returncode, 0)
        self.assertIn('cannot place', completed.stdout + completed.stderr)
        self.assertEqual(calls, [])

    SKIPPING = 'unit_test_args = ["--skip", "slow"]'

    def test_every_crate_runs_in_exactly_one_shard(self):
        crates = {
            'trogonai-harness-tui-app': self.SKIPPING,
            'trogon-peer-mcp': self.SKIPPING,
            'trogonai-harness-cli': self.SKIPPING,
            'brand-new-crate': self.SKIPPING,
        }
        ran = {}
        for shard in ('tui', 'rest'):
            completed, calls = self.run_task(crates, shard=shard)
            self.assertEqual(completed.returncode, 0, completed.stdout + completed.stderr)
            ran[shard] = {call[2] for call in calls}

        self.assertEqual(ran['tui'], {'trogonai-harness-tui-app', 'trogon-peer-mcp'})
        self.assertEqual(ran['rest'], {'trogonai-harness-cli', 'brand-new-crate'})

    def test_no_shard_runs_every_crate(self):
        completed, calls = self.run_task({
            'trogonai-harness-tui-app': self.SKIPPING,
            'trogonai-harness-cli': self.SKIPPING,
        })

        self.assertEqual(completed.returncode, 0, completed.stdout + completed.stderr)
        self.assertEqual({call[2] for call in calls}, {'trogonai-harness-tui-app', 'trogonai-harness-cli'})

    def test_an_unknown_shard_fails_the_task(self):
        completed, calls = self.run_task({'example': self.SKIPPING}, shard='typo')

        self.assertNotEqual(completed.returncode, 0)
        self.assertIn('names no shard', completed.stdout + completed.stderr)
        self.assertEqual(calls, [])

    def test_a_crate_the_component_tests_run_is_not_run_twice(self):
        completed, calls = self.run_task({
            'trogonai-harness-wasmtime-host': 'integration_tests = {"loads": {"tags": ["manual"]}}',
            'other': self.SKIPPING,
        })

        self.assertEqual(completed.returncode, 0, completed.stdout + completed.stderr)
        self.assertEqual({call[2] for call in calls}, {'other'})

    def test_the_component_tests_still_run_every_crate_the_manual_tests_leave_out(self):
        source = TASK.read_text(encoding='utf-8')
        left_out = re.search(r'RUN_BY_COMPONENT_TESTS = \{(.*?)\}', source).group(1)
        component_tests = (TASK.parent / 'component-tests').read_text(encoding='utf-8')
        for crate in re.findall(r'"([^"]+)"', left_out):
            self.assertRegex(component_tests, rf'-p {crate}\b(?!-)[^\n]*--all-features', crate)


if __name__ == '__main__':
    unittest.main()
