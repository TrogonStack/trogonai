import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { once } from 'node:events';
import { mkdtempSync, rmSync } from 'node:fs';
import { createServer } from 'node:http';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { PassThrough, Readable, Writable } from 'node:stream';
import { test } from 'node:test';

import { streamResponses } from './responses.mjs';

const body = Buffer.from('  {"model":"fixture","stream":true,"store":false,"extra":{"id":12345678901234567890}}\n');
const delta = Buffer.from('event: response.output_text.delta\r\ndata: {"delta":"🦜"}\r\n\r\n');
const done = Buffer.from('data: {"type":"response.completed"}\n\n');

async function gateway(t, respond) {
  const directory = mkdtempSync(join(tmpdir(), 'stream-'));
  const socketPath = join(directory, 'api.sock');
  const identity = randomUUID();
  const calls = [];
  const server = createServer(async (req, res) => {
    const chunks = [];
    for await (const part of req) chunks.push(part);
    calls.push({
      method: req.method,
      path: req.url,
      authorized: req.headers.authorization === 'Bearer ' + identity,
      key: req.headers['idempotency-key'],
      client: req.headers['x-trogonai-client'],
      parent: req.headers.traceparent,
      body: Buffer.concat(chunks),
    });
    respond(res);
  });
  t.after(() => {
    server.closeAllConnections();
    server.close();
    rmSync(directory, { recursive: true, force: true });
  });
  server.listen(socketPath);
  await once(server, 'listening');
  const run = (output, options = {}) =>
    streamResponses({
      input: Readable.from([body.subarray(0, 3), body.subarray(3)]),
      output,
      socketPath,
      identify: async () => identity,
      signal: AbortSignal.timeout(4000),
      ...options,
    });
  return { run, calls };
}

test('forwards exact bytes and yields the first delta before the gateway completes', async (t) => {
  const first = Promise.withResolvers();
  const { run, calls } = await gateway(t, (res) => {
    res.writeHead(200, { 'Content-Type': 'text/event-stream; charset=utf-8' });
    res.write(delta);
    first.promise.then(() => res.end(done));
  });
  const key = randomUUID();
  const chunks = [];
  const output = new PassThrough();
  output.on('data', (part) => {
    chunks.push(part);
    if (Buffer.concat(chunks).equals(delta)) first.resolve();
  });
  await run(output, { key });
  assert.deepEqual(calls, [
    { method: 'POST', path: '/v1/responses', authorized: true, key, body, client: undefined, parent: undefined },
  ]);
  assert.deepEqual(Buffer.concat(chunks), Buffer.concat([delta, done]));
});

test('each new call gets a fresh key and errors never expose gateway details or trigger retries', async (t) => {
  const { run, calls } = await gateway(t, (res) => {
    res.writeHead(403, { 'Content-Type': 'text/event-stream' });
    res.end('private response');
  });
  for (let i = 0; i < 2; i++) {
    const output = new PassThrough();
    await assert.rejects(run(output), { message: 'Gateway returned HTTP 403.' });
    assert.equal(output.readableLength, 0);
  }
  assert.equal(calls.length, 2);
  assert.match(calls[0].key, /^[a-f0-9-]{36}$/);
  assert.notEqual(calls[0].key, calls[1].key);
});

test('a non-streaming HTTP 200 never reaches stdout', async (t) => {
  const { run } = await gateway(t, (res) => {
    res.writeHead(200, { 'Content-Type': 'application/json' });
    res.end('private response');
  });
  const output = new PassThrough();
  await assert.rejects(run(output), { message: 'Expected an event stream.' });
  assert.equal(output.readableLength, 0);
});

test('broken output cancels the active response without a second request', { timeout: 5000 }, async (t) => {
  const closed = Promise.withResolvers();
  const { run, calls } = await gateway(t, (res) => {
    res.on('close', closed.resolve);
    res.writeHead(200, { 'Content-Type': 'text/event-stream' });
    res.write(delta);
  });
  const output = new Writable({
    write(_chunk, _encoding, callback) {
      callback(new Error('private downstream failure'));
    },
  });
  await assert.rejects(run(output), { message: 'Gateway stream interrupted.' });
  await closed.promise;
  assert.equal(calls.length, 1);
});

