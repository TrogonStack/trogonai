import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { test } from 'node:test';
import { spawnSync } from 'node:child_process';
import yaml from 'js-yaml';
import { Lexer, Parser, Evaluator, data } from '@actions/expressions';

const root = fileURLToPath(new URL('../../', import.meta.url));
const workflows = fs.readdirSync(path.join(root, '.github/workflows'))
  .filter((file) => file.endsWith('.yml'))
  .map((file) => yaml.load(fs.readFileSync(path.join(root, '.github/workflows', file), 'utf8')));
const bazel = workflows.find((workflow) => workflow.name === 'CI Bazel');
const continuations = workflows.filter((workflow) => workflow.on.workflow_run?.workflows?.includes(bazel.name));

function evaluate(value, context) {
  if (typeof value !== 'string' || !value.startsWith('${{')) return value;
  const expression = new Parser(new Lexer(value.slice(3, -2)).lex().tokens, Object.keys(context), []).parse();
  const convert = (v) => {
    if (v === null) return new data.Null();
    if (Array.isArray(v)) return new data.Array(...v.map(convert));
    if (typeof v === 'object') return new data.Dictionary(...Object.entries(v).map(([key, val]) => ({ key, value: convert(val) })));
    if (typeof v === 'boolean') return new data.BooleanData(v);
    return new data.StringData(v);
  };
  return new Evaluator(expression, convert(context)).evaluate().coerceString();
}

const supplemental = ['cargo', 'sandbox-conformance', 'sandbox-windows', 'sandbox-ratchets'];

test('Bazel result runs fast validation by default and gates the full suites on request', () => {
  const gate = bazel.jobs.result;
  assert.equal(gate.name, 'Bazel result');
  assert.equal(gate.if, '${{ always() }}');
  assert.ok(bazel.on.pull_request.types.includes('labeled'));
  const fast = gate.steps.find((step) => step.run?.endsWith(':validate-pr'));
  const full = gate.steps.find((step) => step.run?.endsWith('ci-bazel:result'));
  for (const [event, labels, mode] of [
    ['pull_request', [], false], ['pull_request', ['dependencies'], false],
    ['pull_request', ['ci:full'], true], ['push', [], true],
  ]) {
    const context = { github: { event_name: event, event: { pull_request: { labels: labels.map((name) => ({ name })) } } } };
    context.env = { FULL_BAZEL: evaluate(bazel.env.FULL_BAZEL, context) };
    // Nothing chooses a runner in front of the jobs: trusted first attempts go
    // straight to the self-hosted label, and fork pull requests, reruns and
    // runs with SELF_HOSTED_RUNNERS=off stay hosted.
    assert.equal(bazel.jobs['choose-runner'], undefined);
    assert.equal(bazel.jobs.verify.needs, undefined);
    const self = 'sunny-go-trogonstack-linux-x64';
    // Pushes to main ask for the label only the held slot and the pool share,
    // so no pull request can take the held slot.
    const main = 'sunny-go-trogonstack-main';
    for (const [head, attempt, variable, selfHosted] of [
      ['example/project', 1, 'on', true], ['example/project', 1, undefined, true],
      ['example/project', 2, 'on', false], ['example/project', 1, 'off', false],
      ['contributor/project', 1, 'on', false], ['contributor/project', 2, 'off', false],
    ]) {
      const placed = {
        ...context,
        github: { ...context.github, repository: 'example/project', run_attempt: attempt, event: { pull_request: { ...context.github.event.pull_request, head: { repo: { full_name: head } } } } },
        vars: variable === undefined ? {} : { SELF_HOSTED_RUNNERS: variable },
      };
      const expected = (event === 'pull_request' ? selfHosted : attempt === 1 && variable !== 'off') ? (event === 'push' ? main : self) : 'ubuntu-latest';
      assert.equal(evaluate(bazel.jobs.verify['runs-on'], placed), expected);
      // A full run's result job only reads the other jobs' results, so it
      // stays hosted and never holds a cancelled run open for a busy slot.
      assert.equal(evaluate(gate['runs-on'], placed), mode ? 'ubuntu-latest' : expected);
      // The watcher runs only when a pull request's verify was sent to
      // self-hosted. A push to main waits for a slot instead of falling back.
      const watched = evaluate(bazel.jobs['watch-self-hosted-queue'].if, placed);
      assert.equal(watched, String(mode && event === 'pull_request' && expected === self), `${event} ${head} ${attempt} ${variable}`);
    }
    assert.equal(evaluate(bazel.jobs.verify.if, context), String(mode));
    assert.equal(evaluate(fast.if, context), String(!mode));
    assert.equal(evaluate(full.if, context), String(mode));
    assert.equal(evaluate(bazel['run-name'], context), mode ? 'Full Bazel verification' : 'Bazel PR validation');
    for (const id of supplemental) {
      assert.equal(evaluate(bazel.jobs[id].if, context), String(mode && event === 'pull_request'));
      assert.ok(gate.needs.includes(id));
      const called = yaml.load(fs.readFileSync(path.join(root, bazel.jobs[id].uses), 'utf8'));
      assert.ok('workflow_call' in called.on && !('pull_request' in called.on));
      assert.deepEqual(called.on.push.branches, ['main']);
    }
  }
});

