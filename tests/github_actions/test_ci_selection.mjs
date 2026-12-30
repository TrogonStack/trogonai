import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { test } from 'node:test';
import yaml from 'js-yaml';
import picomatch from 'picomatch';
import { Lexer, Parser, Evaluator, data } from '@actions/expressions';

const root = fileURLToPath(new URL('../../', import.meta.url));
const load = (file) => yaml.load(fs.readFileSync(path.join(root, file), 'utf8'));
const workflows = {
  codeql: load('.github/workflows/codeql.yml'),
};

function matches(patterns, files) {
  return patterns.flat(Infinity).some((pattern) => {
    const match = picomatch(pattern, { dot: true, flags: 's' });
    return files.some((file) => match(file));
  });
}

function selected(name, files) {
  const filters = load(workflows[name].jobs.changes.with.filters);
  return Object.keys(filters).filter((language) => matches(filters[language], files));
}

test('canary and automation changes skip CodeQL', () => {
  const files = [
    '.config/mise/tasks/github/workflows/canary-container-images/resolve-canary-target',
    'tests/github_actions/test_canary_publish.py', '.config/buf/buf.gen.yaml',
    '.github/workflows/codeql.yml', '.github/workflows/ci-selection.yml',
    '.github/filters/codeql.yml', 'tests/github_actions/test_ci_selection.mjs',
  ];
  assert.deepEqual(selected('codeql', files), []);
});

for (const [file, language] of [
  ['rsworkspace/crates/platform/trogon-gateway/src/lib.rs', 'rust'],
  ['rsworkspace/Cargo.lock', 'rust'],
  ['goworkspace/internal/protowit/generate.go', 'go'],
  ['tsworkspace/apps/console/src/index.ts', 'javascript-typescript'],
]) test(`CodeQL language: ${file}`, () => assert.deepEqual(selected('codeql', [file]), [language]));

test('automation changes cannot hide Rust changes from CodeQL', () => {
  const files = ['.config/mise/tasks/github/workflows/canary-container-images/resolve-canary-target', 'rsworkspace/crates/platform/trogonai-proto/src/gen/mod.rs'];
  assert.deepEqual(selected('codeql', files), ['rust']);
});

async function evaluate(source, context, cancelled = false) {
  function convert(value) {
    if (typeof value === 'string') return new data.StringData(value);
    if (typeof value === 'boolean') return new data.BooleanData(value);
    if (value === null || value === undefined) return new data.Null();
    return new data.Dictionary(...Object.entries(value).map(([key, item]) => ({ key, value: convert(item) })));
  }
  const functions = [{ name: 'cancelled', minArgs: 0, maxArgs: 0, call: () => new data.BooleanData(cancelled) }];
  const lexer = new Lexer(source.replace(/^\$\{\{\s*/, '').replace(/\s*\}\}$/, ''));
  const parser = new Parser(lexer.lex().tokens, Object.keys(context), functions);
  return new Evaluator(parser.parse(), convert(context), new Map(functions.map((f) => [f.name, f]))).evaluate();
}

test('every heavy job is gated, including comparison failures and cancellation', async () => {
  for (const [suite, workflow] of Object.entries(workflows)) {
    assert.equal(workflow.jobs.changes.uses, './.github/workflows/ci-selection.yml');
    assert.equal(workflow.jobs.changes.permissions['pull-requests'], 'read');
    for (const [id, job] of Object.entries(workflow.jobs)) {
      if (id === 'changes' || id === 'result') continue;
      assert.equal(job.needs, 'changes');
      for (const result of ['success', 'failure']) {
        const outputs = { changes: '[]' };
        const context = { needs: { changes: { result, outputs } }, github: { event_name: 'pull_request' } };
        assert.equal((await evaluate(job.if, context)).coerceString(), String(result !== 'success'), `${suite}/${id}`);
        assert.equal((await evaluate(job.if, context, true)).coerceString(), 'false', `${suite}/${id} cancellation`);
        outputs.changes = '["rust"]';
        assert.equal((await evaluate(job.if, context)).coerceString(), 'true', `${suite}/${id} relevant change`);
      }
    }
  }
});

test('selection always runs with conservative fallback defaults', async () => {
  const job = load('.github/workflows/ci-selection.yml').jobs.filter;
  const filter = job.steps.find((step) => step.id === 'filter');
  assert.equal(filter.if, undefined);
  assert.deepEqual(Object.keys(job.outputs), ['changes']);
  assert.equal((await evaluate(job.outputs.changes, { steps: { filter: { outputs: {} } } })).coerceString(), '["go","javascript-typescript","rust"]');
  const checkout = job.steps.find((step) => step.uses?.startsWith('actions/checkout@'));
  assert.equal((await evaluate(checkout.with['fetch-depth'], { github: { event_name: 'push' } })).coerceString(), '0');
});

