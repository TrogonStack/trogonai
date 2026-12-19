import assert from 'node:assert/strict';
import { mkdtempSync, readFileSync, renameSync, rmSync, statSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';

import { bootstrap } from './bootstrap.mjs';

function volumes(t) {
  const dir = mkdtempSync(join(tmpdir(), 'demo-custody-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  return { envelope: join(dir, 'bootstrap'), wrapping: join(dir, 'wrapping') };
}

function issuer(onInit = () => {}) {
  let initialized = false;
  return async (path, body) => {
    if (path === 'sys/init' && !body) return { initialized };
    if (path === 'sys/init') {
      onInit();
      initialized = true;
      return { keys: ['fixture'], root_token: 'fixture' };
    }
    if (path === 'sys/seal-status') return { sealed: false };
    if (path === 'sys/health') return {};
    if (path === 'sys/mounts') return { 'secret/': { type: 'kv', options: { version: '2' } } };
    assert.fail('Unexpected request');
  };
}

test('reserves both private files before initialization and reopens the same authority', async (t) => {
  const files = volumes(t);
  const request = issuer(() => {
    for (const file of Object.values(files)) assert.equal(statSync(file).mode & 0o777, 0o600);
    assert.equal(statSync(files.wrapping).size, 32);
    assert.equal(statSync(files.envelope).size, 0);
  });
  const first = await bootstrap({ ...files, request, provision: true });
  const reopened = await bootstrap({ ...files, request, provision: false });
  assert.ok(first.seed && first.seed === reopened.seed && first.admin === reopened.admin);
});

test('an ordinary open cannot provision empty custody volumes', async (t) => {
  const files = volumes(t);
  const initialize = t.mock.fn();
  await assert.rejects(bootstrap({ ...files, request: issuer(initialize), provision: false }));
  assert.equal(initialize.mock.callCount(), 0);
  for (const file of Object.values(files)) assert.throws(() => statSync(file), { code: 'ENOENT' });
});

test('a mismatched wrapping volume cannot reopen the saved authority', async (t) => {
  const files = volumes(t);
  const other = volumes(t);
  const request = issuer();
  await bootstrap({ ...files, request, provision: true });
  await bootstrap({ ...other, request: issuer(), provision: true });
  await assert.rejects(bootstrap({ envelope: files.envelope, wrapping: other.wrapping, request, provision: false }));
});

for (const existing of ['envelope', 'wrapping']) {
  test('refuses an existing ' + existing + ' before initialization', async (t) => {
    const files = volumes(t);
    writeFileSync(files[existing], 'existing', { flag: 'wx', mode: 0o600 });
    const initialize = t.mock.fn();
    await assert.rejects(bootstrap({ ...files, request: issuer(initialize), provision: true }));
    assert.equal(initialize.mock.callCount(), 0);
    assert.ok(readFileSync(files[existing], 'utf8') === 'existing');
  });
}

test('writes only to the reserved envelope if its path changes during initialization', async (t) => {
  const files = volumes(t);
  const original = files.envelope + '.original';
  const request = issuer(() => {
    renameSync(files.envelope, original);
    writeFileSync(files.envelope, 'replacement', { flag: 'wx', mode: 0o600 });
  });
  await assert.rejects(bootstrap({ ...files, request, provision: true }));
  assert.ok(readFileSync(files.envelope, 'utf8') === 'replacement');
  assert.ok(statSync(original).size > 0);
});
