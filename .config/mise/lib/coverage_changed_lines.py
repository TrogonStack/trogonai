"""Gate a pull request on the coverage of the lines it changes.

The whole-workspace comparison against main's stored report cannot gate a pull
request: consecutive main runs report newly missed lines in files no commit
between them touched, so run-to-run noise alone trips any rule about missed
lines growing. The lines a pull request adds or rewrites are its own, so they
are the lines it must cover.

A changed line counts when the Cobertura report lists it as a statement. Lines
the report leaves out (comments, declarations, test modules, files the coverage
build does not compile) are not statements and do not count. Changed files the
report leaves out entirely are listed as a warning, since the gate cannot see
them at all.

Changed lines miss one regression: a pull request that deletes or weakens tests
loses coverage on lines it never touches. Given main's stored report, the gate
also counts, per file, the lines main covered that the pull request's run no
longer covers. Only files whose crate main did not change since its report
are compared, and in a file the pull request edits only the lines it leaves
alone, mapped through the diff to their new numbers: tests deleted from a file
the pull request also edits still count. In crates main left alone,
consecutive main runs lose at most 11 covered lines in one file and 21 in all
(the median is 0), so a file losing more than DROP_LIMIT lines fails, and so do
more than TOTAL_DROP_LIMIT lost in all.
"""

import argparse
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
from xml.etree import ElementTree as ET

# Measured on 93 consecutive main report pairs a day or less apart (December
# 2026): in crates main left alone, the worst file in a pair lost at most 11
# covered lines (p95 4, median 0). Measurements and method:
# https://github.com/TrogonStack/trogonai/issues/3092#issuecomment-7877010396
DROP_LIMIT = 25
# Losses spread thinly over many files pass the per-file limit. Over the same
# 93 pairs, crates main left alone lost at most 21 covered lines in all (p95
# 10). Across every crate the worst total was 64, from one pair that spanned 63
# commits; the gate compares only crates main has not changed since its report,
# which counts that pair as 21. A change that loses more takes the reset label.
TOTAL_DROP_LIMIT = 50
SHOWN_DROPS = 20
# Integration tests, benchmarks, examples and build scripts never reach the
# coverage report, so a change to one is not a blind spot.
NOT_MEASURED_DIRS = frozenset({'tests', 'benches', 'examples'})
HUNK = re.compile(r'^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@')


def header_path(text):
    """Decode a diff header path: git ends a name holding a space with a TAB
    and C-quotes one holding special or non-ASCII characters."""
    text = text.removesuffix('\t')
    if text.startswith('"') and text.endswith('"'):
        text = text[1:-1].encode('latin-1').decode('unicode_escape').encode('latin-1').decode('utf-8')
    return text


def changed_lines(diff):
    """Map each file to the line numbers a zero-context unified diff adds in it."""
    changed = {}
    path = None
    body = 0
    for line in diff.splitlines():
        # Hunk bodies are skipped by count: a source line can look like a
        # `+++ ` header or an `@@` hunk.
        if body:
            body -= 1
        elif line.startswith('+++ '):
            target = header_path(line[4:])
            path = None if target == '/dev/null' else target.removeprefix('b/')
        elif match := HUNK.match(line):
            _, old, start, new = hunk_counts(match)
            body = old + new
            if path is not None and new:
                changed.setdefault(path, set()).update(range(start, start + new))
    return changed


def hunk_counts(match):
    """(old start, old count, new start, new count) of a hunk header; a count git omits is 1."""
    return tuple(int(group) if group is not None else 1 for group in match.groups())


def moved_lines(diff):
    """Map each file a zero-context unified diff edits to a function from its old
    line numbers to its new ones, None for a line the diff deletes or rewrites.

    A file the diff deletes is left out: it has no new lines to compare.
    """
    hunks = {}
    old_path = path = None
    body = 0
    for line in diff.splitlines():
        if body:
            body -= 1
        elif line.startswith('--- '):
            old_path = header_path(line[4:]).removeprefix('a/')
        elif line.startswith('+++ '):
            target = header_path(line[4:])
            path = None if target == '/dev/null' or old_path != target.removeprefix('b/') else old_path
            if path is not None:
                hunks[path] = []
        elif match := HUNK.match(line):
            old_start, old, _, new = hunk_counts(match)
            body = old + new
            if path is not None:
                hunks[path].append((old_start, old, new))
    return {path: mover(edits) for path, edits in hunks.items()}


def mover(hunks):
    def move(number):
        shift = 0
        for start, old, new in hunks:
            # A pure insertion (old == 0) goes after line `start`.
            if number < start + max(old, 1):
                return None if old and number >= start else number + shift
            shift += new - old
        return number + shift
    return move


