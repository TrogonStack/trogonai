import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { test } from 'node:test';
import { spawnSync } from 'node:child_process';
import yaml from 'js-yaml';
import { Lexer, Parser, Evaluator, data } from '@actions/expressions';

const root = fileURLToPath(new URL('../../', import.meta.url));
const HEAD_SHA = 'a'.repeat(40);
const workflows = fs.readdirSync(path.join(root, '.github/workflows'))
  .filter((file) => file.endsWith('.yml'))
  .map((file) => yaml.load(fs.readFileSync(path.join(root, '.github/workflows', file), 'utf8')));
const bazel = workflows.find((workflow) => workflow.name === 'CI Bazel');
const continuations = workflows.filter((workflow) => workflow.on.workflow_run?.workflows?.includes(bazel.name));
const forkCoverage = workflows.find((workflow) => workflow.name === 'CI Bazel Fork Coverage');
const bazelResult = workflows.find((workflow) => workflow.name === 'CI Bazel Result');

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

const labelGuard = "!((github.event.action == 'labeled' && github.event.label.name != 'ci:full' && github.event.label.name != 'rust:coverage-baseline-reset') || (github.event.action == 'opened' && contains(github.event.pull_request.labels.*.name, 'ci:full')))";

function bazelContext(event, labels = [], { action, label, fork = false } = {}) {
  const context = {
    github: {
      event_name: event,
      repository: 'example/project',
      event: {
        action: action ?? (event === 'pull_request' ? 'synchronize' : ''),
        label: { name: label ?? '' },
        pull_request: {
          labels: labels.map((name) => ({ name })),
          head: { repo: { full_name: fork ? 'contributor/project' : 'example/project' } },
        },
      },
    },
  };
  context.env = { FULL_BAZEL: evaluate(bazel.env.FULL_BAZEL, context) };
  return context;
}

// Suites that need ci:full or a merge queue entry.
const fullOnly = ['cargo', 'sandbox-conformance', 'sandbox-windows'];
const supplemental = [...fullOnly, 'sandbox-ratchets'];

