import assert from 'node:assert/strict';
import { once } from 'node:events';
import { connect as connectHttp2, createServer } from 'node:http2';
import { test } from 'node:test';

import { ContentType } from '@buf/trogonstack_trogon-proto.bufbuild_es/trogon/nats/micro/v1alpha1/options_pb.js';
import { StringValueSchema } from '@bufbuild/protobuf/wkt';
import {
  Code,
  ConnectError,
  createClient,
  createConnectRouter,
  createContextKey,
  createContextValues,
} from '@connectrpc/connect';
import {
  connectNodeAdapter,
  createConnectTransport,
  createGrpcTransport,
  createGrpcWebTransport,
  Http2SessionManager,
} from '@connectrpc/connect-node';
import { parseTimeout } from '@connectrpc/connect/protocol-grpc';
import { Match } from '@nats-io/nats-core';
import { registerNatsRoutes, registerNatsService } from '@trogonstack/connect-nats';

import { echo, fixture, trackOptionReads } from './fixture.mjs';
import { startNats } from './server.mjs';

const allowedHeaders = ['x-request-id', 'x-user-locale', 'x-start', 'x-end'];
const key = createContextKey('unset');

async function gateway(t, options, methods = [echo.method.say, echo.method.watch]) {
  const server = createServer(
    connectNodeAdapter({
      routes: (router) => registerNatsRoutes(router, methods, options),
      contextValues: () => createContextValues().set(key, 'gateway'),
    }),
  );
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  const baseUrl = `http://127.0.0.1:${server.address().port}`;
  const sessionManager = new Http2SessionManager(baseUrl);
  t.after(async () => {
    sessionManager.abort();
    await server[Symbol.asyncDispose]();
  });
  return { httpVersion: '2', baseUrl, sessionManager, defaultTimeoutMs: 5000 };
}

function denied() {
  return new ConnectError('access revoked', Code.PermissionDenied, { 'x-end': 'denied' }, [
    { desc: StringValueSchema, value: { value: 'explanation' } },
  ]);
}

function checkError(error) {
  assert.equal(error.code, Code.PermissionDenied);
  assert.equal(error.rawMessage, 'access revoked');
  assert.equal(error.metadata.get('x-end'), 'denied');
  assert.equal(error.findDetails(StringValueSchema)[0]?.value, 'explanation');
  return true;
}

async function* values(...items) {
  for (const value of items) yield { value };
}

function stockClients(http) {
  return [
    ['Connect JSON', createConnectTransport({ ...http, useBinaryFormat: false })],
    ['gRPC', createGrpcTransport(http)],
    ['gRPC-Web', createGrpcWebTransport(http)],
  ];
}

