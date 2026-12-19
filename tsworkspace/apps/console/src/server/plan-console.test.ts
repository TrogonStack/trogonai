import { EventEmitter, once } from 'node:events';
import { chmodSync } from 'node:fs';
import type { ServerResponse } from 'node:http';

import { afterEach, expect, it, vi } from 'vitest';

import { browser, deployment, fixture, json, personal } from './testing/local-backend';

const connectionId = 'a'.repeat(43);
const active = { state: 'active', connectionId };
const otherBrowser = '__Host-trogonai-plan-8443=' + 'c'.repeat(43);
const cookie = browser + '; Secure; HttpOnly; SameSite=Lax; Path=/; Max-Age=28800';
const connect = personal + '&deployment=example.test&intent=reconnect';
const models = personal + '&connectionId=' + connectionId;
const test = models + '&model=example&prompt=private+prompt%21';
const location = 'https://auth.openai.com/api/accounts/authorize?client_id=example';
const catalog = { models: [{ slug: 'example' }, { slug: 'hidden', visibility: 'hide' }] };
const event =
  'data: {"type":"response.output_text.done","text":"answer"}\n\n' +
  'data: {"type":"response.completed","response":{"output":[]}}\n\n';

afterEach(() => void vi.restoreAllMocks());

const locked = { state: 'locked', requestId: '0123456789abcdef01234567' };

it('roots a separate trusted socket trace for discovery and inference regardless of browser headers', async () => {
  const { send, calls } = await fixture(({ path }, res) => {
    if (path.endsWith('/status')) return json(res, active);
    if (path.endsWith('/models')) return json(res, catalog);
    if (path.endsWith('/ledger')) return json(res, { total: 0, events: [] });
    if (path.endsWith('/disconnect')) return res.writeHead(204).end();
    res.writeHead(200, { 'content-type': 'text/event-stream', 'x-trogonai-upstream': '1' }).end(event);
  });
  const propagation = {
    traceparent: '00-' + '1'.repeat(32) + '-' + '2'.repeat(16) + '-01',
    tracestate: 'external=private',
    baggage: 'untrusted=private',
  };
  const request = (action: string, body: string) =>
    send('/auth/chatgpt/' + action, { body, cookie: browser, propagation });
  const discovery = await request('status', personal);
  const inference = await request('test', test);
  await request('ledger', models);
  await request('disconnect', models);
  expect(calls.map(({ path }) => path.split('/').at(-1))).toEqual(['status', 'models', 'test', 'ledger', 'disconnect']);
  expect(calls.map(({ traceparent }) => traceparent)).toEqual([
    undefined,
    expect.stringMatching(new RegExp('^00-' + discovery.data.traces[0].id + '-[a-f0-9]{16}-01$')),
    expect.stringMatching(new RegExp('^00-' + inference.data.trace.id + '-[a-f0-9]{16}-01$')),
    undefined,
    undefined,
  ]);
  expect(discovery.data.traces[0].id).not.toBe(inference.data.trace.id);
  for (const call of calls) {
    expect(call.traceparent?.split('-')[1]).not.toBe(propagation.traceparent.split('-')[1]);
    expect(call.tracestate).toBeUndefined();
    expect(call.baggage).toBeUndefined();
  }
});

it('forwards a locked status and browser binding without exposing an account or calling the provider', async () => {
  const { call, calls } = await fixture(({ cookie: incoming }, res) => {
    if (!incoming) res.setHeader('Set-Cookie', cookie);
    json(res, locked);
  });
  const status = await call('status', personal, '');
  expect(status.status).toBe(200);
  expect(status.headers['set-cookie']).toEqual([cookie]);
  expect(status.data).toEqual({ ...locked, deployment });
  for (const [action, body] of [
    ['models', models],
    ['test', test],
  ]) {
    const result = await call(action, body);
    expect(result.status).toBe(409);
    expect(result.data).toEqual({ error: 'reconnect' });
  }
  expect(calls.map((c) => c.path)).toEqual(Array(3).fill('/auth/chatgpt/status'));
});

const legacy = { ...active, requiresReconnection: true };

