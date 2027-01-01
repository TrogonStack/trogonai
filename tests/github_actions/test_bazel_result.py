"""Exercise the Bazel result continuation against recorded Actions API shapes."""

import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
TASK = ROOT / '.config/mise/tasks/github/workflows/ci-bazel-result/report'
INVALIDATE_TASK = ROOT / '.config/mise/tasks/github/workflows/ci-bazel-result/invalidate'
WORKFLOW = '.github/workflows/ci-bazel.yml'
PREFIX = 'repos/example/project'
HEAD = 'a' * 40
MAIN = 'b' * 40
NEW_MAIN = 'c' * 40
REPO = {'id': 1, 'full_name': 'example/project'}
FORK = {'id': 2, 'full_name': 'contributor/project'}
CHECK_RUNS = f'/commits/{HEAD}/check-runs?check_name=Bazel%20result&filter=all'


def job(name, conclusion, status='completed'):
    return {'name': name, 'status': status, 'conclusion': conclusion}


def fast_jobs(validate='success'):
    return [
        job('Bazel PR validation', validate),
        job('verify', 'skipped'),
        job('coverage', 'skipped'),
        job('fork-coverage', 'skipped'),
        job('cargo', 'skipped'),
        job('sandbox-conformance', 'skipped'),
        job('sandbox-windows', 'skipped'),
        job('dylint / Dylint scope', 'success'),
        job('dylint / relay-scope / RelayRunner', 'success'),
        job('dylint / Dylint', 'success'),
        job('journal-source-proof / Journal source proof', 'success'),
        job('sandbox-ratchets / File size and ignored-test ratchets', 'success'),
        job('sandbox-ratchets / relay-ratchets / RelayRunner', 'success'),
        job('sandbox-ratchets / Substrate worker bindings are current', 'skipped'),
        job('sandbox-ratchets / relay-substrate-bindings', 'skipped'),
    ]


def full_jobs(event='pull_request', fork=False):
    trusted = event != 'pull_request' or not fork
    return [
        job('verify', 'success'),
        job('Bazel PR validation', 'skipped'),
        job('coverage', 'success' if trusted and event != 'merge_group' else 'skipped'),
        job('fork-coverage', 'success' if event == 'pull_request' and fork else 'skipped'),
        job('cargo / Cargo-only component tests', 'success'),
        job('cargo / Release binary tests', 'success'),
        job('dylint / Dylint scope', 'success'),
        job('dylint / relay-scope / RelayRunner', 'success'),
        job('dylint / Dylint', 'success'),
        job('journal-source-proof / Journal source proof', 'success'),
        job('sandbox-conformance / Conformance (docker worker)', 'success'),
        job('sandbox-conformance / Conformance (subprocess worker)', 'success'),
        job('sandbox-windows / Cargo check on Windows', 'success'),
        job('sandbox-ratchets / File size and ignored-test ratchets', 'success'),
        job('sandbox-ratchets / relay-ratchets / RelayRunner', 'success'),
        job('sandbox-ratchets / Substrate worker bindings are current', 'success'),
        job('sandbox-ratchets / relay-substrate-bindings / RelayRunner', 'success'),
    ]


