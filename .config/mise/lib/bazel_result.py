"""Keep the required Bazel result check current for completed CI Bazel runs.

The check lives in its own workflow_run continuation instead of an always() job
in CI Bazel itself. A cancelled run that keeps an always() job waits for a
runner before it completes, and the concurrency group holds every later run
while it waits (#3596, #3856). Without that job a cancelled run completes
without a runner, so the group is released even when the hosted queue is full;
this continuation may wait for a runner, but it is not in that group.

The continuation reconciles the commit's check with the newest CI Bazel run for
it: an in-progress run leaves the check pending, and only its completed result
becomes the check. A report for an older run therefore cannot leave a stale
success behind while a newer run is queued or running.
"""

import json
import os
from pathlib import Path
import re
import subprocess
import sys
import urllib.parse

WORKFLOW = '.github/workflows/ci-bazel.yml'
CHECK_NAME = 'Bazel result'
MAIN_BRANCH = 'main'
MAIN_REF = 'refs/heads/main'
STALE_PREFIX = 'bazel-result-stale-'
FAST_TITLE = 'Bazel PR validation'
FULL_TITLE = 'Full Bazel verification'
# The title the workflow sets on a no-op event: a labeled event for a label it
# ignores, or an opened event whose pull request already carries ci:full (the
# labeled event that follows runs full verification). Such a run skips every
# job and must not replace the result of a run that did work.
IGNORED_TITLE = 'Bazel event ignored'
TITLES = (FAST_TITLE, FULL_TITLE)
EVENTS = ('push', 'pull_request', 'merge_group')
CONCLUSIONS = ('success', 'failure', 'neutral', 'cancelled', 'skipped', 'timed_out',
               'action_required', 'stale', 'startup_failure')
PASSING_CHILD = ('success', 'skipped')
# Jobs whose result `Bazel result` aggregates, and the name each reports in the
# Actions jobs API. A called workflow prefixes its jobs with the caller's job
# id (`cargo / ...`); a call whose `if` skipped it appears as one skipped job
# named after the caller.
PLAIN_JOBS = {
    'verify': 'verify',
    'validate': 'Bazel PR validation',
    'coverage': 'coverage',
    'fork-coverage': 'fork-coverage',
}
CALLED_JOBS = ('journal-source-proof', 'cargo', 'dylint', 'sandbox-conformance',
               'sandbox-windows', 'sandbox-ratchets')
FAILURE_ORDER = ('failure', 'timed_out', 'startup_failure', 'action_required', 'stale',
                 'cancelled', 'skipped', 'neutral', 'incomplete')
ATTEMPTS = 4


def require(condition):
    if not condition:
        raise ValueError('Invalid or stale Bazel result input')


def integer(value):
    require(type(value) is int and 0 < value < 2**53)
    return value


def sha(value):
    require(isinstance(value, str) and re.fullmatch('[0-9a-f]{40}', value) and value != '0' * 40)
    return value


def repository(value):
    require(isinstance(value, dict))
    integer(value['id'])
    require(isinstance(value['full_name'], str) and re.fullmatch(r'[A-Za-z0-9][A-Za-z0-9_.-]*/[A-Za-z0-9][A-Za-z0-9_.-]*', value['full_name']))
    return value['id'], value['full_name'].lower()


def unique_json(data):
    def pairs(items):
        result = {}
        for key, value in items:
            require(key not in result)
            result[key] = value
        return result
    return json.loads(data, object_pairs_hook=pairs)


def report_id(run_id, attempt, run_number):
    return f'bazel-result-{run_id}-{attempt}-{run_number}'


def parse_report_id(value):
    if not isinstance(value, str):
        return None
    match = re.fullmatch(r'bazel-result-(\d+)-(\d+)-(\d+)', value)
    if not match:
        return None
    run_id, attempt, run_number = (int(group) for group in match.groups())
    return run_number, attempt, run_id


class ApiError(ValueError):
    """`gh api` exited non-zero; keeps its stderr to tell a missing resource
    from a transient API or network failure."""

    def __init__(self, detail):
        super().__init__('GitHub API request failed')
        self.detail = detail


