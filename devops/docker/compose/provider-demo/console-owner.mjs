import { randomUUID } from 'node:crypto';
import { linkSync, readFileSync, unlinkSync, writeFileSync } from 'node:fs';
import { isDeepStrictEqual } from 'node:util';

import { issuerURL, realm, realmName } from './realm.mjs';

function existing(path) {
  try {
    return JSON.parse(readFileSync(path, 'utf8'));
  } catch (error) {
    if (error.code !== 'ENOENT') throw error;
  }
}

// A restart after either publish reuses the same installation-specific subject.
function publish(path, value) {
  const pending = path + '.' + randomUUID();
  writeFileSync(pending, JSON.stringify(value), { flag: 'wx', mode: 0o400, flush: true });
  try {
    linkSync(pending, path);
  } finally {
    unlinkSync(pending);
  }
}

// Existing demos pinned the owner in the original Keycloak realm. Reuse
// only that identity, leaving the original database and custody record intact.
function ownerIdentity(record, fixture) {
  if (record.definition === undefined) return record;
  const { issuer, origin, definition } = record;
  const [owner, other] = definition.users;
  if (
    definition.realm !== realmName ||
    definition.users.length !== (fixture ? 2 : 1) ||
    owner.username !== 'owner' ||
    (fixture && other.username !== 'other') ||
    record.subject !== undefined ||
    record.otherSubject !== undefined
  )
    throw new Error('Invalid legacy Console owner');
  return { issuer, origin, subject: owner.id, ...(fixture && { otherSubject: other.id }) };
}

export async function provisionOwner(
  store,
  {
    origin = 'https://localhost:' + (process.env.TROGONAI_LOCAL_CONSOLE_PORT ?? '8444'),
    issuer = issuerURL(),
    project = process.env.PROVIDER_DEMO_TEST_PROJECT,
    directory = '/issuer/import',
    trust = '/public',
  } = {},
) {
  const fixture = project !== undefined;
  if (fixture && !/^trogonai-provider-demo-check-[a-z0-9]+$/.test(project)) throw new Error();
  const definitionPath = directory + '/' + realmName + '-realm.json';
  const policyPath = trust + '/owner.json';
  const definition = existing(definitionPath);
  const owner = existing(policyPath);
  let record = await store.read();
  if (!record) {
    if (owner !== undefined || definition !== undefined) throw new Error();
    record = {
      issuer,
      origin,
      subject: randomUUID(),
      ...(fixture && { otherSubject: randomUUID() }),
    };
    await store.create(record);
  }
  const identity = ownerIdentity(record, fixture);
  if (identity.issuer !== issuer || identity.origin !== origin || fixture !== (identity.otherSubject !== undefined))
    throw new Error('Console installation mismatch');
  const policy = { issuer, origin, subject: identity.subject };
  const expected = realm(origin, identity.subject, identity.otherSubject);
  if (
    (definition !== undefined && !isDeepStrictEqual(definition, expected)) ||
    (owner !== undefined && !isDeepStrictEqual(owner, policy))
  )
    throw new Error('Console volume mismatch');
  if (definition === undefined) publish(definitionPath, expected);
  if (owner === undefined) publish(policyPath, policy);
}
