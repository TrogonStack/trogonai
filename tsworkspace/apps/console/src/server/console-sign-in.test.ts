import type { ServerResponse } from 'node:http';

import { expect, it } from 'vitest';

import { consoleIssuer } from './console-sign-in';
import { browser, deployment, fixture, issuer, json, origin, personal, session } from './testing/local-backend';

const gateway = '172.16.0.1';
const settings = '/provider-settings?view=personal';
const denied = settings + '&signin=denied';
const callback = '/auth/callback';
const state = 's'.repeat(43);
const loginCookie = '__Host-trogon_console=' + 'l'.repeat(43);
const attributes = '; Path=/; Secure; HttpOnly; SameSite=Lax; Max-Age=';
const router = '__Host-trogonai-router-8443=' + 'r'.repeat(43);
const authorized =
  issuer +
  '/protocol/openid-connect/auth?' +
  new URLSearchParams({
    redirect_uri: origin + callback,
    client_id: 'console',
    response_type: 'code',
    scope: 'openid',
    state,
    nonce: 'n'.repeat(43),
    code_challenge: 'a'.repeat(43),
    code_challenge_method: 'S256',
  });
const returned = callback + '?code=example%2Bcode&state=' + state;
const marker = '<meta name="trogonai-console-sign-in" content="required">';
const active = { state: 'active', connectionId: 'x'.repeat(43) };
const account = personal + '&connectionId=' + active.connectionId;
const turn = account + '&model=example&prompt=hello';
const catalog = { models: [{ slug: 'example' }] };

it('enables signed-in operations only on Compose and keeps POSTs on the exact origin', async () => {
  const local = await fixture((_, res) => res.writeHead(500).end());
  const demo = await fixture((_, res) => res.writeHead(500).end(), origin, gateway);
  expect((await local.send(settings, { method: 'GET' })).text).not.toContain(marker);
  expect((await demo.send(settings, { method: 'GET' })).text).toContain(marker);
  for (const path of ['/auth/session', '/auth/login', '/auth/logout']) {
    expect((await local.send(path)).status).toBe(404);
    expect((await demo.send(path, { method: 'GET' })).status).toBe(404);
    expect((await demo.send(path, { origin: 'https://wrong.example' })).status).toBe(403);
    expect((await demo.send(path, { body: 'person=other' })).status).toBe(400);
    expect((await demo.send(path + '?next=other')).status).toBe(404);
  }
  expect((await local.send(returned, { method: 'GET' })).status).toBe(404);
  expect((await demo.send(callback)).status).toBe(404);
  expect(local.calls).toHaveLength(0);
  expect(demo.calls).toHaveLength(0);
});

it('routes the Compose dashboard to the protected Console with a fixed destination', async () => {
  const local = await fixture((_, res) => res.writeHead(500).end());
  const demo = await fixture((_, res) => res.writeHead(500).end(), origin, gateway);
  for (const method of ['GET', 'HEAD']) {
    expect(await demo.send('/?next=https://other.example', { method })).toMatchObject({
      status: 303,
      headers: { location: settings, 'cache-control': 'no-store' },
      text: '',
    });
    expect((await local.send('/', { method })).status).toBe(404);
  }
  expect((await demo.send('/')).status).toBe(404);
  const page = await demo.send(settings, { method: 'GET' });
  expect(page.text).toContain(marker);
  expect(page.text).not.toContain('trogonai-worker-access');
  expect(demo.calls).toHaveLength(0);
});