class GitHub:
    def __init__(self):
        self.repo = os.environ['GITHUB_REPOSITORY'].lower()
        self.repo_id = integer(int(os.environ['GITHUB_REPOSITORY_ID']))
        require(repository({'id': self.repo_id, 'full_name': self.repo}) == (self.repo_id, self.repo))

    def request(self, endpoint, *, method='GET', body=None, limit=8 * 1024 * 1024):
        require(endpoint.startswith('/') and not endpoint.startswith('//'))
        command = ['gh', 'api', '--hostname', 'github.com', '--method', method]
        if body is not None:
            command += ['--input', '-']
        command += [f'repos/{self.repo}{endpoint}']
        environment = {key: os.environ[key] for key in ('PATH', 'HOME', 'SYSTEMROOT', 'GH_TOKEN') if key in os.environ}
        result = subprocess.run(command, input=None if body is None else json.dumps(body).encode(),
                                env=environment, capture_output=True, timeout=120)
        if result.returncode != 0:
            raise ApiError(result.stderr.decode('utf-8', 'replace'))
        require(len(result.stdout) <= limit)
        return unique_json(result.stdout)

    def pages(self, endpoint, field):
        rows = []
        total = None
        for page in range(1, 12):
            separator = '&' if '?' in endpoint else '?'
            response = self.request(f'{endpoint}{separator}per_page=100&page={page}')
            require(type(response['total_count']) is int and 0 <= response['total_count'] <= 1000)
            if total is None:
                total = response['total_count']
            require(total == response['total_count'])
            values = response[field]
            require(isinstance(values, list) and len(values) <= 100)
            rows.extend(values)
            require(len(rows) <= 1000)
            if len(values) < 100:
                require(len(rows) == total)
                return rows
        raise ValueError('Incomplete GitHub pagination')

    def list_pages(self, endpoint):
        rows = []
        for page in range(1, 12):
            separator = '&' if '?' in endpoint else '?'
            response = self.request(f'{endpoint}{separator}per_page=100&page={page}')
            require(isinstance(response, list) and len(response) <= 100)
            rows.extend(response)
            require(len(rows) <= 1000)
            if len(response) < 100:
                return rows
        raise ValueError('Incomplete GitHub pagination')


def main_sha(github):
    ref = github.request('/git/ref/heads/main')
    require(isinstance(ref, dict) and ref.get('ref') == MAIN_REF)
    target = ref.get('object')
    require(isinstance(target, dict) and target.get('type') == 'commit')
    return sha(target.get('sha'))


def pull_request_base(github, run, associated=None):
    """The pull request and base branch a pull_request run was created for."""
    head_sha = sha(run['head_sha'])
    head_repository = repository(run['head_repository'])
    prs = run.get('pull_requests')
    if prs is None:
        prs = []
    require(isinstance(prs, list))
    if prs:
        require(len(prs) == 1)
        pr = prs[0]
        require(isinstance(pr, dict))
        base = pr.get('base')
        require(isinstance(base, dict))
        ref = base.get('ref')
        require(isinstance(ref, str) and 0 < len(ref) <= 255)
        return {'number': integer(pr['number']), 'base_ref': ref, 'base_sha': sha(base.get('sha'))}
    # workflow_run.pull_requests is empty for forks. Resolve the pull request
    # from the commit association instead of treating the run as fresh.
    if associated is None:
        associated = github.list_pages(f'/commits/{head_sha}/pulls')

    def matching_pulls(rows):
        matching = []
        for pr in rows:
            require(isinstance(pr, dict))
            head, base = pr.get('head'), pr.get('base')
            if not isinstance(head, dict) or not isinstance(base, dict):
                continue
            if head.get('sha') != head_sha:
                continue
            if repository(head['repo']) != head_repository:
                continue
            if repository(base['repo']) != (github.repo_id, github.repo):
                continue
            matching.append(pr)
        return matching

    matching = matching_pulls(associated)
    if not matching and head_repository != (github.repo_id, github.repo):
        # A commit that exists only in a fork is not associated with its pull
        # request by the commit pulls endpoint. Look the pull request up by
        # fork owner and branch instead, keeping the same strict checks. Closed
        # pull requests are included so a closed or merged one takes the same
        # path below, and finding none still fails closed.
        branch = run.get('head_branch')
        require(isinstance(branch, str) and 0 < len(branch) <= 1024)
        owner = head_repository[1].split('/', 1)[0]
        head = urllib.parse.quote(f'{owner}:{branch}', safe=':/')
        matching = matching_pulls(github.list_pages(f'/pulls?state=all&head={head}'))
    open_pulls = [pr for pr in matching if pr.get('state') == 'open']
    if not open_pulls:
        # A closed or merged pull request no longer gates a merge. A missing
        # association for a pull_request run is malformed and fails closed.
        require(bool(matching))
        return None
    require(len(open_pulls) == 1)
    pr = open_pulls[0]
    ref = pr['base'].get('ref')
    require(isinstance(ref, str) and 0 < len(ref) <= 255)
    return {'number': integer(pr['number']), 'base_ref': ref, 'base_sha': sha(pr['base'].get('sha'))}