test('Bazel PR validation runs by default and full suites run on request or push', () => {
  assert.equal(bazel.jobs.result, undefined, 'the in-run always() result job is replaced by the continuation');
  assert.ok(bazel.on.pull_request.types.includes('labeled'));
  const validate = bazel.jobs.validate;
  const fast = validate.steps.find((step) => step.run?.endsWith(':validate-pr'));
  const build = validate.steps.find((step) => step.run?.includes(':build-affected'));
  assert.equal(fast.if, undefined);
  assert.equal(build.if, undefined);
  // Every job in the workflow honours the label guard: a labeled event for a
  // label this workflow ignores skips every job.
  for (const [id, job] of Object.entries(bazel.jobs)) {
    assert.ok(String(job.if ?? '').includes(labelGuard), `${id} is not guarded by the label filter`);
  }
  const fullOnly = ['cargo', 'sandbox-conformance', 'sandbox-windows'];
  const supplemental = [...fullOnly, 'sandbox-ratchets'];
  const cases = [
    // event, labels, action, label, mode, fullSuites
    ['push', [], undefined, undefined, 'full', true],
    ['merge_group', [], undefined, undefined, 'full', true],
    ['pull_request', [], 'opened', undefined, 'fast', false],
    ['pull_request', [], 'synchronize', undefined, 'fast', false],
    ['pull_request', ['ci:full'], 'synchronize', undefined, 'full', true],
    ['pull_request', ['ci:full'], 'reopened', undefined, 'full', true],
    ['pull_request', ['ci:full'], 'labeled', 'ci:full', 'full', true],
    ['pull_request', [], 'labeled', 'rust:coverage-baseline-reset', 'fast', false],
    ['pull_request', ['ci:full'], 'labeled', 'rust:coverage-baseline-reset', 'full', true],
  ];
  for (const [event, labels, action, label, mode, fullSuites] of cases) {
    const context = bazelContext(event, labels, { action, label });
    const pr = event === 'pull_request';
    const fullRun = mode === 'full';
    assert.equal(evaluate(bazel.jobs.verify.if, context), String(fullRun), `verify ${event} ${action} ${labels}`);
    assert.equal(evaluate(validate.if, context), String(pr && !fullRun), `validate ${event} ${action} ${labels}`);
    assert.equal(evaluate(bazel['run-name'], context), fullRun ? 'Full Bazel verification' : 'Bazel PR validation');
    assert.equal(evaluate(bazel.jobs.coverage.if, context), String(event !== 'merge_group'), `coverage ${event} ${action}`);
    assert.equal(evaluate(bazel.jobs['fork-coverage'].if, context), 'false');
    assert.equal(evaluate(bazel.jobs['journal-source-proof'].if, context), 'true');
    assert.equal(evaluate(bazel.jobs.dylint.if, context), String(event !== 'push'), `dylint ${event} ${action}`);
    assert.equal(evaluate(bazel.jobs['sandbox-ratchets'].if, context), String(event !== 'push'), `ratchets ${event} ${action}`);
    for (const id of supplemental) {
      const expected = event === 'merge_group' || (pr && (id === 'sandbox-ratchets' || fullRun));
      assert.equal(evaluate(bazel.jobs[id].if, context), String(expected), `${id} ${event} ${action} ${labels}`);
      const called = yaml.load(fs.readFileSync(path.join(root, bazel.jobs[id].uses), 'utf8'));
      assert.ok('workflow_call' in called.on && !('pull_request' in called.on));
      assert.deepEqual(called.on.push.branches, ['main']);
    }
    // Nothing chooses a runner in front of the jobs: trusted runs, reruns
    // included, go straight to the self-hosted label because a full verify
    // runs out of disk on hosted. Fork pull requests and runs with
    // SELF_HOSTED_RUNNERS=off stay hosted.
    assert.equal(bazel.jobs['choose-runner'], undefined);
    assert.equal(bazel.jobs.verify.needs, undefined);
    const self = 'sunny-go-trogonstack-linux-x64';
    // Pushes to main ask for the label only the held slot and the pool share,
    // so no pull request can take the held slot. A merge queue entry asks for
    // it too, so it never waits behind the pool.
    const main = 'sunny-go-trogonstack-main';
    for (const [head, attempt, variable, selfHosted] of [
      ['example/project', 1, 'on', true], ['example/project', 1, undefined, true],
      ['example/project', 2, 'on', true], ['example/project', 1, 'off', false],
      ['contributor/project', 1, 'on', false], ['contributor/project', 2, 'off', false],
    ]) {
      const placed = {
        ...context,
        github: { ...context.github, run_attempt: attempt, event: { ...context.github.event, pull_request: { ...context.github.event.pull_request, head: { repo: { full_name: head } } } } },
        vars: variable === undefined ? {} : { SELF_HOSTED_RUNNERS: variable },
      };
      const expected = (pr ? selfHosted : variable !== 'off') ? (event === 'push' || event === 'merge_group' ? main : self) : 'ubuntu-latest';
      assert.equal(evaluate(bazel.jobs.verify['runs-on'], placed), expected);
      if (pr) assert.equal(evaluate(validate['runs-on'], placed), expected);
    }
  }
  // Labels this workflow ignores start no work: every job skips and the run
  // name marks the run as a no-op the continuation reports nothing for.
  for (const [labels, action, label] of [
    [[], 'labeled', 'dependencies'],
    [['ci:full'], 'labeled', 'dependencies'],
    [['dependencies'], 'labeled', 'preview'],
    [['ci:full'], 'opened', undefined],
    [['ci:full', 'dependencies'], 'opened', undefined],
  ]) {
    const context = bazelContext('pull_request', labels, { action, label });
    for (const [id, job] of Object.entries(bazel.jobs)) {
      assert.equal(evaluate(job.if, context), 'false', `${id} must skip no-op event ${action} ${label}`);
    }
    assert.equal(evaluate(bazel['run-name'], context), 'Bazel event ignored');
  }
  // Opening a pull request with ci:full does not start a second full run: the
  // opened event is a no-op and the labeled event runs full verification.
  const labeled = bazelContext('pull_request', ['ci:full'], { action: 'labeled', label: 'ci:full' });
  assert.equal(evaluate(bazel.jobs.verify.if, labeled), 'true');
  assert.equal(evaluate(bazel.jobs.validate.if, labeled), 'false');
  assert.equal(evaluate(bazel['run-name'], labeled), 'Full Bazel verification');
  // Fork pull requests run validation hosted and select fork-coverage on full runs.
  for (const [labels, action, label, fullRun] of [
    [[], 'opened', undefined, false],
    [['ci:full'], 'labeled', 'ci:full', true],
  ]) {
    const context = bazelContext('pull_request', labels, { action, label, fork: true });
    assert.equal(evaluate(bazel.jobs.coverage.if, context), 'false');
    assert.equal(evaluate(bazel.jobs['fork-coverage'].if, context), 'true');
    assert.equal(evaluate(validate.if, context), String(!fullRun));
    assert.equal(evaluate(bazel.jobs.verify.if, context), String(fullRun));
  }
});

