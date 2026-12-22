"""Exercise delayed review triggers without dispatching a workflow."""

import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest


TASK = Path(__file__).resolve().parents[2] / '.config/mise/tasks/github/workflows/pullfrog-trigger/dispatch'
HEAD = {'sha': 'a' * 40, 'repo': {'full_name': 'test/project'}}
PR = {'number': 12, 'state': 'open', 'draft': False, 'head': HEAD}


class PullfrogTrigger(unittest.TestCase):
    def dispatch(self, live=PR, reviewed='', status=0):
        with tempfile.TemporaryDirectory() as tmp:
            folder = Path(tmp)
            event = folder / 'event'
            event.write_text(json.dumps({'pull_request': PR}))
            gh = folder / 'gh'
            gh.write_text("""#!/usr/bin/env bash
set -eu
case "$1 $2" in
  "api repos/test/project/pulls/12") echo "$LIVE"; exit "$STATUS" ;;
  "api --paginate") echo "$REVIEWED" ;;
  "workflow run") echo "$*" >> "$RECEIPT" ;;
  *) exit 2 ;;
esac
""")
            gh.chmod(0o700)
            receipt = folder / 'receipt'
            result = subprocess.run([TASK], text=True, capture_output=True, env={
                'PATH': tmp + os.pathsep + os.environ['PATH'],
                'GITHUB_REPOSITORY': 'test/project', 'GITHUB_EVENT_PATH': str(event),
                'PR_NUMBER': '12', 'LIVE': json.dumps(live), 'REVIEWED': reviewed,
                'STATUS': str(status), 'RECEIPT': str(receipt),
            })
            self.assertEqual(result.returncode, status, result.stderr)
            return receipt.read_text() if receipt.exists() else ''

    def test_current_head_gets_full_or_incremental_review(self):
        self.assertIn('Review pull request #12', self.dispatch())
        self.assertIn('"before_sha":"' + 'b' * 40 + '"', self.dispatch(reviewed='b' * 40))

    def test_obsolete_and_duplicate_events_do_not_dispatch(self):
        for change in [{'state': 'closed'}, {'draft': True}, {'head': HEAD | {'sha': 'b' * 40}},
                       {'head': HEAD | {'repo': {'full_name': 'fork/project'}}}]:
            with self.subTest(change=change):
                self.assertEqual(self.dispatch(PR | change), '')
        self.assertEqual(self.dispatch(reviewed=HEAD['sha']), '')

    def test_failed_lookup_does_not_dispatch(self):
        self.assertEqual(self.dispatch(status=1), '')