it('drops cached models and traces for a legacy connection while keeping ledger and disconnect available', async () => {
  let state = active;
  const page = { total: 0, events: [] };
  const { call, calls, restart } = await fixture(({ path }, res) => {
    if (path.endsWith('/status')) return json(res, state);
    if (path.endsWith('/ledger')) return json(res, page);
    if (path.endsWith('/disconnect')) return res.writeHead(204).end();
    json(res, catalog);
  });
  const first = await call('status');
  expect(first.data.models).toEqual(['example']);
  state = legacy;
  const restricted = await call('status');
  expect(restricted.status).toBe(200);
  expect(restricted.data).toEqual({ ...legacy, deployment, models: [], traces: [] });
  for (const [action, body] of [
    ['models', models],
    ['test', test],
  ]) {
    const result = await call(action, body);
    expect(result.status).toBe(409);
    expect(result.data).toEqual({ error: 'reconnect' });
  }
  expect((await call('ledger', models)).data).toEqual(page);
  expect((await call('disconnect', models)).status).toBe(204);
  restart();
  expect((await call('test', test)).status).toBe(409);
  expect(calls.map((c) => c.path)).toEqual([
    '/auth/chatgpt/status',
    '/auth/chatgpt/models',
    '/auth/chatgpt/status',
    '/auth/chatgpt/status',
    '/auth/chatgpt/status',
    '/auth/chatgpt/ledger',
    '/auth/chatgpt/disconnect',
    '/auth/chatgpt/status',
  ]);
  state = active;
  const reconnected = await call('status');
  expect(reconnected.data.models).toEqual(['example']);
  expect(reconnected.data.traces).toHaveLength(1);
  expect(reconnected.data.traces[0].id).not.toBe(first.data.traces[0].id);
});

it.each([
  { ...active, requiresReconnection: false },
  { ...active, requiresReconnection: 'true' },
  { ...legacy, connectionId: 'short' },
  { state: 'available', requiresReconnection: true },
])('rejects an invalid reconnection flag or binding before discovery', async (state) => {
  const { call, calls } = await fixture((_, res) => json(res, state));
  expect((await call('status')).status).toBe(503);
  expect(calls.map((c) => c.path)).toEqual(['/auth/chatgpt/status']);
});

it('keeps unlock local and preserves browser access decisions for the ledger and account controls', async () => {
  const { call, calls } = await fixture(({ path, cookie: incoming }, res) => {
    if (path.endsWith('/ledger') && incoming === otherBrowser) return res.writeHead(403).end();
    if (path.endsWith('/status')) return json(res, locked);
    json(res, { error: 'reconnect' }, 409);
  });
  expect((await call('ledger', models, otherBrowser)).status).toBe(403);
  expect((await call('status')).data).toEqual({ ...locked, deployment });
  expect((await call('unlock', personal + '&requestId=' + locked.requestId)).status).toBe(404);
  expect((await call('ledger', models)).status).toBe(409);
  expect((await call('connect', connect)).status).toBe(409);
  expect((await call('disconnect', models)).status).toBe(409);
  expect(calls.some((c) => c.path.endsWith('/unlock'))).toBe(false);
});

it.each([
  { state: 'locked' },
  { ...locked, requestId: 'a'.repeat(23) },
  { ...locked, requestId: 'f'.repeat(25) },
  { ...locked, requestId: 'B'.repeat(24) },
  { ...locked, requestId: 'a'.repeat(20) + ';foo' },
  { ...locked, connectionId },
])('rejects a malformed or overbroad unlock response without setting a cookie', async (body) => {
  const { call } = await fixture((_, res) => {
    res.setHeader('Set-Cookie', cookie);
    json(res, body);
  });
  const status = await call('status', personal, '');
  expect(status.status).toBe(503);
  expect(status.headers['set-cookie']).toBeUndefined();
  expect(status.data).toEqual({ error: 'unavailable' });
});

it('discards stale models and traces across a browser lock and local approval', async () => {
  let state: object = active;
  const { call, calls } = await fixture(({ path }, res) => json(res, path.endsWith('/status') ? state : catalog));
  const first = await call('status');
  state = locked;
  expect((await call('status')).data).toEqual({ ...locked, deployment });
  expect(calls.filter((c) => c.path.endsWith('/models'))).toHaveLength(1);
  state = active;
  const next = await call('status');
  expect(next.data).toMatchObject({ ...active, models: ['example'] });
  expect(next.data.traces).toHaveLength(1);
  expect(next.data.traces[0].id).not.toBe(first.data.traces[0].id);
  expect(calls.filter((c) => c.path.endsWith('/models'))).toHaveLength(2);
});