def statements(report, source_root, wanted=None):
    """Map each wanted repository path in a Cobertura report to its per-line hit counts.

    The workspace report is tens of megabytes, so it is streamed and only the
    files in `wanted` (every file when None) are kept. Hits add up when a file
    appears in more than one class, as it does when several test targets
    measure it.
    """
    prefix = source_root.strip('/') + '/'
    measured = {}
    for _, node in ET.iterparse(report):
        if node.tag != 'class':
            continue
        name = node.get('filename')
        path = name if name.startswith(prefix) else prefix + name
        if wanted is None or path in wanted:
            hits = measured.setdefault(path, {})
            for line in node.iterfind('lines/line'):
                number = int(line.get('number'))
                hits[number] = hits.get(number, 0) + int(line.get('hits'))
        node.clear()
    return measured


def evaluate(changed, measured):
    """Return the changed statement count and the changed statements no test ran."""
    total = 0
    uncovered = []
    for path in sorted(changed):
        hits = measured.get(path, {})
        for number in sorted(changed[path] & hits.keys()):
            total += 1
            if hits[number] == 0:
                uncovered.append((path, number))
    return total, uncovered


def unmeasured(changed, measured, source_root):
    """Changed Rust files under the source root that the report does not contain.

    The coverage build never compiled them (a crate outside Bazel coverage,
    platform-gated code), so the changed-lines rule cannot see them.
    """
    prefix = source_root.strip('/') + '/'
    return sorted(path for path, lines in changed.items()
                  if lines and path.startswith(prefix) and path not in measured and not outside_coverage(path))


def outside_coverage(path):
    """A crate's build script, or a file in its tests, benches or examples
    directory; a `tests` module under `src/` is still measured."""
    parts = path.split('/')[:-1]
    return path.endswith('/build.rs') or bool(NOT_MEASURED_DIRS & set(parts[:parts.index('src')] if 'src' in parts else parts))


def crate_dir(path):
    """The crate directory a source file belongs to: everything before its `src/`."""
    head, separator, _ = path.partition('/src/')
    return head if separator else path.rsplit('/', 1)[0]


def comparable(paths, drift):
    """Files in `paths` whose crate holds no path in `drift`, what main changed
    between its report and the pull request's base: main's own test changes
    there would show up as the pull request's loss."""
    dirty = set()
    for name in drift:
        parts = name.split('/')
        dirty.update('/'.join(parts[:end]) for end in range(1, len(parts)))
    return {path for path in paths if crate_dir(path) not in dirty}


def failing_drops(drops):
    """The per-file drops beyond run-to-run noise."""
    return [row for row in drops or () if row[1] > DROP_LIMIT]


def drops_fail(drops, lost=None):
    """Whether the drops fail the gate: one file beyond DROP_LIMIT, or `lost`
    (every file's loss, when `drops` is a prefix of them) beyond TOTAL_DROP_LIMIT."""
    return bool(failing_drops(drops)) or drop_total(drops, lost) > TOTAL_DROP_LIMIT


def drop_total(drops, lost=None):
    return sum(row[1] for row in drops or ()) if lost is None else lost


def coverage_drops(baseline, current, paths, moves=None):
    """Return (path, lost) for each file in `paths` whose lines main covered went uncovered, most first.

    `moves` maps a file the pull request edits to its line mapping (see
    moved_lines); only the lines it leaves alone are compared, at their new
    numbers. A file missing from the current report lost every line main
    covered in it.
    """
    moves = moves or {}
    drops = []
    for path in paths:
        now = current.get(path, {})
        move = moves.get(path, lambda number: number)
        lost = sum(1 for number, hits in baseline.get(path, {}).items()
                   if hits and (moved := move(number)) is not None and not now.get(moved))
        if lost:
            drops.append((path, lost))
    return sorted(drops, key=lambda row: (-row[1], row[0]))


def git_lines(cwd, *args):
    return subprocess.run(['git', *args], cwd=cwd, check=True, capture_output=True, timeout=120).stdout


def diff_paths(old, new, cwd=None):
    """Paths that differ between two commits, in either direction."""
    names = git_lines(cwd, 'diff', '--no-renames', '--name-only', '-z', old, new)
    return [name.decode('utf-8', 'surrogateescape') for name in names.split(b'\0') if name]


def baseline_drops(baseline_report, manifest, current, base, head, source_root, cwd=None):
    """Compare a measured report with main's stored one; `manifest` is its sources.json."""
    if not isinstance(manifest, dict) or not isinstance(manifest.get('sources'), dict):
        raise ValueError('baseline manifest has no sources')
    commit = manifest.get('commit')
    if not isinstance(commit, str) or not re.fullmatch('[0-9a-f]{40}', commit):
        raise ValueError('baseline manifest has no commit')
    paths = comparable(manifest['sources'], diff_paths(commit, base, cwd))
    edited = paths & set(diff_paths(commit, head, cwd))
    # An edited file is compared on the lines the edit leaves alone, so tests
    # deleted alongside other changes to their file still count. A deleted,
    # renamed or non-Rust file has no such lines and is skipped.
    moves = moved_lines(git_diff(commit, head, cwd=cwd, paths=sorted(edited))) if edited else {}
    paths -= edited - moves.keys()
    return coverage_drops(statements(baseline_report, source_root, paths), current, paths, moves)