test('Bazel PR validation installs wasm-tools before building affected crates', () => {
  const { steps } = bazel.jobs.validate;
  const build = steps.findIndex((step) => step.run?.endsWith(':build-affected'));
  const install = steps.findIndex((step) => step.uses?.startsWith('jdx/mise-action@')
    && step.with?.install_args?.split(/\s+/).includes('github:bytecodealliance/wasm-tools'));
  assert.ok(install >= 0 && install < build);
  assert.equal(steps[install].if, undefined);
  assert.notEqual(steps[install].with.install, false);
});

test('a cancelled run releases the concurrency group without waiting for a runner', () => {
  // Cancelling a run cancels every job whose if holds; an always() job would
  // survive cancellation and hold the concurrency group while it waits for a
  // hosted runner (#3596, #3856). No job in CI Bazel or a workflow it calls
  // survives cancellation; the required check is reported by the continuation.
  assert.equal(bazel.jobs.result, undefined);
  const called = Object.values(bazel.jobs).filter((job) => job.uses?.startsWith('./'))
    .map((job) => yaml.load(fs.readFileSync(path.join(root, job.uses), 'utf8')));
  for (const workflow of [bazel, ...called]) {
    for (const [id, job] of Object.entries(workflow.jobs)) {
      assert.doesNotMatch(String(job.if ?? ''), /always\(\)|cancelled\(\)|failure\(\)/, `${workflow.name}: ${id}`);
    }
  }
  assert.ok(bazelResult, 'the continuation that reports Bazel result is missing');
  assert.ok(!bazelResult.concurrency.group.startsWith('ci-bazel-${{'));
});

test('verify waits for a self-hosted slot instead of moving to hosted', () => {
  assert.equal(bazel.jobs['watch-self-hosted-queue'], undefined);
  assert.equal(workflows.find((workflow) => workflow.name === 'CI Requeue'), undefined);
  assert.doesNotMatch(bazel.jobs.verify['runs-on'], /run_attempt/);
});

test('every trusted runner expression falls back to hosted when the variable is off', () => {
  const files = fs.readdirSync(path.join(root, '.github/workflows')).filter((file) => file.endsWith('.yml'));
  let pinned = 0;
  for (const file of files) {
    const text = fs.readFileSync(path.join(root, '.github/workflows', file), 'utf8');
    for (const line of text.split('\n').filter((item) => item.includes('sunny-go-trogonstack-linux-x64') && item.includes('runs-on:'))) {
      pinned += 1;
      assert.match(line, /vars\.SELF_HOSTED_RUNNERS != 'off'/, `${file}: ${line}`);
      assert.match(line, /\|\| 'ubuntu-latest' \}\}$/, `${file}: ${line}`);
    }
  }
  assert.ok(pinned > 0);
});