it('separates a provider model denial from a local session expiry and accepts a fresh locked binding', async () => {
  let expired = false;
  const replacement = cookie.replace(browser, otherBrowser);
  const { call, calls } = await fixture(({ path }, res) => {
    if (path.endsWith('/status')) {
      if (!expired) return json(res, active);
      res.setHeader('Set-Cookie', replacement);
      return json(res, locked);
    }
    if (expired) return json(res, { error: 'reconnect' }, 409);
    json(res, { error: 'reconnect' }, 403);
  });
  expect((await call('status')).data).toMatchObject({
    ...active,
    modelError: 'rejected',
    traces: [{ operation: 'models', httpStatus: 403 }],
  });
  expired = true;
  const result = await call('models', models);
  expect(result.status).toBe(409);
  expect(result.data).toEqual({ error: 'reconnect' });
  const next = await call('status');
  expect(next.headers['set-cookie']).toEqual([replacement]);
  expect(next.data).toEqual({ ...locked, deployment });
  expect(calls.map((c) => c.path)).toEqual([
    '/auth/chatgpt/status',
    '/auth/chatgpt/models',
    '/auth/chatgpt/models',
    '/auth/chatgpt/status',
  ]);
});

it('refuses an unsafe locked cookie and cannot silently bind a new browser to an active account', async () => {
  let state: object = locked;
  const { call } = await fixture((_, res) => {
    res.setHeader('Set-Cookie', state === locked ? browser + '; Path=/' : cookie);
    json(res, state);
  });
  for (const account of [locked, active, legacy]) {
    state = account;
    const result = await call('status', personal, '');
    expect(result.status).toBe(503);
    expect(result.headers['set-cookie']).toBeUndefined();
  }
});

it('gets sign-in state and browser binding from the backend and passes explicit consent unchanged', async () => {
  let state: object = { state: 'available', intent: 'reconnect' };
  const { call, calls } = await fixture(({ path, cookie: incoming }, res) => {
    if (path === '/auth/chatgpt/connect') {
      state = { state: 'pending' };
      res.writeHead(303, { location }).end();
    } else if (path === '/auth/chatgpt/cancel') {
      state = { state: 'available', intent: 'reconnect', error: 'cancelled' };
      res.writeHead(204).end();
    } else {
      if (!incoming) res.setHeader('set-cookie', cookie);
      json(res, state);
    }
  });
  const available = await call('status', personal, '');
  expect(available.data).toEqual({ state: 'available', intent: 'reconnect', deployment, traces: [] });
  expect(available.headers['set-cookie']).toEqual([cookie]);
  const redirect = await call('connect', connect, browser + '; unrelated=ignore');
  expect(redirect.status).toBe(303);
  expect(redirect.headers.location).toBe(location);
  expect(calls[1]).toEqual({
    path: '/auth/chatgpt/connect',
    body: connect,
    method: 'POST',
    cookie: browser,
    auth: undefined,
  });
  expect((await call('status')).data).toEqual({ state: 'pending', deployment });
  expect((await call('cancel')).status).toBe(204);
  expect((await call('status')).data).toMatchObject({
    error: 'cancelled',
    traces: [{ operation: 'authorization', error: 'cancelled' }],
  });
});

it.each(['workspace', 'denied', 'timeout', 'changed', 'mismatch', 'expired', 'registration'])(
  'records a single %s authorization failure across repeated status checks without inventing an HTTP status',
  async (error) => {
    const { call } = await fixture((_, res) => json(res, { state: 'available', intent: 'reconnect', error }));
    const first = await call('status');
    const second = await call('status');
    expect(first.data.traces).toEqual([
      {
        operation: 'authorization',
        error,
        id: expect.stringMatching(/^[0-9a-f]{32}$/),
        startedAt: expect.any(Number),
        durationMs: expect.any(Number),
      },
    ]);
    expect(second.data.traces).toEqual(first.data.traces);
    expect(first.text).not.toContain(browser);
  },
);

