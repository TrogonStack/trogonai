import { chmodSync, symlinkSync, writeFileSync } from 'node:fs';
import { dirname, join } from 'node:path';

import { expect, it } from 'vitest';

import { managedLocal } from './managed-local';
import { browser, fixture, json, origin, personal } from './testing/local-backend';

const router = '__Host-trogonai-router-8443=' + 'r'.repeat(43);
const account = {
  state: 'available',
  label: 'Personal',
  project: 'Local',
  slot: 'default',
  authorizationOrigin: 'https://openrouter.ai',
};
const provider = '/auth/provider/';
const callback = provider + 'callback';

it('forwards OpenRouter status, consent and account changes without following redirects or copying unrelated cookies', async () => {
  const cookie = router + '; Secure; HttpOnly; Path=/; SameSite=Lax';
  const location = 'https://openrouter.ai/auth?example';
  const { send, calls } = await fixture(({ path }, res) => {
    res.setHeader('X-Internal', 'private');
    if (path === provider + 'status') {
      res.setHeader('Set-Cookie', cookie);
      return json(res, account);
    }
    if (path === provider + 'connect') return res.writeHead(303, { location }).end();
    res.writeHead(204).end();
  });
  const status = await send(provider + 'status', { cookie: 'unrelated=ignored' });
  expect(status.status).toBe(200);
  expect(status.data).toEqual(account);
  expect(status.headers['set-cookie']).toEqual([cookie]);
  expect(status.headers['x-internal']).toBeUndefined();
  expect(status.headers['cache-control']).toBe('no-store');
  expect(calls[0].cookie).toBeUndefined();
  const signedIn = await send(provider + 'connect', {
    body: 'slot=work',
    cookie: router + '; unrelated=ignored; ' + router.replace('-8443=', '-9443='),
  });
  expect(signedIn.status).toBe(303);
  expect(signedIn.headers.location).toBe(location);
  expect(calls[1]).toMatchObject({ body: 'slot=work', cookie: router, method: 'POST' });
  for (const [operation, body] of [
    ['cancel', 'slot=work'],
    ['disconnect', 'slot=work&connectionId=example&revision=1'],
  ]) {
    expect((await send(provider + operation, { body, cookie: router })).status).toBe(204);
    expect(calls.at(-1)).toMatchObject({ path: provider + operation, body, cookie: router });
  }
  expect(calls).toHaveLength(4);
});

it('forwards the ChatGPT browser receipt and OpenRouter returns to the shared callback without interpreting them', async () => {
  const { send, calls } = await fixture(({ path, body }, res) => {
    if (path.endsWith('/manual')) return res.writeHead(204).end();
    const location = body.startsWith('receipt=')
      ? '/provider-settings?chatgpt=returned&slot=work'
      : '/provider-settings?oauth=returned';
    res.writeHead(303, { location }).end();
  });
  for (const [query, cookie, expected] of [
    ['receipt=' + 'x'.repeat(43), browser, '/provider-settings?chatgpt=returned&slot=work'],
    ['error=access_denied&state=test%2Breturn', router, '/provider-settings?oauth=returned'],
  ]) {
    const reply = await send(callback + '?' + query, { method: 'GET', cookie });
    expect(reply.status).toBe(303);
    expect(reply.headers.location).toBe(expected);
    expect(reply.headers['referrer-policy']).toBe('no-referrer');
    expect(calls.at(-1)).toMatchObject({ method: 'POST', path: callback, body: query, cookie });
  }
  const query = 'error=access_denied&state=test%2Breturn';
  const manual = await send(callback, {
    type: 'text/plain; charset=UTF-8',
    cookie: router,
    body: origin + callback + '?' + query,
  });
  expect(manual.status).toBe(204);
  expect(calls.at(-1)).toMatchObject({ path: provider + 'manual', body: query, cookie: router });
});

it('rejects cross-origin forms, oversized bodies, unknown actions and invalid manual callback origins before dispatch', async () => {
  const { send, calls } = await fixture((_, res) => res.writeHead(500).end());
  for (const path of [provider + 'status', '/auth/chatgpt/status']) {
    expect((await send(path, { body: personal, origin: 'https://elsewhere.example' })).status).toBe(403);
    expect((await send(path, { body: personal, type: 'text/plain' })).status).toBe(400);
    expect((await send(path, { body: 'x'.repeat(16_385) })).status).toBe(413);
  }
  for (const path of [
    provider + 'manual',
    provider + 'reconnect',
    provider + 'test',
    '/auth/chatgpt/unknown',
    '/ready',
  ])
    expect((await send(path)).status).toBe(404);
  for (const body of [
    'https://elsewhere.example' + callback + '?state=test',
    origin + callback + '?state=test#other',
    origin + callback + '/?state=test',
  ])
    expect((await send(callback, { body, type: 'text/plain' })).status).toBe(400);
  expect((await send(callback, { body: origin + callback + '?state=test' })).status).toBe(400);
  expect(calls).toHaveLength(0);
});