it('relays only Console login fields and rotates and clears the authenticated cookie', async () => {
  const { calls, send } = await fixture(
    ({ path }, res) => {
      res.setHeader('x-trogonai-session-seconds', '1234');
      if (path === '/auth/login')
        return res.writeHead(303, { location: authorized, 'set-cookie': loginCookie + attributes + '300' }).end();
      if (path === callback)
        return res.writeHead(303, { location: settings, 'set-cookie': session + attributes + '3600' }).end();
      if (path === '/auth/session') return res.writeHead(204).end();
      res.writeHead(204, { 'set-cookie': '__Host-trogon_console=' + attributes + '0' }).end();
    },
    origin,
    gateway,
  );
  const extras = browser + '; unrelated=ignored; ' + router;
  const start = await send('/auth/login', { cookie: extras });
  expect(start).toMatchObject({ status: 303, text: '' });
  expect(start.headers.location).toBe(authorized);
  expect(start.headers['x-trogonai-session-seconds']).toBeUndefined();
  expect(start.headers['set-cookie']).toEqual([loginCookie + attributes + '300']);
  const finish = await send(returned + '&session_state=ignored&iss=' + encodeURIComponent(issuer), {
    method: 'GET',
    cookie: extras + '; ' + loginCookie,
  });
  expect(finish).toMatchObject({ status: 303, text: '' });
  expect(finish.headers.location).toBe(settings);
  expect(finish.headers['set-cookie']).toEqual([session + attributes + '3600']);
  expect(finish.headers['referrer-policy']).toBe('no-referrer');
  const cookie = session + '; ' + extras;
  const read = await send('/auth/session', { cookie });
  expect(read).toMatchObject({ status: 204, text: '' });
  expect(read.headers['x-trogonai-session-seconds']).toBe('1234');
  const signedOut = await send('/auth/logout', { cookie });
  expect(signedOut.headers['set-cookie']).toEqual(['__Host-trogon_console=' + attributes + '0']);
  expect(calls.map(({ path, method, cookie, body }) => [path, method, cookie, body])).toEqual([
    ['/auth/login', 'POST', undefined, ''],
    [callback, 'POST', loginCookie, 'code=example%2Bcode&state=' + state],
    ['/auth/session', 'POST', session, ''],
    ['/auth/logout', 'POST', session, ''],
  ]);
});

it('refuses to sign out a session other than the one the page names', async () => {
  const { calls, send } = await fixture(
    ({ path }, res) => {
      if (path === '/auth/session') return res.writeHead(204, { 'x-trogonai-session-seconds': '1234' }).end();
      res.writeHead(204, { 'set-cookie': '__Host-trogon_console=' + attributes + '0' }).end();
    },
    origin,
    gateway,
  );
  const newer = '__Host-trogon_console=' + 'n'.repeat(43);
  const tag = (await send('/auth/session', { cookie: session })).headers['trogonai-session'];
  const headers = { 'trogonai-session': tag };
  expect((await send('/auth/logout', { cookie: newer, headers })).status).toBe(409);
  expect(calls.map(({ path }) => path)).toEqual(['/auth/session']);
  expect((await send('/auth/logout', { cookie: session, headers })).status).toBe(204);
});

it('accepts the required session attributes in any order without relaxing the lifetime for each route', async () => {
  const reordered = '; HttpOnly; Max-Age=300; SameSite=Lax; Path=/; Secure';
  let issued = loginCookie + reordered;
  const { send } = await fixture(
    ({ path }, res) => {
      if (path === '/auth/logout') return res.writeHead(204, { 'set-cookie': issued }).end();
      const location = path === '/auth/login' ? authorized : settings;
      res.writeHead(303, { location, 'set-cookie': issued }).end();
    },
    origin,
    gateway,
  );
  expect((await send('/auth/login')).headers['set-cookie']).toEqual([issued]);
  const finish = () => send(returned, { method: 'GET', cookie: loginCookie });
  issued = session + reordered.replace('300', '3600');
  expect((await finish()).headers['set-cookie']).toEqual([issued]);
  expect((await send('/auth/login')).status).toBe(503);
  expect((await send('/auth/logout')).status).toBe(503);
  issued = session + attributes + '3601';
  expect((await finish()).status).toBe(503);
  issued = '__Host-trogon_console=' + reordered.replace('300', '0');
  expect((await finish()).status).toBe(503);
  expect((await send('/auth/logout')).headers['set-cookie']).toEqual([issued]);
});