test('Dylint and the sandbox ratchets run on every pull request and merge queue entry', () => {
  for (const [event, labels, action, label] of [
    ['pull_request', [], 'opened', undefined],
    ['pull_request', ['ci:full'], 'labeled', 'ci:full'],
    ['pull_request', [], 'labeled', 'rust:coverage-baseline-reset'],
    ['pull_request', [], 'labeled', 'dependencies'],
    ['push', [], undefined, undefined],
    ['merge_group', [], undefined, undefined],
  ]) {
    const context = bazelContext(event, labels, { action, label });
    const guarded = !(action === 'labeled' && label !== 'ci:full' && label !== 'rust:coverage-baseline-reset');
    const expected = String(guarded && event !== 'push');
    assert.equal(evaluate(bazel.jobs.dylint.if, context), expected, `dylint ${event} ${action} ${label}`);
    assert.equal(evaluate(bazel.jobs['sandbox-ratchets'].if, context), expected, `ratchets ${event} ${action} ${label}`);
    assert.equal(evaluate(bazel.jobs['journal-source-proof'].if, context), String(guarded), `proof ${event} ${action} ${label}`);
  }
  const called = yaml.load(fs.readFileSync(path.join(root, bazel.jobs.dylint.uses), 'utf8'));
  assert.ok('workflow_call' in called.on && !('pull_request' in called.on));
});

test('the sandbox ratchets run unconditionally while the substrate bindings wait for ci:full', () => {
  const called = yaml.load(fs.readFileSync(path.join(root, bazel.jobs['sandbox-ratchets'].uses), 'utf8'));
  const { ratchets, 'relay-ratchets': relay } = called.jobs;
  // A condition here would skip the ratchets inside a suite that still reports
  // success, which is how files crossed their ceilings unseen (#3685).
  for (const item of [relay, ratchets, ...ratchets.steps]) {
    assert.equal(item.if, undefined);
    assert.equal(item['continue-on-error'], undefined);
  }
  assert.deepEqual(ratchets.steps.filter((step) => step.run).map((step) => step.run), [
    'mise run --skip-tools github:workflows:ci-sandbox-ratchets:file-sizes',
    'mise run --skip-tools github:workflows:ci-sandbox-ratchets:ignored-tests',
  ]);
  for (const [event, labels, runs] of [
    ['pull_request', [], false], ['pull_request', ['dependencies'], false],
    ['pull_request', ['ci:full'], true], ['push', [], true], ['merge_group', [], true],
  ]) {
    const context = { github: { event_name: event, event: { pull_request: { labels: labels.map((name) => ({ name })) } } } };
    for (const id of ['relay-substrate-bindings', 'substrate-bindings']) {
      assert.equal(evaluate(called.jobs[id].if, context), String(runs), `${id} ${event} ${labels}`);
    }
  }
});

test('journal proof bootstraps owned routing before conditional verification tools', () => {
  const steps = workflows.find((workflow) => workflow.name === 'CI journal source proof').jobs.proof.steps;
  const bootstrap = steps.findIndex((step) => step.uses?.startsWith('jdx/mise-action@') && step.with?.install === false);
  const controls = steps.findIndex((step) => step.run === 'mise run --skip-tools github:workflows:ci-journal-source-proof:test-scope');
  const routing = steps.findIndex((step) => step.id === 'scope');
  assert.ok(bootstrap >= 0 && bootstrap < controls && controls < routing);
  assert.equal(steps[routing].run, 'mise run --skip-tools github:workflows:ci-journal-source-proof:scope');
  const install = steps.find((step) => step.with?.install_args?.includes('github:leanprover/lean4@4.35.0-rc4'));
  const verify = steps.find((step) => step.run === 'mise run --skip-tools github:workflows:ci-journal-source-proof:check');
  assert.ok(steps.indexOf(install) > routing);
  for (const run of ['false', 'true']) {
    const context = { steps: { scope: { outputs: { run } } } };
    assert.equal(evaluate(install.if, context), run);
    assert.equal(evaluate(verify.if, context), run);
  }
});