it('uses verified status on each read, discovers once per connection, and resumes through the backend after restart', async () => {
  let selected = active;
  const { call, calls, restart } = await fixture(({ path }, res) => {
    if (path.endsWith('/status')) return json(res, selected);
    if (path.endsWith('/models')) return json(res, catalog);
    if (path.endsWith('/disconnect')) return res.writeHead(204).end();
    res.writeHead(200, { 'content-type': 'text/event-stream' }).end(event);
  });
  const first = await call('status');
  expect(first.data).toMatchObject({
    ...active,
    deployment,
    models: ['example'],
    traces: [{ operation: 'models', httpStatus: 200 }],
  });
  expect(calls[1].body).toBe(models);
  expect((await call('status')).data).toEqual(first.data);
  expect(calls.map((c) => c.path)).toEqual(['/auth/chatgpt/status', '/auth/chatgpt/models', '/auth/chatgpt/status']);
  const turn = await call('test', test);
  expect(turn.data).toMatchObject({
    model: 'example',
    modelSource: 'requested',
    text: 'answer',
    trace: { operation: 'responses', model: 'example', httpStatus: 200, outputKind: 'text' },
  });
  expect(calls.at(-1)?.body).toBe(test);
  const after = await call('status');
  expect(after.data.traces[0]).toEqual(turn.data.trace);
  expect(after.text).not.toMatch(/private|prompt|answer/);
  for (const [slot, key] of [
    [personal, otherBrowser],
    ['slot=work', browser],
  ]) {
    const isolated = await call('status', slot, key);
    expect(isolated.data.traces).toHaveLength(1);
    expect(isolated.data.traces[0].id).not.toBe(first.data.traces[0].id);
  }
  selected = { state: 'active', connectionId: 'd'.repeat(43) };
  const next = await call('status');
  expect(next.data.connectionId).toBe(selected.connectionId);
  expect(next.data.traces).toHaveLength(1);
  expect((await call('test', test)).status).toBe(409);
  selected = active;
  restart();
  expect((await call('test', test)).data.text).toBe('answer');
  expect(calls.slice(-3).map((c) => c.path)).toEqual([
    '/auth/chatgpt/status',
    '/auth/chatgpt/models',
    '/auth/chatgpt/test',
  ]);
  expect((await call('disconnect', models)).status).toBe(204);
  expect(calls.at(-1)?.body).toBe(models);
});

it('delivers a successful non-text completion without sending tool payloads to the browser or trace', async () => {
  const { call, calls } = await fixture(({ path }, res) => {
    if (path.endsWith('/status')) return json(res, active);
    if (path.endsWith('/models')) return json(res, catalog);
    res.writeHead(200, { 'content-type': 'application/vnd.provider+json' }).end(
      JSON.stringify({
        status: 'completed',
        output: [{ type: 'function_call', arguments: 'private' }],
        usage: { input_tokens: 12, output_tokens: 0, extra: 'private' },
      }),
    );
  });
  const result = await call('test', test);
  expect(result.status).toBe(200);
  expect(result.data).toMatchObject({
    text: null,
    model: 'example',
    modelSource: 'requested',
    trace: { operation: 'responses', httpStatus: 200, outputKind: 'non_text', inputTokens: 12, outputTokens: 0 },
  });
  expect(result.data.trace.error).toBeUndefined();
  expect(result.text).not.toMatch(/private|function_call|arguments/);
  const after = await call('status');
  expect(after.data.traces[0]).toEqual(result.data.trace);
  expect(after.text).not.toMatch(/private|function_call|arguments/);
  expect(calls.filter((c) => c.path.endsWith('/test'))).toHaveLength(1);
});

it.each([
  ['completed', { outputKind: 'empty' }],
  ['incomplete', { error: 'incomplete', reason: 'provider' }],
  ['cancelled', { error: 'incomplete', reason: 'provider' }],
] as const)('keeps only reported safe token counts for %s responses', async (state, outcome) => {
  const { call } = await fixture(({ path }, res) => {
    if (path.endsWith('/status')) return json(res, active);
    if (path.endsWith('/models')) return json(res, catalog);
    const response = { output: [], usage: { input_tokens: -1, output_tokens: 0, extra: 'private' } };
    const frame = { type: 'response.' + state, response };
    res.writeHead(200, { 'content-type': 'text/event-stream', 'x-trogonai-upstream': '1' });
    res.end('data: ' + JSON.stringify(frame) + '\n\n');
  });
  const result = await call('test', test);
  expect(result.data.trace).toEqual({
    id: expect.stringMatching(/^[a-f0-9]{32}$/),
    operation: 'responses',
    model: 'example',
    via: 'llm-gateway',
    startedAt: expect.any(Number),
    durationMs: expect.any(Number),
    httpStatus: 200,
    outputTokens: 0,
    ...outcome,
  });
  expect((await call('status')).data.traces[0]).toEqual(result.data.trace);
});