def fetch_baseline(repository, storage, directory):
    """Fetch main's report and manifest from the storage branch into `directory`.

    The branch tip holds every branch's reports, over a gigabyte in all, so it
    is fetched without blobs and only the two files are read.
    """
    store = Path(directory) / 'storage'
    for args in (['init', '--quiet', str(store)],
                 ['-C', str(store), 'remote', 'add', 'origin', repository],
                 ['-C', str(store), 'fetch', '--quiet', '--no-tags', '--depth=1', '--filter=blob:none',
                  'origin', f'+refs/heads/{storage}:refs/remotes/origin/storage']):
        subprocess.run(['git', *args], check=True, capture_output=True, timeout=300)
    files = []
    for name in ('coverage.xml', 'sources.json'):
        target = Path(directory) / name
        target.write_bytes(subprocess.run(['git', '-C', str(store), 'show', f'origin/storage:data/main/{name}'],
                                          check=True, capture_output=True, timeout=300).stdout)
        files.append(target)
    return files


def git_diff(base, head, cwd=None, paths=('*.rs',)):
    """Diff the Rust files (or `paths`) of `base` against `head`, or against the working tree when `head` is None."""
    return subprocess.run(
        # header_path decodes only fully escaped names, so the setting is pinned.
        # No external diff or textconv driver runs, so the diff is plain data.
        ['git', '-c', 'core.quotePath=true', 'diff', '--no-color', '--no-ext-diff', '--no-textconv', '--unified=0', '--find-renames',
         base, *([head] if head else []), '--', *paths],
        cwd=cwd, check=True, capture_output=True, text=True, timeout=120,
    ).stdout


def untracked_lines(cwd=None):
    """Map each untracked, unignored Rust file to all of its line numbers: every line is new."""
    root = Path(subprocess.run(['git', 'rev-parse', '--show-toplevel'], cwd=cwd, check=True,
                               capture_output=True, text=True).stdout.strip())
    names = subprocess.run(['git', 'ls-files', '-z', '--others', '--exclude-standard', '--full-name', '--', '*.rs'],
                           cwd=cwd, check=True, capture_output=True, text=True).stdout
    return {name: set(range(1, len((root / name).read_bytes().splitlines()) + 1))
            for name in names.split('\0') if name}


def summary(total, uncovered, waived, missed=None, item=lambda path, number: f'`{path}:{number}`',
            missing=(), drops=None, name=lambda path: f'`{path}`', drop_note=None, lost=None):
    """Describe the result in Markdown. `uncovered` may be a bounded prefix of
    `missed` lines; `item` renders one line and `name` one path, so a caller
    can escape them. `drops` is None when no baseline was compared, and then
    `drop_note` says why. `lost` is the total of every drop when `drops` is a
    bounded prefix of them."""
    missed = len(uncovered) if missed is None else missed
    failing = failing_drops(drops)
    total_lost = drop_total(drops, lost)
    over_total = total_lost > TOTAL_DROP_LIMIT
    lines = ['### Coverage of changed lines', '']
    if not total:
        lines.append('No changed line is a measured statement.')
    else:
        lines.append(f'{total - missed} of {total} changed statements are covered.')
    if missed:
        lines += ['', 'Not covered by any test:', '']
        lines += [f'- {item(path, number)}' for path, number in uncovered]
        if missed > len(uncovered):
            lines.append(f'- and {missed - len(uncovered)} more')
    if missing:
        lines += ['', 'Warning: these changed Rust files are not in the coverage report, so no rule above checked them '
                  '(the coverage build does not compile them, or they hold no statements):', '']
        lines += [f'- {name(path)}' for path in missing]
    lines += ['', '### Coverage lost on unchanged lines', '']
    if drops is None:
        lines.append(drop_note or 'Not checked: no main baseline to compare with.')
    elif failing or over_total:
        lines += [f'{total_lost} lines main covered, on lines this change leaves alone, are no longer covered '
                  f'(more than {DROP_LIMIT} in one file or {TOTAL_DROP_LIMIT} in all fails; '
                  'deleted or weakened tests do this):', '']
        shown = (failing or drops)[:SHOWN_DROPS]
        lines += [f'- {name(path)}: {count} lines' for path, count in shown]
        if rest := total_lost - sum(row[1] for row in shown):
            lines.append(f'- and {rest} lines in other files')
    else:
        worst = f' (at most {drops[0][1]} in one file, {total_lost} in all)' if drops else ''
        lines.append(f'No file lost more than {DROP_LIMIT} covered lines against main, '
                     f'nor all files more than {TOTAL_DROP_LIMIT}{worst}.')
    if waived and (missed or failing or over_total):
        lines += ['', 'The `rust:coverage-baseline-reset` label waives this gate.']
    return '\n'.join(lines) + '\n'


