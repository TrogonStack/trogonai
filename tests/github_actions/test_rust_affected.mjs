import assert from 'node:assert/strict';
import { test } from 'node:test';
import { affected } from '../../.config/mise/lib/rust-affected.mjs';

// top -> mid -> base; lone stands alone; external crates are not members.
const members = [
  { name: 'base', dir: 'rsworkspace/crates/core/base', deps: ['serde'] },
  { name: 'mid', dir: 'rsworkspace/crates/core/mid', deps: ['base', 'tokio'] },
  { name: 'top', dir: 'rsworkspace/cli/top', deps: ['mid'] },
  { name: 'lone', dir: 'rsworkspace/crates/other/lone', deps: [] },
  { name: 'inner', dir: 'rsworkspace/crates/other/lone/inner', deps: [] },
];
const run = (files, extra = {}) => affected({ files, members, ...extra });

test('a changed package pulls in its transitive workspace dependents', () => {
  assert.deepEqual(run(['rsworkspace/crates/core/base/src/lib.rs']), {
    changed: ['base'], dependents: ['mid', 'top'], workspaceWide: [],
  });
});

test('--no-dependents keeps only the changed packages', () => {
  assert.deepEqual(run(['rsworkspace/crates/core/base/src/lib.rs'], { dependents: false }).dependents, []);
});

test('a dependent that also changed is listed once, as changed', () => {
  const result = run(['rsworkspace/crates/core/base/src/lib.rs', 'rsworkspace/cli/top/src/main.rs']);
  assert.deepEqual(result.changed, ['base', 'top']);
  assert.deepEqual(result.dependents, ['mid']);
});

test('a nested package owns its own files', () => {
  assert.deepEqual(run(['rsworkspace/crates/other/lone/inner/src/lib.rs']).changed, ['inner']);
  assert.deepEqual(run(['rsworkspace/crates/other/lone/src/lib.rs']).changed, ['lone']);
});

test('files outside any package select nothing but workspace-wide files are reported', () => {
  assert.deepEqual(run(['README.md', 'rsworkspace/Cargo.lock', 'rsworkspace/crates/core/based/x.rs']), {
    changed: [], dependents: [], workspaceWide: ['rsworkspace/Cargo.lock'],
  });
});
