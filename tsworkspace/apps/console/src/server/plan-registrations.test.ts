import { createHash } from 'node:crypto';
import {
  chmodSync,
  copyFileSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  rmSync,
  statSync,
  symlinkSync,
  writeFileSync,
} from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

import { afterEach, beforeEach, expect, it } from 'vitest';

import { openPlanInstallation, planRegistrations } from './plan-registrations';

const registration = {
  clientId: 'issued-client',
  subjectHash: createHash('sha256').update('example').digest('base64url'),
};
let root: string;
let directory: string;
let personal: string;

beforeEach(() => {
  root = mkdtempSync(join(tmpdir(), 'plan-registrations-'));
  directory = join(root, 'console');
  personal = join(directory, 'plan-registration-personal.json');
});

afterEach(() => rmSync(root, { recursive: true, force: true }));

it('loads only registration metadata on restart and keeps each slot private', () => {
  const store = planRegistrations(directory, 'host');
  expect(store.get('personal')).toBeUndefined();
  store.save('personal', registration);
  expect(store.get('work')).toBeUndefined();
  store.save('work', { ...registration, clientId: 'another-client' });
  const reopened = planRegistrations(directory, 'host');
  expect(reopened.get('personal')).toEqual(registration);
  expect(reopened.get('work')?.clientId).toBe('another-client');
  expect(statSync(directory).mode & 0o777).toBe(0o700);
  expect(statSync(personal).mode & 0o777).toBe(0o600);
  expect(JSON.parse(readFileSync(personal, 'utf8'))).toEqual({ hostId: 'host', slot: 'personal', registration });
});

it('accepts identical saves and rejects conflicting registrations without replacing the first record', () => {
  const first = planRegistrations(directory, 'host');
  const second = planRegistrations(directory, 'host');
  expect(second.get('personal')).toBeUndefined();
  first.save('personal', registration);
  const inode = statSync(personal).ino;
  second.save('personal', registration);
  expect(() => second.save('personal', { ...registration, clientId: 'different' })).toThrow();
  expect(() =>
    second.save('personal', { ...registration, subjectHash: createHash('sha256').update('other').digest('base64url') }),
  ).toThrow();
  expect(statSync(personal).ino).toBe(inode);
  expect(first.get('personal')).toEqual(registration);
  expect(readdirSync(directory)).toEqual(['plan-registration-personal.json']);
});

it('rejects a registration copied to another installation or slot', () => {
  const store = planRegistrations(directory, 'host');
  store.save('personal', registration);
  copyFileSync(personal, join(directory, 'plan-registration-work.json'));
  expect(() => store.get('work')).toThrow();
  expect(() => planRegistrations(directory, 'different').get('personal')).toThrow();
});

it.each([
  { ...registration, clientId: 'dynamic_agent_client' },
  { ...registration, clientId: 'bad id' },
  { ...registration, subjectHash: 'invalid' },
  { ...registration, extra: true },
])('rejects invalid registration data before saving or reusing it', (invalid) => {
  const store = planRegistrations(directory, 'host');
  expect(() => store.save('personal', invalid)).toThrow();
  expect(store.get('personal')).toBeUndefined();
  writeFileSync(personal, JSON.stringify({ hostId: 'host', slot: 'personal', registration: invalid }), { mode: 0o600 });
  expect(() => store.get('personal')).toThrow();
});

it('does not replace unreadable or malformed data with a new registration', () => {
  const store = planRegistrations(directory, 'host');
  writeFileSync(personal, '{', { mode: 0o600 });
  expect(() => store.get('personal')).toThrow();
  expect(() => store.save('personal', registration)).toThrow();
  expect(readFileSync(personal, 'utf8')).toBe('{');
});

it('refuses public files, public directories and symlinks', () => {
  const store = planRegistrations(directory, 'host');
  store.save('personal', registration);
  chmodSync(personal, 0o644);
  expect(() => store.get('personal')).toThrow();
  chmodSync(personal, 0o600);
  const alias = join(root, 'alias');
  symlinkSync(directory, alias);
  expect(() => planRegistrations(alias, 'host').get('personal')).toThrow();
  symlinkSync(personal, join(directory, 'plan-registration-work.json'));
  expect(() => store.get('work')).toThrow();
  chmodSync(directory, 0o755);
  expect(() => store.get('personal')).toThrow();
  expect(() => store.save('personal', registration)).toThrow();
  expect(() => planRegistrations(directory, 'host').get('personal')).toThrow();
});

it('rejects copied registrations even if both the host ID and registration file were copied', () => {
  const dev = { organization: 'acme', environment: 'dev', displayName: 'Acme' };
  const prod = { ...dev, environment: 'production' };
  const first = openPlanInstallation(directory, dev);
  first.registrations.save('personal', registration);
  const second = openPlanInstallation(directory, prod);
  expect(second.registrations.get('personal')).toBeUndefined();
  for (const file of ['plan-host-id', 'plan-registration-personal.json']) {
    copyFileSync(join(directory, 'plan-acme.dev', file), join(directory, 'plan-acme.production', file));
  }
  const copied = openPlanInstallation(directory, prod);
  expect(() => copied.registrations.get('personal')).toThrow();
});
