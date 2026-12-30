import assert from 'node:assert/strict';
import test from 'node:test';

import { create, toBinary } from '@bufbuild/protobuf';
import { StringValueSchema } from '@bufbuild/protobuf/wkt';
import { Code, createClient, createContextKey, createContextValues } from '@connectrpc/connect';
import { createAsyncIterable } from '@connectrpc/connect/protocol';
import { headers, Match } from '@nats-io/nats-core';
import { createNatsTransport, registerNatsService } from '@trogonstack/connect-nats';

import { echo, fixture, trackOptionReads } from './fixture.mjs';
import { startNats } from './server.mjs';

const watch = 'example.echo.v1.Watch';
const body = (value) => toBinary(StringValueSchema, create(StringValueSchema, { value }));
function fields(values) {
  const result = headers();
  for (const [k, v] of Object.entries(values)) result.set(k, v);
  return result;
}

function respond(connection, subject, fn) {
  return connection.subscribe(subject, {
    callback: (err, msg) => {
      assert.ifError(err);
      fn(msg);
    },
  });
}

function trackInboxes(t, connection) {
  const subscribe = connection.subscribe.bind(connection);
  const inboxes = [];
  t.mock.method(connection, 'subscribe', (subject, options) => {
    const sub = subscribe(subject, options);
    if (subject.startsWith('_INBOX.')) inboxes.push(sub);
    return sub;
  });
  return inboxes;
}

for (const websocket of [false, true]) {
  test(`independent unary calls over ${websocket ? 'WebSocket' : 'TCP'} publish once and preserve Connect metadata`, async (t) => {
    const connection = await startNats(t, '', websocket);
    const requests = [];
    respond(connection, 'echo.say', (msg) => {
      requests.push(msg);
      if (requests.length === 2) {
        for (const item of [...requests].reverse()) {
          item.respond(item.data, {
            headers: fields({ 'X-Trace': 'arrived', 'Trailer-X-Trace': 'complete', 'X-Other': 'ignored' }),
          });
        }
      }
    });
    const key = createContextKey('missing');
    const transport = createNatsTransport({
      connection,
      inboxPrefix: '_INBOX.scoped',
      allowedHeaders: ['x-trace', 'Authorization', 'grpc-status', 'grpc-timeout', 'content-type'],
      interceptors: [
        (next) => (req) => {
          req.header.set('x-trace', req.contextValues.get(key));
          return next(req);
        },
      ],
    });
    const calls = ['first', 'second'].map((value) =>
      transport.unary(
        echo.method.say,
        undefined,
        3000,
        {
          authorization: 'example',
          cookie: 'unlisted',
          'grpc-status': '1',
          'grpc-timeout': '1H',
          'content-type': 'text/plain',
        },
        { value },
        createContextValues().set(key, value),
      ),
    );
    const result = await Promise.all(calls);
    assert.deepEqual(
      result.map((r) => r.message.value),
      ['first', 'second'],
    );
    assert.equal(result[0].header.get('x-trace'), 'arrived');
    assert.equal(result[0].header.has('x-other'), false);
    assert.equal(result[0].trailer.get('x-trace'), 'complete');
    assert.equal(requests.length, 2);
    assert.notEqual(requests[0].reply, requests[1].reply);
    assert.match(requests[0].reply, /^_INBOX\.scoped\./);
    assert.equal(requests[0].headers.get('x-trace'), 'first');
    assert.equal(requests[0].headers.get('authorization', Match.IgnoreCase), 'example');
    assert.equal(requests[0].headers.has('cookie', Match.IgnoreCase), false);
    assert.deepEqual(requests[0].headers.values('content-type', Match.IgnoreCase), ['application/protobuf']);
    assert.equal(requests[0].headers.has('grpc-status', Match.IgnoreCase), false);
    assert.match(requests[0].headers.get('grpc-timeout'), /^\d+m$/);
  });
}