test('stock clients call the same NATS service through HTTP/2', async (t) => {
  const connection = await startNats(t);
  const requests = [];
  const deadlines = [];
  const service = await registerNatsService({ connection, allowedHeaders }, echo, {
    say(request, context) {
      if (request.value === 'deny') throw denied();
      deadlines.push(context.timeoutMs());
      context.responseHeader.set('x-user-locale', context.requestHeader.get('x-user-locale'));
      context.responseHeader.set('x-start', 'say');
      context.responseTrailer.set('x-end', 'done');
      return { value: context.requestHeader.get('x-request-id') };
    },
    async *watch(request, context) {
      if (request.value === 'deny-first') throw denied();
      context.responseHeader.set('x-start', 'watch');
      if (request.value !== 'empty') yield request;
      if (request.value === 'deny') throw denied();
      context.responseTrailer.set('x-end', 'done');
    },
  });
  t.after(() => service.stop());
  const options = {
    connection,
    allowedHeaders,
    timeoutMs: 10000,
    interceptors: [
      (next) => (request) => {
        requests.push({
          id: request.header.get('x-request-id'),
          authorization: request.header.get('authorization'),
          source: request.contextValues.get(key),
        });
        return next(request);
      },
    ],
  };
  const descriptor = fixture();
  const http = await gateway(t, options, descriptor.methods);
  const reads = trackOptionReads(descriptor);

  for (const [protocol, transport] of stockClients(http)) {
    await t.test(protocol, async () => {
      const client = createClient(echo, transport);
      const metadata = [];
      let locale;
      const call = {
        headers: { 'x-request-id': protocol, 'x-user-locale': 'en', authorization: 'unlisted' },
        onHeader(headers) {
          locale = headers.get('x-user-locale');
          metadata.push(headers.get('x-start'));
        },
        onTrailer: (trailers) => metadata.push(trailers.get('x-end')),
      };
      assert.equal((await client.say({ value: 'hello' }, call)).value, protocol);
      assert.equal(locale, 'en');
      assert.deepEqual(requests.at(-1), { id: protocol, authorization: null, source: 'gateway' });
      assert.ok(deadlines.at(-1) > 0 && deadlines.at(-1) <= http.defaultTimeoutMs);
      assert.deepEqual(await Array.fromAsync(client.watch({ value: 'echo' }, call), (r) => r.value), ['echo']);
      assert.deepEqual(await Array.fromAsync(client.watch({ value: 'empty' }, call)), []);
      assert.deepEqual(metadata, ['say', 'done', 'watch', 'done', 'watch', 'done']);

      await assert.rejects(client.say({ value: 'deny' }), checkError);
      await assert.rejects(Array.fromAsync(client.watch({ value: 'deny-first' })), checkError);
      const stream = client.watch({ value: 'deny' })[Symbol.asyncIterator]();
      assert.equal((await stream.next()).value.value, 'deny');
      await assert.rejects(stream.next(), checkError);
    });
  }
  assert.deepEqual(reads, [], 'gateway routes should be prepared at registration');
});

test('stock HTTP/2 clients stream input to the same NATS service', { timeout: 15000 }, async (t) => {
  const connection = await startNats(t);
  const requests = [];
  const deadlines = [];
  const descriptor = fixture({ streamingInput: true });
  const service = await registerNatsService({ connection, allowedHeaders }, descriptor, {
    async say(incoming, context) {
      const received = [];
      for await (const request of incoming) {
        if (request.value === 'deny') throw denied();
        received.push(request.value);
      }
      deadlines.push(context.timeoutMs());
      context.responseHeader.set('x-user-locale', context.requestHeader.get('x-user-locale'));
      context.responseHeader.set('x-start', 'say');
      context.responseTrailer.set('x-end', 'done');
      return { value: `${context.requestHeader.get('x-request-id')}:${received.join(',')}` };
    },
    async *watch(incoming, context) {
      context.responseHeader.set('x-start', 'watch');
      for await (const request of incoming) {
        if (request.value === 'deny-first') throw denied();
        if (request.value !== 'empty') yield request;
        if (request.value === 'deny') throw denied();
      }
      context.responseTrailer.set('x-end', 'done');
    },
  });
  t.after(() => service.stop());
  const options = {
    connection,
    allowedHeaders,
    timeoutMs: 10000,
    interceptors: [
      (next) => (request) => {
        requests.push({
          id: request.header.get('x-request-id'),
          authorization: request.header.get('authorization'),
          source: request.contextValues.get(key),
        });
        return next(request);
      },
    ],
  };
  const http = await gateway(t, options, descriptor.methods);
  const reads = trackOptionReads(descriptor);

  for (const [protocol, transport] of stockClients(http)) {
    await t.test(protocol, async () => {
      const client = createClient(descriptor, transport);
      const metadata = [];
      let locale;
      const call = {
        headers: { 'x-request-id': protocol, 'x-user-locale': 'en', authorization: 'unlisted' },
        onHeader(headers) {
          locale = headers.get('x-user-locale');
          metadata.push(headers.get('x-start'));
        },
        onTrailer: (trailers) => metadata.push(trailers.get('x-end')),
      };
      assert.equal((await client.say(values('hello', protocol), call)).value, `${protocol}:hello,${protocol}`);
      assert.equal(locale, 'en');
      assert.deepEqual(requests.at(-1), { id: protocol, authorization: null, source: 'gateway' });
      assert.ok(deadlines.at(-1) > 0 && deadlines.at(-1) <= http.defaultTimeoutMs);

      const released = Promise.withResolvers();
      t.after(() => released.resolve());
      async function* duplex() {
        yield { value: 'first' };
        await released.promise;
        yield { value: 'second' };
      }
      const stream = client.watch(duplex(), call)[Symbol.asyncIterator]();
      assert.equal((await stream.next()).value.value, 'first');
      released.resolve();
      assert.equal((await stream.next()).value.value, 'second');
      assert.equal((await stream.next()).done, true);
      assert.deepEqual(await Array.fromAsync(client.watch(values('empty'), call)), []);
      assert.deepEqual(metadata, ['say', 'done', 'watch', 'done', 'watch', 'done']);

      await assert.rejects(client.say(values('deny')), checkError);
      await assert.rejects(Array.fromAsync(client.watch(values('deny-first'))), checkError);
      const failing = client.watch(values('deny'))[Symbol.asyncIterator]();
      assert.equal((await failing.next()).value.value, 'deny');
      await assert.rejects(failing.next(), checkError);
    });
  }
  assert.deepEqual(reads, [], 'gateway routes should be prepared at registration');
});

