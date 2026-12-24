import { expect, it, vi } from 'vitest';

import { readWorkers, saveWorker, type WorkerChange } from '../worker-access';
import { browser as legacy, session as browser, fixture, json, origin } from './testing/local-backend';

const workers = '/auth/chatgpt/workers';
const edit = '/auth/chatgpt/worker-access';
const gateway = '172.16.0.1';
const account = { slot: 'personal', connectionId: 'x'.repeat(43) } as const;
const body = new URLSearchParams(account).toString();
const change = body + '&agent=worker-a&revision=9007199254740993&access=both&model=gpt-6';
const response = { agent: 'worker-a', revision: '9007199254740993', access: 'responses', model: 'gpt-6' };
const allowed = {
  agent: 'worker-a',
  decision: 'allow',
  operation: 'responses',
  occurredAt: '2026-12-17T14:13:12.123456789Z',
  trace: '0123456789abcdef',
  outcome: 'completed',
  inputTokens: 11,
  outputTokens: 4,
};
const page = {
  workers: [
    response,
    { agent: 'worker-b', revision: '0', access: 'off' },
    { agent: 'worker-c', revision: '0', access: 'elsewhere' },
  ],
  activity: [allowed, { agent: 'worker-a', decision: 'deny', operation: 'models', occurredAt: allowed.occurredAt }],
};

it('exposes worker controls only on the Compose Console', async () => {
  const standalone = await fixture((_, res) => res.writeHead(500).end());
  const compose = await fixture((_, res) => res.writeHead(500).end(), origin, gateway);
  const marker = '<meta name="trogonai-worker-access" content="enabled">';
  const path = '/provider-settings?view=personal';
  expect((await standalone.send(path, { method: 'GET' })).text).not.toContain(marker);
  expect((await compose.send(path, { method: 'GET' })).text).not.toContain(marker);
  expect((await standalone.call('workers', body)).status).toBe(404);
  expect((await standalone.call('worker-access', change)).status).toBe(404);
  expect(standalone.calls).toHaveLength(0);
});

it('passes only the Console session cookie and exact worker operations without triggering discovery', async () => {
  const { send, calls } = await fixture(
    ({ path }, res) => {
      if (path === workers) return json(res, page);
      res.writeHead(204).end();
    },
    origin,
    gateway,
  );
  const cookie = browser + '; ' + legacy + '; unrelated=ignored; __Host-trogonai-router-8443=' + 'r'.repeat(43);
  const propagation = { traceparent: 'untrusted', tracestate: 'untrusted', baggage: 'untrusted' };
  const list = await send(workers, { body, cookie, propagation });
  expect(list.data).toEqual(page);
  expect(list.headers['cache-control']).toBe('no-store');
  const updates = [
    change,
    change.replace('personal', 'work').replace('both', 'responses'),
    body + '&agent=worker-b&revision=0&access=models',
    body + '&agent=worker-a&revision=18446744073709551615&access=off',
  ];
  for (const update of updates) {
    expect((await send(edit, { body: update, cookie, propagation })).status).toBe(204);
  }
  expect(calls).toMatchObject([
    { path: workers, body, cookie: browser },
    ...updates.map((body) => ({ path: edit, body, cookie: browser })),
  ]);
  for (const call of calls) {
    expect(call).toMatchObject({
      method: 'POST',
      auth: undefined,
      traceparent: undefined,
      tracestate: undefined,
      baggage: undefined,
    });
  }
});

it('rejects unbound or ambiguous requests before contacting the private socket', async () => {
  const { send, calls } = await fixture((_, res) => res.writeHead(500).end(), origin, gateway);
  for (const [path, data] of [
    [workers, body],
    [edit, change],
  ]) {
    const request = { body: data, cookie: browser };
    expect((await send(path, { body: data })).status).toBe(401);
    expect((await send(path, { ...request, cookie: legacy })).status).toBe(401);
    expect((await send(path, { ...request, cookie: browser + '; ' + browser })).status).toBe(401);
    expect((await send(path, { ...request, cookie: browser.slice(0, -1) })).status).toBe(401);
    expect((await send(path, { ...request, origin: 'https://example.invalid' })).status).toBe(403);
    expect((await send(path, { ...request, type: 'text/plain' })).status).toBe(400);
    expect((await send(path, { method: 'GET' })).status).toBe(404);
    expect((await send(path + '?slot=work', request)).status).toBe(404);
    for (const invalid of [
      data + '&slot=work',
      data + '&owner=other',
      data.replace('personal', 'default'),
      data.replace(account.connectionId, 'short'),
    ]) {
      expect((await send(path, { ...request, body: invalid })).status).toBe(400);
    }
  }
  expect((await send(workers, { body: change, cookie: browser })).status).toBe(400);
  for (const invalid of [
    body,
    change + '&revision=7',
    change.replace('worker-a', 'unknown'),
    ...['-1', '00', '1e2', '18446744073709551616', ''].map((value) => change.replace(response.revision, value)),
    ...['models', 'off', 'elsewhere', 'admin'].map((access) => change.replace('both', access)),
    change.split('&model')[0],
    change.replace('gpt-6', 'a'.repeat(257)),
    change.replace('gpt-6', 'a+b'),
  ]) {
    expect((await send(edit, { body: invalid, cookie: browser })).status).toBe(400);
  }
  expect(calls).toHaveLength(0);
});