test('repeat unary and streaming calls reuse prepared methods with fresh request headers', async (t) => {
  const connection = await startNats(t);
  const descriptor = fixture();
  const client = createClient(descriptor, createNatsTransport({ connection, allowedHeaders: ['X-Trace'] }));
  respond(connection, 'echo.say', (msg) => msg.respond(body(msg.headers.get('x-trace'))));
  respond(connection, watch, (msg) => {
    msg.respond(body(msg.headers.get('x-trace')));
    msg.respond(undefined, { headers: fields({ 'grpc-status': '0' }) });
  });

  async function callBoth(value) {
    const options = { headers: { 'x-trace': value } };
    assert.equal((await client.say({}, options)).value, value);
    assert.deepEqual(await Array.fromAsync(client.watch({}, options), (r) => r.value), [value]);
  }
  await callBoth('first');
  const reads = trackOptionReads(descriptor);
  await callBoth('second');
  assert.deepEqual(reads, []);
});

test('transports bind the same method independently and snapshot routing and metadata policy', async (t) => {
  const connection = await startNats(t);
  const descriptor = fixture({ annotated: false });
  const defaultClient = createClient(descriptor, createNatsTransport({ connection }));
  const options = { connection, subjectPrefix: 'one', subjectLimits: { maxTokens: 3 }, allowedHeaders: ['x-one'] };
  const first = createClient(descriptor, createNatsTransport(options));
  options.subjectPrefix = 'two';
  options.allowedHeaders[0] = 'x-two';
  const second = createClient(descriptor, createNatsTransport(options));
  options.subjectLimits.maxTokens = 1;
  const requests = [];
  for (const subject of ['one.EchoService.Say', 'two.EchoService.Say', 'example.echo.v1.EchoService.Say']) {
    respond(connection, subject, (msg) => {
      requests.push([msg.subject, msg.headers.get('x-one'), msg.headers.get('x-two')]);
      msg.respond(msg.data);
    });
  }
  const headers = { 'x-one': 'first', 'x-two': 'second' };
  for (const client of [first, second, defaultClient, first]) await client.say({}, { headers });
  assert.deepEqual(requests, [
    ['one.EchoService.Say', 'first', ''],
    ['two.EchoService.Say', '', 'second'],
    ['example.echo.v1.EchoService.Say', '', ''],
    ['one.EchoService.Say', 'first', ''],
  ]);
});

test('a zero-byte protobuf item survives, trailers arrive only at the successful end', async (t) => {
  const connection = await startNats(t);
  const inboxes = trackInboxes(t, connection);
  respond(connection, watch, (msg) => {
    msg.respond(new Uint8Array(), { headers: fields({ 'x-trace': 'initial' }) });
    msg.respond(body('second'));
    msg.respond(undefined, { headers: fields({ 'GRPC-Status': '0', 'x-trace': 'final' }) });
    msg.respond(body('late'));
  });
  const transport = createNatsTransport({ connection, allowedHeaders: ['x-trace'] });
  const result = await transport.stream(echo.method.watch, undefined, 2000, undefined, createAsyncIterable([{}]));
  assert.equal(result.header.get('x-trace'), 'initial');
  assert.equal(result.trailer.has('x-trace'), false);
  assert.deepEqual(await Array.fromAsync(result.message, (r) => r.value), ['', 'second']);
  assert.equal(result.trailer.get('x-trace'), 'final');
  assert.equal(inboxes[0].isClosed(), true);
});

test('micro denial wins over a conflicting success, and malformed terminators fail closed', async (t) => {
  const connection = await startNats(t);
  const client = createClient(echo, createNatsTransport({ connection }));
  for (const [status, data, code] of [
    [fields({ 'grpc-status': '0', 'nats-service-error-code': '7' }), undefined, Code.PermissionDenied],
    [fields({ 'grpc-status': '7' }), undefined, Code.DataLoss],
    [fields({ 'grpc-status': '' }), undefined, Code.DataLoss],
    [fields({ 'grpc-status': '0', 'Grpc-Status': '0' }), undefined, Code.DataLoss],
    [fields({ 'grpc-status': '0' }), body('unexpected'), Code.DataLoss],
    [fields({ 'Content-Type': 'application/json' }), undefined, Code.DataLoss],
    [
      fields({ 'Content-Type': 'application/protobuf', 'content-type': 'application/protobuf' }),
      undefined,
      Code.DataLoss,
    ],
    [headers(), Uint8Array.of(255), Code.DataLoss],
  ]) {
    const sub = respond(connection, watch, (msg) => {
      msg.respond(body('item'));
      msg.respond(data, { headers: status });
    });
    const stream = client.watch({})[Symbol.asyncIterator]();
    assert.equal((await stream.next()).value.value, 'item');
    await assert.rejects(stream.next(), { code });
    sub.unsubscribe();
  }
});