test('an expired deadline closes a stalled request before receiving headers', { timeout: 5000 }, async (t) => {
  const abort = new AbortController();
  const closed = Promise.withResolvers();
  const { run, calls } = await gateway(t, (res) => {
    res.on('close', closed.resolve);
    abort.abort();
  });
  await assert.rejects(run(new PassThrough(), { signal: abort.signal }), { message: 'Gateway stream interrupted.' });
  await closed.promise;
  assert.equal(calls.length, 1);
});

test('cancellation still stops an SSE stream under backpressure', { timeout: 5000 }, async (t) => {
  const abort = new AbortController();
  const { run } = await gateway(t, (res) => {
    res.writeHead(200, { 'Content-Type': 'text/event-stream' });
    res.write(delta);
    res.write(done);
  });
  const stalled = Promise.withResolvers();
  const output = new Writable({
    highWaterMark: 1,
    write(_chunk, _encoding, _callback) {
      stalled.resolve();
    },
  });
  const pending = run(output, { signal: abort.signal });
  await stalled.promise;
  abort.abort();
  await assert.rejects(pending, { message: 'Gateway stream interrupted.' });
  assert.ok(output.destroyed);
});

test('oversized responses are cut off at the absolute relay byte budget', async (t) => {
  const maximum = 8 * 1024 * 1024;
  const { run } = await gateway(t, (res) => {
    res.writeHead(200, { 'Content-Type': 'text/event-stream' });
    res.end(Buffer.alloc(maximum + 1));
  });
  let written = 0;
  const output = new Writable({
    write(chunk, _encoding, callback) {
      written += chunk.length;
      callback();
    },
  });
  await assert.rejects(run(output), { message: 'Response exceeded the relay limit.' });
  assert.ok(written <= maximum);
});

test('bad idempotency keys and unbounded input fail before acquiring an identity', async () => {
  let attempts = 0;
  for (const [key, bytes] of [
    ['bad', body],
    ['00000000-0000-0000-0000-000000000000', body],
    [randomUUID(), Buffer.alloc(256 * 1024 + 1)],
    [randomUUID(), Buffer.alloc(0)],
  ]) {
    await assert.rejects(
      streamResponses({
        input: Readable.from([bytes]),
        output: new PassThrough(),
        key,
        identify: async () => {
          attempts++;
          throw new Error('private failure');
        },
      }),
      { message: 'Invalid request or idempotency key.' },
    );
  }
  assert.equal(attempts, 0);
});

test('only Codex mode marks the private request and returns a short server-selected lookup', async (t) => {
  const trace = randomUUID().replaceAll('-', '');
  const { run, calls } = await gateway(t, (res) => {
    res.writeHead(200, { 'Content-Type': 'text/event-stream', 'x-trogonai-trace': trace });
    res.end(done);
  });
  const lookups = [];
  const output = new PassThrough();
  await run(output, { onCodexTrace: (value) => lookups.push(value) });
  assert.deepEqual(output.read(), done);
  assert.deepEqual(lookups, [trace.slice(0, 16)]);
  assert.equal(calls[0].client, 'codex');
  assert.equal(calls[0].parent, undefined);
  assert.ok(calls[0].authorized);
  await run(new PassThrough());
  assert.equal(calls[1].client, undefined);
});

test('denial is traceable but invalid and ambiguous diagnostics are dropped', async (t) => {
  const trace = randomUUID().replaceAll('-', '');
  const values = [trace, [trace, trace], '0'.repeat(32), trace + 'extra', 'private text'];
  const { run } = await gateway(t, (res) => {
    res.writeHead(403, { 'x-trogonai-trace': values.shift() });
    res.end('private response');
  });
  const lookups = [];
  while (values.length) {
    const output = new PassThrough();
    await assert.rejects(run(output, { onCodexTrace: (value) => lookups.push(value) }), {
      message: 'Gateway returned HTTP 403.',
    });
    assert.equal(output.readableLength, 0);
  }
  assert.deepEqual(lookups, [trace.slice(0, 16)]);
});
