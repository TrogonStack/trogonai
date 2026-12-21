"""Drive the real harness:deny task against fake cargo and cargo-deny binaries."""

import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[2]
TASK = ROOT / '.config/mise/tasks/harness/deny'
CI_TASK = ROOT / '.config/mise/tasks/github/workflows/ci-harness/deny'
CI_ADVISORIES_TASK = ROOT / '.config/mise/tasks/github/workflows/ci-harness/deny-advisories'

GRAPHS = {
    'rsworkspace/Cargo.toml': 'workspace',
    'rsworkspace/fuzz/trogonai-harness-fuzz/Cargo.toml': 'fuzz',
    'rsworkspace/standalone/trogonai-harness-script-sandbox/Cargo.toml': 'sandbox',
    'rsworkspace/crates/harness/trogonai-harness-sdk/tests/fixtures/consumer/Cargo.toml': 'consumer',
}
EXIT_CODES = {'workspace': 17, 'fuzz': 23, 'sandbox': 29, 'consumer': 31}

DISPATCH = r'''
import json
import os
from pathlib import Path
import sys

root = Path(os.environ['HARNESS_DENY_TEST_ROOT'])
tool, *argv = sys.argv[1:]


def record(value):
    with open(os.environ['HARNESS_DENY_TEST_LOG'], 'a', encoding='utf-8') as log:
        log.write(json.dumps(value) + '\n')


def option(name):
    index = argv.index(name) if name in argv else -1
    return argv[index + 1] if 0 <= index < len(argv) - 1 else None


if tool == 'cargo' and argv[:1] == ['metadata']:
    members = json.loads(os.environ['HARNESS_DENY_TEST_MEMBERS'])
    packages = [
        {'id': f'{name} 0.0.1', 'name': name, 'manifest_path': str(root / 'rsworkspace' / path / 'Cargo.toml')}
        for name, path in members.items()
    ]
    # A path dependency that is not a workspace member must not become an exclude.
    packages.append({'id': 'outside 0.0.1', 'name': 'outside', 'manifest_path': str(root / 'elsewhere/Cargo.toml')})
    record({'kind': 'metadata', 'argv': argv})
    print(json.dumps({'workspace_members': [package['id'] for package in packages[:-1]], 'packages': packages}))
    raise SystemExit(0)

if tool == 'cargo-deny':
    manifest = option('--manifest-path')
    relative = str(Path(manifest).relative_to(root)) if manifest and Path(manifest).is_absolute() else manifest
    names = json.loads(os.environ['HARNESS_DENY_TEST_GRAPH_NAMES'])
    name = names.get(relative, 'unknown')
    record({'kind': 'deny', 'graph': name, 'argv': argv, 'cwd': os.getcwd()})
    if name == 'unknown':
        raise SystemExit(97)
    codes = json.loads(os.environ['HARNESS_DENY_TEST_EXIT_CODES'])
    raise SystemExit(codes[name] if name in os.environ['HARNESS_DENY_TEST_FAILURES'].split(',') else 0)

record({'kind': 'unexpected', 'tool': tool, 'argv': argv})
raise SystemExit(97)
'''

MEMBERS = {
    'trogonai-harness-cli': 'crates/harness/trogonai-harness-cli',
    'trogonai-harness-host': 'crates/harness/trogonai-harness-host',
    'trogon-std': 'crates/std/trogon-std',
    'trogon-nats': 'crates/nats/trogon-nats',
    'trogonai-decider': 'crates/decider/trogonai-decider',
}


