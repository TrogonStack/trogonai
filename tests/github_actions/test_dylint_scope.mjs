import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { test } from 'node:test';
import { spawnSync } from 'node:child_process';
import yaml from 'js-yaml';
import { scope, packageName, ownerOf } from '../../.config/mise/lib/dylint-scope.mjs';

const root = fileURLToPath(new URL('../../', import.meta.url));
const tree = fs.mkdtempSync(path.join(os.tmpdir(), 'dylint-scope-'));
const write = (file, text) => {
  fs.mkdirSync(path.dirname(path.join(tree, file)), { recursive: true });
  fs.writeFileSync(path.join(tree, file), text);
};
const manifest = (name) => `[package]\nname = "${name}"\nversion = "0.1.0"\n\n[lib]\nname = "other_name"\n`;
write('rsworkspace/crates/sandbox/alpha/Cargo.toml', manifest('alpha'));
write('rsworkspace/crates/sandbox/beta/Cargo.toml', manifest('beta-pkg'));
write('rsworkspace/cli/gamma/Cargo.toml', manifest('gamma'));
write('rsworkspace/wasm-components/delta/Cargo.toml', manifest('delta'));
write('rsworkspace/dylints/trogonai_dylint/Cargo.toml', manifest('trogonai_dylint'));
const pr = (files, extra = {}) => scope({ files, event: 'pull_request', fullLabel: false, workspaceRoot: tree, ...extra });

test('a changed file maps to the nearest workspace member package', () => {
  assert.equal(packageName(manifest('x')), 'x');
  assert.equal(packageName('[workspace]\nmembers = []\n'), null);
  assert.equal(ownerOf('rsworkspace/crates/sandbox/alpha/src/deep/lib.rs', tree), 'alpha');
  assert.equal(ownerOf('rsworkspace/crates/sandbox/beta/Cargo.toml', tree), 'beta-pkg');
  assert.equal(ownerOf('rsworkspace/cli/gamma/tests/a.rs', tree), 'gamma');
  assert.equal(ownerOf('rsworkspace/wasm-components/delta/src/lib.rs', tree), 'delta');
  assert.equal(ownerOf('rsworkspace/crates/sandbox/gone/src/lib.rs', tree), null);
  assert.equal(ownerOf('rsworkspace/AGENTS.md', tree), null);
  assert.equal(ownerOf('docs/readme.md', tree), null);
});

test('a pull request lints only the packages it changes, sorted and deduplicated', () => {
  const result = pr([
    'rsworkspace/cli/gamma/src/main.rs', 'rsworkspace/crates/sandbox/alpha/src/a.rs',
    'rsworkspace/crates/sandbox/alpha/src/b.rs', 'README.md',
  ]);
  assert.deepEqual(result, { packages: 'alpha gamma', checkLockfile: false });
});

test('a pull request that changes no Rust package lints nothing', () => {
  assert.deepEqual(pr(['README.md', 'rsworkspace/AGENTS.md', '.github/workflows/ci-bazel.yml']), { packages: '', checkLockfile: false });
  assert.deepEqual(pr([]), { packages: '', checkLockfile: false });
});

test('changes to what every package is linted with select the whole workspace', () => {
  for (const file of [
    'rsworkspace/Cargo.toml', 'rsworkspace/rust-toolchain.toml', 'rsworkspace/dylints/trogonai_dylint/src/lib.rs',
    'rsworkspace/clippy.toml', '.github/workflows/ci-dylint.yml', '.github/actions/setup-rust/action.yml',
    '.config/mise/tasks/github/workflows/ci-dylint/rust-dylint', '.config/mise/lib/rustup-path.sh',
    '.config/mise/lib/dylint-target-lock.py',
  ]) {
    assert.deepEqual(pr([file, 'rsworkspace/cli/gamma/src/main.rs']), { packages: 'all', checkLockfile: true }, file);
  }
});

test('main, ci:full and an unreadable history select the whole workspace', () => {
  const all = { packages: 'all', checkLockfile: true };
  assert.deepEqual(scope({ files: [], event: 'push', fullLabel: false, workspaceRoot: tree }), all);
  assert.deepEqual(scope({ files: [], event: 'merge_group', fullLabel: false, workspaceRoot: tree }), all);
  assert.deepEqual(pr(['README.md'], { fullLabel: true }), all);
  assert.deepEqual(pr(null), all);
});

test('an unsafe package name is refused', () => {
  write('rsworkspace/cli/evil/Cargo.toml', manifest('a;b'));
  assert.throws(() => pr(['rsworkspace/cli/evil/src/main.rs']), /unsafe package name/);
});

test('the task writes the scope to the job output for a real merge commit', () => {
  const repo = fs.mkdtempSync(path.join(os.tmpdir(), 'dylint-scope-git-'));
  // Use the ambient identity when there is one; a runner has none.
  const ambient = spawnSync('git', ['config', 'user.email'], { encoding: 'utf8' }).stdout.trim() !== '';
  const identity = ambient ? [] : ['-c', 'user.name=t', '-c', 'user.email=t@example.com'];
  const git = (...args) => spawnSync('git', [...identity, ...args], { cwd: repo, encoding: 'utf8' });
  fs.cpSync(path.join(tree, 'rsworkspace'), path.join(repo, 'rsworkspace'), { recursive: true });
  fs.mkdirSync(path.join(repo, '.config/mise/lib'), { recursive: true });
  fs.copyFileSync(path.join(root, '.config/mise/lib/dylint-scope.mjs'), path.join(repo, '.config/mise/lib/dylint-scope.mjs'));
  git('init', '-q', '-b', 'yordis/ci-scope-fixture');
  git('add', '-A');
  git('commit', '-sqm', 'base');
  fs.appendFileSync(path.join(repo, 'rsworkspace/cli/gamma/Cargo.toml'), '# change\n');
  git('commit', '-sqam', 'change');
  const output = path.join(repo, '..', `out-${path.basename(repo)}`);
  const run = spawnSync(path.join(root, '.config/mise/tasks/github/workflows/ci-dylint/scope'), [], {
    cwd: repo, encoding: 'utf8',
    env: { ...process.env, GITHUB_WORKSPACE: repo, GITHUB_EVENT_NAME: 'pull_request', CI_FULL: 'false', GITHUB_OUTPUT: output },
  });
  assert.equal(run.status, 0, run.stderr);
  assert.equal(fs.readFileSync(output, 'utf8'), 'packages=gamma\ncheck-lockfile=false\n');
});

test('the Dylint workflow gates its expensive steps on the scope output', () => {
  const dylint = yaml.load(fs.readFileSync(path.join(root, '.github/workflows/ci-dylint.yml'), 'utf8'));
  assert.equal(dylint.jobs.dylint.needs, 'scope');
  const gated = (name) => dylint.jobs.dylint.steps.find((step) => step.name === name);
  const some = "${{ needs.scope.outputs.packages != '' }}";
  assert.equal(dylint.jobs.dylint.steps[0].if, some);
  for (const name of ['Setup Rust', 'Cache dependencies', 'Run repo Rust policy lints']) assert.equal(gated(name).if, some, name);
  assert.equal(gated('Check repo Rust policy lint crate builds from its lockfile').if, "${{ needs.scope.outputs.check-lockfile == 'true' }}");
  assert.equal(gated('Run repo Rust policy lints').env.DYLINT_PACKAGES, '${{ needs.scope.outputs.packages }}');
});
