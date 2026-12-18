"""Gate a pull request on the coverage of the lines it changes.

The whole-workspace comparison against main's stored report cannot gate a pull
request: consecutive main runs report newly missed lines in files no commit
between them touched, so run-to-run noise alone trips any rule about missed
lines growing. The lines a pull request adds or rewrites are its own, so they
are the lines it must cover.

A changed line counts when the Cobertura report lists it as a statement. Lines
the report leaves out (comments, declarations, test modules, files the coverage
build does not compile) are not statements and do not count.
"""

import argparse
import os
from pathlib import Path
import re
import subprocess
import sys
from xml.etree import ElementTree as ET

HUNK = re.compile(r'^@@ -\d+(?:,(\d+))? \+(\d+)(?:,(\d+))? @@')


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
            old, start, new = (int(group) if group else 1 for group in (match.group(1), match.group(2), match.group(3)))
            body = old + new
            if path is not None and new:
                changed.setdefault(path, set()).update(range(start, start + new))
    return changed


def statements(report, source_root, wanted):
    """Map each wanted repository path in a Cobertura report to its per-line hit counts.

    The workspace report is tens of megabytes, so it is streamed and only the
    files in `wanted` are kept. Hits add up when a file appears in more than one
    class, as it does when several test targets measure it.
    """
    prefix = source_root.strip('/') + '/'
    measured = {}
    for _, node in ET.iterparse(report):
        if node.tag != 'class':
            continue
        name = node.get('filename')
        path = name if name.startswith(prefix) else prefix + name
        if path in wanted:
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


def git_diff(base, head, cwd=None):
    """Diff `base` against `head`, or against the working tree when `head` is None."""
    return subprocess.run(
        # header_path decodes only fully escaped names, so the setting is pinned.
        # No external diff or textconv driver runs, so the diff is plain data.
        ['git', '-c', 'core.quotePath=true', 'diff', '--no-color', '--no-ext-diff', '--no-textconv', '--unified=0', '--find-renames',
         base, *([head] if head else []), '--', '*.rs'],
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


def summary(total, uncovered, waived, missed=None, item=lambda path, number: f'`{path}:{number}`'):
    """Describe the result in Markdown. `uncovered` may be a bounded prefix of
    `missed` lines; `item` renders one line, so a caller can escape it."""
    missed = len(uncovered) if missed is None else missed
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
        if waived:
            lines += ['', 'The `rust:coverage-baseline-reset` label waives this gate.']
    return '\n'.join(lines) + '\n'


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
    args = parser.parse_args(argv)

    changed = changed_lines(git_diff(args.base, None if args.working_tree else args.head))
    if args.working_tree:
        changed.update(untracked_lines())
    total, uncovered = evaluate(changed, statements(args.report, args.source_root, changed.keys()))
    text = summary(total, uncovered, args.waive)
    print(text, end='')
    if step_summary := os.environ.get('GITHUB_STEP_SUMMARY'):
        with Path(step_summary).open('a') as handle:
            handle.write(text)
    if os.environ.get('GITHUB_ACTIONS') == 'true':
        level = 'warning' if args.waive else 'error'
        for path, number in uncovered:
            print(f'::{level} file={path},line={number}::No test covers this changed line')
    return 0 if args.waive or not uncovered else 1


if __name__ == '__main__':
    sys.exit(main())
