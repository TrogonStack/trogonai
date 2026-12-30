import assert from 'node:assert/strict';
import test from 'node:test';

import { StatusSchema } from '@buf/googleapis_googleapis.bufbuild_es/google/rpc/status_pb.js';
import {
  ContentType,
  SubjectLayout,
} from '@buf/trogonstack_trogon-proto.bufbuild_es/trogon/nats/micro/v1alpha1/options_pb.js';
import { create, fromBinary, toBinary } from '@bufbuild/protobuf';
import { StringValueSchema } from '@bufbuild/protobuf/wkt';
import { Code, ConnectError, createClient } from '@connectrpc/connect';
import { headers, Match, RequestError } from '@nats-io/nats-core';
import { createNatsTransport, registerNatsService } from '@trogonstack/connect-nats';

import { echo, fixture, trackOptionReads } from './fixture.mjs';
import { startNats } from './server.mjs';

const implementation = {
  say: (request) => request,
  async *watch(request) {
    yield request;
  },
};

function message(value) {
  return toBinary(StringValueSchema, create(StringValueSchema, { value }));
}

test('native micro clients discover the service, call a remapped endpoint and see real request statistics', async (t) => {
  const connection = await startNats(t);
  const service = await registerNatsService({ connection }, echo, implementation);
  t.after(() => service.stop());
  const info = (await connection.request('$SRV.INFO.EchoService')).json();
  assert.equal(info.version, '1.2.3');
  assert.equal(info.description, 'Echo test service');
  assert.deepEqual(info.metadata, { team: 'echo' });
  assert.deepEqual(info.endpoints, [
    { name: 'Say', subject: 'echo.say', queue_group: 'q', metadata: { operation: 'say' } },
    { name: 'Watch', subject: 'example.echo.v1.Watch', queue_group: 'q', metadata: {} },
  ]);
  assert.equal((await connection.request('$SRV.PING.EchoService')).json().id, info.id);

  const response = await connection.request('echo.say', message('hello'));
  assert.equal(response.headers.get('Content-Type'), 'application/protobuf');
  assert.equal(response.headers.has('grpc-status'), false);
  assert.equal(fromBinary(StringValueSchema, response.data).value, 'hello');

  const invalid = await connection.request('echo.say', Uint8Array.of(255));
  assert.equal(invalid.headers.get('Nats-Service-Error-Code'), '3');
  assert.equal(fromBinary(StatusSchema, invalid.data).code, Code.InvalidArgument);
  const stats = (await connection.request('$SRV.STATS.EchoService')).json();
  const say = stats.endpoints.find((endpoint) => endpoint.name === 'Say');
  assert.equal(say.num_requests, 2);
  assert.equal(say.num_errors, 1);
});

test('discovery advertises each distinct route and each client publishes only on its chosen subject', async (t) => {
  const connection = await startNats(t);
  const descriptor = fixture({
    layouts: [SubjectLayout.PACKAGE_METHOD, SubjectLayout.PREFIX_SERVICE_METHOD],
    subjects: ['legacy.echo.say', 'echo.say', 'echo.say'],
  });
  const service = await registerNatsService({ connection, queue: 'workers' }, descriptor, implementation);
  t.after(() => service.stop());
  const info = (await connection.request('$SRV.INFO.EchoService')).json();
  const routes = [
    ['Say-1', 'echo.say'],
    ['Say-2', 'legacy.echo.say'],
    ['Watch-1', 'example.echo.v1.EchoService.Watch'],
    ['Watch-2', 'example.echo.v1.Watch'],
  ];
  assert.deepEqual(
    info.endpoints,
    routes.map(([name, subject]) => ({
      name,
      subject,
      queue_group: 'workers',
      metadata: name.startsWith('Say-') ? { operation: 'say' } : {},
    })),
  );
  const before = connection.stats().outMsgs;
  for (const selectSubject of [undefined, () => 'not.allowed']) {
    const client = createClient(descriptor, createNatsTransport({ connection, selectSubject }));
    await assert.rejects(client.say({}), { code: Code.InvalidArgument });
    await assert.rejects(Array.fromAsync(client.watch({})), { code: Code.InvalidArgument });
  }
  assert.equal(connection.stats().outMsgs, before);
  for (const [say, watch] of [
    ['legacy.echo.say', 'example.echo.v1.Watch'],
    ['echo.say', 'example.echo.v1.EchoService.Watch'],
  ]) {
    const selectSubject = t.mock.fn((method) => (method === descriptor.method.say ? say : watch));
    const client = createClient(descriptor, createNatsTransport({ connection, selectSubject }));
    assert.equal((await client.say({ value: say })).value, say);
    assert.equal((await client.say({ value: say })).value, say);
    assert.deepEqual(await Array.fromAsync(client.watch({ value: watch }), (r) => r.value), [watch]);
    assert.equal(selectSubject.mock.callCount(), 2);
  }
  const stats = (await connection.request('$SRV.STATS.EchoService')).json();
  assert.deepEqual(
    stats.endpoints.map(({ subject, num_requests }) => [subject, num_requests]),
    routes.map(([name, subject]) => [subject, name.startsWith('Say-') ? 2 : 1]),
  );
});

