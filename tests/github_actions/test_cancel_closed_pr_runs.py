"""Run the closed-PR cleanup with a local GitHub CLI stub."""

import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[2]
TASK = ROOT / '.config/mise/tasks/github/workflows/cancel-closed-pr-runs/cancel'
REPO = 'test/project'
HEAD = {'ref': 'topic', 'sha': 'a' * 40, 'repo': {'full_name': REPO}}
PR = {'number': 12, 'head': HEAD, 'state': 'closed',
      'created_at': '2026-01-01T12:00:00Z', 'closed_at': '2026-01-01T13:00:00Z'}
RUN = {'id': 41, 'event': 'pull_request', 'status': 'queued', 'run_attempt': 1,
       'head_repository': HEAD['repo'], 'head_branch': HEAD['ref'], 'head_sha': HEAD['sha'],
       'created_at': '2026-01-01T12:30:00Z', 'pull_requests': [], 'path': '.github/workflows/check.yml'}


class CancelClosedPullRequest(unittest.TestCase):
    def cleanup(self, runs, *, pulls=(PR,), current=None, post_status=0):
        with tempfile.TemporaryDirectory() as tmp:
            folder = Path(tmp)
            event = folder / 'event'
            event.write_text(json.dumps({'pull_request': PR}))
            gh = folder / 'gh'
            gh.write_text("""#!/usr/bin/env bash
set -eu
case " $* " in
  *"/pulls "*) echo "$PULLS" ;;
  *"/actions/runs "*) echo "$RUNS" ;;
  *"/cancel "*) echo "$4"; exit "$POST_STATUS" ;;
  *"/actions/runs/"*) echo "$CURRENT" ;;
  *) exit 2 ;;
esac
""")
            gh.chmod(0o700)
            result = subprocess.run([TASK], text=True, capture_output=True, env={
                'PATH': tmp + os.pathsep + os.environ['PATH'],
                'GITHUB_REPOSITORY': REPO, 'GITHUB_RUN_ID': '42', 'GITHUB_EVENT_PATH': str(event),
                'PULLS': json.dumps(pulls), 'RUNS': json.dumps({'workflow_runs': runs}),
                'CURRENT': json.dumps(current or RUN), 'POST_STATUS': str(post_status),
            })
            self.assertEqual(result.returncode, post_status, result.stderr)
            return result.stdout.splitlines()

    def test_only_original_run_belongs_to_closed_pr_even_when_github_drops_links(self):
        others = [
            {'id': 42}, {'event': 'workflow_dispatch'}, {'event': 'push'}, {'run_attempt': 2},
            {'head_repository': {'full_name': 'other/project'}}, {'head_branch': 'main'},
            {'head_sha': 'b' * 40}, {'pull_requests': [{'number': 13}]}, {'status': 'completed'},
            {'created_at': PR['closed_at']}, {'created_at': '2025-12-01T12:00:00Z'},
            {'path': '.github/workflows/cancel-closed-pr-runs.yml'},
        ]
        self.assertEqual(self.cleanup([RUN] + [RUN | changes for changes in others]),
                         ['repos/test/project/actions/runs/41/cancel'])

    def test_reopened_reclosed_or_reused_branch_is_skipped(self):
        for pulls in ([PR | {'state': 'open'}], [PR | {'closed_at': '2026-01-02T00:00:00Z'}],
                      [PR, PR | {'number': 13}], []):
            with self.subTest(pulls=pulls):
                self.assertEqual(self.cleanup([RUN], pulls=pulls), [])

    def test_delayed_cleanup_cannot_cancel_a_rerun_started_after_listing(self):
        self.assertEqual(self.cleanup([RUN], current=RUN | {'run_attempt': 2}), [])

    def test_api_error_on_still_active_run_is_not_silenced(self):
        self.cleanup([RUN], post_status=1)
