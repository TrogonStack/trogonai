"""Gate pull requests on their changed lines, not on noise elsewhere in the workspace."""

import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from xml.sax.saxutils import quoteattr

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / '.config/mise/lib'))

import coverage_changed_lines as gate  # noqa: E402

TASK = ROOT / '.config/mise/tasks/github/workflows/ci-bazel/coverage-changed-lines'
LOCAL_TASK = ROOT / '.config/mise/tasks/rust-coverage-gate'


def cobertura(files):
    classes = ''.join(
        f'<class name={quoteattr(name)} filename={quoteattr(name)}><lines>'
        + ''.join(f'<line number="{number}" hits="{hits}"/>' for number, hits in lines.items())
        + '</lines></class>'
        for name, lines in files.items()
    )
    return f'<coverage><packages><package name="p"><classes>{classes}</classes></package></packages></coverage>'


def git(cwd, *args):
    return subprocess.run(['git', *args], cwd=cwd, check=True, capture_output=True, text=True).stdout.strip()


class ChangedLinesTest(unittest.TestCase):
    def test_reads_added_lines_and_skips_deleted_files(self):
        diff = '\n'.join([
            'diff --git a/rsworkspace/a.rs b/rsworkspace/a.rs',
            '--- a/rsworkspace/a.rs',
            '+++ b/rsworkspace/a.rs',
            '@@ -3 +3 @@',
            '-    old();',
            '+    new();',
            '@@ -10,0 +11,2 @@',
            '+++ x;',
            '+@@ -1 +900 @@',
            '@@ -20,2 +22,0 @@',
            '---- y;',
            '-    gone();',
            'diff --git a/rsworkspace/gone.rs b/rsworkspace/gone.rs',
            '--- a/rsworkspace/gone.rs',
            '+++ /dev/null',
            '@@ -1,2 +0,0 @@',
            '-fn a() {}',
            '-fn b() {}',
        ])
        self.assertEqual(gate.changed_lines(diff), {'rsworkspace/a.rs': {3, 11, 12}})

    def test_decodes_spaced_and_quoted_file_names(self):
        diff = '\n'.join([
            '--- a/rsworkspace/a b.rs\t',
            '+++ b/rsworkspace/a b.rs\t',
            '@@ -0,0 +1 @@',
            '+fn a() {}',
            '--- /dev/null',
            '+++ "b/rsworkspace/caf\\303\\251\\t.rs"',
            '@@ -0,0 +2 @@',
            '+fn b() {}',
        ])
        self.assertEqual(gate.changed_lines(diff),
                         {'rsworkspace/a b.rs': {1}, 'rsworkspace/caf\u00e9\t.rs': {2}})

    def test_counts_only_changed_statements(self):
        changed = {'rsworkspace/a.rs': {1, 2, 3}, 'rsworkspace/unmeasured.rs': {1}, 'README.md': {1}}
        measured = {'rsworkspace/a.rs': {1: 4, 3: 0, 9: 0}, 'rsworkspace/other.rs': {5: 0}}
        self.assertEqual(gate.evaluate(changed, measured), (2, [('rsworkspace/a.rs', 3)]))

    def test_report_paths_resolve_under_the_source_root_either_way(self):
        with tempfile.TemporaryDirectory() as temporary:
            report = Path(temporary) / 'coverage.xml'
            report.write_text(cobertura({'crates/a.rs': {1: 1}, 'rsworkspace/crates/b.rs': {2: 0}, 'crates/c.rs': {3: 0}}))
            wanted = {'rsworkspace/crates/a.rs', 'rsworkspace/crates/b.rs'}
            self.assertEqual(gate.statements(report, 'rsworkspace', wanted),
                             {'rsworkspace/crates/a.rs': {1: 1}, 'rsworkspace/crates/b.rs': {2: 0}})