test('a secondary subject must be safe and unclaimed before any endpoint is registered', async (t) => {
  const connection = await startNats(t);
  const subscribe = t.mock.method(connection, 'subscribe');
  for (const secondary of ['example.echo.v1.Watch', '_INBOX.echo', 'echo.*']) {
    const descriptor = fixture({ subjects: ['echo.say', secondary] });
    await assert.rejects(registerNatsService({ connection }, descriptor, implementation), {
      code: Code.InvalidArgument,
    });
  }
  assert.equal(subscribe.mock.callCount(), 0);
  const first = fixture({ subjects: ['echo.say', 'shared.say'] });
  const second = fixture({ pkg: 'other.v1', subjects: ['other.say', 'shared.say'] });
  const service = await registerNatsService({ connection }, first, implementation);
  await assert.rejects(registerNatsService({ connection }, second, implementation), { code: Code.AlreadyExists });
  await service.stop();
  const replacement = await registerNatsService({ connection }, second, implementation);
  await replacement.stop();
});

test('live stream control routes are protected in both registration orders and released at shutdown', async (t) => {
  const connection = await startNats(t);
  const streaming = fixture({ streamingInput: true, subjects: ['echo.say', 'legacy.echo.say'] });
  const ordinary = fixture({ pkg: 'other.v1', subjects: ['other.say', 'legacy.echo.say._rpc.cancel'] });
  for (const [first, second] of [
    [streaming, ordinary],
    [ordinary, streaming],
  ]) {
    const service = await registerNatsService({ connection }, first, {});
    await assert.rejects(registerNatsService({ connection }, second, {}), { code: Code.InvalidArgument });
    await service.stop();
  }
});

test('an unannotated responder and client share the package prefix by default', async (t) => {
  const connection = await startNats(t);
  const descriptor = fixture({ annotated: false });
  const service = await registerNatsService({ connection }, descriptor, implementation);
  t.after(() => service.stop());
  assert.deepEqual(
    service.info().endpoints.map((endpoint) => endpoint.subject),
    ['example.echo.v1.EchoService.Say', 'example.echo.v1.EchoService.Watch'],
  );
  const client = createClient(descriptor, createNatsTransport({ connection }));
  assert.equal((await client.say({ value: 'hello' })).value, 'hello');
  assert.deepEqual(await Array.fromAsync(client.watch({ value: 'hello' }), (item) => item.value), ['hello']);
});

test('registration prepares the encoding policy while each request selects its encoding', async (t) => {
  const connection = await startNats(t);
  const descriptor = fixture();
  const service = await registerNatsService({ connection }, descriptor, implementation);
  t.after(() => service.stop());
  const reads = trackOptionReads(descriptor);

  const json = headers();
  json.set('Content-Type', 'application/json');
  const first = await connection.request('echo.say', '"json"', { headers: json });
  assert.equal(first.json(), 'json');
  const second = await connection.request('echo.say', message('binary'));
  assert.equal(fromBinary(StringValueSchema, second.data).value, 'binary');
  assert.deepEqual(reads, []);
});

