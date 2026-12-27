import assert from 'node:assert/strict';
import { once } from 'node:events';
import { createServer } from 'node:http2';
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

  for (const [protocol, transport] of [
    ['Connect JSON', createConnectTransport({ ...http, useBinaryFormat: false })],
    ['gRPC', createGrpcTransport(http)],
    ['gRPC-Web', createGrpcWebTransport(http)],
  ]) {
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
    const http = await gateway(t, { connection, timeoutMs });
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
  assert.throws(() => registerNatsRoutes(router, fixture({ streamingInput: true }).methods, { connection }), {
    code: Code.Unimplemented,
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

test('adding another HTTP route cannot reuse a subject registered in a previous batch', async (t) => {
  const connection = await startNats(t);
  const router = createConnectRouter();
  registerNatsRoutes(router, [echo.method.say], { connection });
  const other = fixture({ name: 'OtherService' });
  assert.throws(() => registerNatsRoutes(router, [other.method.say], { connection }), { code: Code.InvalidArgument });
  assert.equal(router.handlers.length, 1);
});