it('only requests a fresh Keycloak login for an explicit switch and checks the returned prompt', async () => {
  let location = authorized + '&prompt=login';
  const { send, calls } = await fixture(
    (_, res) => res.writeHead(303, { location, 'set-cookie': loginCookie + attributes + '300' }).end(),
    origin,
    gateway,
  );
  const body = 'prompt=login';
  const start = await send('/auth/login', { body });
  expect(start).toMatchObject({ status: 303, headers: { location } });
  expect(calls[0].body).toBe(body);
  for (const path of ['/auth/logout', '/auth/session']) expect((await send(path, { body })).status).toBe(400);
  for (const invalid of ['prompt=none', 'prompt=login&prompt=login', 'prompt=login&return_to=/', 'prompt=']) {
    expect((await send('/auth/login', { body: invalid })).status).toBe(400);
  }
  expect((await send('/auth/login', { body, type: 'text/plain' })).status).toBe(400);
  expect(calls).toHaveLength(1);
  expect((await send('/auth/login')).status).toBe(503);
  location = authorized;
  expect((await send('/auth/login', { body })).status).toBe(503);
  location = authorized + '&max_age=0';
  expect((await send('/auth/login')).status).toBe(503);
});

it('rejects missing or ambiguous callbacks and never reflects provider errors or destinations', async () => {
  const { send, calls } = await fixture(
    (_, res) => {
      res.writeHead(403, { location: '/elsewhere', 'set-cookie': session + attributes + '55' }).end('diagnostic');
    },
    origin,
    gateway,
  );
  for (const url of [
    callback,
    callback + '?error=access_denied',
    returned + '&code=second',
    returned + '&%73tate=bad',
    returned + '&iss=https://other.example',
    returned + '&error=private',
    returned + '&return=elsewhere',
    returned + '#private',
    callback + '?code=&state=' + state,
    returned + 'trailing',
    returned,
  ]) {
    const result = await send(url, { method: 'GET', cookie: loginCookie });
    expect(result).toMatchObject({ status: 303, headers: { location: denied }, text: '' });
    expect(result.headers['set-cookie']).toBeUndefined();
  }
  for (const cookie of [undefined, browser, loginCookie + '; ' + loginCookie]) {
    expect((await send(returned, { method: 'GET', cookie })).headers.location).toBe(denied);
  }
  expect(calls).toHaveLength(1);
});

it('admits only canonical HTTPS issuers and pinned code flow redirects', async () => {
  expect(consoleIssuer(issuer)).toBe(issuer);
  for (const value of [
    undefined,
    null,
    '',
    'http://example.org',
    'https://user:password@127.0.0.1',
    'https://example.org/../login',
    issuer + '?client=wrong',
    issuer + '#fragment',
  ])
    expect(() => consoleIssuer(value)).toThrow();
  let location = '';
  const { send } = await fixture(
    (_, res) => {
      res.writeHead(303, { location, 'set-cookie': loginCookie + attributes + '300' }).end('diagnostic');
    },
    origin,
    gateway,
  );
  for (const target of [
    authorized.replace('login.localhost', 'login.localhost.example'),
    authorized.replace('https:', 'http:'),
    authorized.replace('https://', 'https://user@'),
    authorized.replace('9444', '9445'),
    authorized + '#fragment',
    authorized + '&state=bad',
    authorized.replace('S256', 'plain'),
    authorized.replace('8443', '8444'),
    '/auth/elsewhere',
  ]) {
    location = target;
    const result = await send('/auth/login');
    expect(result).toMatchObject({ status: 503, text: '' });
    expect(result.headers.location).toBeUndefined();
    expect(result.headers['set-cookie']).toBeUndefined();
  }
  location = authorized;
  expect((await send(returned, { method: 'GET', cookie: loginCookie })).status).toBe(503);
});