test('CodeQL preserves the baseline configuration set for each selected language', async () => {
  const matrix = workflows.codeql.jobs.analyze.strategy.matrix.language;
  const baseline = ['go', 'javascript-typescript', 'rust'];
  for (const [event, expected] of [['schedule', baseline], ['workflow_dispatch', baseline], ['push', ['go', 'javascript-typescript']], ['pull_request', ['go', 'javascript-typescript']], ['merge_group', ['go', 'javascript-typescript']]]) {
    for (const language of baseline) {
      const context = { github: { event_name: event }, needs: { changes: { outputs: { changes: JSON.stringify([language]) } } } };
      const actual = (await evaluate(matrix, context)).values().map((item) => item.coerceString());
      assert.deepEqual(actual, expected, `${event}: ${language} changes keep the configurations for that event`);
    }
  }
});

test('empty CodeQL matrices are skipped and selected build modes are preserved', async () => {
  const job = workflows.codeql.jobs.analyze;
  const init = job.steps.find((step) => step.name === 'Initialize CodeQL');
  assert.equal(init.with.queries, 'security-and-quality');
  assert.equal(job.steps.find((step) => step.name === 'Perform CodeQL analysis').with.category, '/language:${{ matrix.language }}');
  for (const [language, expected] of [['go', 'autobuild'], ['rust', 'none'], ['javascript-typescript', 'none']]) {
    assert.equal((await evaluate(init.with['build-mode'], { matrix: { language } })).coerceString(), expected);
  }
});

function runResult(workflow, step, env) {
  assert.equal(step.run, `mise run --skip-tools github:workflows:${workflow}:result`);
  const task = path.join(root, `.config/mise/tasks/github/workflows/${workflow}/result`);
  return spawnSync(task, [], { env: { ...process.env, MISE_PROJECT_ROOT: root, ...env }, encoding: 'utf8' });
}

test('CodeQL result reports every outcome so branch rules can require it', async () => {
  const job = workflows.codeql.jobs.result;
  assert.equal(job.name, 'CodeQL result');
  assert.deepEqual(job.needs, ['changes', 'analyze']);
  assert.equal(job.if, '${{ always() }}');
  const step = job.steps.at(-1);
  assert.deepEqual(step.env, {
    SELECTION_RESULT: '${{ needs.changes.result }}',
    SELECTED: "${{ needs.changes.outputs.changes != '[]' }}",
    JOB_RESULTS: '${{ needs.analyze.result }}',
  });
  for (const [selection, languages, analyze, status] of [
    ['success', '["rust"]', 'success', 0],
    ['failure', '', 'success', 0],
    ['success', '[]', 'skipped', 0],
    ['cancelled', '', 'skipped', 1],
    ['success', '["rust"]', 'skipped', 1],
    ['success', '["rust"]', 'failure', 1],
    ['success', '["rust"]', 'cancelled', 1],
  ]) {
    const context = { needs: { changes: { outputs: { changes: languages } } } };
    const selected = (await evaluate(step.env.SELECTED, context)).coerceString();
    const run = runResult('codeql', step, { SELECTION_RESULT: selection, SELECTED: selected, JOB_RESULTS: analyze });
    assert.equal(run.status, status, `selection ${selection} ${languages}, analyze ${analyze}: ${run.stderr}`);
  }
});

test('automation changes exercise the selection tests, canary regression, and task syntax', () => {
  const workflow = load('.github/workflows/ci-automation.yml');
  const files = ['tests/github_actions/test_canary_publish.py', '.github/workflows/ci-selection.yml', '.github/filters/codeql.yml', '.config/mise/tasks/rust/coverage'];
  const catalogFiles = [
    'devops/docker/images/trogon-sandbox-celesto-worker/image.json',
    'devops/docker/images/trogon-sandbox-celesto-worker/Dockerfile',
  ];
  for (const event of ['push', 'pull_request']) {
    for (const file of [...files, ...catalogFiles]) assert.equal(matches(workflow.on[event].paths, [file]), true, file);
  }
  assert.equal(workflow.jobs.verify.steps.at(-1).run, 'mise run --skip-tools github:workflows:ci-automation:verify');
  const task = fs.readFileSync(path.join(root, '.config/mise/tasks/github/workflows/ci-automation/verify'), 'utf8');
  assert.match(task, /node --test tests\/github_actions\/test_ci_selection.mjs/);
  assert.match(task, /python3 -m unittest discover -s tests\/github_actions/);
  assert.match(task, /bash -n "\$task"/);
  assert.equal(JSON.parse(fs.readFileSync(new URL('./package.json', import.meta.url))).devDependencies.picomatch, '4.0.7');
});