def needed(event, fast, fork):
    """The jobs `Bazel result` requires for this run, as the in-run result job
    listed them: the fast path gates validation, Dylint, the journal proof and
    the ratchets; a full run also gates verify and the coverage job selected
    for the event, and on a pull request or merge queue entry the full suites."""
    if fast:
        return ('validate', 'dylint', 'journal-source-proof', 'sandbox-ratchets')
    jobs = ['verify', 'journal-source-proof']
    if event != 'merge_group':
        jobs.append('fork-coverage' if event == 'pull_request' and fork else 'coverage')
    if event in ('pull_request', 'merge_group'):
        jobs.extend(['cargo', 'dylint', 'sandbox-conformance', 'sandbox-windows', 'sandbox-ratchets'])
    return tuple(jobs)


def worst(conclusions):
    for conclusion in FAILURE_ORDER:
        if conclusion in conclusions:
            return conclusion
    return 'success'


def workflow_jobs(path):
    """Read job-level `name`, `uses` and `continue-on-error` from a trusted
    workflow file. Only literal values are trusted; anything else is ignored."""
    jobs = {}
    current = None
    inside = False
    for line in path.read_text(encoding='utf-8').splitlines():
        if not line.strip() or line.lstrip().startswith('#'):
            continue
        top = re.match(r'^([A-Za-z0-9_-]+):', line)
        if top:
            inside = top.group(1) == 'jobs'
            current = None
            continue
        if not inside:
            continue
        job = re.match(r'^  ([A-Za-z0-9_-]+):\s*(?:#.*)?$', line)
        if job:
            current = job.group(1)
            jobs[current] = {'name': None, 'uses': None, 'continue_on_error': False}
            continue
        if current is None:
            continue
        prop = re.match(r'^    ([A-Za-z0-9_-]+):\s*(.*?)\s*$', line)
        if not prop:
            continue
        key, value = prop.group(1), re.sub(r'\s+#.*$', '', prop.group(2))
        if key == 'name':
            if value and not value.startswith('${{'):
                if len(value) >= 2 and value[0] == value[-1] and value[0] in ('"', "'"):
                    value = value[1:-1]
                jobs[current]['name'] = value
        elif key == 'uses':
            jobs[current]['uses'] = value
        elif key == 'continue-on-error':
            jobs[current]['continue_on_error'] = value == 'true'
    return jobs


def tolerated_failures(root):
    """API job names of called-workflow jobs declared job-level
    continue-on-error: true in the trusted workflow files. Only those jobs can
    fail without failing the called workflow and the run."""
    bazel = workflow_jobs(root / '.github/workflows/ci-bazel.yml')
    tolerated = set()
    for caller in CALLED_JOBS:
        uses = bazel.get(caller, {}).get('uses')
        require(isinstance(uses, str) and uses.startswith('./.github/workflows/') and uses.endswith('.yml'))
        path = root / uses
        require(path.is_file())
        for job_id, job in workflow_jobs(path).items():
            if job['continue_on_error']:
                name = job['name']
                require(isinstance(name, str) and name != '')
                tolerated.add(f'{caller} / {name}')
    return tolerated