class TaskTest(unittest.TestCase):
    """Run the task against a real repository, as the workflow does."""

    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.repo = Path(self.temporary.name)
        git(self.repo, 'init', '--quiet')
        git(self.repo, 'config', 'user.email', 'test@example.com')
        git(self.repo, 'config', 'user.name', 'test')
        self.source = self.repo / 'rsworkspace/crates/a/src/lib.rs'
        self.source.parent.mkdir(parents=True)
        self.source.write_text('fn a() {\n    one();\n}\nfn b() {\n    two();\n}\n')
        git(self.repo, 'add', '.')
        git(self.repo, 'commit', '--quiet', '-m', 'base')
        self.base = git(self.repo, 'rev-parse', 'HEAD')

    def tearDown(self):
        self.temporary.cleanup()

    def run_task(self, report, *extra):
        path = self.repo / 'rsworkspace/coverage-bazel.xml'
        path.write_text(cobertura(report))
        env = {**os.environ, 'MISE_PROJECT_ROOT': str(ROOT)}
        for name in ('GITHUB_STEP_SUMMARY', 'GITHUB_ACTIONS', 'COVERAGE_WAIVE'):
            env.pop(name, None)
        return subprocess.run(
            [sys.executable, str(TASK), '--report', str(path), '--source-root', 'rsworkspace',
             '--base', self.base, '--head', 'HEAD', *extra],
            cwd=self.repo, env=env, capture_output=True, text=True,
        )

    def commit(self, text):
        self.source.write_text(text)
        git(self.repo, 'commit', '--quiet', '-am', 'change')

    def test_passes_without_rust_changes_despite_misses_elsewhere(self):
        (self.repo / 'compose.yaml').write_text('services: {}\n')
        git(self.repo, 'add', '.')
        git(self.repo, 'commit', '--quiet', '-m', 'compose only')
        result = self.run_task({'crates/a/src/lib.rs': {2: 0, 5: 0}})
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn('No changed line is a measured statement.', result.stdout)

    def test_passes_when_the_changed_line_is_covered(self):
        self.commit('fn a() {\n    one_renamed();\n}\nfn b() {\n    two();\n}\n')
        result = self.run_task({'crates/a/src/lib.rs': {2: 3, 5: 0}})
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn('1 of 1 changed statements are covered.', result.stdout)

    def test_fails_when_a_changed_line_loses_coverage(self):
        self.commit('fn a() {\n    one_renamed();\n}\nfn b() {\n    two();\n}\n')
        result = self.run_task({'crates/a/src/lib.rs': {2: 0, 5: 1}})
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn('`rsworkspace/crates/a/src/lib.rs:2`', result.stdout)

    def test_fails_when_new_code_has_no_test(self):
        self.commit('fn a() {\n    one();\n}\nfn b() {\n    two();\n}\nfn c() {\n    three();\n}\n')
        result = self.run_task({'crates/a/src/lib.rs': {2: 1, 5: 1, 8: 0}})
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn('`rsworkspace/crates/a/src/lib.rs:8`', result.stdout)

    def test_finds_unusual_file_names_whatever_the_quote_setting(self):
        git(self.repo, 'config', 'core.quotePath', 'false')
        name = 'crates/a/src/caf\u00e9" b.rs'
        (self.repo / 'rsworkspace' / name).write_text('fn d() {\n    four();\n}\n')
        git(self.repo, 'add', '.')
        git(self.repo, 'commit', '--quiet', '-m', 'add')
        result = self.run_task({name: {2: 0}})
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn(f'`rsworkspace/{name}:2`', result.stdout)

    def test_waiver_reports_without_failing(self):
        self.commit('fn a() {\n    one_renamed();\n}\nfn b() {\n    two();\n}\n')
        result = self.run_task({'crates/a/src/lib.rs': {2: 0}}, '--waive')
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn('label waives this gate', result.stdout)


class LocalTaskTest(unittest.TestCase):
    """The local task applies the same rule to the working tree against its merge base with main."""

    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.repo = Path(self.temporary.name)
        git(self.repo, 'init', '--quiet')
        git(self.repo, 'config', 'user.email', 'test@example.com')
        git(self.repo, 'config', 'user.name', 'test')
        self.source = self.repo / 'rsworkspace/crates/a/src/lib.rs'
        self.source.parent.mkdir(parents=True)
        self.source.write_text('fn a() {\n    one();\n}\n')
        git(self.repo, 'add', '.')
        git(self.repo, 'commit', '--quiet', '-m', 'base')
        git(self.repo, 'update-ref', 'refs/remotes/origin/main', 'HEAD')
        git(self.repo, 'checkout', '--quiet', '-b', 'feature')
        self.source.write_text('fn a() {\n    one();\n}\nfn b() {\n    two();\n}\n')
        git(self.repo, 'commit', '--quiet', '-am', 'committed change')

    def tearDown(self):
        self.temporary.cleanup()

    def run_task(self, report):
        (self.repo / 'rsworkspace/coverage.xml').write_text(cobertura(report))
        env = dict(os.environ)
        for name in ('GITHUB_STEP_SUMMARY', 'GITHUB_ACTIONS', 'COVERAGE_WAIVE'):
            env.pop(name, None)
        return subprocess.run([sys.executable, str(LOCAL_TASK)], cwd=self.repo, env=env, capture_output=True, text=True)

    def test_passes_when_changed_lines_are_covered(self):
        result = self.run_task({'crates/a/src/lib.rs': {2: 0, 5: 1}})
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn('1 of 1 changed statements are covered.', result.stdout)

    def test_gates_uncommitted_and_untracked_lines(self):
        self.source.write_text('fn a() {\n    one();\n}\nfn b() {\n    two();\n    three();\n}\n')
        (self.repo / 'rsworkspace/crates/a/src/new.rs').write_text('fn c() {\n    four();\n}\n')
        result = self.run_task({'crates/a/src/lib.rs': {5: 1, 6: 0}, 'crates/a/src/new.rs': {2: 0}})
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn('1 of 3 changed statements are covered.', result.stdout)
        self.assertIn('`rsworkspace/crates/a/src/lib.rs:6`', result.stdout)
        self.assertIn('`rsworkspace/crates/a/src/new.rs:2`', result.stdout)


if __name__ == '__main__':
    unittest.main()
