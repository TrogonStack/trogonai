import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { request } from 'node:http';
import { PassThrough, Readable } from 'node:stream';
import { buffer, text } from 'node:stream/consumers';
import { test } from 'node:test';

import { startBridge } from './codex-bridge.mjs';

const model = 'gpt-6.3-astra';
const body = Buffer.from(
  '  {"model":"gpt-6.3-astra", "stream":true,"store":false,"future":{"n":12345678901234567890}}\n',
);
const first = Buffer.from(
  'event: response.output_text.delta\r\ndata: {"type":"response.output_text.delta","delta":"🦜"}\r\n\r\n',
);
const last = Buffer.from('data: {"type":"response.completed"}\n\n');

async function client(t, forward) {
  const { baseUrl, token, close } = await startBridge({ model, forward });
  let stopping;
  const shutdown = () => (stopping ??= close());
  t.after(shutdown);
  assert.match(baseUrl, /^http:\/\/127\.0\.0\.1:\d+\/v1$/);
  const send = ({ method = 'POST', path = '/responses', headers, input = body, authorize = true } = {}) =>
    new Promise((resolve, reject) => {
      const req = request(
        baseUrl + path,
        {
          agent: false,
          method,
          signal: AbortSignal.timeout(4000),
          headers: {
            'Content-Type': 'application/json',
            Accept: 'text/event-stream',
            ...(authorize && { Authorization: 'Bearer ' + token }),
            ...headers,
          },
        },
        resolve,
      );
      req.on('error', reject);
      req.end(input);
    });
  return { send, shutdown };
}

test('passes the native request unchanged and delivers the first event before the worker finishes', async (t) => {
  const stream = new PassThrough();
  let received;
  const { send } = await client(t, async ({ body }) => {
    received = body;
    stream.write(first);
    return { status: 200, stream };
  });
  const response = await send();
  assert.equal(response.statusCode, 200);
  assert.match(response.headers['content-type'], /^text\/event-stream\b/);
  assert.deepEqual(received, body);
  const chunks = [];
  for await (const chunk of response) {
    chunks.push(chunk);
    if (!stream.writableEnded && Buffer.concat(chunks).equals(first)) stream.end(last);
  }
  assert.deepEqual(Buffer.concat(chunks), Buffer.concat([first, last]));
});

test('the same request keeps its worker UUID on retry while a different request gets a new UUID', async (t) => {
  const keys = [];
  const { send } = await client(t, async ({ key }) => {
    keys.push(key);
    return { status: 200, stream: Readable.from([last]) };
  });
  for (const input of [body, body, Buffer.from(JSON.stringify({ model, stream: true, store: false, input: 'next' }))]) {
    assert.deepEqual(await buffer(await send({ input })), last);
  }
  assert.equal(keys.length, 3);
  for (const key of keys) assert.match(key, /^[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}$/);
  assert.equal(keys[0], keys[1]);
  assert.notEqual(keys[1], keys[2]);
});

test('rejects untrusted, off-route and invalid requests before starting a worker', async (t) => {
  let calls = 0;
  const { send } = await client(t, async () => {
    calls++;
    return { status: 200, stream: Readable.from([last]) };
  });
  const oversized = Buffer.concat([body, Buffer.alloc(256 * 1024 + 1 - body.length, 32)]);
  for (const options of [
    { authorize: false },
    { headers: { Authorization: 'Bearer ' + randomUUID() } },
    { headers: { Cookie: 'session=synthetic' } },
    { headers: { Host: 'wrong.invalid' } },
    { headers: { Origin: 'https://example.invalid' } },
    { method: 'PUT' },
    { path: '/models' },
    { path: '/responses?extra=true' },
    { headers: { 'Content-Type': 'text/plain' } },
    { headers: { 'Content-Encoding': 'gzip' } },
    { input: '{' },
    { input: JSON.stringify({ model: 'other', stream: true, store: false }) },
    { input: JSON.stringify({ model, stream: false, store: false }) },
    { input: oversized },
    { headers: { 'Transfer-Encoding': 'chunked' }, input: oversized },
  ]) {
    const response = await send(options);
    await buffer(response);
    assert.ok(response.statusCode >= 400 && response.statusCode < 500);
    assert.equal(calls, 0);
  }
});

test('keeps worker error bodies and internal failures private without retrying', async (t) => {
  let calls = 0;
  const { send } = await client(t, async () => {
    if (++calls === 1) return { status: 403, stream: Readable.from(['private worker failure']) };
    throw new Error('private worker exception');
  });
  for (let i = 0; i < 2; i++) {
    const response = await send();
    assert.ok(response.statusCode >= 400);
    assert.ok(!(await text(response)).includes('private worker'));
  }
  assert.equal(calls, 2);
});

test('a worker failure after the first event interrupts the HTTP response', async (t) => {
  const stream = new PassThrough();
  const { send } = await client(t, async () => {
    stream.write(first);
    return { status: 200, stream };
  });
  const response = await send();
  assert.equal(response.statusCode, 200);
  const reading = buffer(response);
  stream.destroy(new Error('private worker failure'));
  await assert.rejects(reading);
  assert.equal(response.complete, false);
});

test('closing the Codex response cancels the active worker', { timeout: 5000 }, async (t) => {
  const cancelled = Promise.withResolvers();
  const { send } = await client(t, async ({ signal }) => {
    signal.addEventListener('abort', cancelled.resolve, { once: true });
    const stream = new PassThrough();
    stream.write(first);
    return { status: 200, stream };
  });
  const response = await send();
  assert.equal(response.statusCode, 200);
  response.destroy();
  await cancelled.promise;
});

test('bridge shutdown cancels a worker still waiting for headers', { timeout: 5000 }, async (t) => {
  const started = Promise.withResolvers();
  const cancelled = Promise.withResolvers();
  const { send, shutdown } = await client(t, async ({ signal }) => {
    signal.addEventListener('abort', cancelled.resolve, { once: true });
    started.resolve();
    await cancelled.promise;
    throw new Error('worker cancelled');
  });
  const rejected = assert.rejects(send());
  await started.promise;
  await shutdown();
  await Promise.all([rejected, cancelled.promise]);
});

test('a Codex caller cannot select telemetry context or read internal diagnostics', async (t) => {
  let forwarded;
  const { send } = await client(t, async (request) => {
    forwarded = request;
    return { status: 200, stream: Readable.from([last]), traceId: randomUUID() };
  });
  const response = await send({
    headers: {
      traceparent: '00-' + 'a'.repeat(32) + '-' + 'b'.repeat(16) + '-01',
      tracestate: 'vendor=private',
      baggage: 'private=content',
      'x-trogonai-client': 'private',
      'x-trogonai-trace': 'a'.repeat(32),
    },
  });
  assert.deepEqual(Object.keys(forwarded).sort(), ['body', 'key', 'signal']);
  assert.deepEqual(forwarded.body, body);
  assert.equal(response.headers['x-trogonai-trace'], undefined);
  assert.equal(response.headers.traceparent, undefined);
  assert.deepEqual(await buffer(response), last);
});
