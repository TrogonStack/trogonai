import { randomUUID } from 'node:crypto';
import {
  closeSync,
  constants,
  fstatSync,
  linkSync,
  lstatSync,
  mkdirSync,
  openSync,
  readFileSync,
  unlinkSync,
  writeFileSync,
} from 'node:fs';
import { join } from 'node:path';

import { z } from 'zod';

import { deploymentKey, type PlanDeployment } from '../plan-deployment.ts';
import { localDeployment } from './plan-config.ts';

export const registrationSchema = z.strictObject({
  clientId: z
    .string()
    .regex(/^[A-Za-z0-9._~-]{1,256}$/)
    .refine((id) => id !== 'dynamic_agent_client'),
  subjectHash: z.base64url().length(43),
});
export type Registration = z.infer<typeof registrationSchema>;

const slotName = z.enum(['personal', 'work']);
type Slot = z.infer<typeof slotName>;
const record = z.strictObject({
  deployment: z.string().optional(),
  hostId: z.string().min(1).max(256),
  slot: slotName,
  registration: registrationSchema,
});

function invalid() {
  return new Error('Invalid local ChatGPT registration');
}

function privateDirectory(directory: string) {
  mkdirSync(directory, { recursive: true, mode: 0o700 });
  const dir = lstatSync(directory);
  if (!dir.isDirectory() || dir.uid !== process.getuid?.() || dir.mode & 0o077) throw invalid();

  return dir;
}

export function openPlanInstallation(
  root: string,
  deployment: PlanDeployment,
  mode?: { seedHostId: string } | 'existing',
) {
  const expectedHostId = typeof mode === 'object' ? mode.seedHostId : undefined;
  const expected = expectedHostId === undefined ? undefined : z.uuid().parse(expectedHostId.slice('urn:uuid:'.length));
  if (expected && expectedHostId !== 'urn:uuid:' + expected) throw invalid();
  privateDirectory(root);
  const key = deploymentKey(deployment);
  // Only the original local profile may open pre-deployment registrations.
  const scope = key === deploymentKey(localDeployment) ? undefined : key;
  const directory = scope ? join(root, 'plan-' + scope) : root;
  privateDirectory(directory);
  const path = join(directory, 'plan-host-id');
  try {
    if (mode !== 'existing') writeFileSync(path, expected ?? randomUUID(), { flag: 'wx', mode: 0o600 });
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code !== 'EEXIST') throw invalid();
  }
  const fd = openSync(path, constants.O_RDONLY | constants.O_NOFOLLOW | constants.O_NONBLOCK);
  try {
    const file = fstatSync(fd);
    if (!file.isFile() || file.uid !== process.getuid?.() || file.mode & 0o077 || file.size > 64) throw invalid();
    const id = readFileSync(fd, 'utf8').trim();
    if (!z.uuid().safeParse(id).success || (expected && expected !== id)) throw invalid();
    const hostId = 'urn:uuid:' + id;
    return { directory, hostId, registrations: planRegistrations(directory, hostId, scope) };
  } finally {
    closeSync(fd);
  }
}

export function planRegistrations(directory: string, hostId: string, deployment?: string) {
  const dir = privateDirectory(directory);

  function path(slot: Slot) {
    const current = lstatSync(directory);
    if (current.dev !== dir.dev || current.ino !== dir.ino || current.uid !== dir.uid || current.mode & 0o077)
      throw invalid();
    return join(directory, 'plan-registration-' + slotName.parse(slot) + '.json');
  }

  function read(slot: Slot): Registration | undefined {
    const target = path(slot);
    let fd: number;
    try {
      fd = openSync(target, constants.O_RDONLY | constants.O_NOFOLLOW | constants.O_NONBLOCK);
    } catch (error) {
      if ((error as NodeJS.ErrnoException).code === 'ENOENT') return undefined;
      throw invalid();
    }
    try {
      const file = fstatSync(fd);
      if (!file.isFile() || file.uid !== dir.uid || file.mode & 0o077 || file.size > 4096) throw invalid();
      const saved = record.parse(JSON.parse(readFileSync(fd, 'utf8')));
      if (saved.hostId !== hostId || saved.slot !== slot || saved.deployment !== deployment) throw invalid();
      return saved.registration;
    } catch {
      throw invalid();
    } finally {
      closeSync(fd);
    }
  }

  // Keep a verified registration across a failed write so a retry cannot create another client.
  const unsaved = new Map<Slot, Registration>();

  function get(slot: Slot): Registration | undefined {
    const pending = unsaved.get(slot);
    if (pending) save(slot, pending);
    return read(slot);
  }

  function save(slot: Slot, registration: Registration) {
    const parsed = record.safeParse({ hostId, deployment, slot, registration });
    if (!parsed.success) throw invalid();
    const pending = unsaved.get(slot);
    if (pending && (pending.clientId !== registration.clientId || pending.subjectHash !== registration.subjectHash))
      throw invalid();
    unsaved.set(slot, parsed.data.registration);
    const saved = read(slot);
    if (saved) {
      unsaved.delete(slot);
      if (saved.clientId !== registration.clientId || saved.subjectHash !== registration.subjectHash) throw invalid();
      return;
    }
    const target = path(slot);
    const temp = target + '.' + randomUUID();
    const fd = openSync(temp, 'wx', 0o600);
    try {
      writeFileSync(fd, JSON.stringify(parsed.data), { flush: true });
      // A hard link publishes the complete file without replacing a concurrent winner.
      try {
        linkSync(temp, target);
      } catch (error) {
        if ((error as NodeJS.ErrnoException).code !== 'EEXIST') throw error;
        const existing = read(slot);
        if (existing?.clientId !== registration.clientId || existing.subjectHash !== registration.subjectHash)
          throw invalid();
      }
      unsaved.delete(slot);
    } finally {
      closeSync(fd);
      unlinkSync(temp);
    }
  }

  return { get, save };
}