test('unary replies reject a stream terminator even on a prepared route', async (t) => {
  const connection = await startNats(t);
  const client = createClient(echo, createNatsTransport({ connection }));
  let first = true;
  respond(connection, 'echo.say', (msg) => {
    msg.respond(msg.data, first ? {} : { headers: fields({ 'grpc-status': '0' }) });
    first = false;
  });
  assert.equal((await client.say({})).value, '');
  await assert.rejects(client.say({}), { code: Code.DataLoss });
});

test('early exit, cancellation, missing terminator and overflow release private subscriptions', async (t) => {
  const connection = await startNats(t);
  const inboxes = trackInboxes(t, connection);
  let burst = false;
  respond(connection, watch, (msg) => {
    msg.respond(body('item'));
    if (burst) for (let i = 0; i < 20; i++) msg.respond(body('extra'));
  });
  const client = createClient(echo, createNatsTransport({ connection, maxPendingMessages: 2 }));
  for await (const item of client.watch({})) {
    assert.equal(item.value, 'item');
    break;
  }
  assert.equal(inboxes[0].isClosed(), true);
  const abort = new AbortController();
  const stream = client.watch({}, { signal: abort.signal })[Symbol.asyncIterator]();
  await stream.next();
  abort.abort();
  await assert.rejects(stream.next(), { code: Code.Canceled });
  await assert.rejects(Array.fromAsync(client.watch({}, { timeoutMs: 80 })), { code: Code.DeadlineExceeded });
  burst = true;
  await assert.rejects(Array.fromAsync(client.watch({})), { code: Code.ResourceExhausted });
  assert.equal(inboxes.length, 4);
  assert.ok(inboxes.every((sub) => sub.isClosed()));
  assert.equal(connection.isClosed(), false);
});

test('unavailable endpoints, oversize payloads and a disconnected stream have explicit outcomes', async (t) => {
  const connection = await startNats(t, 'max_payload: 1024');
  const client = createClient(echo, createNatsTransport({ connection, timeoutMs: 3000 }));
  await assert.rejects(client.say({}), { code: Code.Unavailable });
  await assert.rejects(client.say({ value: 'x'.repeat(2048) }), { code: Code.ResourceExhausted });
  respond(connection, watch, (msg) => msg.respond(body('item')));
  const stream = client.watch({})[Symbol.asyncIterator]();
  await stream.next();
  const stopped = assert.rejects(stream.next(), { code: Code.Unavailable });
  await connection.reconnect();
  await stopped;
});

test('failed route selection and collisions leave the transport free to claim valid subjects', async (t) => {
  const connection = await startNats(t);
  const streaming = fixture({ streamingInput: true, subjects: ['echo.say', 'legacy.echo.say'] });
  const service = await registerNatsService({ connection }, streaming, {
    async say() {
      return { value: 'bound' };
    },
  });
  t.after(() => service.stop());
  const transport = createNatsTransport({
    connection,
    selectSubject(method) {
      if (method === streaming.method.say) return 'echo.say';
      return method.parent.name === 'Misconfigured' ? 'unknown.say' : 'a.free';
    },
  });
  const client = createClient(streaming, transport);
  assert.equal((await client.say(createAsyncIterable([]))).value, 'bound');
  const before = connection.stats().outMsgs;
  for (const descriptor of [
    fixture({ name: 'Misconfigured', subjects: ['a.free'] }),
    fixture({ subjects: ['a.free', 'legacy.echo.say'] }),
    fixture({ subjects: ['a.free', 'legacy.echo.say._rpc.cancel'] }),
  ]) {
    await assert.rejects(createClient(descriptor, transport).say({}), { code: Code.InvalidArgument });
  }
  assert.equal(connection.stats().outMsgs, before);
  respond(connection, 'a.free', (message) => message.respond(message.data));
  const valid = createClient(fixture({ subjects: ['a.free'] }), transport);
  assert.equal((await valid.say({ value: 'ok' })).value, 'ok');
});