it('reports a relay rejection with the status the gateway returned and keeps the grant active', async () => {
  const { call, calls } = await fixture(({ path }, res) => {
    if (path.endsWith('/status')) return json(res, active);
    if (path.endsWith('/models')) return json(res, catalog);
    res.writeHead(502, { 'trogon-relay-rejected-status': '200' }).end('private provider detail');
  });
  await call('status');
  const result = await call('test', test);
  expect(result.data).toMatchObject({
    error: 'incomplete',
    reason: 'relay',
    trace: { error: 'incomplete', reason: 'relay', httpStatus: 502 },
  });
  expect(result.text).not.toContain('private');
  expect((await call('status')).data.state).toBe('active');
  expect(calls.filter((c) => c.path.endsWith('/test'))).toHaveLength(1);
});

it('checks models without inference and keeps quota traces free of diagnostics', async () => {
  let refreshed = false;
  const { call, calls } = await fixture(({ path }, res) => {
    if (path.endsWith('/status')) return json(res, active);
    if (path.endsWith('/models')) return json(res, refreshed ? { data: [{ id: 'latest' }] } : catalog);
    json(res, { error: { code: 'insufficient_quota', message: 'private reason' } }, 429);
  });
  await call('status');
  refreshed = true;
  expect((await call('models', models)).data.models).toEqual(['latest']);
  expect(calls.filter((c) => c.path.endsWith('/test'))).toHaveLength(0);
  expect((await call('test', test)).status).toBe(400);
  const result = await call('test', test.replace('model=example', 'model=latest'));
  expect(result.status).toBe(502);
  expect(result.data).toMatchObject({
    error: 'quota',
    trace: { operation: 'responses', model: 'latest', error: 'quota', httpStatus: 429 },
  });
  expect(result.text).not.toMatch(/private|insufficient_quota|prompt/);
  expect(calls.filter((c) => c.path.endsWith('/test'))).toHaveLength(1);
});

it.each([
  ['recovered', 'auth-recovered'],
  ['unavailable', 'auth-unavailable'],
  ['rejected', 'auth-rejected'],
  [undefined, 'auth-unavailable'],
  ['unknown', 'auth-unavailable'],
  [['reconnect', 'reconnect'], 'auth-unavailable'],
] as const)('keeps the account active after prompt 401 with recovery %j and never replays', async (action, error) => {
  const { call, calls } = await fixture(({ path }, res) => {
    if (path.endsWith('/status')) return json(res, active);
    if (path.endsWith('/models')) return json(res, catalog);
    res.setHeader('x-trogonai-upstream', '1');
    if (action) res.setHeader('x-trogonai-recovery', action);
    json(res, { message: 'private', error: 'reconnect' }, 401);
  });
  await call('status');
  const result = await call('test', test);
  expect(result.status).toBe(401);
  expect(result.data).toMatchObject({ error, trace: { error, via: 'llm-gateway', httpStatus: 401 } });
  expect(result.headers['x-trogonai-recovery']).toBeUndefined();
  expect(result.text).not.toContain('private');
  const current = await call('status');
  expect(current.data).toMatchObject({ ...active, models: ['example'] });
  expect(current.data.traces[0]).toEqual(result.data.trace);
  expect(calls.filter((c) => c.path.endsWith('/test'))).toHaveLength(1);
  expect(calls.filter((c) => c.path.endsWith('/models'))).toHaveLength(1);
});

it('never recovers or resends a prompt after a partial stream, even if its content mentions a 401', async () => {
  const { call, calls } = await fixture(({ path }, res) => {
    if (path.endsWith('/status')) return json(res, active);
    if (path.endsWith('/models')) return json(res, catalog);
    res.writeHead(200, { 'content-type': 'text/event-stream', 'x-trogonai-upstream': '1' });
    res.end('data: {"type":"response.output_text.delta","delta":"private 401 invalid_grant"}\n\n');
  });
  const failed = await call('test', test);
  expect(failed.data).toMatchObject({
    error: 'incomplete',
    reason: 'truncated',
    trace: { via: 'llm-gateway', httpStatus: 200 },
  });
  expect(failed.text).not.toMatch(/private|invalid_grant/);
  expect((await call('status')).data).toMatchObject(active);
  expect(calls.filter((c) => c.path.endsWith('/test'))).toHaveLength(1);
  expect(calls.filter((c) => c.path.endsWith('/models'))).toHaveLength(1);
});