test('the queue watcher starts beside verify and requeues through a workflow that outlives it', () => {
  const watcher = bazel.jobs['watch-self-hosted-queue'];
  assert.equal(watcher.needs, undefined);
  assert.equal(watcher['runs-on'], 'ubuntu-latest');
  assert.deepEqual(watcher.permissions, { actions: 'write' });
  const step = watcher.steps.find((item) => item.uses?.startsWith('TrogonStack/github-actions/actions/runs-on-fallback-watch-queue@'));
  assert.equal(step.with['job-name'], 'verify');
  assert.equal(step.with['requeue-workflow'], 'ci-requeue.yml');
  assert.ok(!bazel.jobs.result.needs.includes('watch-self-hosted-queue'));
  const requeue = workflows.find((workflow) => workflow.name === 'CI Requeue');
  assert.deepEqual(requeue.permissions, { actions: 'write' });
  assert.ok(requeue.jobs.rerun.steps.some((item) => item.with?.['workflow-path'] === '.github/workflows/ci-bazel.yml'));
});

test('every trusted runner expression falls back to hosted on reruns and when the variable is off', () => {
  const files = fs.readdirSync(path.join(root, '.github/workflows')).filter((file) => file.endsWith('.yml'));
  let pinned = 0;
  for (const file of files) {
    const text = fs.readFileSync(path.join(root, '.github/workflows', file), 'utf8');
    for (const line of text.split('\n').filter((item) => item.includes('sunny-go-trogonstack-linux-x64') && item.includes('runs-on:'))) {
      pinned += 1;
      assert.match(line, /github\.run_attempt == 1 && vars\.SELF_HOSTED_RUNNERS != 'off'/, `${file}: ${line}`);
      assert.match(line, /\|\| 'ubuntu-latest' \}\}$/, `${file}: ${line}`);
    }
  }
  assert.ok(pinned > 0);
});