it('refuses unexpected cookies and untrusted session lifetime values', async () => {
  let issued: string | string[] = '';
  let seconds: string | string[] | undefined;
  const { send } = await fixture(
    ({ path }, res) => {
      if (path === '/auth/session') {
        if (seconds !== undefined) res.setHeader('x-trogonai-session-seconds', seconds);
        return res.writeHead(204).end();
      }
      res.writeHead(303, { location: authorized, 'set-cookie': issued }).end();
    },
    origin,
    gateway,
  );
  const valid = loginCookie + attributes + '300';
  for (const cookie of [
    [valid, valid],
    browser + attributes + '300',
    loginCookie + attributes + '301',
    loginCookie + attributes + '0300',
    loginCookie + attributes + '0',
    valid.replace('Path=/', 'Path=/auth'),
    valid.replace('Path=/', '__Host-; Path=/'),
    valid.replace('Secure', 'HttpOnly'),
    valid.replace('Secure', 'Max-Age=1'),
    valid + '; Max-Age=1',
    valid + '; Secure',
    valid + '; SameSite=None',
    valid + '; Domain=localhost',
    valid.replace('Secure; ', ''),
    valid.replace('HttpOnly; ', ''),
    valid.replace('Lax', 'None'),
  ]) {
    issued = cookie;
    const result = await send('/auth/login');
    expect(result.status).toBe(503);
    expect(result.headers['set-cookie']).toBeUndefined();
  }
  for (const value of [undefined, '-1', '01', '3601', '1.5', ['10', '30']]) {
    seconds = value;
    const result = await send('/auth/session', { cookie: session });
    expect(result.status).toBe(503);
    expect(result.headers['x-trogonai-session-seconds']).toBeUndefined();
  }
});

it('guards all provider routes against old browser cookies and strips unrelated cookies', async () => {
  const { send, calls } = await fixture((_, res) => res.writeHead(401).end('diagnostic'), origin, gateway);
  const extras = browser + '; ' + router;
  const cookie = session + '; ' + extras;
  for (const [path, body] of [
    ['/auth/chatgpt/status', personal],
    ['/auth/chatgpt/cancel', personal],
    ['/auth/chatgpt/ledger', account],
    ['/auth/chatgpt/workers', account],
    ['/auth/chatgpt/worker-access', account + '&agent=worker-a&revision=1&access=off'],
    ['/auth/provider/status', ''],
    ['/auth/provider/ledger', account.replace('personal', 'default')],
  ]) {
    for (const bad of [undefined, extras, session + '; ' + session, session + 'x']) {
      expect((await send(path, { body, cookie: bad })).status).toBe(401);
    }
    const result = await send(path, { body, cookie });
    expect(result).toMatchObject({ status: 401, text: '' });
    expect(calls.at(-1)?.cookie).toBe(path.startsWith('/auth/provider/') ? session + '; ' + router : session);
  }
  expect(calls).toHaveLength(7);
});

it('keeps the provider callback separate from Console sign-in and isolates OpenRouter cookies', async () => {
  const cookie = [session, router, browser].join('; ');
  const { send, calls } = await fixture(
    ({ body }, res) => {
      const location = body.startsWith('receipt=')
        ? '/provider-settings?chatgpt=returned&slot=personal'
        : '/provider-settings?oauth=returned';
      res.writeHead(303, { location }).end();
    },
    origin,
    gateway,
  );
  for (const [query, expected] of [
    ['receipt=' + 'a'.repeat(43), session],
    ['code=example&state=example', session + '; ' + router],
  ]) {
    const response = await send('/auth/provider/callback?' + query, { method: 'GET', cookie });
    expect(response.status).toBe(303);
    expect(calls.at(-1)).toMatchObject({ path: '/auth/provider/callback', body: query, cookie: expected });
  }
});

it('rejects a provider status that tries to replace the Console session', async () => {
  const { call, send } = await fixture(
    ({ path }, res) => {
      res.setHeader('Set-Cookie', session + attributes + '300');
      return json(res, path.startsWith('/auth/provider/') ? { state: 'available' } : active);
    },
    origin,
    gateway,
  );
  for (const result of [await call('status'), await send('/auth/provider/status', { cookie: session })]) {
    expect(result.status).toBe(503);
    expect(result.headers['set-cookie']).toBeUndefined();
  }
});