it('accepts a manual resubmission after recovery without re-enrollment or rediscovery', async () => {
  let unauthorized = true;
  const { call, calls } = await fixture(({ path }, res) => {
    if (path.endsWith('/status')) return json(res, active);
    if (path.endsWith('/models')) return json(res, catalog);
    res.setHeader('x-trogonai-upstream', '1');
    if (unauthorized) {
      unauthorized = false;
      return res.writeHead(401, { 'x-trogonai-recovery': 'recovered' }).end();
    }
    res.writeHead(200, { 'content-type': 'text/event-stream' }).end(event);
  });
  await call('status');
  const failed = await call('test', test);
  expect(failed.data.error).toBe('auth-recovered');
  expect(calls.filter((c) => c.path.endsWith('/test'))).toHaveLength(1);
  const retried = await call('test', test);
  expect(retried.data).toMatchObject({ text: 'answer', trace: { via: 'llm-gateway', httpStatus: 200 } });
  const current = await call('status');
  expect(current.data).toMatchObject(active);
  expect(current.data.traces.slice(0, 2)).toEqual([retried.data.trace, failed.data.trace]);
  expect(calls.map((c) => c.path)).toEqual([
    '/auth/chatgpt/status',
    '/auth/chatgpt/models',
    '/auth/chatgpt/test',
    '/auth/chatgpt/test',
    '/auth/chatgpt/status',
  ]);
});

it.each([
  ['recovered', 'auth-recovered'],
  ['rejected', 'auth-rejected'],
  ['unavailable', 'auth-unavailable'],
  [undefined, 'auth-unavailable'],
] as const)('leaves discovery 401 with recovery %s to the next manual check', async (action, modelError) => {
  let retry = false;
  const { call, calls } = await fixture(({ path }, res) => {
    if (path.endsWith('/status')) return json(res, active);
    if (retry) return json(res, catalog);
    if (action) res.setHeader('x-trogonai-recovery', action);
    json(res, { message: 'private' }, 401);
  });
  const first = await call('status');
  expect(first.data).toMatchObject({
    ...active,
    models: [],
    modelError,
    traces: [{ operation: 'models', httpStatus: 401, error: modelError }],
  });
  expect(first.text).not.toContain('private');
  expect((await call('status')).data).toEqual(first.data);
  expect(calls.filter((c) => c.path.endsWith('/models'))).toHaveLength(1);
  retry = true;
  expect((await call('models', models)).data).toMatchObject({ ...active, models: ['example'] });
  expect(calls.filter((c) => c.path.endsWith('/test'))).toHaveLength(0);
});

it.each([429, 503])('ignores a reconnect header on HTTP %i', async (status) => {
  const { call, calls } = await fixture(({ path }, res) => {
    if (path.endsWith('/status')) return json(res, active);
    if (path.endsWith('/models')) return json(res, catalog);
    res.setHeader('x-trogonai-upstream', '1');
    res.setHeader('x-trogonai-recovery', 'reconnect');
    json(res, { message: 'private' }, status);
  });
  await call('status');
  const result = await call('test', test);
  expect(result.data).toMatchObject({
    error: status === 429 ? 'rate-limit' : 'unavailable',
    trace: { httpStatus: status },
  });
  expect((await call('status')).data.traces[0]).toEqual(result.data.trace);
  expect(calls.filter((c) => c.path.endsWith('/test'))).toHaveLength(1);
});

it.each(['models', 'test'])('requires reconnect only on a confirmed permanent 401 for %s', async (operation) => {
  const { call, calls } = await fixture(({ path }, res) => {
    if (path.endsWith('/status')) return json(res, active);
    if (path.endsWith('/' + operation)) {
      res.setHeader('x-trogonai-recovery', 'reconnect');
      return json(res, { message: 'private' }, 401);
    }
    json(res, catalog);
  });
  const current = await call('status');
  if (operation === 'models') {
    expect(current.data).toMatchObject({
      state: 'available',
      intent: 'reconnect',
      error: 'expired',
      traces: [{ error: 'reconnect', httpStatus: 401 }],
    });
  } else {
    const result = await call('test', test);
    expect(result.data).toMatchObject({ error: 'reconnect', trace: { httpStatus: 401 } });
    expect(result.text).not.toContain('private');
  }
  expect(calls.filter((c) => c.path.endsWith('/' + operation))).toHaveLength(1);
});

