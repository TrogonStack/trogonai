import assert from 'node:assert/strict';
import childProcess from 'node:child_process';
import { EventEmitter } from 'node:events';
import { readFileSync, statSync } from 'node:fs';
import { open } from 'node:fs/promises';
import { syncBuiltinESMExports } from 'node:module';
import { tmpdir } from 'node:os';
import { dirname } from 'node:path';
import { test } from 'node:test';

test('the SPIRE agent receives the trust bundle in a private per-launch directory', async (t) => {
  const config = readFileSync(new URL('./spire-agent.conf', import.meta.url), 'utf8');
  assert.match(config, /trust_bundle_path = "\$SPIRE_TRUST_BUNDLE"/);

  const mask = process.umask();
  t.after(() => {
    process.umask(mask);
    t.mock.restoreAll();
    syncBuiltinESMExports();
  });
  let agent;
  t.mock.method(childProcess, 'spawn', (binary, args, { env }) => {
    if (binary === 'spire-agent') agent = { args, env };
    return new EventEmitter();
  });
  t.mock.method(childProcess, 'execFileSync', (_, [command]) =>
    command === 'token' ? JSON.stringify({ value: 'fixture' }) : 'test bundle',
  );
  syncBuiltinESMExports();
  await import('./identity-server.mjs');

  assert.ok(agent.args.includes('-expandEnv'));
  const bundlePath = agent.env.SPIRE_TRUST_BUNDLE;
  const directory = dirname(bundlePath);
  assert.equal(dirname(directory), tmpdir());
  await using bundle = await open(bundlePath, 'r');
  assert.equal(statSync(directory).mode & 0o777, 0o700);
  assert.equal((await bundle.stat()).mode & 0o777, 0o600);
  assert.equal(await bundle.readFile('utf8'), 'test bundle');
});
