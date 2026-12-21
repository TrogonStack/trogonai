import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { mkdtempSync, readFileSync, rmSync, statSync, unlinkSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';

import { ownerStore } from './bootstrap.mjs';
import { provisionOwner } from './console-owner.mjs';
import { ownerUsername } from './realm.mjs';

function installation(t) {
  const directory = mkdtempSync(join(tmpdir(), 'console-owner-'));
  t.after(() => rmSync(directory, { recursive: true, force: true }));
  const config = {
    directory,
    trust: directory,
    origin: 'https://localhost:8444',
    issuer: 'https://login.localhost:18447/realms/trogonai',
  };
  let data;
  let writes = 0;
  const store = ownerStore(undefined, async (path, body, _, method, optional) => {
    assert.equal(path, 'secret/data/provider-demo/console-owner');
    if (method === 'GET') {
      assert.ok(optional && !body);
      return data && { data: { metadata: { version: 1 }, data: structuredClone(data) } };
    }
    assert.equal(method, 'POST');
    assert.deepEqual(body.options, { cas: 0 });
    if (data) throw new Error('Concurrent create');
    data = structuredClone(body.data);
    writes++;
    return { data: { version: 1 } };
  });
  return {
    config,
    store,
    writes: () => writes,
    definition: join(directory, 'trogonai-realm.json'),
    policy: join(directory, 'owner.json'),
  };
}

test('first boot pins a unique subject without storing a recoverable password', async (t) => {
  const { config, store, definition, policy, writes } = installation(t);
  await provisionOwner(store, config);
  const saved = await store.read();
  const another = installation(t);
  await provisionOwner(another.store, another.config);
  assert.notEqual(saved.subject, (await another.store.read()).subject);
  assert.deepEqual(Object.keys(saved).sort(), ['issuer', 'origin', 'subject']);
  const imported = JSON.parse(readFileSync(definition));
  assert.equal(imported.users.length, 1);
  assert.equal(imported.users[0].id, saved.subject);
  assert.equal(imported.users[0].username, ownerUsername);
  assert.deepEqual(imported.users[0].credentials, [
    { type: 'password', value: '${TROGONAI_DEMO_PASSWORD}', temporary: false },
  ]);
  for (const path of [definition, policy]) {
    assert.equal(statSync(path).mode & 0o777, 0o400);
  }
  const owner = JSON.parse(readFileSync(policy));
  assert.deepEqual(owner, saved);
  await provisionOwner(store, config);
  for (const path of [definition, policy]) {
    const original = readFileSync(path, 'utf8');
    unlinkSync(path);
    await provisionOwner(store, config);
    assert.ok(readFileSync(path, 'utf8') === original);
  }
  assert.equal(writes(), 1);
});

test('owner provisioning refuses mismatched volumes, issuer, origin and test flags', async (t) => {
  const { config, store, writes } = installation(t);
  await provisionOwner(store, config);
  const other = installation(t);
  await assert.rejects(provisionOwner(other.store, config));
  assert.equal(other.writes(), 0);
  await provisionOwner(other.store, other.config);
  await assert.rejects(provisionOwner(other.store, config));
  for (const change of [
    { origin: 'https://localhost:9444' },
    { issuer: 'https://login.localhost:19447/realms/trogonai' },
    { project: 'regular-deployment' },
    { project: 'trogonai-provider-demo-check-abc' },
  ]) {
    await assert.rejects(provisionOwner(store, { ...config, ...change }));
  }
  assert.equal(writes(), 1);
});

test('interrupted custody create resumes without replacing the subject and competing creates cannot both win', async (t) => {
  const { store, config, writes } = installation(t);
  const interrupted = {
    read: store.read,
    async create(record) {
      await store.create(record);
      throw new Error('Lost reply');
    },
  };
  await assert.rejects(provisionOwner(interrupted, config));
  await provisionOwner(store, config);
  assert.equal(writes(), 1);
  const next = installation(t);
  const results = await Promise.allSettled([
    provisionOwner(next.store, next.config),
    provisionOwner(next.store, next.config),
  ]);
  assert.equal(results.filter((r) => r.status === 'fulfilled').length, 1);
  assert.equal(next.writes(), 1);
});

test('upgrading a generated login reuses the owner without copying the original credentials', async (t) => {
  const { store, config, writes, definition, policy } = installation(t);
  const { origin, issuer } = config;
  const subject = randomUUID();
  const user = { username: 'owner', id: subject, credentials: [{ secretData: 'legacy-hash' }] };
  const legacy = {
    issuer,
    origin,
    password: 'legacy-fixture',
    definition: { realm: 'trogonai', users: [user] },
  };
  await store.create(legacy);
  await provisionOwner(store, config);
  await provisionOwner(store, config);
  assert.equal(writes(), 1);
  assert.deepEqual(await store.read(), legacy);
  assert.deepEqual(JSON.parse(readFileSync(policy)), { issuer, origin, subject });
  const imported = JSON.parse(readFileSync(definition));
  assert.equal(imported.users[0].id, subject);
  assert.equal(imported.users[0].username, ownerUsername);
  assert.equal(imported.users[0].credentials[0].value, '${TROGONAI_DEMO_PASSWORD}');
  assert.ok(!JSON.stringify(imported).includes('legacy-'));
  for (const change of [
    { realm: 'other' },
    { users: [{ ...user, username: 'other' }] },
    { users: [{ ...user, id: randomUUID() }] },
    { users: [user, user] },
  ]) {
    const read = async () => ({ ...legacy, definition: { ...legacy.definition, ...change } });
    await assert.rejects(provisionOwner({ ...store, read }, config));
  }
});

test('only a disposable test installation gets a second issuer user', async (t) => {
  const { store, config, definition } = installation(t);
  const check = { ...config, project: 'trogonai-provider-demo-check-abc' };
  await provisionOwner(store, check);
  const users = JSON.parse(readFileSync(definition)).users;
  assert.deepEqual(
    users.map((user) => user.username),
    [ownerUsername, 'other'],
  );
  assert.notEqual(users[0].id, users[1].id);
  await assert.rejects(provisionOwner(store, config));
});

test('a replacement OpenBao owner record is rejected', async () => {
  const changed = ownerStore(undefined, async () => ({
    data: { data: {}, metadata: { version: 2 } },
  }));
  await assert.rejects(changed.read());
});

test('a new KV mount can finish upgrading before the first read, without retrying other failures', async (t) => {
  const upgrading = () =>
    Response.json({ errors: ['Upgrading from non-versioned to versioned data.'] }, { status: 400 });
  const replies = [
    upgrading(),
    new Response(null, { status: 404 }),
    Response.json({ errors: ['Bad request'] }, { status: 400 }),
    new Response(null, { status: 403 }),
    upgrading(),
  ];
  const fetch = t.mock.method(globalThis, 'fetch', () => replies.shift());
  const store = ownerStore(undefined);
  assert.equal(await store.read(), undefined);
  assert.equal(fetch.mock.callCount(), 2);
  await assert.rejects(store.read());
  await assert.rejects(store.read());
  await assert.rejects(store.create({}));
  assert.equal(fetch.mock.callCount(), 5);
});

test('invalid subjects fail closed without creating a different owner', async (t) => {
  const { store, config, writes } = installation(t);
  await provisionOwner(store, config);
  const saved = await store.read();
  for (const change of [{ subject: undefined }, { subject: '' }, { otherSubject: randomUUID() }]) {
    await assert.rejects(provisionOwner({ ...store, read: async () => ({ ...saved, ...change }) }, config));
  }
  assert.equal(writes(), 1);
});