it('rejects partial, duplicate, unredacted or unexpected worker data', async () => {
  const replies = [
    { ...page, workers: page.workers.slice(1) },
    { ...page, workers: [response, response, response] },
    { ...page, workers: [{ ...response, access: 'elsewhere' }, ...page.workers.slice(1)] },
    { ...page, workers: [{ agent: 'worker-a', access: 'elsewhere', revision: '1' }, ...page.workers.slice(1)] },
    { ...page, payload: 'private' },
  ];
  let index = 0;
  const { call } = await fixture((_, res) => json(res, replies[index++]), origin, gateway);
  for (let i = 0; i < replies.length; i++) {
    expect(await call('workers', body)).toMatchObject({ status: 503, text: '' });
  }
});

it('drops invalid activity without preventing owners from revoking assignments', async () => {
  const replies = [
    { ...page, activity: null },
    { ...page, activity: Array(26).fill(allowed) },
    ...[
      { headers: 'private' },
      { outcome: 'private' },
      { inputTokens: -1 },
      { outputTokens: Number.MAX_SAFE_INTEGER + 1 },
      { trace: 'unredacted' },
      { decision: 'deny' },
      { operation: 'models' },
    ].map((extra) => ({ ...page, activity: [{ ...allowed, ...extra }] })),
  ];
  let index = 0;
  const revoke = body + '&agent=worker-a&revision=' + response.revision + '&access=off';
  const { call } = await fixture(
    (request, res) => {
      if (request.path === edit) return res.writeHead(request.body === revoke ? 204 : 400).end();
      json(res, replies[index++]);
    },
    origin,
    gateway,
  );
  for (let i = 0; i < replies.length; i++) {
    expect((await call('workers', body)).data).toEqual({ ...page, activity: null });
  }
  expect((await call('worker-access', revoke)).status).toBe(204);
});

it('preserves conflicts, never forwards diagnostics or redirects and does not retry writes', async () => {
  const codes = [400, 403, 409, 412, 500, 200, 303, 204];
  const { call, calls } = await fixture(
    (_, res) => {
      const status = codes.shift();
      res.writeHead(status!, { location: '/private', 'set-cookie': 'private' }).end('private');
    },
    origin,
    gateway,
  );
  for (const status of [400, 403, 409, 412, 503, 503, 503, 503]) {
    const result = await call('worker-access', change);
    expect(result).toMatchObject({ status, text: '' });
    expect(result.headers.location).toBeUndefined();
    expect(result.headers['set-cookie']).toBeUndefined();
  }
  expect(calls).toHaveLength(8);
});

it('keeps the browser client same-origin and distinguishes stale policy from lost account access', async (ctx) => {
  const controller = new AbortController();
  const { signal } = controller;
  const request = vi.fn<typeof fetch>().mockResolvedValueOnce(Response.json(page));
  vi.stubGlobal('fetch', request);
  ctx.onTestFinished(() => {
    vi.unstubAllGlobals();
  });
  expect(await readWorkers(account, signal)).toEqual(page);
  const update: WorkerChange = { ...account, agent: 'worker-b', revision: '0', access: 'off', model: undefined };
  for (const [status, expected] of [
    [204, 'saved'],
    [412, 'stale'],
    [403, 'access-changed'],
    [409, 'access-changed'],
  ] as const) {
    request.mockResolvedValueOnce(new Response(null, { status }));
    expect(await saveWorker(update, signal)).toBe(expected);
  }
  const options = { method: 'POST', credentials: 'same-origin', cache: 'no-store', redirect: 'error' };
  expect(request).toHaveBeenNthCalledWith(1, workers, expect.objectContaining(options));
  expect(request).toHaveBeenNthCalledWith(2, edit, expect.objectContaining(options));
  expect(request.mock.calls[1][1]?.body?.toString()).toBe(body + '&agent=worker-b&revision=0&access=off');
  controller.abort();
  for (const [, init] of request.mock.calls) expect(init?.signal?.aborted).toBe(true);
});