test('an unencodable JSON detail produces a terminal internal error for unary and streaming calls', async (t) => {
  const connection = await startNats(t);
  const fault = new ConnectError('private failure', Code.PermissionDenied);
  fault.details = [{ type: 'example.UnknownDetail', value: new Uint8Array() }];
  const service = await registerNatsService({ connection }, echo, {
    say() {
      throw fault;
    },
    async *watch(request) {
      yield request;
      throw fault;
    },
  });
  t.after(() => service.stop());
  const json = headers();
  json.set('Content-Type', 'application/json');
  const unary = await connection.request('echo.say', '"hello"', { headers: json });
  const stream = await connection.requestMany('example.echo.v1.Watch', '"hello"', {
    headers: json,
    strategy: (reply) => !reply.headers?.has('Nats-Service-Error-Code'),
    maxWait: 2000,
  });
  const replies = await Array.fromAsync(stream);
  assert.equal(replies.length, 2);
  assert.equal(replies[0].json(), 'hello');
  for (const reply of [unary, replies[1]]) {
    assert.equal(reply.headers.get('Content-Type'), 'application/json');
    assert.equal(reply.headers.get('Nats-Service-Error-Code'), String(Code.Internal));
    assert.equal(reply.headers.has('grpc-status'), false);
    assert.deepEqual(reply.json(), { code: Code.Internal, message: 'Internal service error' });
    assert.equal(reply.headers.get('Nats-Service-Error'), 'Internal service error');
  }
  assert.deepEqual(
    (await service.stats()).endpoints.map((endpoint) => endpoint.num_errors),
    [1, 1],
  );
});

test('oversized data and errors still return one canonical status when only a minimal reply fits', async (t) => {
  const connection = await startNats(t, 'max_payload: 128\n');
  const large = 'x'.repeat(128);
  const service = await registerNatsService({ connection }, echo, {
    ...implementation,
    say(request) {
      if (request.value === 'fail') throw new ConnectError(large, Code.PermissionDenied);
      return { value: large };
    },
  });
  t.after(() => service.stop());
  for (const [value, code, errors] of [
    ['fail', Code.PermissionDenied, 1],
    ['data', Code.ResourceExhausted, 2],
  ]) {
    const reply = await connection.request('echo.say', message(value));
    assert.equal(reply.headers.get('Nats-Service-Error-Code'), String(code));
    assert.equal(reply.headers.get('Content-Type'), 'application/protobuf');
    assert.equal(fromBinary(StatusSchema, reply.data).code, code);
    assert.equal((await service.stats()).endpoints[0].num_errors, errors);
  }
  const json = headers();
  json.set('Content-Type', 'application/json');
  const reply = await connection.request('echo.say', '"fail"', { headers: json });
  assert.equal(reply.headers.get('Content-Type'), 'application/json');
  assert.equal(reply.headers.get('Nats-Service-Error-Code'), String(Code.PermissionDenied));
  assert.equal(reply.headers.has('grpc-status'), false);
  assert.equal(reply.json().code, Code.PermissionDenied);
  assert.equal((await service.stats()).endpoints[0].num_errors, 3);
});

test('a minimal error that cannot fit leaves the service healthy', { timeout: 5000 }, async (t) => {
  const connection = await startNats(t, 'max_payload: 64\n');
  const logged = t.mock.method(console, 'error', () => {});
  const finished = Promise.withResolvers();
  const service = await registerNatsService({ connection }, echo, {
    ...implementation,
    say(request, context) {
      if (request.value === 'ok') return request;
      context.signal.addEventListener('abort', finished.resolve, { once: true });
      throw new ConnectError('denied', Code.PermissionDenied);
    },
  });
  t.after(() => service.stop());
  connection.publish('echo.say', message('fail'), { reply: '_INBOX.test' });
  await finished.promise;
  const reply = await connection.request('echo.say', message('ok'));
  assert.equal(fromBinary(StringValueSchema, reply.data).value, 'ok');
  assert.equal(logged.mock.callCount(), 0);
});

