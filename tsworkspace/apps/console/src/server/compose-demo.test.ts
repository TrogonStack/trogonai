import { createHash, randomUUID } from 'node:crypto';
import { mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

import { expect, it, onTestFinished } from 'vitest';

import {
  composeGateway,
  exportRegistrations,
  registrationSnapshot,
  saveRegistrations,
  seedInstallation,
} from './compose-demo';
import { loadPlanDeployment, localDeployment } from './plan-config';
import { openPlanInstallation } from './plan-registrations';

const registration = {
  clientId: 'fixture',
  subjectHash: createHash('sha256').update('example').digest('base64url'),
};

function fixture() {
  const dir = mkdtempSync(join(tmpdir(), 'console-setup-'));
  onTestFinished(() => rmSync(dir, { recursive: true, force: true }));
  const directory = join(dir, 'console');
  const metadata = { deployment: localDeployment, hostId: 'urn:uuid:' + randomUUID() };
  const open = () => openPlanInstallation(directory, metadata.deployment);
  return { directory, metadata, open };
}

it('seeds exactly the supplied metadata and retains registrations later made inside the demo', () => {
  const { directory, metadata, open } = fixture();
  const input = { ...metadata, work: registration };
  seedInstallation(directory, input);
  expect(open().hostId).toBe(metadata.hostId);
  expect(open().registrations.get('personal')).toBeUndefined();
  const other = { ...registration, clientId: 'other' };
  open().registrations.save('personal', other);
  seedInstallation(directory, input);
  expect(open().registrations.get('personal')).toEqual(other);
  expect(open().registrations.get('work')).toEqual(registration);
});

it('refuses a different host, deployment or conflicting registration before adding any missing slot', () => {
  const { directory, metadata, open } = fixture();
  seedInstallation(directory, { ...metadata, work: registration });
  for (const change of [
    { hostId: 'urn:uuid:' + randomUUID() },
    { deployment: { ...localDeployment, environment: 'other' } },
    { deployment: { ...localDeployment, displayName: 'Other' } },
    { work: { ...registration, clientId: 'different' } },
    { work: { ...registration, subjectHash: 'a'.repeat(43) } },
  ]) {
    expect(() => seedInstallation(directory, { ...metadata, personal: registration, ...change })).toThrow();
    expect(open().registrations.get('personal')).toBeUndefined();
    expect(open().registrations.get('work')).toEqual(registration);
    expect(open().hostId).toBe(metadata.hostId);
    expect(loadPlanDeployment(join(directory, 'deployment.toml'))).toEqual(metadata.deployment);
  }
});

it('preserves non-default deployment settings, including quoting', () => {
  const { directory, metadata } = fixture();
  const deployment = { organization: 'example', environment: 'test', displayName: 'Demo "Test"' };
  seedInstallation(directory, { ...metadata, deployment, personal: registration });
  expect(loadPlanDeployment(join(directory, 'deployment.toml'))).toEqual(deployment);
  expect(openPlanInstallation(directory, deployment).registrations.get('personal')).toEqual(registration);
  expect(openPlanInstallation(directory, localDeployment).registrations.get('personal')).toBeUndefined();
});

it('refuses extra data on the provisioning channel and non-issued clients', () => {
  const { directory, metadata } = fixture();
  for (const change of [
    { extra: true },
    { personal: { ...registration, extra: true } },
    { work: { ...registration, clientId: 'dynamic_agent_client' } },
    { hostId: 'urn:uuid:' + 'a'.repeat(36) },
  ]) {
    expect(() => seedInstallation(directory, { ...metadata, ...change })).toThrow();
  }
});

it('identifies the default bridge address and requires a gateway entry', () => {
  const route = 'eth0\t00000000\t010010AC\t0003\t0';
  expect(composeGateway(route)).toBe('172.16.0.1');
  for (const invalid of ['', route.replace('0003', '0001'), route.replace('010010AC', '00000000')]) {
    expect(() => composeGateway(invalid)).toThrow();
  }
});

it('exports only matching public registration metadata before an explicit volume reset', () => {
  const { directory: local } = fixture();
  const { directory: volume } = fixture();
  const first = openPlanInstallation(local, localDeployment);
  first.registrations.save('personal', registration);
  const initial = registrationSnapshot(local, localDeployment);
  seedInstallation(volume, initial);
  const newWork = { ...registration, clientId: 'another-client' };
  openPlanInstallation(volume, localDeployment).registrations.save('work', newWork);
  const exported = exportRegistrations(volume, initial);
  expect(exported).toEqual({ ...initial, work: newWork });
  saveRegistrations(local, localDeployment, exported);
  saveRegistrations(local, localDeployment, exported);
  expect(registrationSnapshot(local, localDeployment)).toEqual(exported);
});

it('fails closed on an absent, foreign, conflicting or malformed volume at reset', () => {
  const { directory, metadata } = fixture();
  expect(() => saveRegistrations(directory, localDeployment, metadata)).toThrow();
  expect(() => exportRegistrations(directory, metadata)).toThrow();
  seedInstallation(directory, { ...metadata, work: registration });
  for (const change of [
    { hostId: 'urn:uuid:' + randomUUID() },
    { deployment: { ...localDeployment, organization: 'other' } },
    { work: { ...registration, clientId: 'unused' } },
    { extra: true },
  ]) {
    const input = { ...metadata, personal: registration, ...change };
    expect(() => saveRegistrations(directory, localDeployment, input)).toThrow();
    expect(() => exportRegistrations(directory, input)).toThrow();
    expect(registrationSnapshot(directory, localDeployment).personal).toBeUndefined();
  }
});
