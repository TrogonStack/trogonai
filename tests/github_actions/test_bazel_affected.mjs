import assert from 'node:assert/strict';
import { test } from 'node:test';
import { bazelAffected, consumers, lockPackages } from '../../.config/mise/lib/bazel-affected.mjs';

// base -> wrapper -> leaf; top -> base; lone uses neither. wrapper is external.
const members = ['base', 'top', 'lone'].map((name) => ({ name, dir: `rsworkspace/crates/${name}` }));
const entry = (name, version, deps = [], source = true) => [
  '[[package]]',
  `name = "${name}"`,
  `version = "${version}"`,
  ...(source ? ['source = "registry+https://example.test"'] : []),
  ...(deps.length > 0 ? ['dependencies = [', ...deps.map((dep) => ` "${dep}",`), ']'] : []),
  '',
].join('\n');
const lock = (leaf, { baseDeps = ['wrapper'] } = {}) => [
  entry('base', '0.1.0', baseDeps, false),
  entry('leaf', leaf),
  entry('lone', '0.1.0', ['other 1.0.0'], false),
  entry('other', '1.0.0'),
  entry('other', '2.0.0'),
  entry('top', '0.1.0', ['base'], false),
  entry('wrapper', '1.0.0', ['leaf']),
].join('\n');

const moduleLock = (spec, inputs = [], hub = 'crates') => JSON.stringify({
  moduleExtensions: {
    '@@rules_rust+//crate_universe:extensions.bzl%crate': {
      general: { generatedRepoSpecs: { [`${hub}__leaf-1.0.0`]: spec }, recordedInputs: inputs },
    },
  },
});

const run = (files, contents = {}) => bazelAffected({ files, members, read: (file) => contents[file] });
const locks = (before, after) => ({ 'rsworkspace/Cargo.lock': [before, after] });

test('a member manifest selects that member alone, not its dependents', () => {
  assert.deepEqual(run(['rsworkspace/crates/base/Cargo.toml']), ['rsworkspace/crates/base']);
});

test('sources and manifests nested under a member select nothing', () => {
  assert.deepEqual(run(['rsworkspace/crates/base/src/lib.rs', 'rsworkspace/crates/base/fixture/Cargo.toml']), []);
});

test('a locked bump reaches the nearest member through external packages', () => {
  assert.deepEqual(run(['rsworkspace/Cargo.lock'], locks(lock('1.0.0'), lock('1.0.1'))), ['rsworkspace/crates/base']);
});

test('a member whose locked dependencies change is selected', () => {
  const after = lock('1.0.0', { baseDeps: ['wrapper', 'other 2.0.0'] });
  assert.deepEqual(run(['rsworkspace/Cargo.lock'], locks(lock('1.0.0'), after)), ['rsworkspace/crates/base']);
});

test('a dependency listed with its version resolves to that version', () => {
  const packages = lockPackages(lock('1.0.0'));
  assert.deepEqual(consumers(packages, ['other 1.0.0'], ['lone']), ['lone']);
  assert.deepEqual(consumers(packages, ['other 2.0.0'], ['lone']), []);
});

test('a module lock change selects the consumers of a changed crate repository', () => {
  const contents = {
    'rsworkspace/Cargo.lock': [lock('1.0.0'), lock('1.0.0')],
    'MODULE.bazel.lock': [moduleLock({ patch: 'a' }), moduleLock({ patch: 'b' })],
  };
  assert.deepEqual(run(['MODULE.bazel.lock'], contents), ['rsworkspace/crates/base']);
});

test('a changed wasm crate repository selects the same consumers', () => {
  const wasm = (patch) => moduleLock({ patch }, [], 'crates_wasm');
  const contents = {
    'rsworkspace/Cargo.lock': [lock('1.0.0'), lock('1.0.0')],
    'MODULE.bazel.lock': [wasm('a'), wasm('b')],
  };
  assert.deepEqual(run(['MODULE.bazel.lock'], contents), ['rsworkspace/crates/base']);
});

test('a module lock change selects a member whose recorded manifest hash changed', () => {
  const input = (hash) => `FILE:@@//rsworkspace/crates/lone/Cargo.toml ${hash}`;
  const contents = {
    'rsworkspace/Cargo.lock': [lock('1.0.0'), lock('1.0.0')],
    'MODULE.bazel.lock': [moduleLock({}, [input('a')]), moduleLock({}, [input('b')])],
  };
  assert.deepEqual(run(['MODULE.bazel.lock'], contents), ['rsworkspace/crates/lone']);
});

test('a module lock change outside the crate extension selects nothing', () => {
  const contents = {
    'rsworkspace/Cargo.lock': [lock('1.0.0'), lock('1.0.0')],
    'MODULE.bazel.lock': [moduleLock({}), moduleLock({})],
  };
  assert.deepEqual(run(['MODULE.bazel.lock'], contents), []);
});