test('a native stream preserves zero-byte messages and terminates with one success or service error', async (t) => {
  const connection = await startNats(t);
  const service = await registerNatsService({ connection, allowedHeaders: ['x-start', 'x-end'] }, echo, {
    ...implementation,
    async *watch(request, context) {
      context.responseHeader.set('x-start', 'first');
      yield { value: '' };
      yield request;
      yield { value: 'last' };
      context.responseTrailer.set('x-end', 'finished');
      if (request.value === 'fail') throw new ConnectError('denied', Code.PermissionDenied);
    },
  });
  t.after(() => service.stop());
  for (const value of ['pass', 'fail']) {
    const replies = await connection.requestMany('example.echo.v1.Watch', message(value), {
      strategy: (reply) => !reply.headers.has('grpc-status') && !reply.headers.has('Nats-Service-Error-Code'),
      maxWait: 2000,
    });
    const items = await Array.fromAsync(replies);
    assert.equal(items.length, 4);
    const [empty, data, last, final] = items;
    assert.equal(empty.data.length, 0);
    assert.equal(empty.headers.get('x-start'), 'first');
    for (const item of [data, last]) {
      assert.equal(item.headers.has('x-start'), false);
      assert.equal(item.headers.has('grpc-status'), false);
      assert.equal(item.headers.get('Content-Type'), 'application/protobuf');
    }
    assert.equal(fromBinary(StringValueSchema, last.data).value, 'last');
    assert.equal(final.headers.has('x-start'), false);
    assert.equal(fromBinary(StringValueSchema, data.data).value, value);
    assert.equal(final.headers.get('x-end'), 'finished');
    if (value === 'fail') {
      assert.equal(final.headers.has('grpc-status'), false);
      assert.equal(final.headers.get('Nats-Service-Error-Code'), '7');
      assert.equal(fromBinary(StatusSchema, final.data).message, 'denied');
    } else {
      assert.equal(final.headers.get('grpc-status'), '0');
      assert.equal(final.data.length, 0);
    }
  }
});

test('JSON-only endpoints enforce content type, run Connect interceptors and hide internal errors', async (t) => {
  const connection = await startNats(t);
  const descriptor = fixture({ contentType: ContentType.JSON });
  const intercepted = [];
  const service = await registerNatsService(
    {
      connection,
      interceptors: [
        (next) => (request) => {
          intercepted.push(request.method.name);
          return next(request);
        },
      ],
    },
    descriptor,
    {
      ...implementation,
      say(request) {
        if (request.value === 'fail') throw new Error('private implementation detail');
        return request;
      },
    },
  );
  t.after(() => service.stop());
  const invalid = await connection.request('echo.say', message('hello'));
  assert.equal(invalid.headers.get('Nats-Service-Error-Code'), '3');
  assert.equal(invalid.json().code, Code.InvalidArgument);
  const repeated = headers();
  repeated.set('Content-Type', 'application/json');
  repeated.set('content-type', 'application/json');
  const ambiguous = await connection.request('echo.say', '"hello"', { headers: repeated });
  assert.equal(ambiguous.json().code, Code.InvalidArgument);
  const client = createClient(descriptor, createNatsTransport({ connection }));
  assert.equal((await client.say({ value: 'hello' })).value, 'hello');
  assert.deepEqual(await Array.fromAsync(client.watch({ value: 'hi' }), (r) => r.value), ['hi']);
  await assert.rejects(client.say({ value: 'fail' }), { code: Code.Internal, rawMessage: 'Internal service error' });
  assert.deepEqual(intercepted, ['Say', 'Watch', 'Say']);
});

test(
  'deadlines and shutdown end pending calls even if the handler ignores cancellation',
  { timeout: 10000 },
  async (t) => {
    const connection = await startNats(t);
    const signals = [];
    const entered = Promise.withResolvers();
    const release = Promise.withResolvers();
    const service = await registerNatsService({ connection }, echo, {
      ...implementation,
      async say(request, context) {
        signals.push(context.signal);
        if (request.value === 'shutdown') entered.resolve();
        await release.promise;
        return request;
      },
    });
    t.after(() => release.resolve());
    const deadline = headers();
    deadline.set('grpc-timeout', '20m');
    const timedOut = await connection.request('echo.say', message('deadline'), { headers: deadline });
    assert.equal(fromBinary(StatusSchema, timedOut.data).code, Code.DeadlineExceeded);
    assert.equal(signals[0].aborted, true);
    const pending = connection.request('echo.say', message('shutdown'), { timeout: 5000 });
    await entered.promise;
    await service.stop();
    assert.equal(fromBinary(StatusSchema, (await pending).data).code, Code.Unavailable);
    assert.equal(signals[1].aborted, true);
    assert.equal(connection.isClosed(), false);
    const before = connection.stats().outMsgs;
    release.resolve();
    await connection.flush();
    assert.equal(connection.stats().outMsgs, before);
  },
);