test('journal proof uploads hidden evidence using only the explicit receipt and Lean whitelist', () => {
  const steps = workflows.find((workflow) => workflow.name === 'CI journal source proof').jobs.proof.steps;
  const uploads = steps.filter((step) => step.uses?.startsWith('actions/upload-artifact@') && step.with.name.startsWith('journal-source-proof-'));
  assert.equal(uploads.length, 1);
  const [upload] = uploads;
  assert.equal(upload.with['include-hidden-files'], true);
  assert.equal(upload.with['if-no-files-found'], 'error');
  assert.deepEqual(upload.with.path.trim().split(/\r?\n/), [
    'projects/scheduler-journal-proof/.evidence/result.json',
    'projects/scheduler-journal-proof/.evidence/*.lean',
  ]);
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
  assert.equal(forkCoverage.on.workflow_run.workflows.length, 1);
  const workflow = forkCoverage;
  assert.deepEqual(workflow.on.workflow_run.types, ['completed']);
  // Real runs serialize per pull request branch; a no-op run gets its own
  // group so it cannot cancel a comparison in flight.
  const forkGroup = (title, run_id, branch = 'change') => workflow.concurrency.group.replace(/\$\{\{.*?\}\}/g, (expr) => evaluate(expr, {
    github: { event: { workflow_run: { head_repository: { id: 2 }, head_branch: branch, display_title: title, id: run_id } } },
  }));
  assert.equal(forkGroup('Full Bazel verification', '100'), 'bazel-fork-coverage-branch-2-change');
  assert.equal(forkGroup('Bazel PR validation', '101'), 'bazel-fork-coverage-branch-2-change');
  const ignoredGroup = forkGroup('Bazel event ignored', '102');
  assert.equal(ignoredGroup, 'bazel-fork-coverage-ignored-2-102');
  assert.notEqual(forkGroup('Bazel event ignored', '103'), ignoredGroup);
  // Real and ignored runs use disjoint key namespaces: a branch name that looks
  // like an ignored suffix cannot collide with one.
  assert.notEqual(forkGroup('Full Bazel verification', '100', 'ignored-2-102'), ignoredGroup);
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

test('Bazel result is reported by a continuation outside the CI Bazel concurrency group', () => {
  assert.ok(bazelResult, 'CI Bazel Result workflow is missing');
  assert.deepEqual(bazelResult.on.workflow_run, { workflows: ['CI Bazel'], types: ['requested', 'in_progress', 'completed'] });
  assert.deepEqual(bazelResult.permissions, {});
  // One report per completed attempt; it is never cancelled, and it is not in
  // the CI Bazel group, so a report waiting for a hosted runner cannot hold
  // the next CI Bazel run (#3856).
  const group = (context) => bazelResult.concurrency.group.replace(/\$\{\{.*?\}\}/g, (expr) => evaluate(expr, context));
  assert.equal(group({ github: { event_name: 'workflow_run', event: { workflow_run: { id: 100, run_attempt: 2 } } } }),
    'ci-bazel-result-100-2');
  assert.equal(group({ github: { event_name: 'push', sha: HEAD_SHA } }),
    'ci-bazel-result-push-' + HEAD_SHA);
  assert.equal(bazelResult.concurrency['cancel-in-progress'], false);
  const job = bazelResult.jobs.report;
  assert.equal(job.name, 'Report Bazel result');
  assert.equal(job['runs-on'], 'ubuntu-latest');
  assert.equal(job['timeout-minutes'], 10);
  assert.equal(evaluate(job.if, { github: { event_name: 'workflow_run' } }), 'true');
  assert.equal(evaluate(job.if, { github: { event_name: 'push' } }), 'false');
  assert.deepEqual(job.permissions, { actions: 'read', checks: 'write', contents: 'read' });
  const checkout = job.steps.find((step) => step.uses?.startsWith('actions/checkout@'));
  assert.equal(checkout.with.ref, '${{ github.workflow_sha }}');
  assert.equal(checkout.with['persist-credentials'], false);
  assert.match(checkout.with['sparse-checkout'], /\.config\/mise/);
  assert.match(checkout.with['sparse-checkout'], /\.github\/workflows/);
  const report = job.steps.find((step) => step.run);
  assert.equal(report.run, 'mise run --skip-tools github:workflows:ci-bazel-result:report');
  assert.equal(report.env.GH_TOKEN, '${{ github.token }}');
});

test('a push to main invalidates green Bazel results verified against an older main', () => {
  assert.deepEqual(bazelResult.on.push, { branches: ['main'] });
  const job = bazelResult.jobs.invalidate;
  assert.ok(job, 'CI Bazel Result must invalidate stale pull request checks on push to main');
  assert.equal(job.name, 'Invalidate stale Bazel results');
  assert.equal(evaluate(job.if, { github: { event_name: 'push' } }), 'true');
  assert.equal(evaluate(job.if, { github: { event_name: 'workflow_run' } }), 'false');
  assert.equal(job['runs-on'], 'ubuntu-latest');
  assert.equal(job['timeout-minutes'], 10);
  assert.deepEqual(job.permissions, { actions: 'read', checks: 'write', contents: 'read', 'pull-requests': 'read' });
  const checkout = job.steps.find((step) => step.uses?.startsWith('actions/checkout@'));
  assert.equal(checkout.with.ref, '${{ github.sha }}');
  assert.equal(checkout.with['persist-credentials'], false);
  assert.match(checkout.with['sparse-checkout'], /\.config\/mise/);
  const invalidate = job.steps.find((step) => step.run);
  assert.equal(invalidate.run, 'mise run --skip-tools github:workflows:ci-bazel-result:invalidate');
  assert.equal(invalidate.env.GH_TOKEN, '${{ github.token }}');
});

test('the original fork check stays read-only and the fork continuation only runs on full runs', () => {
  const fork = bazel.jobs['fork-coverage'];
  assert.deepEqual(fork.permissions, { contents: 'read', 'pull-requests': 'read' });
  assert.ok(fork.steps.some((step) => step.run === 'mise run --skip-tools github:workflows:ci-bazel:coverage-fork'));
  assert.ok(String(fork.if).includes(labelGuard));
  // A labeled event for an ignored label must not run the fork coverage
  // continuation: it did no work and has no verify job to compare.
  const compare = forkCoverage.jobs.compare;
  assert.match(compare.if, /github\.event\.workflow_run\.display_title == 'Full Bazel verification'/);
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
  const jobs = [bazel.jobs.coverage, bazel.jobs['fork-coverage'], forkCoverage.jobs.compare,
    workflows.find((workflow) => workflow.name === 'CI Automation').jobs.verify];
  for (const job of jobs) {
    const checkout = job.steps.find((step) => step.with?.repository === 'TrogonStack/github-actions');
    assert.equal(checkout.with.ref, pin);
    for (const step of job.steps.filter((step) => step.uses)) assert.match(step.uses, /@[0-9a-f]{40}$/);
  }
});

const queueRef = 'refs/heads/gh-readonly-queue/main/pr-7-0123456789abcdef0123456789abcdef01234567';
const writerContext = (event, ref) => ({ github: { event_name: event, ref, event: {} } });

test('workflows isolate pull request reruns even when their ref is main', () => {
  const main = 'refs/heads/main';
  for (const name of ['CI Bazel', 'CodeQL', 'PR Title Lint', 'CI Harness', 'CI OSV', 'CI Sandbox Ratchets', 'CI Dylint']) {
    const { concurrency } = workflows.find((workflow) => workflow.name === name);
    function group(event_name, ref, number, run_id) {
      const context = { github: { event_name, ref, event: number ? { number } : {}, run_id } };
      return concurrency.group.replace(/\$\{\{.*?\}\}/g, (expr) => evaluate(expr, context));
    }
    const original = group('pull_request', 'refs/pull/7/merge', '7', '100');
    const retry = group('pull_request', main, '7', '100');
    assert.equal(retry, original, name);
    assert.equal(group('pull_request', 'refs/pull/7/merge', '7', '101'), original, name);
    assert.notEqual(retry, group('pull_request', main, '8', '102'), name);
    assert.notEqual(retry, group('push', main), name);
    assert.notEqual(group('pull_request', main, undefined, '103'), group('pull_request', main, undefined, '104'), name);
    assert.notEqual(group('merge_group', queueRef), group('merge_group', queueRef + 'a'), name);
  }
  // A labeled event for a label CI Bazel ignores gets its own group, so it
  // cannot cancel the verification in flight for the pull request.
  const bazelConcurrency = bazel.concurrency.group;
  function bazelGroup(event_name, run_id, action, label, labels = []) {
    const context = { github: { event_name, ref: 'refs/pull/7/merge', run_id,
      event: { number: 7, action, label: { name: label ?? '' },
        pull_request: { labels: labels.map((name) => ({ name })) } } } };
    return bazelConcurrency.replace(/\$\{\{.*?\}\}/g, (expr) => evaluate(expr, context));
  }
  const original = bazelGroup('pull_request', '100', 'labeled', 'ci:full', ['ci:full']);
  assert.equal(original, 'ci-bazel-refs/pull/7/merge');
  assert.equal(bazelGroup('pull_request', '100', 'labeled', 'rust:coverage-baseline-reset'), original);
  assert.equal(bazelGroup('pull_request', '100', 'synchronize', undefined, ['ci:full']), original);
  for (const [action, label, labels] of [
    ['labeled', 'dependencies', []],
    ['opened', undefined, ['ci:full']],
  ]) {
    const ignored = bazelGroup('pull_request', '100', action, label, labels);
    assert.notEqual(ignored, original, `${action} ${label}`);
    assert.notEqual(ignored, bazelGroup('pull_request', '101', action, label, labels));
  }
});

test('a merge queue entry runs the full verification and skips coverage', () => {
  assert.deepEqual(bazel.on.merge_group, { types: ['checks_requested'] });
  const context = bazelContext('merge_group');
  assert.equal(evaluate(bazel.jobs.verify.if, context), 'true');
  assert.equal(evaluate(bazel.jobs.validate.if, context), 'false');
  assert.equal(evaluate(bazel.jobs.coverage.if, context), 'false');
  assert.equal(evaluate(bazel.jobs['fork-coverage'].if, context), 'false');
  assert.equal(evaluate(bazel.jobs['journal-source-proof'].if, context), 'true');
  for (const id of ['cargo', 'dylint', 'sandbox-conformance', 'sandbox-windows', 'sandbox-ratchets']) {
    assert.equal(evaluate(bazel.jobs[id].if, context), 'true', id);
  }
  assert.equal(evaluate(bazel['run-name'], context), 'Full Bazel verification');
});

test('only main and its merge queue entries may write the Bazel remote cache', () => {
  for (const [event, ref, writes] of [
    ['push', 'refs/heads/main', true], ['merge_group', queueRef, true],
    ['push', 'refs/heads/other', false], ['pull_request', 'refs/pull/7/merge', false],
    ['merge_group', 'refs/heads/gh-readonly-queue/release/pr-7-0123456789abcdef0123456789abcdef01234567', false],
  ]) {
    const context = writerContext(event, ref);
    for (const file of ['ci-bazel.yml', 'ci-cargo.yml']) {
      const workflow = yaml.load(fs.readFileSync(path.join(root, '.github/workflows', file), 'utf8'));
      assert.equal(evaluate(workflow.env.CACHE_WRITER, context), String(writes), `${file} ${event} ${ref}`);
      const job = workflow.jobs.verify ?? workflow.jobs['release-binary'];
      assert.equal(evaluate(job.environment, context), writes ? 'bazel-writer' : '', `${file} ${event} ${ref}`);
    }
  }
});

test('Validate PR Title reports on a merge queue entry without a pull request', () => {
  const title = workflows.find((workflow) => workflow.name === 'PR Title Lint');
  assert.deepEqual(title.on.merge_group, { types: ['checks_requested'] });
  const job = title.jobs['lint-pr-title'];
  assert.equal(job.name, 'Validate PR Title');
  assert.equal(job.steps.length, 1);
  const [lint] = job.steps;
  assert.equal(evaluate(lint.if, { github: { event_name: 'merge_group' }, vars: {} }), 'false');
  assert.equal(evaluate(lint.if, { github: { event_name: 'pull_request' }, vars: {} }), 'true');
  assert.equal(job['runs-on'], '${{ needs.relay-lint-pr-title.outputs.runner }}');
});

test('light jobs ask RelayRunner for a runner so they never queue behind a Bazel verify', () => {
  const light = {
    'ci-automation.yml': ['verify'],
    'ci-buf-breaking.yml': ['breaking'],
    'ci-pnpm-lockfiles.yml': ['install'],
    'ci-sandbox-deploy-checks.yml': ['check-charts'],
    'ci-sandbox-ratchets.yml': ['ratchets', 'substrate-bindings'],
    'ci-dylint.yml': ['scope'],
    'ci-harness.yml': ['checks', 'wasm', 'agent-tests', 'sdk-consumer', 'fuzz-check', 'bench', 'tla-traces'],
    'pr-title.yml': ['lint-pr-title'],
  };
  for (const [file, ids] of Object.entries(light)) {
    const workflow = yaml.load(fs.readFileSync(path.join(root, '.github/workflows', file), 'utf8'));
    for (const id of ids) {
      const relay = workflow.jobs[`relay-${id}`];
      const job = workflow.jobs[id];
      assert.match(relay.uses, /^relayrunner\/actions\/\.github\/workflows\/relay\.yml@[0-9a-f]{40}$/, `${file}: relay-${id}`);
      assert.equal(relay.if, job.if, `${file}: relay-${id} if`);
      assert.ok([job.needs].flat().includes(`relay-${id}`), `${file}: ${id} needs its relay`);
      const legs = job.strategy?.matrix;
      if (legs) {
        // A routed label runs one job, so each matrix leg needs its own runner.
        const [axis] = Object.values(legs);
        assert.deepEqual(yaml.load(relay.with.jobs), { [id]: { os: 'linux', count: axis.length } }, `${file}: relay-${id}`);
        assert.equal(
          job['runs-on'],
          `\${{ fromJSON(needs.relay-${id}.outputs.runners).${id}[strategy.job-index] }}`,
          `${file}: ${id}`,
        );
      } else {
        assert.deepEqual(relay.with, { os: 'linux' }, `${file}: relay-${id}`);
        assert.equal(job['runs-on'], `\${{ needs.relay-${id}.outputs.runner }}`, `${file}: ${id}`);
      }
    }
  }
});


test('direct journal constructor remains required within the selected journal proof job', () => {
  const steps = workflows.find((workflow) => workflow.name === 'CI journal source proof').jobs.proof.steps;
  const setup = steps.find((step) => step.run === 'mise run --skip-tools github:workflows:ci-journal-source-proof:direct-setup');
  const check = steps.find((step) => step.run === 'mise run --skip-tools github:workflows:ci-journal-source-proof:direct-check');
  assert.ok(steps.indexOf(setup) > steps.findIndex((step) => step.id === 'scope'));
  assert.ok(steps.indexOf(check) > steps.indexOf(setup));
  for (const run of ['false', 'true']) {
    const context = { steps: { scope: { outputs: { run } } } };
    assert.equal(evaluate(setup.if, context), run);
    assert.equal(evaluate(check.if, context), run);
  }
  const upload = steps.find((step) => step.with?.name?.startsWith('journal-rust-constructor-'));
  assert.equal(upload.with.path, 'projects/scheduler-journal-rust-proof/.evidence/result.json');
  assert.equal(upload.with['include-hidden-files'], true);
  assert.equal(upload.with['if-no-files-found'], 'error');
});


test('native journal codec checks remain selected and use separate strict evidence', () => {
  const steps = workflows.find((workflow) => workflow.name === 'CI journal source proof').jobs.proof.steps;
  const check = steps.find((step) => step.run === 'mise run --skip-tools github:workflows:ci-journal-source-proof:native-check');
  const upload = steps.find((step) => step.with?.name?.startsWith('journal-native-checks-'));
  assert.ok(check && upload);
  assert.ok(steps.indexOf(check) > steps.findIndex((step) => step.id === 'scope'));
  assert.ok(steps.indexOf(upload) > steps.indexOf(check));
  for (const run of ['false', 'true']) {
    const context = { steps: { scope: { outputs: { run } } } };
    assert.equal(evaluate(check.if, context), run);
    assert.equal(evaluate(upload.if, context), run);
  }
  assert.equal(check['continue-on-error'], undefined);
  assert.equal(upload.with.path, 'projects/scheduler-journal-native-checks/.evidence/native-tests.json');
  assert.equal(upload.with['include-hidden-files'], true);
  assert.equal(upload.with['if-no-files-found'], 'error');
});
