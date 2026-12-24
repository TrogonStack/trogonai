"""Gate pull requests on their changed lines, not on noise elsewhere in the workspace."""

import json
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


class BlindSpotTest(unittest.TestCase):
    def test_lists_changed_files_the_report_does_not_contain(self):
        changed = {'rsworkspace/a/src/lib.rs': {1}, 'rsworkspace/new/src/lib.rs': {1},
                   'rsworkspace/a/src/windows_serve.rs': {4}, 'rsworkspace/a/tests/it.rs': {1},
                   'rsworkspace/a/src/tests/unit.rs': {1},
                   'rsworkspace/a/benches/b.rs': {1}, 'rsworkspace/a/build.rs': {1}, 'other/x.rs': {1}}
        self.assertEqual(gate.unmeasured(changed, {'rsworkspace/a/src/lib.rs': {1: 0}}, 'rsworkspace'),
                         ['rsworkspace/a/src/tests/unit.rs', 'rsworkspace/a/src/windows_serve.rs', 'rsworkspace/new/src/lib.rs'])

    def test_compares_only_files_in_crates_main_left_alone(self):
        paths = ['rsworkspace/a/src/lib.rs', 'rsworkspace/a/src/edited.rs', 'rsworkspace/b/src/lib.rs', 'rsworkspace/c/src/lib.rs']
        drift = ['rsworkspace/Cargo.lock', 'rsworkspace/b/tests/it.rs']
        self.assertEqual(gate.comparable(paths, drift),
                         {'rsworkspace/a/src/lib.rs', 'rsworkspace/a/src/edited.rs', 'rsworkspace/c/src/lib.rs'})

    def test_maps_old_lines_through_the_edits_around_them(self):
        diff = ('diff --git a/x.rs b/x.rs\n--- a/x.rs\n+++ b/x.rs\n'
                '@@ -0,0 +1,2 @@\n+new\n+new\n'          # two lines inserted at the top
                '@@ -3 +5 @@\n--- old\n++++ new\n'       # line 3 rewritten, bodies that look like headers
                '@@ -6,2 +7,0 @@\n-gone\n-gone\n'        # lines 6 and 7 deleted
                'diff --git a/y.rs b/y.rs\n--- a/y.rs\n+++ /dev/null\n@@ -1 +0,0 @@\n-y\n'
                'diff --git a/z.rs b/z.rs\n--- /dev/null\n+++ b/z.rs\n@@ -0,0 +1 @@\n+z\n')
        moves = gate.moved_lines(diff)
        self.assertEqual(moves.keys(), {'x.rs'})
        self.assertEqual([moves['x.rs'](n) for n in range(1, 10)], [3, 4, None, 6, 7, None, None, 8, 9])

    def test_compares_untouched_lines_of_an_edited_file_at_their_new_numbers(self):
        move = gate.moved_lines('--- a/a.rs\n+++ b/a.rs\n@@ -1 +1,3 @@\n-x\n+x\n+y\n+z\n')
        baseline = {'a.rs': {1: 1, 2: 1, 3: 1}}
        current = {'a.rs': {1: 0, 2: 0, 3: 0, 4: 1, 5: 0}}
        self.assertEqual(gate.coverage_drops(baseline, current, {'a.rs'}, move), [('a.rs', 1)])

    def test_counts_lines_main_covered_that_are_now_uncovered(self):
        baseline = {'a.rs': {1: 2, 2: 1, 3: 0}, 'gone.rs': {1: 1, 2: 1, 3: 1}, 'same.rs': {1: 1}}
        current = {'a.rs': {1: 0, 2: 1, 3: 0}, 'same.rs': {1: 5}}
        self.assertEqual(gate.coverage_drops(baseline, current, {'a.rs', 'gone.rs', 'same.rs'}),
                         [('gone.rs', 3), ('a.rs', 1)])

    def test_fetches_only_main_files_from_the_storage_branch(self):
        with tempfile.TemporaryDirectory() as temporary:
            store = Path(temporary) / 'store'
            git(temporary, 'init', '--quiet', str(store))
            git(store, 'config', 'uploadpack.allowFilter', 'true')
            for name, text in (('data/main/coverage.xml', '<coverage/>'), ('data/main/sources.json', '{}'),
                               ('data/other/coverage.xml', 'other')):
                (store / name).parent.mkdir(parents=True, exist_ok=True)
                (store / name).write_text(text)
            git(store, 'add', '.')
            git(store, '-c', 'user.email=t@example.com', '-c', 'user.name=t', 'commit', '--quiet', '-m', 'store')
            git(store, 'branch', 'reports')
            out = Path(temporary) / 'out'
            out.mkdir()
            report, sources = gate.fetch_baseline(store.as_uri(), 'reports', out)
            self.assertEqual((report.read_text(), sources.read_text()), ('<coverage/>', '{}'))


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

    def run_task(self, report, *extra, base=None):
        path = self.repo / 'rsworkspace/coverage-bazel.xml'
        path.write_text(cobertura(report))
        env = {**os.environ, 'MISE_PROJECT_ROOT': str(ROOT)}
        for name in ('GITHUB_STEP_SUMMARY', 'GITHUB_ACTIONS', 'COVERAGE_WAIVE', 'GITHUB_REPOSITORY'):
            env.pop(name, None)
        return subprocess.run(
            [sys.executable, str(TASK), '--report', str(path), '--source-root', 'rsworkspace',
             '--base', base or self.base, '--head', 'HEAD', *extra],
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
        self.assertIn('Not checked: no repository to fetch the main baseline from.', result.stdout)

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

    def test_warns_about_changed_files_the_report_does_not_contain(self):
        gated = self.repo / 'rsworkspace/crates/a/src/windows_serve.rs'
        gated.write_text('fn serve() {\n    run();\n}\n')
        git(self.repo, 'add', '.')
        git(self.repo, 'commit', '--quiet', '-m', 'platform gated')
        result = self.run_task({'crates/a/src/lib.rs': {2: 1}})
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn('not in the coverage report', result.stdout)
        self.assertIn('- `rsworkspace/crates/a/src/windows_serve.rs`', result.stdout)

    def drop_fixture(self, drift=False, edit=None):
        """Commit main with a tested 40-statement file, then a change that deletes its
        tests; `edit` rewrites the file's text in that same change."""
        big = self.repo / 'rsworkspace/crates/a/src/big.rs'
        body = ''.join(f'fn f{i}() {{}}\n' for i in range(40))
        big.write_text(body)
        (self.repo / 'rsworkspace/crates/a/src/big_tests.rs').write_text('#[test]\nfn t() {}\n')
        git(self.repo, 'add', '.')
        git(self.repo, 'commit', '--quiet', '-m', 'main')
        measured = git(self.repo, 'rev-parse', 'HEAD')
        sources = {'commit': measured, 'sources': {'rsworkspace/crates/a/src/big.rs': {
            'blob': git(self.repo, 'rev-parse', 'HEAD:rsworkspace/crates/a/src/big.rs')}}}
        if drift:
            # main changes the crate after storing its report
            (self.repo / 'rsworkspace/crates/a/src/extra.rs').write_text('fn e() {}\n')
            git(self.repo, 'add', '.')
            git(self.repo, 'commit', '--quiet', '-m', 'later main')
        base = git(self.repo, 'rev-parse', 'HEAD')
        git(self.repo, 'rm', '--quiet', 'rsworkspace/crates/a/src/big_tests.rs')
        if edit:
            big.write_text(edit(body))
            git(self.repo, 'add', '.')
        git(self.repo, 'commit', '--quiet', '-m', 'delete tests')
        report = Path(self.temporary.name) / 'main.xml'
        report.write_text(cobertura({'crates/a/src/big.rs': {n: 1 for n in range(1, 41)}}))
        manifest = Path(self.temporary.name) / 'sources.json'
        manifest.write_text(json.dumps(sources))
        return base, ('--baseline-report', str(report), '--baseline-sources', str(manifest))

    @staticmethod
    def big_report(lost):
        """big.rs with its first `lost` lines uncovered."""
        return {'crates/a/src/big.rs': {n: int(n > lost) for n in range(1, 41)}}

    def test_fails_when_an_unchanged_file_loses_coverage_beyond_noise(self):
        base, baseline = self.drop_fixture()
        result = self.run_task(self.big_report(26), *baseline, base=base)
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn('- `rsworkspace/crates/a/src/big.rs`: 26 lines', result.stdout)
        waived = self.run_task(self.big_report(26), *baseline, '--waive', base=base)
        self.assertEqual(waived.returncode, 0, waived.stdout + waived.stderr)
        self.assertIn('label waives this gate', waived.stdout)

    def test_a_loss_within_run_to_run_noise_passes(self):
        base, baseline = self.drop_fixture()
        result = self.run_task(self.big_report(25), *baseline, base=base)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn('No file lost more than 25 covered lines against main, nor all files more than 50 (at most 25 in one file, 25 in all).', result.stdout)

    def test_fails_when_an_edited_file_loses_coverage_on_lines_the_edit_left_alone(self):
        # The change rewrites f0 and deletes the tests that covered the rest of the file.
        base, baseline = self.drop_fixture(edit=lambda body: body.replace('fn f0() {}', 'fn f0() { changed(); }'))
        result = self.run_task(self.big_report(40), *baseline, base=base)
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn('- `rsworkspace/crates/a/src/big.rs`: 39 lines', result.stdout)

    def test_an_edited_file_is_compared_at_its_lines_new_numbers(self):
        # 30 new lines on top move main's 40 covered lines to 31..70, where they stay covered.
        base, baseline = self.drop_fixture(edit=lambda body: '// new\n' * 30 + body)
        result = self.run_task({'crates/a/src/big.rs': {n: 1 for n in range(31, 71)}}, *baseline, base=base)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn('No file lost more than 25 covered lines', result.stdout)

    def test_an_edited_file_deleted_by_the_change_is_not_compared(self):
        base, baseline = self.drop_fixture(edit=lambda body: '')
        git(self.repo, 'rm', '--quiet', 'rsworkspace/crates/a/src/big.rs')
        git(self.repo, 'commit', '--quiet', '-m', 'delete big.rs')
        result = self.run_task({'crates/a/src/lib.rs': {2: 1}}, *baseline, base=base)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_fails_when_losses_spread_over_files_add_up_beyond_noise(self):
        base, baseline = self.drop_fixture()
        report = Path(baseline[1])
        files = {f'crates/a/src/f{n}.rs': {n: 1 for n in range(1, 21)} for n in range(3)}
        report.write_text(cobertura({'crates/a/src/big.rs': {n: 1 for n in range(1, 41)}, **files}))
        manifest = json.loads(Path(baseline[3]).read_text())
        manifest['sources'].update({f'rsworkspace/{name}': {} for name in files})
        Path(baseline[3]).write_text(json.dumps(manifest))
        # 17 lines lost in each of three files: none beyond 25, 51 in all.
        current = {name: {n: int(n > 17) for n in range(1, 21)} for name in files}
        result = self.run_task({**self.big_report(0), **current}, *baseline, base=base)
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn('51 lines main covered, on lines this change leaves alone, are no longer covered', result.stdout)
        self.assertIn('- `rsworkspace/crates/a/src/f0.rs`: 17 lines', result.stdout)
        result = self.run_task({**self.big_report(0), **current, 'crates/a/src/f2.rs': {n: 1 for n in range(1, 21)}},
                               *baseline, base=base)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn('(at most 17 in one file, 34 in all)', result.stdout)

    def test_a_file_dropped_from_the_report_lost_all_its_coverage(self):
        base, baseline = self.drop_fixture()
        result = self.run_task({'crates/a/src/lib.rs': {2: 1}}, *baseline, base=base)
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn('- `rsworkspace/crates/a/src/big.rs`: 40 lines', result.stdout)

    def test_ignores_crates_main_changed_after_its_report(self):
        base, baseline = self.drop_fixture(drift=True)
        result = self.run_task(self.big_report(40), *baseline, base=base)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn('No file lost more than 25', result.stdout)

    def test_an_unreadable_baseline_skips_the_check(self):
        base, baseline = self.drop_fixture()
        Path(baseline[3]).write_text(json.dumps({'commit': '1' * 40, 'sources': {}}))
        result = self.run_task(self.big_report(40), *baseline, base=base)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn('Not checked: the main baseline could not be read', result.stdout)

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