test('registration accepts multi-input methods and rejects colliding routes before subscribing, then frees routes on stop', async (t) => {
  const connection = await startNats(t);
  const streaming = fixture({ streamingInput: true });
  const streamingService = await registerNatsService({ connection }, streaming, {
    async say(requests) {
      let last = { value: '' };
      for await (const request of requests) last = request;
      return last;
    },
    async *watch(requests) {
      for await (const request of requests) yield request;
    },
  });
  await streamingService.stop();
  const service = await registerNatsService({ connection }, echo, implementation);
  const other = fixture({ name: 'OtherService', subjects: ['other.say'] });
  await assert.rejects(registerNatsService({ connection }, other, implementation), { code: Code.AlreadyExists });
  await assert.rejects(connection.request('other.say'), (err) => err instanceof RequestError && err.isNoResponders());
  await service.stop();
  const replacement = await registerNatsService({ connection, queue: 'workers' }, other, implementation);
  assert.equal(replacement.info().endpoints[0].queue_group, 'workers');
  await replacement.stop();
});

test('only a configured reply namespace can invoke a handler or receive a reply', async (t) => {
  const connection = await startNats(t);
  await assert.rejects(registerNatsService({ connection, inboxPrefix: 'echo' }, echo, implementation), {
    code: Code.InvalidArgument,
  });
  let calls = 0;
  const service = await registerNatsService({ connection, inboxPrefix: 'replies' }, echo, {
    ...implementation,
    say(request) {
      calls++;
      return request;
    },
  });
  t.after(() => service.stop());
  const sub = connection.subscribe('replies.allowed', { max: 1, timeout: 3000 });
  for (const reply of ['other.rpc', 'replies-other.rpc', '_INBOX.other', 'echo.say']) {
    connection.publish('echo.say', message('wrong'), { reply });
  }
  connection.publish('echo.say', message('ok'), { reply: 'replies.allowed' });
  const { value: reply } = await sub[Symbol.asyncIterator]().next();
  assert.equal(fromBinary(StringValueSchema, reply.data).value, 'ok');
  assert.equal(calls, 1);
});

test('unary trailers survive without letting a handler forge a stream terminator', async (t) => {
  const connection = await startNats(t);
  const options = { connection, allowedHeaders: ['x-revision', 'grpc-status'] };
  const service = await registerNatsService(options, echo, {
    ...implementation,
    say(request, context) {
      context.responseTrailer.set('x-revision', '42');
      context.responseTrailer.set('grpc-status', '7');
      return request;
    },
  });
  t.after(() => service.stop());

  const raw = await connection.request('echo.say', message('hello'));
  assert.equal(raw.headers.get('Trailer-x-revision'), '42');
  assert.equal(raw.headers.has('grpc-status', Match.IgnoreCase), false);
  assert.equal(raw.headers.has('Trailer-grpc-status', Match.IgnoreCase), false);
  const client = createClient(echo, createNatsTransport(options));
  let trailers;
  const reply = await client.say(
    { value: 'hello' },
    {
      onTrailer: (value) => {
        trailers = value;
      },
    },
  );
  assert.equal(reply.value, 'hello');
  assert.deepEqual([...trailers], [['x-revision', '42']]);
});

test('a handler failure during connection drain does not publish an error', { timeout: 5000 }, async (t) => {
  const connection = await startNats(t);
  const drained = Promise.withResolvers();
  await registerNatsService({ connection }, echo, {
    ...implementation,
    say() {
      drained.resolve(connection.drain());
      throw new ConnectError('denied', Code.PermissionDenied);
    },
  });
  const before = connection.stats().outMsgs;
  connection.publish('echo.say', message('hello'), { reply: '_INBOX.test' });
  await drained.promise;
  assert.equal(connection.stats().outMsgs, before + 1);
});
