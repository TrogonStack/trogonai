import { EventEmitter, once } from 'node:events';
import type { ServerResponse } from 'node:http';
import { setImmediate } from 'node:timers/promises';

import { expect, it } from 'vitest';

import { planTurn } from './plan-responses';
import { browser, fixture, json, personal } from './testing/local-backend';

const connectionId = 'a'.repeat(43);
const model = 'example';
const selection = personal + '&connectionId=' + connectionId;
const endpoint = '/auth/chatgpt/test';
const request = {
  body: selection + '&model=' + model + '&prompt=private',
  cookie: browser,
  accept: 'text/event-stream',
};
const headers = { 'content-type': 'text/event-stream', 'x-trogonai-upstream': '1' };
const frame = (data: object) => 'data: ' + JSON.stringify(data) + '\n\n';
const delta = (text: string) => frame({ type: 'response.output_text.delta', delta: text, extra: 'private' });
const done = frame({
  type: 'response.completed',
  response: { output: [], usage: { input_tokens: 4, output_tokens: 2 } },
});

function setup(test: (res: ServerResponse) => void) {
  return fixture(({ path }, res) => {
    if (path.endsWith('/status')) return json(res, { state: 'active', connectionId });
    if (path.endsWith('/models')) return json(res, { models: [{ slug: model }] });
    if (path.endsWith('/disconnect')) return res.writeHead(204).end();
    test(res);
  });
}

function events(text: string) {
  expect(text.endsWith('\n\n')).toBe(true);
  return text
    .slice(0, -2)
    .split('\n\n')
    .map((entry) => {
      const [, name, value] = /^event: (\w+)\ndata: (.+)$/.exec(entry) ?? [];
      return { name, data: JSON.parse(value) };
    });
}

it('negotiates a safe terminal event even for a document without deltas and keeps JSON by default', async () => {
  const { send } = await setup((res) => {
    json(res, { status: 'completed', output: [{ type: 'function_call', arguments: 'private' }] });
  });
  const result = await send(endpoint, request);
  expect(result.status).toBe(200);
  expect(result.headers['content-type']).toBe('text/event-stream; charset=utf-8');
  expect(result.headers['cache-control']).toContain('no-store');
  expect(result.text).not.toContain('private');
  expect(events(result.text)).toMatchObject([
    { name: 'completed', data: { text: null, model, trace: { outputKind: 'non_text' } } },
  ]);
  for (const accept of [undefined, '*/*', 'application/json', 'text/event-stream;q=0']) {
    const legacy = await send(endpoint, { ...request, accept });
    expect(legacy.headers['content-type']).toBe('application/json');
    expect(legacy.data).toMatchObject({ model, text: null });
  }
});

it('delivers validated text before upstream EOF, then returns the authoritative answer and trace once', async () => {
  const gate = new EventEmitter();
  const first = once(gate, 'delta');
  const started = once(gate, 'start');
  const text = '🌍\r\n\nevent: error\ndata: test';
  const { send, call, calls } = await setup((res) => {
    res.writeHead(200, headers);
    res.write(frame({ type: 'response.function_call_arguments.delta', delta: 'private' }));
    const bytes = Buffer.from(delta(text));
    const cut = bytes.indexOf('🌍') + 1;
    res.write(bytes.subarray(0, cut));
    res.write(bytes.subarray(cut));
    gate.emit('start', res);
  });
  const pending = send(endpoint, {
    ...request,
    onBody: (value) => {
      if (value.endsWith('\n\n')) gate.emit('delta', value);
    },
  });
  const [peer] = (await started) as [ServerResponse];
  const [preview] = await first;
  expect(events(preview)).toEqual([{ name: 'delta', data: { text } }]);
  expect((await send(endpoint, request)).status).toBe(409);
  peer.end(delta('!') + frame({ type: 'response.output_text.done', text: 'final' }) + done);
  const result = await pending;
  expect(result.text).not.toContain('private');
  const received = events(result.text);
  expect(received).toMatchObject([
    { name: 'delta', data: { text } },
    { name: 'delta', data: { text: '!' } },
    {
      name: 'completed',
      data: {
        model,
        text: 'final',
        trace: { inputTokens: 4, outputTokens: 2, outputKind: 'text', via: 'llm-gateway' },
      },
    },
  ]);
  const history = await call('status');
  expect(history.data.traces[0]).toEqual(received[2].data.trace);
  expect(history.text).not.toMatch(/private|final|🌍/);
  expect(calls.filter((c) => c.path === endpoint)).toHaveLength(1);
});