test('no workflow reports the retired Rust, Go or Proto result checks', () => {
  for (const entry of fs.readdirSync(path.join(root, '.github/workflows'))) {
    for (const [id, job] of Object.entries(load(`.github/workflows/${entry}`).jobs)) {
      assert.ok(!['Rust result', 'Go result', 'Proto result'].includes(job.name), `${entry}/${id}`);
    }
  }
});

test('selection starts with approved actions and the repo-owned CLI', () => {
  const job = load('.github/workflows/ci-selection.yml').jobs.filter;
  const filter = job.steps.find((step) => step.id === 'filter');
  assert.equal(filter.uses, undefined);
  assert.equal(filter.run, 'mise run --skip-tools github:workflows:ci-selection:filter');
  assert.equal(filter.env.GH_TOKEN, '${{ github.token }}');
});

// Python tasks keep the language they were written in; their parsing logic has
// no reasonable bash equivalent.
const pythonTasks = new Set([
  '.config/mise/tasks/github/workflows/container-artifacts/image-matrices',
  '.config/mise/tasks/github/workflows/ci-bazel/cache-report',
  '.config/mise/tasks/github/workflows/ci-bazel/coverage-report',
  '.config/mise/tasks/github/workflows/ci-bazel/coverage-changed-lines',
  '.config/mise/tasks/github/workflows/ci-bazel/coverage-context',
  '.config/mise/tasks/github/workflows/ci-bazel/coverage-fork',
  '.config/mise/tasks/github/workflows/ci-bazel-fork-coverage/compare',
  '.config/mise/tasks/github/workflows/ci-bazel-fork-coverage/publish',
  '.config/mise/tasks/github/workflows/ci-bazel-result/invalidate',
  '.config/mise/tasks/github/workflows/ci-bazel-result/report',
  '.config/mise/tasks/github/workflows/ci-cargo/bazel-manual-tests',
  '.config/mise/tasks/github/workflows/ci-cargo/find-component-cache',
  '.config/mise/tasks/github/workflows/ci-sandbox-ratchets/file-sizes',
  '.config/mise/tasks/github/workflows/ci-sandbox-ratchets/ignored-tests',
  '.config/mise/tasks/github/workflows/release-artifacts/verify-agent-archive',
]);