it('keeps an upstream 409 separate from a local sign-in conflict and records the gateway route', async () => {
  const { call, calls } = await fixture(({ path }, res) => {
    if (path.endsWith('/status')) return json(res, active);
    if (path.endsWith('/models')) return json(res, catalog);
    res.setHeader('x-trogonai-upstream', '1');
    json(res, { error: 'reconnect' }, 409);
  });
  const response = await call('test', test);
  expect(response.status).toBe(409);
  expect(response.data).toMatchObject({ error: 'rejected', trace: { via: 'llm-gateway', httpStatus: 409 } });
  expect(response.headers['x-trogonai-upstream']).toBeUndefined();
  expect((await call('status')).data.state).toBe('active');
  expect(calls.filter((c) => c.path.endsWith('/test'))).toHaveLength(1);
});

it.each(['busy', 'reconnect'])(
  'preserves the backend %s conflict without passing arbitrary response text',
  async (error) => {
    const { call } = await fixture(({ path }, res) => {
      if (path.endsWith('/status')) return json(res, active);
      if (path.endsWith('/models')) return json(res, catalog);
      json(res, { error }, 409);
    });
    await call('status');
    for (const [action, body] of [
      ['test', test],
      ['connect', connect],
      ['disconnect', models],
    ]) {
      const response = await call(action, body);
      expect(response.status).toBe(409);
      expect(response.data).toEqual({ error });
    }
  },
);

it('rejects invalid forms, mixed browser bindings, cross-origin and stale deployment before dispatch', async () => {
  const { call, calls } = await fixture((_, res) => res.writeHead(500).end());
  expect((await call('connect', connect.replace('example.test', 'example.dev'))).status).toBe(409);
  expect((await call('connect', connect.replace('intent=reconnect', 'intent=guess'))).status).toBe(400);
  expect((await call('connect', connect + '&intent=register')).status).toBe(400);
  expect((await call('test', test, browser + '; ' + otherBrowser)).status).toBe(403);
  expect((await call('test', test, '')).status).toBe(403);
  expect((await call('test', test, browser.replace('-8443=', '-9443='))).status).toBe(403);
  expect((await call('test', test, browser.replace('-8443=', '='))).status).toBe(403);
  expect((await call('test', test, browser, 'https://elsewhere.example')).status).toBe(403);
  expect((await call('test', test + '&prompt=other')).status).toBe(400);
  expect((await call('test', test + 'x'.repeat(2001))).status).toBe(400);
  expect((await call('status', 'slot=other')).status).toBe(400);
  expect(calls).toHaveLength(0);
});

it('fails closed for invalid, oversized or unsafe backend replies and an unsafe socket', async () => {
  const responses = [
    { ...active, diagnostic: 'private' },
    { state: 'available', error: 'private' },
    { ...active, connectionId: 'short' },
    { state: 'available', detail: 'x'.repeat(8192) },
  ];
  const { call, socket, calls } = await fixture(({ path }, res) => {
    if (path.endsWith('/connect')) return res.writeHead(303, { location: 'https://elsewhere.example/private' }).end();
    json(res, responses.shift() ?? active);
  });
  for (let n = 0; n < 4; n++) {
    const result = await call('status');
    expect(result.status).toBe(503);
    expect(result.text).not.toContain('private');
  }
  const redirect = await call('connect', connect);
  expect(redirect.status).toBe(503);
  expect(redirect.headers.location).toBeUndefined();
  chmodSync(socket, 0o666);
  expect((await call('status')).status).toBe(503);
  expect(calls).toHaveLength(5);
});