it('waits for each write to drain and ignores late or empty deltas', async () => {
  const body =
    delta('first') +
    delta('') +
    delta('second') +
    frame({ type: 'response.output_text.done', text: 'full' }) +
    delta('late') +
    done;
  const order: string[] = [];
  const answer = await planTurn(
    async () => new Response(body, { headers: { 'content-type': 'text/plain' } }),
    model,
    new AbortController().signal,
    () => order.push('completed'),
    async (text) => {
      order.push(text);
      await setImmediate();
      order.push('drained');
    },
  );
  expect(order).toEqual(['first', 'drained', 'second', 'drained', 'completed']);
  expect(answer.text).toBe('full');
});

it('rejects a dropped gateway transfer even if a completion frame arrived', async () => {
  const gate = new EventEmitter();
  const started = once(gate, 'start');
  const first = once(gate, 'delta');
  const { send } = await setup((res) => {
    res.writeHead(200, headers).write(delta('preview') + done);
    gate.emit('start', res);
  });
  const pending = send(endpoint, { ...request, onBody: () => gate.emit('delta') });
  const [peer] = (await started) as [ServerResponse];
  await first;
  peer.destroy();
  const result = await pending;
  expect(events(result.text)).toMatchObject([
    { name: 'delta', data: { text: 'preview' } },
    { name: 'error', data: { error: 'incomplete', reason: 'truncated' } },
  ]);
});

it.each([
  [frame({ type: 'error', error: { code: 'usage_limit_reached', message: 'private' } }), { error: 'usage-limit' }],
  [
    frame({ type: 'response.incomplete', response: { usage: { input_tokens: 9, output_tokens: 0 } } }),
    { error: 'incomplete', reason: 'provider', trace: { inputTokens: 9, outputTokens: 0 } },
  ],
  [delta('ignored').slice(0, -2), { error: 'incomplete', reason: 'truncated' }],
  [
    frame({ type: 'response.output_text.delta', delta: { value: 'private' } }),
    { error: 'incomplete', reason: 'output' },
  ],
] as const)('terminates a partial stream with a closed error and no replay (%#)', async (suffix, failure) => {
  const { send, calls } = await setup((res) => res.writeHead(200, headers).end(delta('preview') + suffix));
  const result = await send(endpoint, request);
  expect(result.status).toBe(200);
  expect(result.text).not.toMatch(/private|ignored/);
  const received = events(result.text);
  expect(received).toMatchObject([
    { name: 'delta', data: { text: 'preview' } },
    { name: 'error', data: failure },
  ]);
  expect(received[1].data.trace).toMatchObject({ httpStatus: 200, error: failure.error });
  expect(received[1].data.trace.outputKind).toBeUndefined();
  expect(calls.filter((c) => c.path === endpoint)).toHaveLength(1);
});

it('retains origin, browser, selection and provider errors before committing stream headers', async () => {
  const { send, calls } = await setup((res) => {
    res.setHeader('x-trogonai-upstream', '1');
    json(res, { error: { code: 'insufficient_quota', message: 'private' } }, 429);
  });
  expect((await send(endpoint, { ...request, origin: 'https://example.invalid' })).status).toBe(403);
  expect((await send(endpoint, { ...request, cookie: undefined })).status).toBe(403);
  expect((await send(endpoint, { ...request, body: request.body.replace(connectionId, 'c'.repeat(43)) })).status).toBe(
    409,
  );
  expect((await send(endpoint, { ...request, body: request.body.replace(model, 'unlisted') })).status).toBe(400);
  const result = await send(endpoint, request);
  expect(result.status).toBe(429);
  expect(result.headers['content-type']).toBe('application/json');
  expect(result.data.error).toBe('quota');
  expect(result.text).not.toContain('private');
  expect(calls.filter((c) => c.path === endpoint)).toHaveLength(1);
});

it('aborts the backend socket when the browser leaves after a delta and frees the connection', async () => {
  const gate = new EventEmitter();
  const aborted = once(gate, 'aborted');
  const controller = new AbortController();
  const { send, call, calls } = await setup((res) => {
    res.on('close', () => gate.emit('aborted'));
    res.writeHead(200, headers).write(delta('preview'));
  });
  const pending = send(endpoint, { ...request, signal: controller.signal, onBody: () => controller.abort() });
  await expect(pending).rejects.toThrow();
  await aborted;
  expect((await call('models', selection)).status).toBe(200);
  expect(calls.filter((c) => c.path === endpoint)).toHaveLength(1);
});

it('terminates an active stream on disconnect without writing a second set of HTTP headers', async () => {
  const gate = new EventEmitter();
  const first = once(gate, 'delta');
  const { send, call } = await setup((res) => res.writeHead(200, headers).write(delta('preview')));
  const pending = send(endpoint, { ...request, onBody: () => gate.emit('delta') });
  await first;
  expect((await call('disconnect', selection)).status).toBe(204);
  const result = await pending;
  expect(events(result.text)).toEqual([
    { name: 'delta', data: { text: 'preview' } },
    { name: 'error', data: { error: 'reconnect' } },
  ]);
});
