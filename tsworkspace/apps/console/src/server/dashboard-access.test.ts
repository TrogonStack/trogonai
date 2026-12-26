import { expect, it } from 'vitest';

import { fixture, origin, session, browser } from './testing/local-backend';

const gateway = '172.16.0.1';
const pages = [
  '/gateway',
  '/setup',
  '/teams',
  '/providers/',
  '/projects/project_1',
  '/keys/migrations/new',
  '/sources/webhooks/a-2',
  '/secrets/vaults/vlt_1',
];
const scripts = [
  '/assets/route.js',
  '/assets/settings.js',
  '/assets/demo-test.js',
  '/assets/gateway.js',
  '/assets/setup.js',
  '/assets/workers.js',
  '/assets/ledger.js',
  '/assets/traces.js',
];

it('serves only login and its static dependencies before authentication', async () => {
  const { send, calls } = await fixture((_, res) => res.writeHead(500).end(), origin, gateway);
  for (const method of ['GET', 'HEAD']) {
    for (const path of ['/provider-settings', '/assets/login.js', '/assets/runtime.js']) {
      expect((await send(path, { method })).status).toBe(200);
    }
    for (const path of pages) {
      const reply = await send(path + '?next=https://other.example', { method });
      expect(reply).toMatchObject({
        status: 303,
        text: '',
        headers: {
          location: '/provider-settings?view=personal#' + path,
          'cache-control': 'no-store',
        },
      });
    }
    for (const path of scripts) {
      for (const cookie of [undefined, browser, session + '; ' + session, session + 'x']) {
        expect(await send(path, { method, cookie })).toMatchObject({ status: 401, text: '' });
      }
    }
    for (const path of [
      '/assets/../index.html',
      '/assets/unlisted.js',
      '/assets/board-route.js',
      '/.vite/manifest.json',
      '/dashboard.toml',
      '/src/demo.tsx',
      '/unknown',
      '/projects/%2f',
      '//other.test',
    ]) {
      expect((await send(path, { method })).status).toBe(404);
    }
  }
  expect(calls).toEqual([]);
});

it('checks every request against the live backend and rejects a previously accepted session after logout', async () => {
  let active = true;
  const { send, calls } = await fixture(
    ({ cookie }, res) => {
      if (active && cookie === session) return res.writeHead(204, { 'x-trogonai-session-seconds': '300' }).end();
      res.writeHead(401).end('private diagnostic');
    },
    origin,
    gateway,
  );
  const cookie = browser + '; ' + session + '; other=ignore';
  for (const path of [...pages, ...scripts]) {
    const reply = await send(path, { method: 'GET', cookie });
    expect(reply.status).toBe(200);
    expect(reply.headers['cache-control']).toBe('no-store');
    expect(reply.text).toContain(pages.includes(path) ? 'trogonai-console-sign-in' : 'export {}');
  }
  active = false;
  for (const path of [...pages, ...scripts]) {
    expect(await send(path, { method: 'GET', cookie })).toMatchObject({
      status: pages.includes(path) ? 303 : 401,
      text: '',
    });
  }
  expect(calls).toHaveLength(2 * (pages.length + scripts.length));
  for (const call of calls)
    expect(call).toMatchObject({ path: '/auth/session', method: 'POST', cookie: session, body: '' });
});

it('fails closed on expired, forbidden, malformed, redirected or unavailable session checks', async () => {
  let mode = '';
  const { send } = await fixture(
    (_, res) => {
      if (mode === 'unavailable') return res.destroy();
      if (mode === 'forbidden') return res.writeHead(403).end('private diagnostic');
      if (mode === 'redirect') res.setHeader('location', 'https://elsewhere.example');
      if (mode === 'cookie') res.setHeader('set-cookie', 'unexpected=1');
      res.writeHead(204, { 'x-trogonai-session-seconds': ['redirect', 'cookie'].includes(mode) ? '12' : mode }).end();
    },
    origin,
    gateway,
  );
  for (mode of ['unavailable', 'forbidden', 'redirect', 'cookie', '0', '01', '3601']) {
    const status = mode === 'forbidden' ? 403 : mode === '0' ? 401 : 503;
    for (const path of ['/projects', '/assets/route.js', '/__console/llm-gateway', '/auth/session']) {
      const reply = await send(path, { method: path === '/auth/session' ? 'POST' : 'GET', cookie: session });
      expect(reply).toMatchObject({ status: path === '/projects' && status !== 503 ? 303 : status, text: '' });
      expect(reply.headers['set-cookie']).toBeUndefined();
      expect(reply.headers.location ?? '').not.toContain('elsewhere');
    }
  }
});