it.each(['disconnect', 'legacy'])(
  'coalesces discovery in parallel tabs and cancels an in-flight answer on %s',
  async (change) => {
    let state = active;
    const events = new EventEmitter();
    const discovery = once(events, 'discovery');
    const started = once(events, 'started');
    const aborted = once(events, 'aborted');
    const { call, calls } = await fixture(({ path }, res) => {
      if (path.endsWith('/status')) return json(res, state);
      if (path.endsWith('/models')) return events.emit('discovery', res);
      if (path.endsWith('/test')) {
        res.once('close', () => events.emit('aborted'));
        res.writeHead(200, { 'content-type': 'text/event-stream' });
        res.write('data: {"type":"response.output_text.delta","delta":"private"}\n\n');
        return events.emit('started');
      }
      res.writeHead(204).end();
    });
    const first = call('status');
    const [pending] = (await discovery) as [ServerResponse];
    const second = call('status');
    expect((await call('models', models)).data).toEqual({ error: 'busy' });
    json(pending, catalog);
    expect((await first).data).toEqual((await second).data);
    expect(calls.filter((c) => c.path.endsWith('/models'))).toHaveLength(1);
    const turn = call('test', test);
    await started;
    expect((await call('test', test)).data).toEqual({ error: 'busy' });
    if (change === 'legacy') {
      state = legacy;
      expect((await call('status')).data).toEqual({ ...legacy, deployment, models: [], traces: [] });
    } else {
      expect((await call('disconnect', models)).status).toBe(204);
    }
    await aborted;
    expect((await turn).data).toEqual({ error: 'reconnect' });
    expect(calls.filter((c) => c.path.endsWith('/test'))).toHaveLength(1);
  },
);

it('rejects a malformed browser cookie and preserves a secure renewal for the same active browser', async () => {
  let issued = browser + '; Path=/';
  const { call, calls } = await fixture(({ path }, res) => {
    if (path.endsWith('/models')) return json(res, catalog);
    res.setHeader('Set-Cookie', issued);
    json(res, issued === cookie ? active : { state: 'available', intent: 'register' });
  });
  const invalid = await call('status', personal, '');
  expect(invalid.status).toBe(503);
  expect(invalid.headers['set-cookie']).toBeUndefined();
  issued = cookie;
  const renewed = await call('status');
  expect(renewed.status).toBe(200);
  expect(renewed.headers['set-cookie']).toEqual([cookie]);
  expect(calls).toHaveLength(3);
});

it('never sends a prompt after a browser has gone away during discovery', async () => {
  const events = new EventEmitter();
  const discovery = once(events, 'discovery');
  const { nextClose, send, call, calls } = await fixture(({ path }, res) => {
    if (path.endsWith('/status')) return json(res, active);
    if (path.endsWith('/models')) return events.emit('discovery', res);
    res.end(event);
  });
  const closed = nextClose();
  const controller = new AbortController();
  const turn = send('/auth/chatgpt/test', { body: test, cookie: browser, signal: controller.signal });
  const [pending] = (await discovery) as [ServerResponse];
  controller.abort();
  await expect(turn).rejects.toMatchObject({ name: 'AbortError' });
  await closed;
  json(pending, catalog);
  await call('status');
  expect(calls.map((c) => c.path)).not.toContain('/auth/chatgpt/test');
});

// Replaces the clock behind every deadline, so a test decides which ones pass.
function deadlines() {
  const timers: { after: number; controller: AbortController }[] = [];
  vi.spyOn(AbortSignal, 'timeout').mockImplementation((after) => {
    const controller = new AbortController();
    timers.push({ after, controller });
    return controller.signal;
  });
  return (elapsed: number) => {
    for (const { after, controller } of timers) if (after <= elapsed) controller.abort();
  };
}

it('confirms a disconnect whose credential cleanup takes a minute', async () => {
  const pass = deadlines();
  const { call } = await fixture((_, res) => {
    pass(60_000);
    setImmediate(() => res.writeHead(204).end());
  });
  expect((await call('disconnect', models)).status).toBe(204);
});

it('says why a disconnect was not confirmed', async () => {
  const log = vi.spyOn(console, 'error').mockImplementation(() => {});
  const pass = deadlines();
  const replies = [
    () => pass(90_000),
    (res: ServerResponse) => res.writeHead(503).end(),
    (res: ServerResponse) => res.destroy(),
  ];
  const { call } = await fixture((_, res) => replies.shift()?.(res));
  for (const error of ['timeout', 'failed', 'unavailable']) {
    const response = await call('disconnect', models);
    expect(response.status).toBe(503);
    expect(response.data).toEqual({ error });
    expect(log).toHaveBeenLastCalledWith('Could not confirm /auth/chatgpt/disconnect: ' + error);
  }
});
