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

    def test_known_flags_and_equals_skip_preserve_ignored_execution(self):
        filters = ['slow_a', 'terminal_session_pty_tests', '']
        cases = [
            ['--include-ignored', '--skip=slow_a', '--skip', filters[1], '--nocapture', '--skip='],
            ['--skip', filters[0], '--skip=' + filters[1], '--skip=', '--nocapture', '--include-ignored'],
            ['--nocapture', '--skip=slow_a', '--skip=' + filters[1], '--skip', '', '--include-ignored'],
        ]
        for arguments in cases:
            with self.subTest(arguments=arguments):
                completed, calls = self.run_task({
                    'flag_only': 'workspace_crate(unit_test_args = ["--include-ignored", "--nocapture"])',
                    'mixed': f'workspace_crate(unit_test_args = {json.dumps(arguments)})',
                })
                self.assertEqual(completed.returncode, 0, completed.stdout + completed.stderr)
                self.assertEqual(len(calls), len(filters))
                for call, name in zip(calls, filters):
                    self.assertEqual(call[:6], ['test', '-p', 'mixed', '--all-features', '--lib', '--'])
                    expected = [name, '--include-ignored']
                    if 'pty' in name:
                        expected.append('--test-threads=1')
                    self.assertCountEqual(call[6:], expected)

    def test_equals_skip_without_flags_preserves_all_filters(self):
        completed, calls = self.run_task({
            'example': 'workspace_crate(unit_test_args = ["--skip=first", "--skip", "second", "--skip="])',
        })
        self.assertEqual(completed.returncode, 0, completed.stdout + completed.stderr)
        self.assertEqual(
            calls,
            [['test', '-p', 'example', '--all-features', '--lib', '--', name] for name in ['first', 'second', '']],
        )

    def test_a_bare_value_no_skip_claims_fails_the_task(self):
        completed, calls = self.run_task({
            'stray': 'workspace_crate(unit_test_args = ["--nocapture", "orphan", "--skip", "slow_a"])',
        })
        self.assertNotEqual(completed.returncode, 0)
        self.assertIn('unsupported option: orphan', completed.stdout + completed.stderr)
        self.assertEqual(calls, [])

    def run_task(self, builds, shard=None):
        with tempfile.TemporaryDirectory(prefix='bazel-manual-tests-') as temporary:
            root = Path(temporary)
            for name, build in builds.items():
                package = root / 'rsworkspace/crates' / name
                package.mkdir(parents=True)
                (package / 'Cargo.toml').write_text(
                    f'[package]\nname = "{name}"\nversion = "0.0.1"\n',
                    encoding='utf-8',
                )
                (package / 'BUILD.bazel').write_text(build, encoding='utf-8')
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

    def test_include_ignored_only_does_not_invent_a_fallback_or_block_other_manual_tests(self):
        arguments = json.dumps(['--include-ignored'])
        completed, calls = self.run_task({
            'producer': f'workspace_crate(unit_test_args = {arguments})\n',
            'unrelated': 'workspace_crate(integration_tests = {"fallback": {"tags": ["manual"]}})\n',
        })
        self.assertEqual(completed.returncode, 0, completed.stdout + completed.stderr)
        self.assertEqual(calls, [['test', '-p', 'unrelated', '--all-features', '--test', 'fallback']])

    def test_include_ignored_reaches_every_skipped_filter_in_any_option_order(self):
        filters = ['first_filter', 'terminal_session_pty_tests', '']
        pairs = ['--skip', filters[0], '--skip', filters[1], '--skip', filters[2]]
        cases = [
            ['--include-ignored', *pairs],
            [*pairs[:2], '--include-ignored', *pairs[2:]],
            [*pairs, '--include-ignored'],
        ]
        for arguments in cases:
            with self.subTest(arguments=arguments):
                completed, calls = self.run_task({
                    'example': f'workspace_crate(unit_test_args = {json.dumps(arguments)})\n',
                })
                self.assertEqual(completed.returncode, 0, completed.stdout + completed.stderr)
                self.assertEqual(len(calls), len(filters))
                for call, name in zip(calls, filters):
                    self.assertEqual(call[:6], ['test', '-p', 'example', '--all-features', '--lib', '--'])
                    self.assertEqual(call.count('--'), 1)
                    expected = [name, '--include-ignored']
                    if 'pty' in name:
                        expected.append('--test-threads=1')
                    self.assertCountEqual(call[6:], expected)

    def test_include_ignored_is_scoped_to_its_argument_block(self):
        blocks = [
            ['--skip', 'plain_filter'],
            ['--skip', 'ignored_filter', '--include-ignored'],
            ['--include-ignored'],
            ['--skip', ''],
        ]
        completed, calls = self.run_task({
            'example': '\n'.join(f'workspace_crate(unit_test_args = {json.dumps(arguments)})' for arguments in blocks),
        })
        self.assertEqual(completed.returncode, 0, completed.stdout + completed.stderr)
        self.assertEqual(len(calls), 3)
        for call, name, include_ignored in zip(calls, ['plain_filter', 'ignored_filter', ''], [False, True, False]):
            self.assertEqual(call[:6], ['test', '-p', 'example', '--all-features', '--lib', '--'])
            expected = [name, '--include-ignored'] if include_ignored else [name]
            self.assertCountEqual(call[6:], expected)

    def test_unknown_malformed_and_nonliteral_unit_args_fail_before_cargo(self):
        expressions = {
            'unknown_option': '["--unknown"]',
            'nocapture_with_equals_value': '["--nocapture=true"]',
            'nocapture_with_separate_value': '["--nocapture", "true"]',
            'equals_skip_followed_by_option': '["--skip=--include-ignored"]',
            'equals_skip_followed_by_short_option': '["--skip=-q"]',
            'equals_skip_with_stray_value': '["--skip=kept", "orphan"]',
            'include_with_equals_value': '["--include-ignored=true"]',
            'include_with_separate_value': '["--include-ignored", "true"]',
            'dangling_skip': '["--skip"]',
            'skip_followed_by_include_ignored': '["--skip", "--include-ignored"]',
            'skip_followed_by_skip': '["--skip", "--skip"]',
            'skip_followed_by_unknown_option': '["--skip", "--unknown"]',
            'skip_followed_by_short_option': '["--skip", "-q"]',
            'duplicate_include_ignored': '["--include-ignored", "--include-ignored"]',
            'balanced_unknown_and_dangling_skip': '["--skip", "kept", "orphan", "--skip"]',
            'nonstring_value': '["--skip", 7]',
            'nonstring_extra': '["--skip", "kept", 7]',
            'nonliteral_extra': '["--skip", "kept", EXTRA]',
            'expanded_extra': '["--skip", "kept", *EXTRA]',
            'computed_list': '["--skip", "kept"] + EXTRA',
            'nonliteral_list': 'ARGS',
            'nonlist_value': '7',
        }
        for name, expression in expressions.items():
            with self.subTest(case=name):
                completed, calls = self.run_task({
                    'a_manual': 'workspace_crate(integration_tests = {"fallback": {"tags": ["manual"]}})\n',
                    'z_invalid': f'workspace_crate(unit_test_args = {expression})\n',
                })
                self.assertNotEqual(completed.returncode, 0, completed.stdout + completed.stderr)
                self.assertEqual(calls, [], completed.stdout + completed.stderr)

    SKIPPING = 'workspace_crate(unit_test_args = ["--skip", "slow"])'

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
            'trogonai-harness-wasmtime-host': 'workspace_crate(integration_tests = {"loads": {"tags": ["manual"]}})',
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
