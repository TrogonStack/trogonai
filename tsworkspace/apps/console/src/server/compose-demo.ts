import { createPrivateKey, randomUUID, X509Certificate } from 'node:crypto';
import { closeSync, constants, fstatSync, openSync, readFileSync, renameSync, rmSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';

import { stringify } from 'smol-toml';
import { z } from 'zod';

import { deploymentSchema, type PlanDeployment } from '../plan-deployment.ts';
import { loadPlanDeployment } from './plan-config.ts';
import { openPlanInstallation, registrationSchema } from './plan-registrations.ts';

const slots = ['personal', 'work'] as const;
const metadata = z.strictObject({
  deployment: deploymentSchema,
  hostId: z.string().startsWith('urn:uuid:').length(45),
  personal: registrationSchema.optional(),
  work: registrationSchema.optional(),
});

const leaf = z.strictObject({
  cert: z.string().max(8192),
  key: z.string().max(8192),
  issuer: z.base64url().length(43),
});
const setup = z.strictObject({ metadata, leaf });

function requireValid(condition: boolean) {
  if (!condition) throw new Error('Invalid or conflicting Compose Console metadata');
}

function readPrivate(path: string) {
  const fd = openSync(path, constants.O_RDONLY | constants.O_NOFOLLOW | constants.O_NONBLOCK);
  try {
    const info = fstatSync(fd);
    requireValid(info.isFile() && info.uid === process.getuid?.() && !(info.mode & 0o077) && info.size <= 32768);
    return readFileSync(fd, 'utf8');
  } finally {
    closeSync(fd);
  }
}

function missing(error: unknown) {
  if ((error as NodeJS.ErrnoException).code !== 'ENOENT') throw error;
}

function matchesDeployment(current: PlanDeployment, incoming: PlanDeployment) {
  return (
    current.organization === incoming.organization &&
    current.environment === incoming.environment &&
    current.displayName === incoming.displayName
  );
}

type Metadata = z.infer<typeof metadata>;

export function registrationSnapshot(root: string, deployment: PlanDeployment, existing = false): Metadata {
  const { hostId, registrations } = openPlanInstallation(root, deployment, existing ? 'existing' : undefined);
  return { deployment, hostId, personal: registrations.get('personal'), work: registrations.get('work') };
}

function checkRegistrations(current: Metadata, data: Metadata) {
  requireValid(matchesDeployment(current.deployment, data.deployment) && data.hostId === current.hostId);
  for (const slot of slots) {
    const incoming = data[slot];
    const saved = current[slot];
    if (incoming && saved)
      requireValid(saved.clientId === incoming.clientId && saved.subjectHash === incoming.subjectHash);
  }
}

export function exportRegistrations(root: string, request: unknown) {
  const config = join(root, 'deployment.toml');
  readPrivate(config);
  const saved = registrationSnapshot(root, loadPlanDeployment(config), true);
  checkRegistrations(saved, metadata.parse(request));
  return saved;
}

export function saveRegistrations(root: string, deployment: PlanDeployment, input: unknown) {
  const data = metadata.parse(input);
  checkRegistrations(registrationSnapshot(root, deployment, true), data);
  const { hostId, registrations } = openPlanInstallation(root, deployment, 'existing');
  requireValid(data.hostId === hostId);
  for (const slot of slots) {
    const incoming = data[slot];
    if (incoming) registrations.save(slot, incoming);
  }
}

export function seedInstallation(root: string, input: unknown) {
  const data = metadata.parse(input);
  const config = join(root, 'deployment.toml');
  let first = false;
  try {
    readPrivate(config);
    requireValid(matchesDeployment(loadPlanDeployment(config), data.deployment));
  } catch (error) {
    missing(error);
    first = true;
  }

  if (first) openPlanInstallation(root, data.deployment, { seedHostId: data.hostId });
  saveRegistrations(root, data.deployment, data);

  if (first) {
    const { organization, environment, displayName } = data.deployment;
    const toml = stringify({
      deployment: { organization, environment },
      oauth: { application: { display_name: displayName } },
    });
    writeFileSync(config, toml, { flag: 'wx', mode: 0o600, flush: true });
  }
}

function certificate(pair: z.infer<typeof leaf>) {
  const cert = new X509Certificate(pair.cert);
  requireValid(
    !cert.ca && cert.checkHost('localhost') === 'localhost' && cert.checkPrivateKey(createPrivateKey(pair.key)),
  );
  return cert;
}

function savedLeaf(root: string) {
  return leaf.parse(JSON.parse(readPrivate(join(root, 'localhost-tls.json'))));
}

export function prepareCompose(root: string, input: unknown) {
  const data = setup.parse(input);
  const next = certificate(data.leaf);
  requireValid(Date.parse(next.validFrom) <= Date.now() && Date.parse(next.validTo) > Date.now());
  seedInstallation(root, data.metadata);
  // The dedicated Chrome profile pins the current leaf independently of the CA.
  try {
    const current = savedLeaf(root);
    const cert = certificate(current);
    if (
      current.issuer === data.leaf.issuer &&
      Date.parse(cert.validFrom) <= Date.now() &&
      Date.parse(cert.validTo) > Date.now() + 86400000
    )
      return;
  } catch (error) {
    missing(error);
  }

  const staging = join(root, randomUUID());
  writeFileSync(staging, JSON.stringify(data.leaf), { flag: 'wx', mode: 0o600, flush: true });
  try {
    renameSync(staging, join(root, 'localhost-tls.json'));
  } finally {
    rmSync(staging, { force: true });
  }
}

export function composeTLS(root: string) {
  const pair = savedLeaf(root);
  const cert = certificate(pair);
  requireValid(Date.parse(cert.validFrom) <= Date.now() && Date.parse(cert.validTo) > Date.now());
  return { cert: pair.cert, key: pair.key };
}

// Docker forwards loopback-published ports through the default bridge.
export function composeGateway(routes = readFileSync('/proc/net/route', 'utf8')) {
  for (const line of routes.split('\n')) {
    const [, destination, gateway, flags] = line.trim().split(/\s+/);
    if (destination !== '00000000' || !(Number.parseInt(flags, 16) & 2)) continue;
    if (/^[\da-fA-F]{8}$/.test(gateway) && gateway !== '00000000') {
      return [...Buffer.from(gateway, 'hex')].reverse().join('.');
    }
  }
  throw new Error('Missing Compose gateway');
}