test('Dylint runs on every pull request and its result gates the fast path too', () => {
  const gate = bazel.jobs.result;
  const check = gate.steps.find((step) => step.name === 'Check Dylint');
  const full = gate.steps.find((step) => step.run?.endsWith('ci-bazel:result'));
  assert.notEqual(full, check);
  assert.ok(gate.needs.includes('dylint'));
  assert.equal(check.run, full.run);
  assert.equal(check.env.SELECTED, 'true');
  assert.equal(check.env.JOB_RESULTS, '${{ needs.dylint.result }}');
  for (const [event, labels, fullRun] of [
    ['pull_request', [], false], ['pull_request', ['ci:full'], true], ['push', [], true],
  ]) {
    const context = { github: { event_name: event, event: { pull_request: { labels: labels.map((name) => ({ name })) } } } };
    context.env = { FULL_BAZEL: evaluate(bazel.env.FULL_BAZEL, context) };
    assert.equal(evaluate(bazel.jobs.dylint.if, context), String(event === 'pull_request'));
    assert.equal(evaluate(check.if, context), String(!fullRun));
  }
  const called = yaml.load(fs.readFileSync(path.join(root, bazel.jobs.dylint.uses), 'utf8'));
  assert.ok('workflow_call' in called.on && !('pull_request' in called.on));
  // The gate treats a skipped or cancelled Dylint as a failure, never a pass.
  for (const [result, ok] of [['success', true], ['skipped', false], ['cancelled', false], ['failure', false]]) {
    const run = spawnSync('bash', ['-c', 'source .config/mise/lib/ci-result.sh && ci_result "Bazel jobs"'], {
      cwd: root, encoding: 'utf8', env: { ...process.env, SELECTION_RESULT: 'success', SELECTED: 'true', JOB_RESULTS: result },
    });
    assert.equal(run.status === 0, ok, `${result}: ${run.stderr}`);
  }
});

test('a fork above 95% still reaches a baseline comparison and trusted publication', () => {
  const context = {
    github: { event_name: 'pull_request', repository: 'example/project', event: { pull_request: { head: { repo: { full_name: 'contributor/project' } } } } },
    steps: { baseline: { outputs: { ready: 'false' } } },
  };
  context.env = { COVERAGE_FORK: evaluate(bazel.jobs.coverage.env.COVERAGE_FORK, context) };
  const action = bazel.jobs.coverage.steps.find((step) => step.uses?.startsWith('TrogonStack/github-actions/actions/coverage-report@'));
  assert.equal(action.with.threshold, 95);
  const directDiff = evaluate(action.with.diff, context) === 'true';
  const directPublish = evaluate(action.with.publish, context) === 'true';
  // A 96% report with new misses passes the threshold. The workflow contract
  // must schedule the missing comparison even though the fork token cannot write.
  assert.ok(directDiff || continuations.some((workflow) => workflow.jobs.compare),
    '96% fork coverage with new misses passes: no baseline comparison is scheduled');
  assert.ok(directPublish || continuations.some((workflow) => workflow.jobs.publish),
    'fork coverage has no trusted publishing continuation');
});

test('the fork continuation separates read-only comparison from comment authority', () => {
  assert.equal(continuations.length, 1, 'expected an unambiguous CI Bazel continuation');
  const workflow = continuations[0];
  assert.deepEqual(workflow.on.workflow_run.types, ['completed']);
  assert.deepEqual(workflow.permissions, {});
  assert.deepEqual(workflow.jobs.compare.permissions, { actions: 'read', contents: 'read', 'pull-requests': 'read' });
  assert.deepEqual(workflow.jobs.publish.permissions, { actions: 'read', contents: 'read', 'pull-requests': 'write' });
  assert.equal(workflow.jobs.publish.needs, 'compare');
  for (const job of Object.values(workflow.jobs)) {
    const checkout = job.steps.find((step) => step.uses?.startsWith('actions/checkout@') && !step.with?.repository);
    assert.equal(checkout.with.ref, '${{ github.workflow_sha }}');
    assert.equal(checkout.with['persist-credentials'], false);
    assert.ok(!job.steps.some((step) => step.uses?.startsWith('actions/download-artifact@')));
    assert.ok(!Object.values(job.permissions).includes('write') || !job.steps.some((step) => step.name === 'Checkout coverage tools'));
  }
});

test('the original fork check gates Bazel result with read-only comparison', () => {
  const fork = bazel.jobs['fork-coverage'];
  assert.ok(fork, 'Bazel result still accepts a fork after checking only the threshold');
  assert.deepEqual(fork.permissions, { contents: 'read', 'pull-requests': 'read' });
  assert.ok(fork.steps.some((step) => step.run === 'mise run --skip-tools github:workflows:ci-bazel:coverage-fork'));
  assert.ok(bazel.jobs.result.needs.includes('fork-coverage'));
  const results = bazel.jobs.result.steps.find((step) => step.env?.JOB_RESULTS).env.JOB_RESULTS;
  assert.match(results, /needs\['fork-coverage'\]\.result/);
});