def summarize(name, jobs, run_conclusion, tolerated):
    """Return (passed, detail) for one needed job id from the API job list."""
    if name in PLAIN_JOBS:
        matches = [job for job in jobs if job['name'] == PLAIN_JOBS[name]]
        if len(matches) != 1:
            return False, 'missing' if not matches else 'duplicate'
        conclusion = matches[0]['conclusion']
        return conclusion == 'success', conclusion or 'incomplete'
    require(name in CALLED_JOBS)
    children = [job for job in jobs if job['name'].startswith(name + ' / ')]
    if children:
        conclusions = []
        passed = 'success' in [job['conclusion'] for job in children]
        for job in children:
            conclusion = job['conclusion'] or 'incomplete'
            conclusions.append(conclusion)
            if conclusion in PASSING_CHILD:
                continue
            # A job with job-level continue-on-error: true that fails leaves the
            # called workflow and the run successful, but only when the trusted
            # workflow declares it and the run itself concluded success.
            if run_conclusion == 'success' and job['name'] in tolerated:
                continue
            passed = False
        return passed, 'success' if passed else worst(conclusions)
    calls = [job for job in jobs if job['name'] == name]
    if len(calls) == 1:
        conclusion = calls[0]['conclusion']
        return conclusion == 'success', conclusion or 'incomplete'
    return False, 'missing' if not calls else 'duplicate'


def jobs_of(github, run_id, attempt, head_sha, needed_names):
    jobs = github.pages(f'/actions/runs/{run_id}/attempts/{attempt}/jobs', 'jobs')
    normalized = []
    for job in jobs:
        require(isinstance(job['name'], str) and isinstance(job['status'], str))
        conclusion = job.get('conclusion') if job['status'] == 'completed' else None
        if conclusion not in CONCLUSIONS:
            conclusion = None
        normalized.append({'name': job['name'], 'conclusion': conclusion})

    # GitHub exposes a called workflow in two different ways. The caller's
    # jobs endpoint can contain only a skipped wrapper job while the child jobs
    # appear as check runs attached to the commit. Reconcile those child check
    # runs so a successful reusable workflow is not reported as skipped by the
    # Bazel aggregate check.
    # `sandbox-ratchets` is the called workflow whose child checks are exposed
    # separately from the parent run. Keep the fallback scoped to that known
    # API shape until another workflow demonstrates the same behavior.
    called = {'sandbox-ratchets'} if 'sandbox-ratchets' in needed_names else set()
    missing_children = any(
        any(job['name'] == name and job['conclusion'] == 'skipped' for job in normalized)
        and not any(job['name'].startswith(name + ' / ') for job in normalized)
        for name in called
    )
    if missing_children:
        rows = github.pages(f'/commits/{head_sha}/check-runs?filter=all', 'check_runs')
        for row in rows:
            require(isinstance(row, dict) and isinstance(row.get('name'), str))
            if not any(row['name'].startswith(name + ' / ') for name in called):
                continue
            require(isinstance(row.get('status'), str))
            conclusion = row.get('conclusion') if row['status'] == 'completed' else None
            if conclusion not in CONCLUSIONS:
                conclusion = None
            normalized.append({'name': row['name'], 'conclusion': conclusion})
    return normalized


def evaluate(binding, jobs, tolerated):
    names = needed(binding['event'], binding['fast'], binding['fork'])
    details = [(name, *summarize(name, jobs, binding['conclusion'], tolerated)) for name in names]
    run_ok = binding['conclusion'] == 'success'
    passed = run_ok and all(ok for _, ok, _ in details)
    summary = 'Bazel jobs: ' + ', '.join(f'{name}={detail}' for name, _, detail in details)
    if not run_ok:
        summary = f'Run conclusion: {binding["conclusion"] or "incomplete"}; ' + summary
    return passed, summary


