import { spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { mkdirSync, mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

import { afterEach, beforeEach, expect, it } from 'vitest';

import { nodeLauncherEnv } from '../test/node-launcher-env.ts';

let home: string;

beforeEach(() => {
  home = mkdtempSync(join(tmpdir(), 'console-registration-'));
  mkdirSync(join(home, '.local', 'share', 'trogonai'), { recursive: true });
});

afterEach(() => rmSync(home, { recursive: true, force: true }));

function run(slot: string, input: unknown = null) {
  // Bazel's process.execPath wrapper needs environment variables this isolated child omits.
  const node = process.env.JS_BINARY__NODE_BINARY ?? process.execPath;
  return spawnSync(node, [join(import.meta.dirname, 'integration-registration.ts')], {
    encoding: 'utf8',
    input: JSON.stringify(input),
    env: { ...nodeLauncherEnv, HOME: home, TROGONAI_CHATGPT_SLOT: slot },
  });
}

it('keeps Work and Personal isolated and refuses to replace another registration', () => {
  const first = run('personal');
  expect(first.status).toBe(0);
  const { hostId } = JSON.parse(first.stdout);
  const registration = {
    clientId: 'registered',
    subjectHash: createHash('sha256').update('subject').digest('base64url'),
  };
  expect(run('personal', [hostId, registration]).status).toBe(0);
  expect(JSON.parse(run('work').stdout)).toEqual({
    organization: 'trogonai',
    environment: 'local',
    displayName: 'TrogonAI Local',
    hostId,
    slot: 'work',
  });
  expect(run('work', [hostId, { ...registration, clientId: 'other' }]).status).toBe(0);
  expect(run('personal', [hostId, { ...registration, clientId: 'other' }]).status).toBe(1);
  expect(JSON.parse(run('personal').stdout).registration).toEqual(registration);
});

it('rejects malformed input, unsupported slots and foreign installations', () => {
  const { hostId } = JSON.parse(run('work').stdout);
  for (const result of [run('other'), run('work', ['foreign', {}]), run('work', [hostId, { extra: true }])]) {
    expect(result.status).toBe(1);
    expect(result.stdout).toBe('');
  }
  expect(JSON.parse(run('work').stdout).registration).toBeUndefined();
});