test('long Connect deadlines respect the timer limit and explicit gateway cap', { timeout: 10000 }, async (t) => {
  const connection = await startNats(t);
  let forwarded;
  connection.subscribe('echo.say', {
    callback: (error, request) => {
      assert.ifError(error);
      forwarded = request.headers.get('grpc-timeout', Match.IgnoreCase);
      request.respond(request.data);
    },
  });

  for (const timeoutMs of [60_000, 100_000_500, undefined]) {
    const options = Object.defineProperty({ connection }, 'timeoutMs', { get: () => timeoutMs });
    const http = await gateway(t, options);
    const client = createClient(echo, createConnectTransport(http));
    const reply = await client.say({ value: 'hello' }, { timeoutMs: 3_000_000_000, signal: t.signal });
    assert.equal(reply.value, 'hello');
    const limit = timeoutMs ?? 0x7fffffff;
    const deadline = parseTimeout(forwarded, limit);
    assert.ifError(deadline.error);
    assert.ok(deadline.timeoutMs > limit - 10_000);
  }
});

test('canceling a gRPC stream after one item aborts the NATS call', { timeout: 10000 }, async (t) => {
  const connection = await startNats(t);
  const canceled = Promise.withResolvers();
  const http = await gateway(t, {
    connection,
    timeoutMs: 3000,
    interceptors: [
      (next) => (request) => {
        request.signal.addEventListener('abort', () => canceled.resolve(request.signal.reason));
        return next(request);
      },
    ],
  });
  const subscription = connection.subscribe('example.echo.v1.Watch');
  const client = createClient(echo, createGrpcTransport(http));
  const abort = new AbortController();
  const stream = client.watch({ value: 'hello' }, { signal: abort.signal })[Symbol.asyncIterator]();
  const first = stream.next();
  const { value: request } = await Promise.race([subscription[Symbol.asyncIterator]().next(), first]);
  subscription.unsubscribe();
  const deadline = parseTimeout(request.headers.get('grpc-timeout', Match.IgnoreCase), 3000);
  assert.ifError(deadline.error);
  assert.ok(deadline.timeoutMs > 0);
  request.respond(request.data);
  assert.equal((await first).value.value, 'hello');
  abort.abort();
  await assert.rejects(stream.next(), { code: Code.Canceled });
  assert.equal((await canceled.promise).code, Code.Canceled);
});

