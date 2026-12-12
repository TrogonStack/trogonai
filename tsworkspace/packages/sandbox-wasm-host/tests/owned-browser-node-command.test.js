import assert from 'node:assert/strict';
import test from 'node:test';

import { nodeCommand } from './owned-browser-node-command.js';

test('host fixtures keep the current Node executable and caller arguments', () => {
  const args = ['fixture.mjs', 'argument'];
  assert.deepEqual(nodeCommand(args, {}), { executable: process.execPath, args });
});

test('rules_js fixtures use the underlying binary and retain the declared require patch', () => {
  assert.deepEqual(
    nodeCommand(['fixture.mjs', 'argument'], {
      JS_BINARY__NODE_BINARY: '/synthetic/bin/node',
      JS_BINARY__NODE_PATCHES: '/synthetic/node-patches.cjs',
    }),
    {
      executable: '/synthetic/bin/node',
      args: ['--require', '/synthetic/node-patches.cjs', 'fixture.mjs', 'argument'],
    },
  );
});

test('an underlying binary without a declared patch adds no require argument', () => {
  assert.deepEqual(nodeCommand(['fixture.mjs'], { JS_BINARY__NODE_BINARY: '/synthetic/bin/node' }), {
    executable: '/synthetic/bin/node',
    args: ['fixture.mjs'],
  });
});

test('the default command reads the inherited rules_js environment', () => {
  const keys = ['JS_BINARY__NODE_BINARY', 'JS_BINARY__NODE_PATCHES'];
  const previous = keys.map((key) => process.env[key]);
  try {
    process.env.JS_BINARY__NODE_BINARY = '/synthetic/bin/node';
    process.env.JS_BINARY__NODE_PATCHES = '/synthetic/node-patches.cjs';
    assert.deepEqual(nodeCommand(['fixture.mjs']), {
      executable: '/synthetic/bin/node',
      args: ['--require', '/synthetic/node-patches.cjs', 'fixture.mjs'],
    });
  } finally {
    keys.forEach((key, index) => {
      if (previous[index] === undefined) delete process.env[key];
      else process.env[key] = previous[index];
    });
  }
});