def bind(github):
    """Validate the triggering workflow_run and return its binding, or None
    with the reason when the run is one this workflow does not report."""
    require(os.environ['GITHUB_EVENT_NAME'] == 'workflow_run')
    event = unique_json(Path(os.environ['GITHUB_EVENT_PATH']).read_bytes())
    require(event['action'] in ('requested', 'in_progress', 'completed'))
    require(repository(event['repository']) == (github.repo_id, github.repo))
    event_run = event['workflow_run']
    run_id, attempt = integer(event_run['id']), integer(event_run['run_attempt'])
    workflow = github.request('/actions/workflows/ci-bazel.yml')
    require(workflow['path'] == WORKFLOW and workflow['name'] == 'CI Bazel')
    workflow_id = integer(workflow['id'])
    run = github.request(f'/actions/runs/{run_id}/attempts/{attempt}')
    latest = github.request(f'/actions/runs/{run_id}')
    fields = ('id', 'run_attempt', 'run_number', 'workflow_id', 'path', 'event', 'head_sha', 'head_branch')
    require(all(run[key] == event_run[key] for key in fields))
    require(run['id'] == run_id and run['run_attempt'] == attempt and run['workflow_id'] == workflow_id)
    require(run['path'] == WORKFLOW and run['event'] in EVENTS)
    require(isinstance(run['status'], str))
    require(repository(run['repository']) == (github.repo_id, github.repo))
    require(latest['id'] == run_id and integer(latest['run_attempt']) >= attempt)
    head_repository = repository(run['head_repository'])
    require(repository(latest['head_repository']) == head_repository)
    require(repository(event_run['head_repository']) == head_repository)
    head_sha = sha(run['head_sha'])
    require(isinstance(run['head_branch'], str) and 0 < len(run['head_branch']) <= 1024)
    title = run.get('display_title')
    require(isinstance(title, str))
    if title == IGNORED_TITLE:
        return None, f'run {run_id} was a no-op event and skipped every job'
    require(title in TITLES)
    require(run['event'] == 'pull_request' or title == FULL_TITLE)
    fork = head_repository != (github.repo_id, github.repo)
    require(run['event'] == 'pull_request' or not fork)
    return {'workflow_id': workflow_id, 'run_id': run_id, 'attempt': attempt,
            'run_number': integer(run['run_number']), 'status': run['status'],
            'event': run['event'], 'title': title, 'fast': title == FAST_TITLE, 'fork': fork,
            'head_sha': head_sha, 'head_branch': run['head_branch'],
            'head_repository': head_repository}, None


def load(github, binding, run_id, attempt, run_number):
    """Load a completed attempt of a run for the same commit."""
    run = github.request(f'/actions/runs/{run_id}/attempts/{attempt}')
    require(run['id'] == run_id and run['run_attempt'] == attempt and run['workflow_id'] == binding['workflow_id'])
    require(run['path'] == WORKFLOW and run['event'] == binding['event'] and run['status'] == 'completed')
    require(repository(run['repository']) == (github.repo_id, github.repo))
    require(sha(run['head_sha']) == binding['head_sha'] and run['head_branch'] == binding['head_branch'])
    require(repository(run['head_repository']) == binding['head_repository'])
    require(integer(run['run_number']) == run_number)
    require(run['conclusion'] is None or isinstance(run['conclusion'], str))
    title = run.get('display_title')
    require(title in TITLES)
    require(run['event'] == 'pull_request' or title == FULL_TITLE)
    return {**binding, 'run_id': run_id, 'attempt': attempt, 'run_number': run_number,
            'title': title, 'fast': title == FAST_TITLE, 'conclusion': run['conclusion'],
            'base': pull_request_base(github, run) if run['event'] == 'pull_request' else None,
            'jobs': jobs_of(github, run_id, attempt, binding['head_sha'],
                            needed(binding['event'], binding['fast'], binding['fork']))}