test('the gateway uses the package prefix for an exposed RPC and keeps its sibling private', async (t) => {
  const connection = await startNats(t);
  const descriptor = fixture({ annotated: false });
  const http = await gateway(t, { connection }, [descriptor.method.say]);
  const client = createClient(descriptor, createConnectTransport(http));
  connection.subscribe('example.echo.v1.EchoService.Say', {
    callback: (error, request) => {
      assert.ifError(error);
      request.respond(request.data);
    },
  });
  assert.equal((await client.say({ value: 'hello' })).value, 'hello');
  const before = connection.stats().outMsgs;
  await assert.rejects(Array.fromAsync(client.watch({})), { code: Code.Unimplemented });
  assert.equal(connection.stats().outMsgs, before);
});

test('invalid route sets leave the existing router unchanged', async (t) => {
  const connection = await startNats(t);
  const router = createConnectRouter();
  router.rpc(echo.method.watch, async function* () {
    yield { value: 'original' };
  });
  assert.throws(() => registerNatsRoutes(router, echo.methods, { connection }), { code: Code.AlreadyExists });
  const conflict = fixture({ name: 'OtherService' });
  assert.throws(() => registerNatsRoutes(router, [echo.method.say, conflict.method.say], { connection }), {
    code: Code.InvalidArgument,
  });
  const json = fixture({ contentType: ContentType.JSON });
  assert.throws(() => registerNatsRoutes(router, [json.method.say], { connection, encoding: 'application/protobuf' }), {
    code: Code.InvalidArgument,
  });
  assert.deepEqual(
    router.handlers.map((h) => h.requestPath),
    ['/example.echo.v1.EchoService/Watch'],
  );
});

test('streaming-input methods register on the allowlist and keep HTTP POST-only routes', async (t) => {
  const connection = await startNats(t);
  const descriptor = fixture({ streamingInput: true });
  const router = createConnectRouter();
  registerNatsRoutes(router, descriptor.methods, { connection });
  assert.deepEqual(router.handlers.map((handler) => handler.requestPath).sort(), [
    '/example.echo.v1.EchoService/Say',
    '/example.echo.v1.EchoService/Watch',
  ]);
  assert.ok(router.handlers.every((handler) => handler.allowedMethods.includes('POST')));
  assert.ok(router.handlers.every((handler) => !handler.allowedMethods.includes('GET')));

  const http = await gateway(t, { connection }, descriptor.methods);
  const session = connectHttp2(http.baseUrl);
  const status = await new Promise((resolve, reject) => {
    const request = session.request({ ':method': 'GET', ':path': '/example.echo.v1.EchoService/Say' });
    request.on('response', (headers) => resolve(headers[':status']));
    request.on('error', reject);
    request.end();
  });
  session.destroy();
  assert.equal(status, 405);

  const isolated = createConnectRouter();
  registerNatsRoutes(isolated, descriptor.methods, { connection });
  assert.equal(isolated.handlers.length, 2);

  const sibling = fixture({ streamingInput: true, annotated: false });
  const privateHttp = await gateway(t, { connection }, [sibling.method.say]);
  const client = createClient(sibling, createConnectTransport(privateHttp));
  const before = connection.stats().outMsgs;
  await assert.rejects(Array.fromAsync(client.watch(values('hidden'))), { code: Code.Unimplemented });
  assert.equal(connection.stats().outMsgs, before);
});

test('the gateway prepares one subject per allowed RPC and checks all candidates across batches', async (t) => {
  const connection = await startNats(t);
  const descriptor = fixture({ subjects: ['echo.say', 'legacy.echo.say'] });
  const service = await registerNatsService({ connection }, descriptor, {
    say(_, context) {
      return { value: context.url };
    },
  });
  t.after(() => service.stop());
  const router = createConnectRouter();
  const methods = [descriptor.method.say];
  for (const selectSubject of [undefined, () => 'unknown.say']) {
    assert.throws(() => registerNatsRoutes(router, methods, { connection, selectSubject }), {
      code: Code.InvalidArgument,
    });
    assert.equal(router.handlers.length, 0);
  }
  const options = { connection, selectSubject: () => 'legacy.echo.say' };
  registerNatsRoutes(router, methods, options);
  const other = fixture({ name: 'Other' });
  assert.throws(() => registerNatsRoutes(router, [other.method.say], { connection }), { code: Code.InvalidArgument });
  assert.equal(router.handlers.length, 1);
  const http = await gateway(t, options, methods);
  const client = createClient(descriptor, createConnectTransport(http));
  assert.equal((await client.say({})).value, 'nats:///legacy.echo.say');
  await assert.rejects(Array.fromAsync(client.watch({})), { code: Code.Unimplemented });
});