test('rejects unsupported RPCs, invalid input counts, collisions and aborted calls before publish', async (t) => {
  const connection = await startNats(t);
  const transport = createNatsTransport({ connection });
  const streaming = createNatsTransport({ connection });
  for (const method of fixture({ streamingInput: true }).methods) {
    await assert.rejects(streaming.stream(method, undefined, 2000, undefined, createAsyncIterable([])), {
      code: Code.Unavailable,
    });
  }
  const before = connection.stats().outMsgs;
  await assert.rejects(transport.stream(echo.method.say, undefined, 2000, undefined, createAsyncIterable([])), {
    code: Code.Unimplemented,
  });
  for (const items of [[], [{}, {}]]) {
    await assert.rejects(transport.stream(echo.method.watch, undefined, 2000, undefined, createAsyncIterable(items)), {
      code: Code.InvalidArgument,
    });
  }
  await assert.rejects(transport.unary(echo.method.watch, undefined, 2000, undefined, {}), {
    code: Code.Unimplemented,
  });
  await assert.rejects(createClient(echo, transport).say({}, { signal: AbortSignal.abort() }), { code: Code.Canceled });
  await assert.rejects(createClient(fixture({ name: 'AlsoEcho' }), transport).say({}), { code: Code.InvalidArgument });
  await assert.rejects(createClient(fixture({ subjects: ['a.b', 'a.c'] }), transport).say({}), {
    code: Code.InvalidArgument,
  });
  assert.equal(connection.stats().outMsgs, before);
});

for (const permission of ['publish: { deny: ["echo.say"] }', 'subscribe: { deny: ["_INBOX.>"] }']) {
  test(`broker denies ${permission} without waiting for the deadline`, async (t) => {
    const connection = await startNats(
      t,
      `no_auth_user: guest
authorization { users: [{user: guest, permissions: { ${permission} }}] }`,
    );
    const inboxes = trackInboxes(t, connection);
    const client = createClient(echo, createNatsTransport({ connection, timeoutMs: 2000 }));
    await assert.rejects(client.say({}), { code: Code.PermissionDenied });
    assert.ok(inboxes[0].isClosed());
    assert.equal(connection.isClosed(), false);
  });
}

test('a stalled input iterator and a pending unary reply both honor cancellation', async (t) => {
  const connection = await startNats(t);
  const transport = createNatsTransport({ connection, timeoutMs: 1000 });
  const input = {
    [Symbol.asyncIterator]() {
      return { next: () => new Promise(() => {}) };
    },
  };
  await assert.rejects(transport.stream(echo.method.watch, undefined, 30, undefined, input), {
    code: Code.DeadlineExceeded,
  });
  assert.equal(connection.stats().outMsgs, 0);
  const inboxes = trackInboxes(t, connection);
  const abort = new AbortController();
  respond(connection, 'echo.say', () => abort.abort());
  await assert.rejects(createClient(echo, transport).say({}, { signal: abort.signal }), { code: Code.Canceled });
  assert.ok(inboxes[0].isClosed());
});

test('JSON requests preserve errors when a native responder omits Content-Type', async (t) => {
  const connection = await startNats(t);
  respond(connection, 'echo.say', (msg) => {
    msg.respond(JSON.stringify({ code: Code.PermissionDenied, message: 'restricted' }), {
      headers: fields({ 'Nats-Service-Error-Code': String(Code.PermissionDenied) }),
    });
  });
  const client = createClient(echo, createNatsTransport({ connection, encoding: 'application/json' }));
  await assert.rejects(client.say({}), { code: Code.PermissionDenied, rawMessage: 'restricted' });
});