class BazelResultTest(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(prefix='bazel-result-')
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        self.env = {key: value for key, value in os.environ.items() if not key.startswith(('GIT_', 'GITHUB_'))}
        self.env.update(GITHUB_REPOSITORY='example/project', GITHUB_REPOSITORY_ID='1',
                        GITHUB_EVENT_NAME='workflow_run', MISE_PROJECT_ROOT=str(ROOT),
                        GITHUB_EVENT_PATH=str(self.root / 'event.json'),
                        GITHUB_STEP_SUMMARY=str(self.root / 'summary'))
        self.write('bin/gh', '#!' + sys.executable + '\n' + 'fixture_root = ' + repr(str(self.root)) + '\n' + '''import json, pathlib, sys
p = pathlib.Path(fixture_root)
args = sys.argv[1:]
calls = json.loads((p / 'calls.json').read_text()) if (p / 'calls.json').exists() else []
calls.append(args)
(p / 'calls.json').write_text(json.dumps(calls))
endpoint = args[-1]
routes = json.loads((p / 'routes.json').read_text())
route = routes.get(endpoint)
if route is None:
    sys.stderr.write('unexpected fixture endpoint: ' + endpoint)
    sys.exit(1)
if '--method' in args and args[args.index('--method') + 1] in ('POST', 'PATCH'):
    body = sys.stdin.read()
    with (p / 'requests.jsonl').open('a') as log:
        log.write(body.strip() + '\\n')
if isinstance(route, dict) and '$error' in route:
    message = route['$error']
    sys.stderr.write(message if isinstance(message, str) else 'error')
    sys.exit(1)
if isinstance(route, dict) and '$sequence' in route:
    index = sum(call[-1] == endpoint for call in calls) - 1
    route = route['$sequence'][min(index, len(route['$sequence']) - 1)]
if isinstance(route, dict) and route.get('$created'):
    lines = (p / 'requests.jsonl').read_text().splitlines()
    route = {**json.loads(lines[-1]), 'id': 1000 + len(lines) - 1}
if isinstance(route, dict) and 'check_runs' in route and '--method' in args and args[args.index('--method') + 1] == 'GET':
    created = []
    if (p / 'requests.jsonl').exists():
        for index, line in enumerate((p / 'requests.jsonl').read_text().splitlines()):
            if line.strip():
                created.append({**json.loads(line), 'id': 1000 + index})
    route = {'total_count': len(route['check_runs']) + len(created), 'check_runs': route['check_runs'] + created}
sys.stdout.write(json.dumps(route))
''')
        (self.root / 'bin/gh').chmod(0o755)
        self.env['PATH'] = str(self.root / 'bin') + os.pathsep + self.env['PATH']
        self.routes = {}
        self.rows = []

    def write(self, name, value):
        path = self.root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(value if isinstance(value, str) else json.dumps(value))

    def add_run(self, run_id=100, attempt=1, *, event='pull_request', title='Bazel PR validation',
                conclusion='success', jobs=None, head_repository=None, head_branch='change',
                run_number=10, latest_attempt=None, status='completed', row_status=None, row_conclusion=None,
                base_sha=MAIN, base_ref='main', pull_requests=None):
        head_repository = head_repository or REPO
        if pull_requests is None:
            pull_requests = [] if event != 'pull_request' else [{
                'number': 7, 'head': {'ref': head_branch, 'sha': HEAD, 'repo': head_repository},
                'base': {'ref': base_ref, 'sha': base_sha, 'repo': REPO},
            }]
        run = {'id': run_id, 'run_attempt': attempt, 'run_number': run_number, 'workflow_id': 3,
               'path': WORKFLOW, 'name': 'CI Bazel', 'event': event, 'status': status,
               'conclusion': conclusion, 'head_sha': HEAD, 'head_branch': head_branch,
               'display_title': title, 'repository': REPO, 'head_repository': head_repository,
               'pull_requests': pull_requests}
        latest = {**run, 'run_attempt': latest_attempt if latest_attempt is not None else attempt,
                  'status': row_status or status, 'conclusion': row_conclusion if row_conclusion is not None else conclusion}
        self.routes[PREFIX + f'/actions/runs/{run_id}/attempts/{attempt}'] = run
        self.routes[PREFIX + f'/actions/runs/{run_id}'] = latest
        self.routes[PREFIX + f'/actions/runs/{run_id}/attempts/{attempt}/jobs?per_page=100&page=1'] = {
            'total_count': len(jobs or []), 'jobs': jobs or []}
        self.rows.append(latest)
        return run

    def add_attempt(self, run_id, attempt, run_number, *, event='pull_request',
                    title='Bazel PR validation', conclusion='success',
                    head_branch='change', head_repository=None, base_sha=MAIN, base_ref='main'):
        head_repository = head_repository or REPO
        pull_requests = [] if event != 'pull_request' else [{
            'number': 7, 'head': {'ref': head_branch, 'sha': HEAD, 'repo': head_repository},
            'base': {'ref': base_ref, 'sha': base_sha, 'repo': REPO},
        }]
        run = {'id': run_id, 'run_attempt': attempt, 'run_number': run_number, 'workflow_id': 3,
               'path': WORKFLOW, 'name': 'CI Bazel', 'event': event, 'status': 'completed',
               'conclusion': conclusion, 'head_sha': HEAD, 'head_branch': head_branch,
               'display_title': title, 'repository': REPO, 'head_repository': head_repository,
               'pull_requests': pull_requests}
        self.routes[PREFIX + f'/actions/runs/{run_id}/attempts/{attempt}'] = run
        return run

    def scenario(self, *, action='completed', event='pull_request', title='Bazel PR validation',
                 conclusion='success', jobs=None, head_repository=None, head_branch='change',
                 run_number=10, attempt=1, latest_attempt=None, status='completed',
                 row_status=None, row_conclusion=None, run_id=100, event_status=None, event_conclusion=None,
                 base_sha=MAIN, base_ref='main', main_sha=MAIN, pull_requests=None):
        self.routes = {
            PREFIX + '/actions/workflows/ci-bazel.yml': {'id': 3, 'path': WORKFLOW, 'name': 'CI Bazel'},
            PREFIX + '/git/ref/heads/main': {'ref': 'refs/heads/main', 'object': {'type': 'commit', 'sha': main_sha}},
            PREFIX + CHECK_RUNS + '&per_page=100&page=1': {'total_count': 0, 'check_runs': []},
            PREFIX + '/check-runs': {'$created': True},
        }
        self.rows = []
        run = self.add_run(run_id, attempt, event=event, title=title, conclusion=conclusion, jobs=jobs,
                           head_repository=head_repository, head_branch=head_branch, run_number=run_number,
                           latest_attempt=latest_attempt, status=status, row_status=row_status,
                           row_conclusion=row_conclusion, base_sha=base_sha, base_ref=base_ref,
                           pull_requests=pull_requests)
        event_run = {key: run[key] for key in ('id', 'run_attempt', 'run_number', 'workflow_id', 'path',
                                               'event', 'status', 'conclusion', 'head_sha', 'head_branch',
                                               'repository', 'head_repository', 'pull_requests')}
        if event_status is not None:
            event_run['status'] = event_status
        if event_conclusion is not None or event_status is not None:
            event_run['conclusion'] = event_conclusion
        self.write('event.json', {'action': action, 'repository': REPO, 'workflow_run': event_run})
        self.set_rows()

    def set_rows(self, sequence=None):
        endpoint = PREFIX + f'/actions/workflows/3/runs?event={self.rows[0]["event"]}&head_sha={HEAD}&per_page=100&page=1'
        if sequence is None:
            self.routes[endpoint] = {'total_count': len(self.rows), 'workflow_runs': list(self.rows)}
        else:
            self.routes[endpoint] = {'$sequence': [{'total_count': len(rows), 'workflow_runs': rows} for rows in sequence]}

    def set_reports(self, sequence):
        endpoint = PREFIX + CHECK_RUNS + '&per_page=100&page=1'
        self.routes[endpoint] = {'$sequence': [{'total_count': len(rows), 'check_runs': rows} for rows in sequence]}

    def set_external_check_runs(self, rows):
        endpoint = PREFIX + f'/commits/{HEAD}/check-runs?filter=all&per_page=100&page=1'
        self.routes[endpoint] = {'total_count': len(rows), 'check_runs': rows}

    def report_row(self, run_id, attempt, run_number, *, status='completed', conclusion='success', check_id=800):
        return {'id': check_id, 'name': 'Bazel result', 'status': status, 'conclusion': conclusion,
                'head_sha': HEAD, 'external_id': f'bazel-result-{run_id}-{attempt}-{run_number}'}

    def run_task(self, task=TASK):
        self.write('routes.json', self.routes)
        return subprocess.run([str(task)], env=self.env, capture_output=True, text=True)

    def run_invalidate(self):
        env = {**self.env, 'GITHUB_EVENT_NAME': 'push'}
        self.write('routes.json', self.routes)
        return subprocess.run([str(INVALIDATE_TASK)], env=env, capture_output=True, text=True)

    def requests(self):
        path = self.root / 'requests.jsonl'
        if not path.exists():
            return []
        return [json.loads(line) for line in path.read_text().splitlines() if line]

    def posts(self):
        return [call for call in self.calls() if call[-1] == PREFIX + '/check-runs']

    def calls(self):
        path = self.root / 'calls.json'
        return json.loads(path.read_text()) if path.exists() else []

    def assert_check(self, conclusion, summary, run_id=100, attempt=1, posts=1):
        result = self.run_task()
        self.assertEqual(result.returncode, 0, result.stderr)
        body = self.requests()[-1]
        self.assertEqual(body['name'], 'Bazel result')
        self.assertEqual(body['head_sha'], HEAD)
        self.assertEqual(body['status'], 'completed')
        self.assertEqual(body['conclusion'], conclusion)
        self.assertEqual(body['details_url'], f'https://github.com/example/project/actions/runs/{run_id}/attempts/{attempt}')
        self.assertTrue(body['external_id'].startswith(f'bazel-result-{run_id}-{attempt}-'))
        self.assertIn(summary, body['output']['summary'])
        self.assertEqual(len(self.posts()), posts)
        self.assertIn('POST', self.posts()[-1])
        return body

    def assert_pending(self, run_id=100, attempt=1, run_number=10):
        result = self.run_task()
        self.assertEqual(result.returncode, 0, result.stderr)
        body = self.requests()[-1]
        self.assertEqual(body['name'], 'Bazel result')
        self.assertEqual(body['head_sha'], HEAD)
        self.assertEqual(body['status'], 'in_progress')
        self.assertNotIn('conclusion', body)
        self.assertEqual(body['external_id'], f'bazel-result-{run_id}-{attempt}-{run_number}')
        self.assertEqual(body['details_url'], f'https://github.com/example/project/actions/runs/{run_id}/attempts/{attempt}')
        self.assertIn('pending', body['output']['title'])
        self.assertEqual(len(self.posts()), 1)
        return body

    def test_fast_path_success_reports_success(self):
        self.scenario(jobs=fast_jobs())
        self.assert_check('success', 'Bazel jobs: validate=success, dylint=success, '
                                    'journal-source-proof=success, sandbox-ratchets=success')

    def test_continue_on_error_child_failure_passes_a_successful_run(self):
        # ci-sandbox-conformance's subprocess worker has job-level
        # continue-on-error: true, so it reports failure while the called
        # workflow and the run succeed.
        jobs = full_jobs()
        for index, entry in enumerate(jobs):
            if entry['name'] == 'sandbox-conformance / Conformance (subprocess worker)':
                jobs[index] = job(entry['name'], 'failure')
        self.scenario(title='Full Bazel verification', jobs=jobs, conclusion='success')
        self.assert_check('success', 'sandbox-conformance=success')
        # Only a job the trusted workflow declares continue-on-error may fail in
        # a successful run; another child failing still fails the check.
        self.setUp()
        undeclared = full_jobs()
        for index, entry in enumerate(undeclared):
            if entry['name'] == 'sandbox-conformance / Conformance (docker worker)':
                undeclared[index] = job(entry['name'], 'failure')
        self.scenario(title='Full Bazel verification', jobs=undeclared, conclusion='success')
        self.assert_check('failure', 'sandbox-conformance=failure')
        # The same declared failure in a failed run still fails.
        self.setUp()
        self.scenario(title='Full Bazel verification', jobs=jobs, conclusion='failure')
        self.assert_check('failure', 'sandbox-conformance=failure')

    def test_cancelled_run_never_reports_success(self):
        # Recorded shape of a superseded fast-path run: the validation job and
        # the called workflows end cancelled, the rest skipped.
        jobs = [job('Bazel PR validation', 'cancelled'), job('verify', 'skipped'),
                job('coverage', 'skipped'), job('fork-coverage', 'skipped'), job('cargo', 'skipped'),
                job('sandbox-conformance', 'skipped'), job('sandbox-windows', 'skipped'),
                job('dylint / Dylint scope', 'cancelled'), job('dylint / relay-scope / RelayRunner', 'cancelled'),
                job('dylint / Dylint', 'cancelled'),
                job('journal-source-proof / Journal source proof', 'cancelled'),
                job('sandbox-ratchets / File size and ignored-test ratchets', 'cancelled'),
                job('sandbox-ratchets / relay-ratchets / RelayRunner', 'cancelled'),
                job('sandbox-ratchets / Substrate worker bindings are current', 'skipped'),
                job('sandbox-ratchets / relay-substrate-bindings', 'skipped')]
        self.scenario(jobs=jobs, conclusion='cancelled')
        self.assert_check('failure', 'validate=cancelled')
        # The run conclusion alone fails the check, even if every job were listed
        # as succeeded.
        self.setUp()
        self.scenario(jobs=fast_jobs(), conclusion='cancelled')
        self.assert_check('failure', 'Run conclusion: cancelled')

    def test_fast_path_failed_dylint_reports_failure(self):
        jobs = fast_jobs()
        jobs[9] = job('dylint / Dylint', 'failure')
        self.scenario(jobs=jobs, conclusion='failure')
        self.assert_check('failure', 'dylint=failure')

    def test_full_pull_request_requires_verify_coverage_and_every_suite(self):
        self.scenario(title='Full Bazel verification', jobs=full_jobs())
        self.assert_check('success', 'verify=success, journal-source-proof=success, coverage=success, '
                                    'cargo=success, dylint=success, sandbox-conformance=success, '
                                    'sandbox-windows=success, sandbox-ratchets=success')
        for name, changed, expected in [
            ('verify', 'failure', 'verify=failure'),
            ('coverage', 'skipped', 'coverage=skipped'),
            ('cargo / Release binary tests', 'failure', 'cargo=failure'),
            ('dylint / Dylint', 'cancelled', 'dylint=cancelled'),
            ('sandbox-conformance / Conformance (docker worker)', 'timed_out', 'sandbox-conformance=timed_out'),
            ('sandbox-windows / Cargo check on Windows', 'failure', 'sandbox-windows=failure'),
            ('sandbox-ratchets / File size and ignored-test ratchets', 'failure', 'sandbox-ratchets=failure'),
            ('journal-source-proof / Journal source proof', 'failure', 'journal-source-proof=failure'),
        ]:
            self.setUp()
            jobs = full_jobs()
            for index, entry in enumerate(jobs):
                if entry['name'] == name:
                    jobs[index] = job(name, changed)
            self.scenario(title='Full Bazel verification', jobs=jobs, conclusion='failure')
            self.assert_check('failure', expected)
        self.setUp()

    def test_full_fork_pull_request_gates_on_fork_coverage(self):
        self.scenario(title='Full Bazel verification', jobs=full_jobs(fork=True), head_repository=FORK)
        self.assert_check('success', 'fork-coverage=success')
        self.setUp()
        jobs = full_jobs(fork=True)
        for index, entry in enumerate(jobs):
            if entry['name'] == 'fork-coverage':
                jobs[index] = job('fork-coverage', 'failure')
        self.scenario(title='Full Bazel verification', jobs=jobs, head_repository=FORK, conclusion='failure')
        self.assert_check('failure', 'fork-coverage=failure')

    def test_cancelled_full_pull_request_reports_failure(self):
        # Recorded shape of run 50670022561 from #3856.
        jobs = [job('Bazel PR validation', 'skipped'), job('verify', 'cancelled'),
                job('coverage', 'cancelled'), job('fork-coverage', 'cancelled'),
                job('cargo / Cargo-only component tests', 'cancelled'),
                job('cargo / Release binary tests', 'cancelled'),
                job('dylint / Dylint scope', 'cancelled'), job('dylint / Dylint', 'cancelled'),
                job('journal-source-proof / Journal source proof', 'cancelled'),
                job('sandbox-conformance / Conformance (docker worker)', 'cancelled'),
                job('sandbox-windows / Cargo check on Windows', 'cancelled'),
                job('sandbox-ratchets / File size and ignored-test ratchets', 'cancelled'),
                job('sandbox-ratchets / Substrate worker bindings are current', 'cancelled')]
        self.scenario(title='Full Bazel verification', jobs=jobs, conclusion='cancelled')
        self.assert_check('failure', 'verify=cancelled')

    def test_push_reports_verify_proof_and_coverage(self):
        jobs = [job('verify', 'success'), job('Bazel PR validation', 'skipped'), job('coverage', 'success'),
                job('fork-coverage', 'skipped'), job('cargo', 'skipped'), job('dylint', 'skipped'),
                job('sandbox-conformance', 'skipped'), job('sandbox-windows', 'skipped'),
                job('sandbox-ratchets', 'skipped'),
                job('journal-source-proof / Journal source proof', 'success')]
        self.scenario(event='push', title='Full Bazel verification', head_branch='main', jobs=jobs)
        self.assert_check('success', 'Bazel jobs: verify=success, journal-source-proof=success, coverage=success')
        self.setUp()
        failed = [job('verify', 'failure'), job('Bazel PR validation', 'skipped'), job('coverage', 'skipped'),
                  job('fork-coverage', 'skipped'), job('cargo', 'skipped'), job('dylint', 'skipped'),
                  job('sandbox-conformance', 'skipped'), job('sandbox-windows', 'skipped'),
                  job('sandbox-ratchets', 'skipped'),
                  job('journal-source-proof / Journal source proof', 'success')]
        self.scenario(event='push', title='Full Bazel verification', head_branch='main', jobs=failed, conclusion='failure')
        self.assert_check('failure', 'verify=failure')

    def test_merge_queue_entry_does_not_gate_on_coverage(self):
        jobs = full_jobs(event='merge_group')
        self.scenario(event='merge_group', title='Full Bazel verification',
                      head_branch='gh-readonly-queue/main/pr-7-0123456789abcdef0123456789abcdef01234567', jobs=jobs)
        body = self.assert_check('success', 'verify=success')
        self.assertNotIn('coverage=', body['output']['summary'])
        self.setUp()
        self.scenario(event='merge_group', title='Full Bazel verification', conclusion='cancelled',
                      head_branch='gh-readonly-queue/main/pr-7-0123456789abcdef0123456789abcdef01234567', jobs=[])
        self.assert_check('failure', 'verify=missing')

    def test_cancelled_run_without_jobs_reports_failure(self):
        # A run cancelled while still queued has no jobs at all (recorded run
        # 50926909206); it verified nothing and must fail the required check.
        self.scenario(title='Full Bazel verification', conclusion='cancelled', jobs=[])
        self.assert_check('failure', 'verify=missing')

    def test_skipped_or_empty_called_workflow_fails_the_check(self):
        jobs = [entry for entry in fast_jobs() if not entry['name'].startswith('dylint / ')]
        jobs.append(job('dylint', 'skipped'))
        self.scenario(jobs=jobs)
        self.assert_check('failure', 'dylint=skipped')
        self.setUp()
        jobs = [entry for entry in fast_jobs() if not entry['name'].startswith('dylint / ')]
        jobs += [job('dylint / Dylint scope', 'skipped'), job('dylint / Dylint', 'skipped')]
        self.scenario(jobs=jobs)
        self.assert_check('failure', 'dylint=skipped')

    def test_skipped_called_workflow_uses_child_check_runs(self):
        # GitHub's jobs API may return only the reusable-workflow wrapper while
        # its child jobs are exposed as check runs on the commit.
        jobs = [entry for entry in fast_jobs()
                if not entry['name'].startswith('sandbox-ratchets / ')]
        jobs.append(job('sandbox-ratchets', 'skipped'))
        self.scenario(jobs=jobs)
        self.set_external_check_runs([
            {'name': 'sandbox-ratchets / relay-ratchets / RelayRunner',
             'status': 'completed', 'conclusion': 'success'},
            {'name': 'sandbox-ratchets / File size and ignored-test ratchets',
             'status': 'completed', 'conclusion': 'success'},
        ])
        self.assert_check('success', 'sandbox-ratchets=success')

    def test_missing_or_duplicated_job_fails_the_check(self):
        jobs = [entry for entry in fast_jobs() if entry['name'] != 'Bazel PR validation']
        self.scenario(jobs=jobs)
        self.assert_check('failure', 'validate=missing')
        self.setUp()
        jobs = fast_jobs() + [job('Bazel PR validation', 'success')]
        self.scenario(jobs=jobs)
        self.assert_check('failure', 'validate=duplicate')

    def test_requested_run_marks_the_check_pending(self):
        # A queued run posts an in-progress check, so a later run cannot leave
        # an earlier success visible while it waits.
        self.scenario(action='requested', status='queued', conclusion=None, jobs=[])
        self.assert_pending()

    def test_completed_run_replaces_the_pending_check(self):
        self.scenario(jobs=fast_jobs())
        self.set_reports([[self.report_row(100, 1, 10, status='in_progress', conclusion=None)]])
        self.assert_check('success', 'validate=success')

    def test_same_sha_escalation_turns_a_success_pending(self):
        # A fast-path success is on the commit; adding ci:full requests a full
        # run for the same commit, which must make the check pending.
        self.scenario(action='requested', run_id=101, run_number=11, title='Full Bazel verification',
                      status='in_progress', conclusion=None, jobs=[])
        self.add_attempt(100, 1, 10)
        self.set_reports([[self.report_row(100, 1, 10, conclusion='success')]])
        self.assert_pending(run_id=101, attempt=1, run_number=11)

    def test_completed_report_skips_when_a_newer_report_is_already_effective(self):
        # The runs list lags behind a newer run's completed report; the report
        # itself proves the newer run, so the older report does nothing.
        self.scenario(jobs=fast_jobs(validate='failure'), conclusion='failure')
        self.add_run(101, 1, title='Full Bazel verification', jobs=full_jobs(), run_number=11, conclusion='success')
        self.set_rows([self.rows[:1]])
        self.set_reports([[self.report_row(101, 1, 11, conclusion='success')]])
        result = self.run_task()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.requests(), [])

    def test_newer_completed_run_reports_instead(self):
        # A superseded run's report adopts the newer completed run for the
        # commit, so a delayed reporter never leaves the older result behind.
        self.scenario(jobs=fast_jobs(validate='cancelled'), conclusion='cancelled')
        self.add_run(101, 1, title='Full Bazel verification', jobs=full_jobs(), run_number=11,
                     conclusion='success')
        self.set_rows()
        self.assert_check('success', 'verify=success', run_id=101, attempt=1)

    def test_newer_in_progress_run_marks_pending(self):
        self.scenario(jobs=fast_jobs())
        self.add_run(101, 1, title='Full Bazel verification', jobs=[], run_number=11,
                     status='in_progress', conclusion=None, row_status='in_progress', row_conclusion=None)
        self.set_rows()
        self.assert_pending(run_id=101, attempt=1, run_number=11)

    def test_a_newer_run_starting_at_the_post_is_left_pending(self):
        # Race: a newer run starts after the preflight and before the POST. The
        # older success is superseded by the newer run's pending check.
        self.scenario(jobs=fast_jobs())
        self.add_run(101, 1, title='Full Bazel verification', jobs=[], run_number=11,
                     status='in_progress', conclusion=None, row_status='in_progress', row_conclusion=None)
        stale_row, newer_row = self.rows[0], self.rows[1]
        self.set_rows([[stale_row], [stale_row, newer_row]])
        result = self.run_task()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(len(self.posts()), 2)
        self.assertEqual(self.requests()[0]['status'], 'completed')
        self.assertEqual(self.requests()[0]['conclusion'], 'success')
        self.assertEqual(self.requests()[-1]['status'], 'in_progress')
        self.assertEqual(self.requests()[-1]['external_id'], 'bazel-result-101-1-11')

    def test_a_newer_completed_run_arriving_at_the_post_is_reported(self):
        # Race: a newer run completes after the preflight and before the POST;
        # the reporter replaces its stale success with the newer result.
        self.scenario(jobs=fast_jobs())
        failed = full_jobs()
        failed[0] = job('verify', 'failure')
        self.add_run(101, 1, title='Full Bazel verification',
                     jobs=failed, run_number=11, conclusion='failure')
        stale_row, newer_row = self.rows[0], self.rows[1]
        self.set_rows([[stale_row], [stale_row, newer_row]])
        result = self.run_task()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(len(self.posts()), 2)
        self.assertEqual(self.requests()[0]['conclusion'], 'success')
        self.assertEqual(self.requests()[-1]['conclusion'], 'failure')
        self.assertEqual(self.requests()[-1]['details_url'],
                         'https://github.com/example/project/actions/runs/101/attempts/1')

    def test_a_newer_report_arriving_at_the_post_is_reposted(self):
        # Race: a newer report lands between the preflight and the POST; the
        # reporter re-posts the newer run's result so it stays the latest check.
        self.scenario(jobs=fast_jobs())
        failed = full_jobs()
        failed[0] = job('verify', 'failure')
        self.add_run(101, 1, title='Full Bazel verification',
                     jobs=failed, run_number=11, conclusion='failure')
        self.set_rows([self.rows[:1]])
        self.set_reports([[], [self.report_row(101, 1, 11, conclusion='failure')]])
        result = self.run_task()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(len(self.posts()), 2)
        self.assertEqual(self.requests()[0]['conclusion'], 'success')
        self.assertEqual(self.requests()[-1]['conclusion'], 'failure')
        self.assertEqual(self.requests()[-1]['details_url'],
                         'https://github.com/example/project/actions/runs/101/attempts/1')

    def test_ignored_label_run_does_not_replace_the_result(self):
        # An ignored-label run skips every job; it must not report or mark the
        # check pending, and its presence must not make the real run stale.
        self.scenario(jobs=fast_jobs(), title='Bazel event ignored')
        result = self.run_task()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.requests(), [])
        self.assertIn('Not reporting Bazel result', result.stdout)
        self.setUp()
        self.scenario(action='requested', status='queued', conclusion=None, jobs=[], title='Bazel event ignored')
        result = self.run_task()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.requests(), [])
        self.setUp()
        self.scenario(jobs=fast_jobs())
        self.add_run(101, 1, title='Bazel event ignored', jobs=[], run_number=11)
        self.set_rows()
        self.assert_check('success', 'validate=success')

    def test_rerun_reports_the_latest_attempt(self):
        # Attempt 1 failed; the rerun attempt 2 succeeded, so a late report for
        # attempt 1 must report attempt 2 instead of leaving a stale failure.
        self.scenario(attempt=1, jobs=fast_jobs(validate='failure'), conclusion='failure')
        self.add_run(100, 2, jobs=fast_jobs(), run_number=10, latest_attempt=2)
        self.rows = [self.routes[PREFIX + '/actions/runs/100']]
        self.set_rows()
        self.assert_check('success', 'validate=success', run_id=100, attempt=2)
        # A failed rerun must not be hidden by the earlier successful attempt.
        self.setUp()
        self.scenario(attempt=1, jobs=fast_jobs(), conclusion='success')
        self.add_run(100, 2, jobs=fast_jobs(validate='failure'), run_number=10, latest_attempt=2,
                     conclusion='failure')
        self.rows = [self.routes[PREFIX + '/actions/runs/100']]
        self.set_rows()
        self.assert_check('failure', 'validate=failure', run_id=100, attempt=2)

    def test_partial_failed_job_rerun_carries_over_the_other_results(self):
        # Recorded shape of run 50929692025 attempt 3: a "re-run failed jobs"
        # attempt lists every job with its effective result, carried-over jobs
        # keeping their earlier conclusion.
        jobs = fast_jobs()
        jobs[9] = job('dylint / Dylint', 'success')
        self.scenario(attempt=3, jobs=jobs, run_number=10, latest_attempt=3)
        self.assert_check('success', 'dylint=success', run_id=100, attempt=3)
        self.setUp()
        jobs = fast_jobs()
        jobs[0] = job('Bazel PR validation', 'success')
        jobs[9] = job('dylint / Dylint', 'failure')
        self.scenario(attempt=3, jobs=jobs, run_number=10, latest_attempt=3, conclusion='failure')
        self.assert_check('failure', 'dylint=failure', run_id=100, attempt=3)

    def test_in_progress_rerun_turns_a_success_pending(self):
        # GitHub does not send `requested` for a rerun; `in_progress` fires when
        # the new attempt starts.
        self.scenario(action='in_progress', attempt=2, run_number=10, latest_attempt=2,
                      status='in_progress', conclusion=None, jobs=[])
        self.add_attempt(100, 1, 10)
        self.set_reports([[self.report_row(100, 1, 10, conclusion='success')]])
        self.assert_pending(run_id=100, attempt=2, run_number=10)

    def test_in_progress_initial_run_marks_pending(self):
        self.scenario(action='in_progress', status='in_progress', conclusion=None, jobs=[])
        self.assert_pending()

    def test_delayed_requested_handler_does_not_reopen_a_completed_attempt(self):
        # The requested event was delivered late: its API fetch saw the attempt
        # queued, but the run has since completed. The completed state wins.
        self.scenario(action='requested', status='completed', conclusion='success', jobs=fast_jobs(),
                      event_status='queued', event_conclusion=None)
        self.assert_check('success', 'validate=success')

    def test_delayed_requested_handler_keeps_a_completed_report_even_when_apis_lag(self):
        # The event, attempt fetch and runs list all still say queued, but the
        # same attempt already has a completed report next to its earlier
        # in-progress one. The completed report wins; nothing is re-posted.
        self.scenario(action='requested', status='queued', conclusion=None, jobs=[],
                      event_status='queued', event_conclusion=None)
        self.set_reports([[
            self.report_row(100, 1, 10, status='in_progress', conclusion=None, check_id=800),
            self.report_row(100, 1, 10, status='completed', conclusion='success', check_id=900),
        ]])
        result = self.run_task()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.requests(), [])

    def test_report_from_another_branch_on_the_same_commit_is_ignored(self):
        # Two branches can point at the same commit; a newer report from the
        # other branch must not refuse this branch's own reconciliation.
        self.scenario(jobs=fast_jobs())
        self.add_run(101, 1, title='Full Bazel verification', jobs=full_jobs(), run_number=11,
                     conclusion='failure', head_branch='other')
        self.set_rows()
        self.set_reports([[self.report_row(101, 1, 11, conclusion='failure')]])
        self.assert_check('success', 'validate=success', run_id=100, attempt=1)

    def test_a_report_whose_run_is_missing_is_ignored(self):
        self.scenario(jobs=fast_jobs())
        self.set_reports([[self.report_row(101, 1, 11, conclusion='failure')]])
        self.routes[PREFIX + '/actions/runs/101/attempts/1'] = {'$error': 'gh: Not Found (HTTP 404)'}
        self.assert_check('success', 'validate=success')

    def test_a_transient_api_error_on_a_report_refuses_instead_of_dropping_it(self):
        self.scenario(jobs=fast_jobs())
        self.set_reports([[self.report_row(101, 1, 11, conclusion='failure')]])
        self.routes[PREFIX + '/actions/runs/101/attempts/1'] = {'$error': 'gh: Service Unavailable (HTTP 503)'}
        result = self.run_task()
        self.assertEqual(result.returncode, 1)
        self.assertEqual(self.requests(), [])

    def test_successful_pull_request_run_on_an_outdated_base_fails(self):
        self.scenario(jobs=fast_jobs(), base_sha=MAIN, main_sha=NEW_MAIN)
        self.assert_check('failure', f'Stale base: run verified {MAIN}, current main is {NEW_MAIN}')

    def test_fork_pull_request_with_empty_run_pull_requests_fails_on_outdated_base(self):
        self.scenario(jobs=fast_jobs(), head_repository=FORK, base_sha=MAIN, main_sha=NEW_MAIN,
                      pull_requests=[])
        self.add_associated_pulls([self.associated_pull(head_repo=FORK)])
        self.assert_check('failure', f'Stale base: run verified {MAIN}, current main is {NEW_MAIN}')

    def test_fork_pull_request_with_empty_run_pull_requests_passes_on_current_base(self):
        self.scenario(jobs=fast_jobs(), head_repository=FORK, base_sha=MAIN, main_sha=MAIN,
                      pull_requests=[])
        self.add_associated_pulls([self.associated_pull(head_repo=FORK)])
        self.assert_check('success', 'validate=success')

    def add_fallback_pulls(self, rows, owner='contributor', branch='change'):
        endpoint = PREFIX + f'/pulls?state=all&head={owner}:{branch}&per_page=100&page=1'
        self.routes[endpoint] = rows

    def test_fork_pull_request_without_commit_association_uses_branch_lookup(self):
        self.scenario(jobs=fast_jobs(), head_repository=FORK, base_sha=MAIN, main_sha=MAIN,
                      pull_requests=[])
        self.add_associated_pulls([])
        self.add_fallback_pulls([self.associated_pull(head_repo=FORK)])
        self.assert_check('success', 'validate=success')

    def test_fork_pull_request_lookup_keeps_a_slashed_branch_literal(self):
        # Real branches look like fix/..., so the head= query must keep both
        # the owner separator and the branch's slash unescaped.
        self.scenario(jobs=fast_jobs(), head_repository=FORK, head_branch='fix/change',
                      base_sha=MAIN, main_sha=MAIN, pull_requests=[])
        self.add_associated_pulls([])
        self.add_fallback_pulls([self.associated_pull(head_repo=FORK)], branch='fix/change')
        self.assert_check('success', 'validate=success')

    def test_fork_pull_request_found_only_closed_is_not_gated(self):
        # A closed or merged fork pull request no longer gates a merge, so its
        # run reports without the stale-base gate, as for a same-repo one.
        self.scenario(jobs=fast_jobs(), head_repository=FORK, base_sha=MAIN, main_sha=NEW_MAIN,
                      pull_requests=[])
        self.add_associated_pulls([])
        self.add_fallback_pulls([self.associated_pull(head_repo=FORK, state='closed')])
        self.assert_check('success', 'validate=success')

    def test_fork_pull_request_with_no_pull_found_refuses(self):
        # Finding no pull request at all is malformed and fails closed, so a
        # lookup miss can never skip the stale-base gate.
        self.scenario(jobs=fast_jobs(), head_repository=FORK, base_sha=MAIN, main_sha=NEW_MAIN,
                      pull_requests=[])
        self.add_associated_pulls([])
        self.add_fallback_pulls([])
        result = self.run_task()
        self.assertEqual(result.returncode, 1)
        self.assertEqual(self.requests(), [])
        self.assertIn('refused', result.stderr)

    def test_fork_pull_request_fallback_with_two_open_pulls_refuses(self):
        self.scenario(jobs=fast_jobs(), head_repository=FORK, pull_requests=[])
        self.add_associated_pulls([])
        self.add_fallback_pulls([self.associated_pull(number=7, head_repo=FORK),
                                 self.associated_pull(number=8, head_repo=FORK)])
        result = self.run_task()
        self.assertEqual(result.returncode, 1)
        self.assertEqual(self.requests(), [])
        self.assertIn('refused', result.stderr)

    def test_fork_pull_request_fallback_with_head_sha_mismatch_refuses(self):
        self.scenario(jobs=fast_jobs(), head_repository=FORK, pull_requests=[])
        self.add_associated_pulls([])
        self.add_fallback_pulls([self.associated_pull(head='d' * 40, head_repo=FORK)])
        result = self.run_task()
        self.assertEqual(result.returncode, 1)
        self.assertEqual(self.requests(), [])
        self.assertIn('refused', result.stderr)

    def test_pull_request_run_targeting_another_base_branch_is_not_gated(self):
        self.scenario(jobs=fast_jobs(), base_ref='release', base_sha=MAIN, main_sha=NEW_MAIN)
        self.assert_check('success', 'validate=success')

    def test_merge_queue_entry_is_not_gated_by_main(self):
        jobs = full_jobs(event='merge_group')
        self.scenario(event='merge_group', title='Full Bazel verification', main_sha=NEW_MAIN,
                      head_branch='gh-readonly-queue/main/pr-7-0123456789abcdef0123456789abcdef01234567', jobs=jobs)
        self.assert_check('success', 'verify=success')

    def invalidate_routes(self, pulls, main_sha=NEW_MAIN):
        self.routes = {
            PREFIX + '/git/ref/heads/main': {'ref': 'refs/heads/main', 'object': {'type': 'commit', 'sha': main_sha}},
            PREFIX + '/actions/workflows/ci-bazel.yml': {'id': 3, 'path': WORKFLOW, 'name': 'CI Bazel'},
            PREFIX + '/pulls?state=open&per_page=100&page=1': pulls,
            PREFIX + '/check-runs': {'$created': True},
        }
        self.rows = []

    def add_check_runs(self, head, rows):
        endpoint = f'/commits/{head}/check-runs?check_name=Bazel%20result&filter=all&per_page=100&page=1'
        self.routes[PREFIX + endpoint] = {'total_count': len(rows), 'check_runs': rows}

    def open_pull(self, number=7, head=HEAD, state='open', head_repo=REPO, base_sha=NEW_MAIN):
        return {'number': number, 'state': state, 'head': {'sha': head, 'repo': head_repo},
                'base': {'ref': 'main', 'sha': base_sha, 'repo': REPO}}

    def associated_pull(self, number=7, head=HEAD, head_repo=REPO, base_sha=MAIN, state='open'):
        return {'id': 700, 'number': number, 'state': state,
                'head': {'ref': 'change', 'sha': head, 'repo': head_repo},
                'base': {'ref': 'main', 'sha': base_sha, 'repo': REPO}}

    def add_associated_pulls(self, rows, head=HEAD):
        endpoint = PREFIX + f'/commits/{head}/pulls?per_page=100&page=1'
        self.routes[endpoint] = rows

    def test_push_to_main_invalidates_a_stale_green_pull_request_check(self):
        self.invalidate_routes([self.open_pull()])
        self.add_run(100, 1, event='pull_request', base_sha=MAIN, jobs=fast_jobs())
        self.add_check_runs(HEAD, [self.report_row(100, 1, 10)])
        result = self.run_invalidate()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(len(self.posts()), 1)
        body = self.requests()[-1]
        self.assertEqual(body['name'], 'Bazel result')
        self.assertEqual(body['head_sha'], HEAD)
        self.assertEqual(body['status'], 'completed')
        self.assertEqual(body['conclusion'], 'failure')
        self.assertEqual(body['external_id'], 'bazel-result-stale-100-1-10')
        self.assertIn(f'Stale base: run verified {MAIN}, current main is {NEW_MAIN}', body['output']['summary'])
        self.assertIn('Invalidated 1 stale', result.stdout)

    def test_push_to_main_invalidates_a_fork_pull_request_with_empty_run_pull_requests(self):
        self.invalidate_routes([self.open_pull(head_repo=FORK, base_sha=MAIN)])
        self.add_run(100, 1, event='pull_request', base_sha=MAIN, jobs=fast_jobs(),
                     head_repository=FORK, pull_requests=[])
        self.add_check_runs(HEAD, [self.report_row(100, 1, 10)])
        result = self.run_invalidate()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(len(self.posts()), 1)
        self.assertEqual(self.requests()[-1]['conclusion'], 'failure')
        self.assertEqual(self.requests()[-1]['external_id'], 'bazel-result-stale-100-1-10')

    def test_push_to_main_reposts_stale_when_a_green_report_lands_after_the_post(self):
        self.invalidate_routes([self.open_pull()])
        self.add_run(100, 1, event='pull_request', base_sha=MAIN, jobs=fast_jobs())
        endpoint = PREFIX + f'/commits/{HEAD}/check-runs?check_name=Bazel%20result&filter=all&per_page=100&page=1'
        green = self.report_row(100, 1, 10, check_id=800)
        concurrent_green = self.report_row(100, 1, 10, check_id=2000)
        self.routes[endpoint] = {'$sequence': [
            {'total_count': 1, 'check_runs': [green]},
            {'total_count': 2, 'check_runs': [green, concurrent_green]},
            {'total_count': 1, 'check_runs': [green]},
        ]}
        result = self.run_invalidate()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(len(self.posts()), 2)
        self.assertEqual([body['conclusion'] for body in self.requests()], ['failure', 'failure'])
        self.assertIn('Invalidated 2 stale', result.stdout)

    def test_push_to_main_leaves_a_fresh_green_pull_request_check_alone(self):
        self.invalidate_routes([self.open_pull()], main_sha=MAIN)
        self.add_run(100, 1, event='pull_request', base_sha=MAIN, jobs=fast_jobs())
        self.add_check_runs(HEAD, [self.report_row(100, 1, 10)])
        result = self.run_invalidate()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.posts(), [])
        self.assertIn('Invalidated 0 stale', result.stdout)

    def test_push_to_main_skips_pending_or_failed_pull_request_checks(self):
        for status, conclusion in [('in_progress', None), ('completed', 'failure'), ('completed', 'cancelled')]:
            self.setUp()
            self.invalidate_routes([self.open_pull()])
            self.add_run(100, 1, event='pull_request', base_sha=MAIN, jobs=fast_jobs())
            self.add_check_runs(HEAD, [self.report_row(100, 1, 10, status=status, conclusion=conclusion)])
            result = self.run_invalidate()
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(self.posts(), [], status)

    def test_push_to_main_invalidates_only_stale_green_pull_requests(self):
        stale_head = 'd' * 40
        fresh_head = 'e' * 40
        self.invalidate_routes([self.open_pull(7, stale_head), self.open_pull(8, fresh_head)])
        self.add_run(100, 1, event='pull_request', base_sha=MAIN, jobs=fast_jobs())
        self.add_run(101, 1, event='pull_request', base_sha=NEW_MAIN, jobs=fast_jobs(), run_number=11)
        self.routes[PREFIX + '/actions/runs/100/attempts/1']['head_sha'] = stale_head
        self.routes[PREFIX + '/actions/runs/101/attempts/1']['head_sha'] = fresh_head
        self.add_check_runs(stale_head, [self.report_row(100, 1, 10)])
        self.add_check_runs(fresh_head, [self.report_row(101, 1, 11)])
        result = self.run_invalidate()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(len(self.posts()), 1)
        self.assertEqual(self.requests()[-1]['head_sha'], stale_head)

    def test_push_to_main_ignores_pull_requests_without_a_reportable_success(self):
        self.invalidate_routes([self.open_pull()])
        self.add_run(100, 1, event='pull_request', base_sha=MAIN, jobs=fast_jobs())
        for rows in ([], [self.report_row(100, 1, 10, conclusion='success') | {'external_id': 'manual'}]):
            self.setUp()
            self.invalidate_routes([self.open_pull()])
            self.add_run(100, 1, event='pull_request', base_sha=MAIN, jobs=fast_jobs())
            self.add_check_runs(HEAD, rows)
            result = self.run_invalidate()
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(self.posts(), [])

    def test_malformed_inputs_refuse_without_reporting(self):
        for change in ('action', 'repository', 'workflow', 'head'):
            self.setUp()
            self.scenario(jobs=fast_jobs())
            event = json.loads((self.root / 'event.json').read_text())
            if change == 'action':
                event['action'] = 'deleted'
            elif change == 'repository':
                event['repository'] = {'id': 9, 'full_name': 'other/project'}
            elif change == 'workflow':
                self.routes[PREFIX + '/actions/workflows/ci-bazel.yml'] = {'id': 3, 'path': '.github/workflows/other.yml', 'name': 'CI Bazel'}
            else:
                event['workflow_run']['head_sha'] = 'not-a-sha'
            self.write('event.json', event)
            result = self.run_task()
            self.assertEqual(result.returncode, 1, change)
            self.assertEqual(self.requests(), [], change)
            self.assertIn('refused', result.stderr)

    def test_api_failure_refuses_without_reporting(self):
        self.scenario(jobs=fast_jobs())
        self.routes[PREFIX + '/actions/runs/100/attempts/1/jobs?per_page=100&page=1'] = {'$error': True}
        result = self.run_task()
        self.assertEqual(result.returncode, 1)
        self.assertEqual(self.requests(), [])


if __name__ == '__main__':
    unittest.main()