test('adding another HTTP route cannot reuse a subject registered in a previous batch', async (t) => {
  const connection = await startNats(t);
  const router = createConnectRouter();
  registerNatsRoutes(router, [echo.method.say], { connection });
  const other = fixture({ name: 'OtherService' });
  assert.throws(() => registerNatsRoutes(router, [other.method.say], { connection }), { code: Code.InvalidArgument });
  assert.equal(router.handlers.length, 1);
});

test('a streaming-input batch still rejects a subject collision from an earlier registration', async (t) => {
  const connection = await startNats(t);
  const router = createConnectRouter();
  registerNatsRoutes(router, [fixture({ streamingInput: true }).method.say], { connection });
  const other = fixture({ name: 'OtherService', streamingInput: true });
  assert.throws(() => registerNatsRoutes(router, [other.method.say], { connection }), { code: Code.InvalidArgument });
  assert.equal(router.handlers.length, 1);
});

test('gateway option getters cannot split the connection or optional timeout cap', { timeout: 10000 }, async (t) => {
  const connection = await startNats(t);
  const closed = await startNats(t);
  await closed.close();
  let connectionReads = 0;
  let timeoutReads = 0;
  const options = {
    get connection() {
      connectionReads += 1;
      return connectionReads === 1 ? connection : closed;
    },
    get timeoutMs() {
      timeoutReads += 1;
      return timeoutReads === 1 ? undefined : 80;
    },
  };
  let forwarded;
  connection.subscribe('echo.say', {
    callback: (error, request) => {
      assert.ifError(error);
      forwarded = request.headers.get('grpc-timeout', Match.IgnoreCase);
      request.respond(request.data);
    },
  });
  const http = await gateway(t, options, [echo.method.say]);
  const client = createClient(
    echo,
    createConnectTransport({
      httpVersion: http.httpVersion,
      baseUrl: http.baseUrl,
      sessionManager: http.sessionManager,
    }),
  );
  assert.equal((await client.say({ value: 'hello' })).value, 'hello');
  const deadline = parseTimeout(forwarded, 30_000);
  assert.ifError(deadline.error);
  assert.ok(deadline.timeoutMs > 20_000);
  const before = connection.stats().outMsgs;
  await assert.rejects(Array.fromAsync(client.watch({ value: 'hidden' })), { code: Code.Unimplemented });
  assert.equal(connection.stats().outMsgs, before);
});

test('canceling HTTP after an upload ends interrupts the bidirectional handler', { timeout: 5000 }, async (t) => {
  const connection = await startNats(t);
  const descriptor = fixture({ streamingInput: true });
  const stopped = Promise.withResolvers();
  const service = await registerNatsService({ connection }, descriptor, {
    async *watch(inputs, context) {
      const items = await Array.fromAsync(inputs, (item) => item.value);
      context.signal.addEventListener('abort', () => stopped.resolve(context.signal.reason), { once: true });
      yield { value: items.join(',') };
      await stopped.promise;
    },
  });
  t.after(() => service.stop());
  const http = await gateway(t, { connection }, [descriptor.method.watch]);
  const client = createClient(descriptor, createGrpcTransport(http));
  const abort = new AbortController();
  const call = client.watch(values('a', 'b'), { signal: abort.signal, timeoutMs: 30000 })[Symbol.asyncIterator]();
  assert.equal((await call.next()).value.value, 'a,b');
  abort.abort();
  await assert.rejects(call.next(), { code: Code.Canceled });
  assert.equal((await stopped.promise).code, Code.Canceled);
});