it('authenticates cached connections and never reuses traces across logout or session changes', async () => {
  let expired = false;
  const { call, send, calls } = await fixture(
    ({ path }, res) => {
      if (expired) return res.writeHead(401).end('expired');
      if (path === '/auth/logout')
        return res.writeHead(204, { 'set-cookie': '__Host-trogon_console=' + attributes + '0' }).end();
      if (path.endsWith('/status')) return json(res, active);
      return json(res, catalog);
    },
    origin,
    gateway,
  );
  const initial = await call('status');
  expect(initial.data).toMatchObject({ ...active, deployment, models: ['example'] });
  expect((await call('status')).data).toEqual(initial.data);
  expect((await call('status', personal, loginCookie)).data.traces[0].id).not.toBe(initial.data.traces[0].id);
  expired = true;
  expect((await call('status')).status).toBe(401);
  expect((await call('test', turn)).status).toBe(401);
  expect(calls.at(-1)?.path).toBe('/auth/chatgpt/status');
  expired = false;
  const next = await call('status');
  expect(next.data.traces[0].id).not.toBe(initial.data.traces[0].id);
  expect((await send('/auth/logout', { cookie: session })).status).toBe(204);
  expect((await call('status')).data.traces[0].id).not.toBe(next.data.traces[0].id);
});

it('streams each text delta to the signed-in Console before the gateway completes', async () => {
  const endpoint = '/auth/chatgpt/test';
  const delta = (text: string) =>
    'data: ' + JSON.stringify({ type: 'response.output_text.delta', delta: text }) + '\n\n';
  let upstream: ServerResponse;
  const { send, calls } = await fixture(
    ({ path, cookie }, res) => {
      if (cookie !== session) return res.writeHead(401).end();
      if (path.endsWith('/status')) return json(res, active);
      if (path.endsWith('/models')) return json(res, catalog);
      upstream = res.writeHead(200, { 'content-type': 'text/event-stream', 'x-trogonai-upstream': '1' });
      upstream.write(delta('hello'));
    },
    origin,
    gateway,
  );
  const request = { body: turn, accept: 'text/event-stream' };
  expect((await send(endpoint, { ...request, cookie: browser })).status).toBe(401);
  expect(calls).toHaveLength(0);

  const first = 'event: delta\ndata: {"text":"hello"}\n\n';
  const both = first + 'event: delta\ndata: {"text":" world"}\n\n';
  const response = await send(endpoint, {
    ...request,
    cookie: session + '; ' + browser,
    onBody(text) {
      // Only release the next upstream frame once the client has received the previous one.
      if (text === first) upstream.write(delta(' world'));
      if (text === both) upstream.end('data: {"type":"response.completed","response":{"output":[]}}\n\n');
    },
  });
  expect(response.status).toBe(200);
  expect(response.headers['content-type']).toBe('text/event-stream; charset=utf-8');
  const prefix = both + 'event: completed\ndata: ';
  expect(response.text.startsWith(prefix)).toBe(true);
  expect(response.text.endsWith('\n\n')).toBe(true);
  expect(JSON.parse(response.text.slice(prefix.length))).toMatchObject({
    model: 'example',
    text: 'hello world',
    trace: { via: 'llm-gateway', outputKind: 'text' },
  });
  expect(calls.filter(({ path }) => path === endpoint)).toHaveLength(1);
});

it('distinguishes Console expiry during model and inference requests from a gateway recovery', async () => {
  let step = 'discovery';
  const { call } = await fixture(
    ({ path }, res) => {
      if (path.endsWith('/status')) return json(res, active);
      if (step !== 'discovery' && path.endsWith('/models')) return json(res, catalog);
      if (step === 'provider') res.setHeader('x-trogonai-recovery', 'recovered');
      res.writeHead(401).end();
    },
    origin,
    gateway,
  );
  expect((await call('status')).status).toBe(401);
  step = 'inference';
  expect((await call('test', turn)).status).toBe(401);
  step = 'provider';
  expect((await call('test', turn)).data.error).toBe('auth-recovered');
});