def newest_run(github, binding):
    runs = github.pages(f'/actions/workflows/{binding["workflow_id"]}/runs?event={binding["event"]}&head_sha={binding["head_sha"]}', 'workflow_runs')
    applicable = [row for row in runs
                  if row.get('display_title') in TITLES
                  and repository(row['head_repository']) == binding['head_repository']
                  and row['head_branch'] == binding['head_branch']
                  and row['event'] == binding['event'] and row['head_sha'] == binding['head_sha']]
    if not applicable:
        return None
    row = max(applicable, key=lambda item: (integer(item['run_number']), integer(item['run_attempt'])))
    return {'run_id': integer(row['id']), 'attempt': integer(row['run_attempt']),
            'run_number': integer(row['run_number']), 'status': row['status']}


def reports(github, binding):
    rows = github.pages(f'/commits/{binding["head_sha"]}/check-runs?check_name=Bazel%20result&filter=all', 'check_runs')
    found = []
    for row in rows:
        parsed = parse_report_id(row.get('external_id'))
        if parsed is None:
            continue
        require(isinstance(row['status'], str))
        found.append({'run_number': parsed[0], 'attempt': parsed[1], 'run_id': parsed[2],
                      'id': integer(row['id']), 'status': row['status']})
    return found


def scoped_reports(github, binding, found):
    """Keep reports whose run is in this binding's event and branch scope. Two
    branches can point at the same commit, and a report from the other branch
    must not shadow or refuse this one's reconciliation."""
    kept = []
    for report in found:
        try:
            run = github.request(f'/actions/runs/{report["run_id"]}/attempts/{report["attempt"]}')
        except ApiError as error:
            # Only a report whose run no longer exists is out of scope; any
            # other API or network failure must refuse instead of dropping it.
            if re.search(r'HTTP 404|Not Found', error.detail):
                continue
            raise
        require(run['id'] == report['run_id'] and run['run_attempt'] == report['attempt']
                and run['workflow_id'] == binding['workflow_id'])
        require(run['path'] == WORKFLOW and repository(run['repository']) == (github.repo_id, github.repo))
        if (run['event'] == binding['event'] and sha(run['head_sha']) == binding['head_sha']
                and run['head_branch'] == binding['head_branch']
                and repository(run['head_repository']) == binding['head_repository']):
            kept.append(report)
    return kept


def target_state(github, binding, found):
    """The newest run and attempt for the commit, and whether it is completed.
    On a tie for the same run and attempt the completed state wins, so a
    delayed event handler cannot leave a completed attempt pending."""
    candidates = [{'run_id': binding['run_id'], 'attempt': binding['attempt'],
                   'run_number': binding['run_number'], 'status': binding['status']}]
    row = newest_run(github, binding)
    if row is not None:
        candidates.append(row)
    best = max((item['run_number'], item['attempt']) for item in candidates)
    known = max(found, key=lambda report: (report['run_number'], report['attempt'],
                                             1 if report['status'] == 'completed' else 0,
                                             report['id']), default=None)
    if known is not None and (known['run_number'], known['attempt']) >= best:
        run = github.request(f'/actions/runs/{known["run_id"]}/attempts/{known["attempt"]}')
        require(run['id'] == known['run_id'] and run['run_attempt'] == known['attempt']
                and run['workflow_id'] == binding['workflow_id'])
        require(run['path'] == WORKFLOW and run['event'] == binding['event'])
        require(repository(run['repository']) == (github.repo_id, github.repo))
        require(sha(run['head_sha']) == binding['head_sha'] and run['head_branch'] == binding['head_branch'])
        require(repository(run['head_repository']) == binding['head_repository'])
        require(integer(run['run_number']) == known['run_number'])
        status = 'completed' if run['status'] == 'completed' or known['status'] == 'completed' else run['status']
        candidates.append({'run_id': known['run_id'], 'attempt': known['attempt'],
                           'run_number': known['run_number'], 'status': status})
    return max(candidates, key=lambda item: (item['run_number'], item['attempt'],
                                             1 if item['status'] == 'completed' else 0))


def stale_base(github, loaded):
    """Whether a successful pull request run verified a base main has moved past."""
    if loaded['event'] != 'pull_request' or loaded.get('base') is None:
        return None
    base = loaded['base']
    if base['base_ref'] != MAIN_BRANCH:
        return None
    current = main_sha(github)
    if base['base_sha'] == current:
        return None
    return f'Stale base: run verified {base["base_sha"]}, current main is {current};'