class HarnessDenyTest(unittest.TestCase):
    def invoke(self, task, *checks, failures=(), members=MEMBERS):
        with tempfile.TemporaryDirectory(prefix='harness-deny-') as temporary:
            temporary = Path(temporary)
            root = temporary / 'repo'
            (root / 'rsworkspace').mkdir(parents=True)
            binary = temporary / 'bin'
            binary.mkdir()
            dispatch = temporary / 'dispatch.py'
            dispatch.write_text(DISPATCH, encoding='utf-8')
            for name in ('cargo', 'cargo-deny', 'mise'):
                shim = binary / name
                shim.write_text(f'#!/bin/sh\nexec "{sys.executable}" "{dispatch}" {name} "$@"\n', encoding='utf-8')
                shim.chmod(0o700)
            log = temporary / 'calls.jsonl'
            environment = {
                'PATH': str(binary) + os.pathsep + os.defpath,
                'HOME': str(temporary),
                'LANG': 'C',
                'MISE_PROJECT_ROOT': str(root),
                'HARNESS_DENY_TEST_ROOT': str(root),
                'HARNESS_DENY_TEST_LOG': str(log),
                'HARNESS_DENY_TEST_MEMBERS': json.dumps(members),
                'HARNESS_DENY_TEST_GRAPHS': ','.join(GRAPHS),
                'HARNESS_DENY_TEST_GRAPH_NAMES': json.dumps(GRAPHS),
                'HARNESS_DENY_TEST_EXIT_CODES': json.dumps(EXIT_CODES),
                'HARNESS_DENY_TEST_FAILURES': ','.join(failures),
            }
            # The CI wrappers exec the dev task by its repository path, so run
            # them from a copy of the real tasks under the fake root.
            tasks = root / '.config/mise/tasks'
            for source in (TASK, CI_TASK, CI_ADVISORIES_TASK):
                target = tasks / source.relative_to(ROOT / '.config/mise/tasks')
                target.parent.mkdir(parents=True, exist_ok=True)
                target.write_bytes(source.read_bytes())
                target.chmod(0o700)
            command = [str(tasks / task.relative_to(ROOT / '.config/mise/tasks')), *checks]
            completed = subprocess.run(
                command, cwd=root, env=environment, stdin=subprocess.DEVNULL,
                capture_output=True, text=True, timeout=30,
            )
            records = [json.loads(line) for line in log.read_text().splitlines()] if log.exists() else []
            return completed, records, root

    def scans(self, records, root):
        self.assertFalse([row for row in records if row['kind'] == 'unexpected'], records)
        scans = [row for row in records if row['kind'] == 'deny']
        self.assertEqual(
            sorted(row['graph'] for row in scans), sorted(GRAPHS.values()),
            'every harness graph is scanned exactly once',
        )
        config = str(root / 'rsworkspace/crates/harness/deny.toml')
        for row in scans:
            argv = row['argv']
            self.assertEqual(argv[argv.index('--config') + 1], config, 'the harness policy is named explicitly')
            self.assertIn('--locked', argv)
            self.assertIn('--all-features', argv)
            self.assertEqual(argv.count('check'), 1)
            self.assertLess(argv.index('--locked'), argv.index('check'), 'global flags precede the subcommand')
        return {row['graph']: row['argv'] for row in scans}

    def test_workspace_graph_excludes_every_non_harness_member(self):
        completed, records, root = self.invoke(TASK)
        self.assertEqual(completed.returncode, 0, completed.stderr)
        argv = self.scans(records, root)['workspace']
        self.assertIn('--workspace', argv)
        excluded = [argv[index + 1] for index, arg in enumerate(argv) if arg == '--exclude']
        self.assertEqual(sorted(excluded), ['trogon-nats', 'trogon-std', 'trogonai-decider'])

    def test_standalone_graphs_are_checked_whole(self):
        completed, records, root = self.invoke(TASK)
        self.assertEqual(completed.returncode, 0, completed.stderr)
        scans = self.scans(records, root)
        for graph in ('fuzz', 'sandbox', 'consumer'):
            self.assertNotIn('--exclude', scans[graph])
            self.assertNotIn('--workspace', scans[graph])

    def test_named_checks_reach_every_graph_and_none_means_every_configured_check(self):
        completed, records, root = self.invoke(TASK, 'bans', 'sources')
        self.assertEqual(completed.returncode, 0, completed.stderr)
        for argv in self.scans(records, root).values():
            self.assertEqual(argv[-2:], ['bans', 'sources'])
        completed, records, root = self.invoke(TASK)
        self.assertEqual(completed.returncode, 0, completed.stderr)
        for argv in self.scans(records, root).values():
            self.assertEqual(argv[-4:], ['advisories', 'bans', 'licenses', 'sources'])

    def test_a_failing_graph_fails_the_task_after_every_graph_ran(self):
        for failing in GRAPHS.values():
            with self.subTest(failing=failing):
                completed, records, root = self.invoke(TASK, failures=(failing,))
                self.scans(records, root)
                self.assertEqual(completed.returncode, EXIT_CODES[failing])

    def test_the_first_failing_graph_sets_the_exit_status(self):
        completed, records, root = self.invoke(TASK, failures=('fuzz', 'sandbox'))
        self.scans(records, root)
        self.assertEqual(completed.returncode, EXIT_CODES['fuzz'])

    def test_a_workspace_without_harness_members_fails_before_scanning(self):
        members = {name: path for name, path in MEMBERS.items() if 'harness' not in path}
        completed, records, _ = self.invoke(TASK, members=members)
        self.assertNotEqual(completed.returncode, 0)
        self.assertFalse([row for row in records if row['kind'] == 'deny'])

    def test_pull_request_step_leaves_advisories_to_the_nightly_step(self):
        completed, records, root = self.invoke(CI_TASK)
        self.assertEqual(completed.returncode, 0, completed.stderr)
        for argv in self.scans(records, root).values():
            checks = {'advisories', 'bans', 'licenses', 'sources'} & set(argv)
            self.assertEqual(checks, {'bans', 'licenses', 'sources'})
        completed, records, root = self.invoke(CI_ADVISORIES_TASK, failures=('workspace',))
        self.assertEqual(completed.returncode, EXIT_CODES['workspace'])
        for argv in self.scans(records, root).values():
            self.assertEqual({'advisories', 'bans', 'licenses', 'sources'} & set(argv), {'advisories'})


if __name__ == '__main__':
    unittest.main()