function assertOwnedTask(run, kind, owner, where) {
  const pattern = new RegExp(`^mise run (?:--skip-tools )?(github:${kind}:${owner.replace(/[.-]/g, '\\$&')}:[a-z0-9-]+)$`);
  const componentTests = 'mise run --skip-tools github:workflows:ci-cargo:component-tests';
  const command = run === `${componentTests} -- --language-services` ? componentTests : run;
  const match = command.match(pattern);
  assert.ok(match, `${where} must run one github:${kind}:${owner} task, got ${JSON.stringify(run)}`);
  const file = `.config/mise/tasks/${match[1].replaceAll(':', '/')}`;
  assert.ok(fs.existsSync(path.join(root, file)), `${where} runs missing task ${file}`);
  assert.notEqual(fs.statSync(path.join(root, file)).mode & 0o111, 0, `${file} is executable`);
  const source = fs.readFileSync(path.join(root, file), 'utf8');
  if (pythonTasks.has(file)) {
    assert.match(source, /^#!\/usr\/bin\/env python3\n#MISE description="/, file);
  } else {
    assert.match(source, /^#!\/usr\/bin\/env bash\n#MISE description="[^"]+"\n(?:#MISE .*\n)*set -euo pipefail\n/, file);
  }
}

test('workflow and action steps each run one task owned by that workflow or action', () => {
  for (const entry of fs.readdirSync(path.join(root, '.github/workflows'))) {
    const owner = entry.replace(/\.ya?ml$/, '');
    for (const [id, job] of Object.entries(load(`.github/workflows/${entry}`).jobs)) {
      for (const step of job.steps ?? []) {
        if (step.run !== undefined) assertOwnedTask(step.run, 'workflows', owner, `${entry}/${id}`);
      }
    }
  }
  for (const owner of fs.readdirSync(path.join(root, '.github/actions'))) {
    const action = load(`.github/actions/${owner}/action.yml`);
    for (const step of action.runs.steps ?? []) {
      if (step.run !== undefined) assertOwnedTask(step.run, 'actions', owner, `actions/${owner}`);
    }
  }
  assert.equal(fs.existsSync(path.join(root, '.config/mise/tasks/github-actions')), false);
});

test('the Cargo-only matrix runs every shard of the manual tests task and no other', () => {
  const task = fs.readFileSync(path.join(root, '.config/mise/tasks/github/workflows/ci-cargo/bazel-manual-tests'), 'utf8');
  const shards = [...task.match(/^SHARDS = \{\n([\s\S]*?)^\}/m)[1].matchAll(/^    "([^"]+)":/gm)].map((match) => match[1]);
  assert.ok(shards.length > 0);
  const { jobs } = load('.github/workflows/ci-cargo.yml');
  assert.deepEqual([...jobs['manual-tests'].strategy.matrix.shard].sort(), [...shards, 'rest'].sort());
});

// Evaluating with no `runner`, `env` or `steps` context fails a rule that reads
// one, so a job saves on whichever runner it lands (#3683).
async function assertOnlyMainPushSaves(saveIf, context, savesOnMain, id) {
  const runs = [
    ['push', 'refs/heads/main', savesOnMain],
    ['pull_request', 'refs/pull/1/merge', false],
    ['merge_group', 'refs/heads/gh-readonly-queue/main/pr-1', false],
    ['push', 'refs/heads/feature', false],
    ['workflow_dispatch', 'refs/heads/main', false],
  ];
  for (const [event_name, ref, saves] of runs) {
    const value = await evaluate(saveIf, { ...context, github: { event_name, ref } });
    assert.equal(value.coerceString(), String(saves), `${id}: ${event_name} ${ref}`);
  }
}

test('each Cargo-only job keeps its rust-cache key and save rule through setup-cargo-only', async () => {
  const action = load('.github/actions/setup-cargo-only/action.yml');
  assert.deepEqual(Object.fromEntries(Object.entries(action.inputs).map(([name, input]) => [name, input.default])), {
    key: undefined, 'add-job-id-key': 'true', save: 'false',
  });
  const cache = action.runs.steps.find((step) => step.uses?.startsWith('Swatinem/rust-cache@'));
  const { 'save-if': saveIf } = cache.with;
  assert.deepEqual(cache.with, {
    'prefix-key': 'v1-cargo',
    key: '${{ inputs.key }}',
    'add-job-id-key': '${{ inputs.add-job-id-key }}',
    workspaces: 'rsworkspace -> target',
    'save-if': saveIf,
  });
  // A composite action reads every input as a string.
  await assertOnlyMainPushSaves(saveIf, { inputs: { save: 'true' } }, true, 'save: true');
  await assertOnlyMainPushSaves(saveIf, { inputs: { save: 'false' } }, false, 'save: false');
  const { jobs } = load('.github/workflows/ci-cargo.yml');
  const expected = {
    'wasm-components': { key: 'wasm-components' },
    'component-tests': { key: 'component-tests', 'add-job-id-key': false },
    'manual-tests': { key: 'manual-tests-${{ matrix.shard }}' },
    demo: { key: 'component-tests', 'add-job-id-key': false, save: false },
  };
  for (const [id, inputs] of Object.entries(expected)) {
    const setup = jobs[id].steps.filter((step) => step.uses === './.github/actions/setup-cargo-only');
    assert.equal(setup.length, 1, id);
    assert.deepEqual(setup[0].with, inputs, id);
    assert.equal(jobs[id].steps.some((step) => step.uses?.startsWith('Swatinem/rust-cache@')), false, id);
  }
});

test('Dylint saves its rust-cache from a push to main only', async () => {
  const { jobs } = load('.github/workflows/ci-dylint.yml');
  const cache = jobs.dylint.steps.find((step) => step.uses?.startsWith('Swatinem/rust-cache@'));
  await assertOnlyMainPushSaves(cache.with['save-if'], {}, true, 'dylint');
});

test('only a main push that found no harness components uploads them, under the key the build restores', async () => {
  const { steps } = load('.github/workflows/ci-cargo.yml').jobs['wasm-components'];
  const at = (predicate) => steps.findIndex(predicate);
  const find = at((step) => step.run?.endsWith('ci-cargo:find-component-cache'));
  const download = at((step) => step.uses?.startsWith('actions/download-artifact@'));
  const build = at((step) => step.run?.endsWith('ci-cargo:wasm-components'));
  const verify = at((step) => step.run?.endsWith('ci-cargo:verify-component-provenance'));
  const upload = at((step) => step.with?.name?.startsWith('harness-components-') && step.uses.startsWith('actions/upload-artifact@'));
  assert.ok(find >= 0 && find < download && download < build && build < verify && verify < upload);
  assert.equal(steps[find].id, 'component-cache');
  assert.equal(steps[download].id, 'component-download');
  assert.equal(steps[download].if, "${{ steps.component-cache.outputs.run-id != '' }}");
  assert.equal(steps[download]['continue-on-error'], true);
  assert.equal(steps[upload]['continue-on-error'], true);
  assert.equal(steps[build].env.TROGONAI_COMPONENT_CACHE, '${{ runner.temp }}/component-cache');
  for (const field of ['name', 'path']) assert.equal(steps[upload].with[field], steps[download].with[field]);
  assert.equal(steps[upload].with.path, `${steps[build].env.TROGONAI_COMPONENT_CACHE}/\${{ steps.component-cache.outputs.key }}`);
  const found = (key, outcome) => ({ steps: { 'component-cache': { outputs: { key } }, 'component-download': { outcome } } });
  await assertOnlyMainPushSaves(steps[upload].if, found('abc', 'skipped'), true, 'miss');
  await assertOnlyMainPushSaves(steps[upload].if, found('abc', 'failure'), true, 'failed download');
  await assertOnlyMainPushSaves(steps[upload].if, found('abc', 'success'), false, 'hit');
  await assertOnlyMainPushSaves(steps[upload].if, found('', 'skipped'), false, 'no key');
});

test('every Cargo-only job that loads the Wasm components verifies their provenance first', () => {
  const { jobs } = load('.github/workflows/ci-cargo.yml');
  for (const id of ['component-tests', 'manual-tests', 'demo']) {
    assert.equal(jobs[id].needs, 'wasm-components', id);
    const runs = jobs[id].steps.map((step) => step.run ?? '');
    const verify = runs.findIndex((run) => run.endsWith('ci-cargo:verify-component-provenance'));
    const download = jobs[id].steps.findIndex((step) => step.uses?.startsWith('actions/download-artifact@'));
    const tests = runs.findIndex((run) => /ci-cargo:(component-tests|bazel-manual-tests|demo)$/.test(run));
    assert.ok(download >= 0 && download < verify && verify < tests, id);
  }
});

test('InstaBox teardown preserves state until each ownership sweep succeeds', (t) => {
  const runnerTemp = fs.mkdtempSync(path.join(os.tmpdir(), 'instabox-recovery-'));
  t.after(() => fs.rmSync(runnerTemp, { recursive: true, force: true }));
  const bin = path.join(runnerTemp, 'bin');
  fs.mkdirSync(bin);
  fs.writeFileSync(path.join(bin, 'docker'), '#!/bin/sh\nexit 0\n', { mode: 0o755 });
  fs.writeFileSync(path.join(bin, 'cargo'), [
    '#!/bin/sh',
    'state="${TROGON_SANDBOX_INSTABOX_STATE_DIR##*/}"',
    'echo "$state" >> "$RUNNER_TEMP/recovered"',
    'test "$state" != instabox-worker-state',
    '',
  ].join('\n'), { mode: 0o755 });
  const stackState = path.join(runnerTemp, 'instabox-worker-state');
  const liveState = path.join(runnerTemp, 'instabox-live-state');
  const dockerState = path.join(runnerTemp, 'docker-worker-state');
  for (const state of [stackState, liveState, dockerState]) fs.mkdirSync(state);
  for (const state of [stackState, liveState]) fs.writeFileSync(path.join(state, 'owner'), 'fixture');

  const tasks = path.join(root, '.config/mise/tasks/github/workflows/sandbox-live-verification');
  const env = { PATH: `${bin}:${process.env.PATH}`, RUNNER_TEMP: runnerTemp };
  const teardown = spawnSync('bash', [path.join(tasks, 'teardown')], { cwd: root, env, encoding: 'utf8' });
  assert.equal(teardown.status, 0, teardown.stderr);
  assert.ok(fs.existsSync(path.join(stackState, 'owner')));
  assert.equal(fs.existsSync(dockerState), false);

  const recovery = spawnSync('bash', [path.join(tasks, 'instabox-live')], {
    cwd: root,
    env: { ...env, TROGON_SANDBOX_INSTABOX_LIVE_RECOVER_ONLY: '1' },
    encoding: 'utf8',
  });
  assert.equal(recovery.status, 1, recovery.stderr);
  assert.equal(fs.readFileSync(path.join(runnerTemp, 'recovered'), 'utf8'), 'instabox-worker-state\ninstabox-live-state\n');
  assert.ok(fs.existsSync(path.join(stackState, 'owner')));
  assert.equal(fs.existsSync(liveState), false);
});