test('Bazel result requires the selected coverage job and refuses failure or cancellation', () => {
  const template = bazel.jobs.result.steps.find((step) => step.env?.JOB_RESULTS).env.JOB_RESULTS;
  for (const fork of [true, false]) {
    for (const outcome of ['success', 'failure', 'cancelled', 'skipped']) {
      const context = {
        github: { event_name: 'pull_request', repository: 'example/project', event: { pull_request: { head: { repo: { full_name: fork ? 'contributor/project' : 'example/project' } } } } },
        needs: { ...Object.fromEntries([...supplemental].map((id) => [id, { result: 'success' }])),
          verify: { result: 'success' }, coverage: { result: fork ? 'skipped' : outcome }, 'fork-coverage': { result: fork ? outcome : 'skipped' } },
      };
      assert.equal(evaluate(bazel.jobs.coverage.if, context), String(!fork));
      assert.equal(evaluate(bazel.jobs['fork-coverage'].if, context), String(fork));
      const results = template.replace(/\$\{\{[\s\S]*?\}\}/g, (expression) => evaluate(expression, context));
      const result = spawnSync(path.join(root, '.config/mise/tasks/github/workflows/ci-bazel/result'), [], {
        cwd: root, encoding: 'utf8', env: { ...process.env, MISE_PROJECT_ROOT: root, SELECTION_RESULT: 'success', SELECTED: 'true', JOB_RESULTS: results },
      });
      assert.equal(result.status === 0, outcome === 'success', `${fork}: ${outcome}: ${result.stderr}`);
    }
  }
});

test('a full PR requires every supplemental suite to succeed', () => {
  const step = bazel.jobs.result.steps.find((item) => item.env?.JOB_RESULTS);
  const needs = Object.fromEntries(bazel.jobs.result.needs.map((id) => [id, { result: 'success' }]));
  const github = { event_name: 'pull_request', repository: 'origin/project', event: { pull_request: { head: { repo: { full_name: 'origin/project' } } } } };
  for (const id of supplemental) {
    for (const outcome of ['failure', 'skipped', 'cancelled']) {
      needs[id].result = outcome;
      const results = step.env.JOB_RESULTS.replace(/\$\{\{[\s\S]*?\}\}/g, (expression) => evaluate(expression, { github, needs }));
      const run = spawnSync(path.join(root, '.config/mise/tasks/github/workflows/ci-bazel/result'), [], {
        env: { ...process.env, MISE_PROJECT_ROOT: root, SELECTION_RESULT: 'success', SELECTED: 'true', JOB_RESULTS: results },
      });
      assert.equal(run.status, 1, `${id} ${outcome}`);
    }
    needs[id].result = 'success';
  }
});

test('coverage producers, consumers and helper dependencies remain aligned', () => {
  const producer = bazel.jobs.verify.steps.find((step) => step.name === 'Upload coverage report');
  assert.equal(producer.with.name, 'bazel-coverage-${{ github.run_attempt }}');
  assert.match(producer.with.path, /coverage-context\.json/);
  for (const name of ['coverage', 'fork-coverage']) {
    const download = bazel.jobs[name].steps.find((step) => step.uses?.startsWith('actions/download-artifact@'));
    assert.equal(download.with.name, producer.with.name);
  }
  const action = bazel.jobs.coverage.steps.find((step) => step.uses?.startsWith('TrogonStack/github-actions/actions/coverage-report@'));
  const pin = action.uses.split('@')[1];
  const jobs = [bazel.jobs.coverage, bazel.jobs['fork-coverage'], continuations[0].jobs.compare,
    workflows.find((workflow) => workflow.name === 'CI Automation').jobs.verify];
  for (const job of jobs) {
    const checkout = job.steps.find((step) => step.with?.repository === 'TrogonStack/github-actions');
    assert.equal(checkout.with.ref, pin);
    for (const step of job.steps.filter((step) => step.uses)) assert.match(step.uses, /@[0-9a-f]{40}$/);
  }
});