def post(github, binding, target, *, passed=None, summary=None):
    url = f'https://github.com/{github.repo}/actions/runs/{target["run_id"]}/attempts/{target["attempt"]}'
    body = {
        'name': CHECK_NAME,
        'head_sha': binding['head_sha'],
        'external_id': report_id(target['run_id'], target['attempt'], target['run_number']),
        'details_url': url,
    }
    if passed is None:
        body['status'] = 'in_progress'
        body['output'] = {'title': 'Bazel result: pending',
                          'summary': f'Waiting for CI Bazel run {target["run_id"]} attempt {target["attempt"]} to finish.'}
    else:
        conclusion = 'success' if passed else 'failure'
        body['status'] = 'completed'
        body['conclusion'] = conclusion
        body['output'] = {'title': f'Bazel result: {conclusion}', 'summary': summary}
    require(len(json.dumps(body).encode()) <= 64000)
    created = github.request('/check-runs', method='POST', body=body)
    require(created['name'] == CHECK_NAME and created['head_sha'] == binding['head_sha']
            and created['status'] == body['status'] and created['external_id'] == body['external_id'])
    if passed is not None:
        require(created['conclusion'] == body['conclusion'])
    integer(created['id'])
    if os.environ.get('GITHUB_STEP_SUMMARY'):
        title = body['output']['title']
        detail = body['output']['summary']
        with Path(os.environ['GITHUB_STEP_SUMMARY']).open('a') as step_summary:
            step_summary.write(f'## {title}\n\n{detail}\n\n{url}\n')


def matches(report, target):
    return (report['run_number'], report['attempt']) == (target['run_number'], target['attempt'])


def step(github, binding):
    """Reconcile the commit's check with the newest run for it. Returns True when
    the check is left in the state the newest run calls for."""
    found = scoped_reports(github, binding, reports(github, binding))
    target = target_state(github, binding, found)
    latest = max(found, key=lambda report: report['id'], default=None)
    completed = target['status'] == 'completed'
    if latest is not None and matches(latest, target) and (latest['status'] == 'completed') == completed:
        return True
    if completed:
        loaded = load(github, binding, target['run_id'], target['attempt'], target['run_number'])
        passed, summary = evaluate(loaded, loaded['jobs'], tolerated_failures(Path(os.environ['MISE_PROJECT_ROOT'])))
        if passed:
            stale = stale_base(github, loaded)
            if stale is not None:
                passed = False
                summary = f'{stale} {summary}'
        post(github, binding, target, passed=passed, summary=summary)
    else:
        post(github, binding, target)
    # A newer run or report may have appeared while this one was being posted;
    # reconcile again so the newest state is the one left as the check.
    found = scoped_reports(github, binding, reports(github, binding))
    target = target_state(github, binding, found)
    latest = max(found, key=lambda report: report['id'], default=None)
    completed = target['status'] == 'completed'
    return latest is not None and matches(latest, target) and (latest['status'] == 'completed') == completed


def check_run_rows(github, head_sha):
    rows = github.pages(f'/commits/{head_sha}/check-runs?check_name=Bazel%20result&filter=all', 'check_runs')
    normalized = []
    for row in rows:
        require(isinstance(row, dict) and row.get('name') == CHECK_NAME)
        require(isinstance(row.get('status'), str))
        conclusion = row.get('conclusion')
        require(conclusion is None or conclusion in CONCLUSIONS)
        external_id = row.get('external_id')
        require(external_id is None or isinstance(external_id, str))
        normalized.append({'id': integer(row['id']), 'status': row['status'],
                           'conclusion': conclusion, 'external_id': external_id})
    return normalized