def annotation(text):
    """Escape a workflow command property value."""
    return text.replace('%', '%25').replace('\r', '%0D').replace('\n', '%0A').replace(':', '%3A').replace(',', '%2C')


def main(argv=None):
    # The defaults fit the pull request checkout: GitHub's merge commit, whose
    # first parent is the base branch, so HEAD^1..HEAD is exactly the change.
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--report', default='rsworkspace/coverage-bazel.xml',
                        help='Cobertura report of the measured tree')
    parser.add_argument('--source-root', default='rsworkspace', help='repository directory report paths are relative to')
    parser.add_argument('--base', default='HEAD^1', help='commit the pull request is compared with')
    parser.add_argument('--head', default='HEAD', help='measured commit')
    parser.add_argument('--working-tree', action='store_true',
                        help='measure the working tree instead of --head, uncommitted and untracked files included')
    parser.add_argument('--waive', action='store_true', default=os.environ.get('COVERAGE_WAIVE') == 'true',
                        help='report uncovered changed lines without failing')
    parser.add_argument('--baseline-report', help="main's Cobertura report, to find coverage lost on unchanged lines")
    parser.add_argument('--baseline-sources', help="main's sources.json manifest, which names the commit it measured")
    parser.add_argument('--baseline-storage', help='storage branch to fetch the baseline report and manifest from')
    parser.add_argument('--baseline-repository',
                        default=f'https://github.com/{os.environ["GITHUB_REPOSITORY"]}.git' if os.environ.get('GITHUB_REPOSITORY') else None,
                        help='repository holding --baseline-storage')
    args = parser.parse_args(argv)
    if args.baseline_report and not args.baseline_sources:
        parser.error('--baseline-report needs --baseline-sources')

    changed = changed_lines(git_diff(args.base, None if args.working_tree else args.head))
    if args.working_tree:
        changed.update(untracked_lines())
    if args.working_tree or not (args.baseline_report or args.baseline_storage):
        measured, drops, note = statements(args.report, args.source_root, changed.keys()), None, None
    else:
        measured = statements(args.report, args.source_root)
        drops, note = compare_baseline(args, measured)
    total, uncovered = evaluate(changed, measured)
    missing = unmeasured(changed, measured, args.source_root)
    text = summary(total, uncovered, args.waive, missing=missing, drops=drops, drop_note=note)
    print(text, end='')
    if step_summary := os.environ.get('GITHUB_STEP_SUMMARY'):
        with Path(step_summary).open('a') as handle:
            handle.write(text)
    failing = failing_drops(drops)
    dropped = drops_fail(drops)
    if os.environ.get('GITHUB_ACTIONS') == 'true':
        level = 'warning' if args.waive else 'error'
        for path, number in uncovered:
            print(f'::{level} file={annotation(path)},line={number}::No test covers this changed line')
        for path in missing:
            print(f'::warning file={annotation(path)}::The coverage report does not contain this changed file')
        for path, lost in failing:
            print(f'::{level} file={annotation(path)}::{lost} lines main covered are no longer covered')
        if dropped and not failing:
            print(f'::{level}::{drop_total(drops)} lines main covered are no longer covered, across files')
    return 0 if args.waive or not (uncovered or dropped) else 1


def compare_baseline(args, measured):
    """Return (drops, None), or (None, why) when the baseline cannot be read.

    A missing or unreadable baseline, such as one whose commit this checkout
    lacks, skips this check and says so in the summary rather than failing the
    pull request for a problem outside it.
    """
    if not (args.baseline_report or args.baseline_repository):
        return None, 'Not checked: no repository to fetch the main baseline from.'
    try:
        with tempfile.TemporaryDirectory(prefix='coverage-baseline-') as directory:
            report, sources = args.baseline_report, args.baseline_sources
            if not report:
                report, sources = fetch_baseline(args.baseline_repository, args.baseline_storage, directory)
            manifest = json.loads(Path(sources).read_bytes())
            return baseline_drops(report, manifest, measured, args.base, args.head, args.source_root), None
    except (OSError, ValueError, KeyError, subprocess.SubprocessError, SyntaxError) as error:
        print(f'coverage baseline unavailable: {type(error).__name__}', file=sys.stderr)
        return None, 'Not checked: the main baseline could not be read, or its commit is not in this checkout.'


if __name__ == '__main__':
    sys.exit(main())
