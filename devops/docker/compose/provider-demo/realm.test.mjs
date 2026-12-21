import { strict as assert } from 'node:assert';
import { randomUUID } from 'node:crypto';
import test from 'node:test';

import { realm } from './realm.mjs';

const origin = 'https://localhost:8444';

test('only the provisioned owner and exact PKCE Console callback are enabled', () => {
  const id = randomUUID();
  const data = realm(origin, id);
  assert.equal(data.registrationAllowed, false);
  assert.equal(data.resetPasswordAllowed, false);
  assert.equal(data.users.length, 1);
  assert.equal(data.users[0].username, 'billy');
  assert.equal(data.users[0].id, id);
  assert.deepEqual(data.users[0].credentials, [
    { type: 'password', value: '${TROGONAI_DEMO_PASSWORD}', temporary: false },
  ]);
  assert.equal(data.clients.length, 1);
  const [client] = data.clients;
  assert.deepEqual(client.redirectUris, [origin + '/auth/callback']);
  assert.equal(client.directAccessGrantsEnabled, false);
  assert.equal(client.implicitFlowEnabled, false);
  assert.equal(client.attributes['pkce.code.challenge.method'], 'S256');
});

test('installation refuses malformed origins, invalid subjects and duplicate identities', () => {
  const id = randomUUID();
  for (const value of ['', 'http://localhost:8444', 'https://example.org', 'https://localhost:8444/path']) {
    assert.throws(() => realm(value, id));
  }
  for (const value of ['', null, 'owner', {}, id + 'extra']) {
    assert.throws(() => realm(origin, value));
    assert.throws(() => realm(origin, id, value));
  }
  assert.throws(() => realm(origin, id, id));
});