def post_stale(github, head_sha, run_id, attempt, run_number, base_sha, current_main):
    url = f'https://github.com/{github.repo}/actions/runs/{run_id}/attempts/{attempt}'
    external_id = f'{STALE_PREFIX}{run_id}-{attempt}-{run_number}'
    body = {
        'name': CHECK_NAME,
        'head_sha': head_sha,
        'external_id': external_id,
        'details_url': url,
        'status': 'completed',
        'conclusion': 'failure',
        'output': {
            'title': 'Bazel result: failure',
            'summary': f'Stale base: run verified {base_sha}, current main is {current_main}; '
                       'update the branch and rerun CI Bazel.',
        },
    }
    require(len(json.dumps(body).encode()) <= 64000)
    created = github.request('/check-runs', method='POST', body=body)
    require(created['name'] == CHECK_NAME and created['head_sha'] == head_sha
            and created['status'] == 'completed' and created['conclusion'] == 'failure'
            and created['external_id'] == external_id)
    integer(created['id'])


def stale_green_report(github, workflow_id, head_sha, row, current_main, associated=None):
    """Return the run behind a green check row when its verified base is stale."""
    if row['status'] != 'completed' or row['conclusion'] != 'success':
        return None
    parsed = parse_report_id(row['external_id'])
    if parsed is None:
        return None
    run_number, attempt, run_id = parsed
    try:
        run = github.request(f'/actions/runs/{run_id}/attempts/{attempt}')
    except ApiError as error:
        if re.search(r'HTTP 404|Not Found', error.detail):
            return None
        raise
    require(integer(run['id']) == run_id and integer(run['run_attempt']) == attempt
            and integer(run['run_number']) == run_number and integer(run['workflow_id']) == workflow_id)
    require(run['path'] == WORKFLOW and run['event'] == 'pull_request')
    require(repository(run['repository']) == (github.repo_id, github.repo))
    require(sha(run['head_sha']) == head_sha)
    require(run.get('display_title') in TITLES)
    base = pull_request_base(github, run, associated)
    if base is None or base['base_ref'] != MAIN_BRANCH or base['base_sha'] == current_main:
        return None
    return {'run_id': run_id, 'attempt': attempt, 'run_number': run_number, 'base_sha': base['base_sha']}


def invalidate(github):
    """Fail open pull requests whose latest green Bazel result predates main."""
    current_main = main_sha(github)
    workflow = github.request('/actions/workflows/ci-bazel.yml')
    require(workflow['path'] == WORKFLOW and workflow['name'] == 'CI Bazel')
    workflow_id = integer(workflow['id'])
    pulls = github.list_pages('/pulls?state=open')
    seen_heads = set()
    invalidated = 0
    for pull in pulls:
        require(isinstance(pull, dict))
        integer(pull['number'])
        require(pull.get('state') == 'open')
        head = pull.get('head')
        require(isinstance(head, dict))
        head_sha = sha(head.get('sha'))
        if head_sha == current_main or head_sha in seen_heads:
            continue
        seen_heads.add(head_sha)
        # A concurrent report can post a newer green check between our read and
        # our stale failure. Re-read after each post and post again until the
        # newest row is no longer a stale green result.
        for attempt in range(ATTEMPTS + 1):
            rows = check_run_rows(github, head_sha)
            latest = max(rows, key=lambda row: row['id'], default=None)
            stale = stale_green_report(github, workflow_id, head_sha, latest, current_main, [pull]) if latest else None
            if stale is None:
                break
            if attempt == ATTEMPTS:
                raise ValueError('newer green Bazel reports kept appearing')
            post_stale(github, head_sha, stale['run_id'], stale['attempt'], stale['run_number'],
                       stale['base_sha'], current_main)
            invalidated += 1
    print(f'Invalidated {invalidated} stale Bazel result check(s).')
    return 0


def report(github):
    binding, skipped = bind(github)
    if binding is None:
        print(f'Not reporting Bazel result: {skipped}')
        return 0
    for _ in range(ATTEMPTS):
        if step(github, binding):
            return 0
    print('Not reporting Bazel result: newer runs kept appearing')
    return 0


def main(command):
    try:
        return {'report': report, 'invalidate': invalidate}[command](GitHub())
    except (KeyError, ValueError, TypeError, AttributeError, IndexError, OSError, UnicodeError, subprocess.SubprocessError, RuntimeError):
        print('Bazel result refused malformed, unavailable, or stale input.', file=sys.stderr)
        return 1