it('requires a private owned socket and its parent on every request and permits only known operations', async () => {
  const { send, socket, calls } = await fixture((_, res) => json(res, account));
  const root = dirname(socket);
  const link = join(root, 'alias');
  const regular = join(root, 'regular');
  symlinkSync(socket, link);
  writeFileSync(regular, '', { mode: 0o600 });
  for (const path of [link, regular, join(root, 'missing')])
    await expect(managedLocal(path, origin).request('/ready', '', undefined)).rejects.toThrow();
  const client = managedLocal(socket, origin);
  for (const action of [
    'http://elsewhere.example',
    '/auth/chatgpt/status?slot=work',
    '/internal',
    '/auth/provider/../ready',
  ])
    await expect(client.request(action, '', undefined)).rejects.toThrow();
  chmodSync(root, 0o755);
  expect((await send(provider + 'status')).status).toBe(503);
  chmodSync(root, 0o700);
  chmodSync(socket, 0o660);
  expect((await send('/auth/chatgpt/status', { body: personal, cookie: browser })).status).toBe(503);
  expect(calls).toHaveLength(0);
  chmodSync(socket, 0o600);
  expect((await send(provider + 'status')).status).toBe(200);
});

it.each(['duplicate headers', 'dropped response'])(
  'fails closed on %s for both providers without retrying',
  async (mode) => {
    const { send, calls } = await fixture((_, res) => {
      if (mode === 'dropped response') return res.destroy();
      res.writeHead(200, { 'set-cookie': ['first=invalid', 'second=invalid'] }).end('private diagnostic');
    });
    for (const [path, cookie, body] of [
      [provider + 'status', router, ''],
      ['/auth/chatgpt/status', browser, personal],
    ]) {
      const result = await send(path, { cookie, body });
      expect(result.status).toBe(503);
      expect(result.text).not.toContain('private');
      expect(result.headers['set-cookie']).toBeUndefined();
    }
    expect(calls).toHaveLength(2);
  },
);

it('binds both providers to the configured localhost port when two Consoles share a browser', async () => {
  const plan = browser.replace('-8443=', '-9443=');
  const work = router.replace('-8443=', '-9443=');
  const { send, calls } = await fixture(({ path }, res) => {
    if (path === '/auth/chatgpt/status') return json(res, { state: 'available', intent: 'reconnect' });
    return json(res, account);
  }, 'https://localhost:9443');
  const old = [browser, router].join('; ');
  const current = [plan, work].join('; ');
  for (const [path, body] of [
    ['/auth/chatgpt/status', personal],
    [provider + 'status', ''],
  ]) {
    const response = await send(path, { body, cookie: old + '; ' + current });
    expect(response.status).toBe(200);
    expect(calls.at(-1)?.cookie).not.toContain('-8443=');
    expect(calls.at(-1)?.cookie).toContain(path.startsWith('/auth/chatgpt/') ? plan : work);
  }
  expect((await send('/auth/chatgpt/cancel', { body: personal, cookie: old })).status).toBe(403);
  expect(calls).toHaveLength(2);
});

it.each([
  [provider + 'connect', 'https://openrouter.ai.example.com/auth?other'],
  [provider + 'connect', 'https://openrouter.ai/auth?unused#fragment'],
  [callback + '?receipt=example', '//elsewhere.example/provider-settings?chatgpt=returned&slot=personal'],
  [callback + '?state=example', '/provider-settings?oauth=returned&unexpected=1'],
])('rejects a redirect outside the local consent protocol on %s', async (path, location) => {
  const { send } = await fixture((_, res) => res.writeHead(303, { location }).end());
  const result = await send(path, { cookie: router, method: path.startsWith(callback) ? 'GET' : 'POST' });
  expect(result.status).toBe(503);
  expect(result.headers.location).toBeUndefined();
});

it('discards an oversized OpenRouter status and a binding for another port', async () => {
  const { send } = await fixture(({ body }, res) => {
    if (body) res.setHeader('Set-Cookie', router.replace('-8443=', '-9443='));
    json(res, body ? account : { ...account, label: 'x'.repeat(16_384) });
  });
  for (const body of ['', 'slot=work']) {
    const result = await send(provider + 'status', { body });
    expect(result.status).toBe(503);
    expect(result.headers['set-cookie']).toBeUndefined();
    expect(result.text).toBe('');
  }
});
