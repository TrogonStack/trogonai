import assert from 'node:assert/strict';
import test from 'node:test';

import { create, toBinary } from '@bufbuild/protobuf';
import { StringValueSchema } from '@bufbuild/protobuf/wkt';
import { Code, ConnectError, createClient } from '@connectrpc/connect';
import { createAsyncIterable } from '@connectrpc/connect/protocol';
import { headers } from '@nats-io/nats-core';
import { connect } from '@nats-io/transport-node';
import { createNatsTransport, registerNatsService } from '@trogonstack/connect-nats';

import { fixture } from './fixture.mjs';
import { startNats } from './server.mjs';

const descriptor = fixture({ streamingInput: true });

function body(value) {
  return toBinary(StringValueSchema, create(StringValueSchema, { value }));
}

async function serve(t, implementation, options = {}) {
  const connection = options.connection ?? (await startNats(t));
  const service = await registerNatsService({ ...options, connection }, descriptor, implementation);
  t.after(() => service.stop());
  return { connection, service, client: createClient(descriptor, createNatsTransport({ connection, ...options })) };
}

test('an early reply stops pulling inputs and closes the producer', { timeout: 5000 }, async (t) => {
  const finished = Promise.withResolvers();
  const { client } = await serve(
    t,
    {
      async say(requests) {
        return (await requests[Symbol.asyncIterator]().next()).value;
      },
    },
    { maxPendingMessages: 1 },
  );
  let reads = 0;
  async function* input() {
    try {
      while (true) yield { value: String(++reads) };
    } finally {
      finished.resolve();
    }
  }
  assert.equal((await client.say(input())).value, '1');
  await finished.promise;
  assert.equal(reads, 1);
});

test('an early reply releases a ReadableStream with a pending read', { timeout: 5000 }, async (t) => {
  const { client } = await serve(t, {
    async say(requests) {
      return (await requests[Symbol.asyncIterator]().next()).value;
    },
  });
  const cleanup = Promise.withResolvers();
  t.after(() => cleanup.resolve());
  let canceled = 0;
  const input = new ReadableStream({
    start(controller) {
      controller.enqueue({ value: 'first' });
    },
    cancel() {
      canceled++;
      return cleanup.promise;
    },
  });
  assert.equal((await client.say(input)).value, 'first');
  assert.equal(input.locked, false);
  assert.equal(canceled, 1);
});

for (const outcome of ['early reply', 'abort']) {
  test(`an interceptor's replacement and original input both close on ${outcome}`, { timeout: 5000 }, async (t) => {
    const { connection } = await serve(t, {
      async say(inputs) {
        return (await inputs[Symbol.asyncIterator]().next()).value;
      },
      async *watch(inputs) {
        yield* inputs;
      },
    });
    const canceled = [];
    const cleanup = Promise.withResolvers();
    t.after(() => cleanup.resolve());
    function source(value) {
      return new ReadableStream({
        start(controller) {
          controller.enqueue(create(StringValueSchema, { value }));
        },
        cancel() {
          canceled.push(value);
          return cleanup.promise;
        },
      });
    }
    const original = source('original');
    const replacement = source('replacement');
    const replace = (next) => async (request) => {
      await request.message[Symbol.asyncIterator]().next();
      return next({ ...request, message: replacement });
    };
    const client = createClient(descriptor, createNatsTransport({ connection, interceptors: [replace] }));
    if (outcome === 'early reply') {
      assert.equal((await client.say(original)).value, 'replacement');
    } else {
      const abort = new AbortController();
      const replies = client.watch(original, { signal: abort.signal })[Symbol.asyncIterator]();
      assert.equal((await replies.next()).value.value, 'replacement');
      abort.abort();
      await assert.rejects(replies.next(), { code: Code.Canceled });
    }
    assert.equal(original.locked, false);
    assert.equal(replacement.locked, false);
    assert.deepEqual(canceled.sort(), ['original', 'replacement']);
  });
}

test('a completed ReadableStream releases its lock before the responder replies', { timeout: 5000 }, async (t) => {
  const input = new ReadableStream({
    start(controller) {
      controller.enqueue({ value: 'one' });
      controller.close();
    },
  });
  const { client } = await serve(t, {
    async say(requests) {
      const [message] = await Array.fromAsync(requests);
      assert.equal(input.locked, false);
      return message;
    },
  });
  assert.equal((await client.say(input)).value, 'one');
  assert.equal(input.locked, false);
});

test('aborting a bidirectional call releases a pending ReadableStream read', { timeout: 5000 }, async (t) => {
  const { client } = await serve(t, {
    async *watch(requests) {
      yield* requests;
    },
  });
  const input = new ReadableStream({
    start(controller) {
      controller.enqueue({ value: 'first' });
    },
  });
  const abort = new AbortController();
  const replies = client.watch(input, { signal: abort.signal })[Symbol.asyncIterator]();
  assert.equal((await replies.next()).value.value, 'first');
  assert.equal(input.locked, true);
  abort.abort();
  await assert.rejects(replies.next(), { code: Code.Canceled });
  assert.equal(input.locked, false);
});

test('an early reply closes the original request iterator exactly once', { timeout: 5000 }, async (t) => {
  const { client } = await serve(t, {
    async say(requests) {
      return (await requests[Symbol.asyncIterator]().next()).value;
    },
  });
  let acquired = 0;
  const closed = [];
  const pending = Promise.withResolvers();
  const input = {
    [Symbol.asyncIterator]() {
      const id = ++acquired;
      let sent = false;
      return {
        async next() {
          if (sent) return pending.promise;
          sent = true;
          return { value: { value: 'first' }, done: false };
        },
        async return() {
          closed.push(id);
          pending.resolve({ done: true });
          return { done: true };
        },
      };
    },
  };
  assert.equal((await client.say(input)).value, 'first');
  assert.deepEqual(closed, [1]);
  assert.equal(acquired, 1);
});

test('a failed open leaves the request source untouched', async (t) => {
  const connection = await startNats(t);
  const client = createClient(descriptor, createNatsTransport({ connection }));
  let acquired = 0;
  const input = {
    [Symbol.asyncIterator]() {
      acquired++;
      return createAsyncIterable([])[Symbol.asyncIterator]();
    },
  };
  await assert.rejects(client.say(input), { code: Code.Unavailable });
  assert.equal(acquired, 0);
});

test('breaking out of a bidi loop wakes a handler blocked on output credit', { timeout: 5000 }, async (t) => {
  const ended = Promise.withResolvers();
  const { client } = await serve(
    t,
    {
      async *watch(_requests, context) {
        try {
          while (!context.signal.aborted) yield { value: 'item' };
        } finally {
          ended.resolve();
        }
      },
    },
    { maxPendingMessages: 1 },
  );
  for await (const response of client.watch(createAsyncIterable([]))) {
    assert.equal(response.value, 'item');
    break;
  }
  await ended.promise;
});

test('a failing producer cancels a pending handler and preserves the local error', { timeout: 5000 }, async (t) => {
  const stopped = Promise.withResolvers();
  const { client } = await serve(
    t,
    {
      async say(requests, context) {
        context.signal.addEventListener('abort', () => stopped.resolve(), { once: true });
        for await (const request of requests) assert.equal(request.value, 'start');
        return { value: 'unexpected' };
      },
    },
    { maxPendingMessages: 1 },
  );
  async function* input() {
    yield { value: 'start' };
    throw new ConnectError('input failed', Code.Aborted);
  }
  await assert.rejects(client.say(input()), { code: Code.Aborted, rawMessage: 'input failed' });
  await stopped.promise;
});

test('service shutdown aborts a pending input stream and leaves the connection open', { timeout: 5000 }, async (t) => {
  const started = Promise.withResolvers();
  const { service, connection, client } = await serve(t, {
    async say(inputs) {
      started.resolve();
      for await (const item of inputs) return item;
      return { value: 'unexpected' };
    },
  });
  const gate = Promise.withResolvers();
  t.after(() => gate.resolve());
  async function* input() {
    await gate.promise;
    yield { value: 'late' };
  }
  const result = assert.rejects(client.say(input()), { code: Code.Unavailable });
  await started.promise;
  await service.stop();
  await result;
  assert.equal(connection.isClosed(), false);
});

test('multi-input calls preserve JSON, interceptors, typed errors and cancellation', async (t) => {
  const intercepted = [];
  const connection = await startNats(t);
  const implementation = {
    async say(requests) {
      for await (const request of requests) {
        if (request.value === 'fail') throw new ConnectError('denied', Code.PermissionDenied);
      }
      return { value: 'ok' };
    },
    async *watch(requests, context) {
      for await (const request of requests) {
        if (request.value === 'fail') throw new ConnectError('denied', Code.PermissionDenied);
        yield request;
        if (request.value === 'hold') {
          await new Promise((_, reject) => {
            context.signal.addEventListener('abort', () => reject(context.signal.reason), { once: true });
          });
        }
      }
    },
  };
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
    implementation,
  );
  t.after(() => service.stop());
  const client = createClient(descriptor, createNatsTransport({ connection, encoding: 'application/json' }));
  assert.equal((await client.say(createAsyncIterable([{ value: 'json' }]))).value, 'ok');
  await assert.rejects(client.say(createAsyncIterable([{ value: 'fail' }])), {
    code: Code.PermissionDenied,
    rawMessage: 'denied',
  });
  await assert.rejects(Array.fromAsync(client.watch(createAsyncIterable([{ value: 'fail' }]))), {
    code: Code.PermissionDenied,
  });
  const abort = new AbortController();
  const held = client.watch(createAsyncIterable([{ value: 'hold' }]), { signal: abort.signal })[Symbol.asyncIterator]();
  assert.equal((await held.next()).value.value, 'hold');
  abort.abort();
  await assert.rejects(held.next(), { code: Code.Canceled });
  assert.deepEqual(intercepted.slice(0, 3), ['Say', 'Say', 'Watch']);
  assert.equal(connection.isClosed(), false);
});

test('one replica buffers the full upload across a one-message window', { timeout: 5000 }, async (t) => {
  const connection = await startNats(t);
  let calls = 0;
  const implementation = {
    async say(requests) {
      calls++;
      const values = await Array.fromAsync(requests, (request) => request.value);
      return { value: values.join(',') };
    },
    async *watch() {},
  };
  const replica = await connect({ servers: connection.getServer() });
  t.after(() => replica.close());
  const first = await registerNatsService({ connection, queue: 'echo' }, descriptor, implementation);
  const second = await registerNatsService({ connection: replica, queue: 'echo' }, descriptor, implementation);
  t.after(() => Promise.all([first.stop(), second.stop()]));
  const client = createClient(descriptor, createNatsTransport({ connection, maxPendingMessages: 1 }));

  const values = Array.from({ length: 20 }, (_, i) => String(i));
  const input = createAsyncIterable(values.map((value) => ({ value })));
  const reply = await client.say(input, { timeoutMs: 3000 });
  assert.equal(reply.value, values.join(','));
  assert.equal(calls, 1);
});

test('native requests reject a redirected call id, repeated token or unexpected open', async (t) => {
  const connection = await startNats(t);
  const service = await registerNatsService({ connection }, descriptor, {
    async say() {
      return { value: 'ok' };
    },
    async *watch() {},
  });
  t.after(() => service.stop());
  const invalid = headers();
  invalid.set('Nats-Rpc-Stream', 'open');
  invalid.set('Nats-Rpc-Call', 'not a token');
  invalid.set('Nats-Rpc-Token', crypto.randomUUID());
  invalid.set('Nats-Rpc-Window', '4');
  const reply = await connection.request('echo.say', undefined, { headers: invalid });
  assert.equal(reply.headers.get('Nats-Service-Error-Code'), String(Code.InvalidArgument));

  invalid.set('Nats-Rpc-Call', crypto.randomUUID());
  invalid.set('nats-rpc-token', crypto.randomUUID());
  const repeated = await connection.request('echo.say', undefined, { headers: invalid });
  assert.equal(repeated.headers.get('Nats-Service-Error-Code'), String(Code.InvalidArgument));

  const unary = headers();
  unary.set('Nats-Rpc-Stream', 'open');
  const plain = await startNats(t);
  const echo = fixture();
  const single = await registerNatsService({ connection: plain }, echo, {
    say: (request) => request,
    async *watch(request) {
      yield request;
    },
  });
  t.after(() => single.stop());
  const rejected = await plain.request('echo.say', body('hello'), { headers: unary });
  assert.equal(rejected.headers.get('Nats-Service-Error-Code'), String(Code.InvalidArgument));
});

for (const operation of ['publish', 'subscribe']) {
  test(`denied ${operation} on the per-call subject fails before the deadline`, { timeout: 5000 }, async (t) => {
    const connection = await startNats(
      t,
      `no_auth_user: guest
authorization { users: [{user: guest, permissions: { ${operation}: { deny: ["echo.say._rpc.*"] } }}] }`,
    );
    const { client } = await serve(
      t,
      {
        async say(inputs) {
          for await (const input of inputs) return input;
          return { value: 'empty' };
        },
      },
      { connection },
    );
    await assert.rejects(client.say(createAsyncIterable([{ value: 'hi' }])), { code: Code.PermissionDenied });
    assert.equal(connection.isClosed(), false);
  });
}

test('stream limits are validated and captured once before opening a call', async (t) => {
  const connection = await startNats(t);
  const before = connection.stats().outMsgs;
  for (const limit of [0, -1, 1.5, Number.MAX_SAFE_INTEGER + 1]) {
    const options = { connection, maxPendingMessages: limit };
    assert.throws(() => createNatsTransport(options), { code: Code.InvalidArgument });
    await assert.rejects(registerNatsService(options, descriptor, {}), { code: Code.InvalidArgument });
    await assert.rejects(registerNatsService({ connection, maxConcurrentStreams: limit }, descriptor, {}), {
      code: Code.InvalidArgument,
    });
  }
  assert.equal(connection.stats().outMsgs, before);

  let reads = 0;
  const transport = createNatsTransport({
    connection,
    get maxPendingMessages() {
      return ++reads === 1 ? 1 : 0;
    },
  });
  await serve(
    t,
    {
      async say(inputs) {
        const values = await Array.fromAsync(inputs, (input) => input.value);
        return { value: values.join(',') };
      },
    },
    { connection },
  );
  const client = createClient(descriptor, transport);
  const result = await client.say(createAsyncIterable([{ value: 'a' }, { value: 'b' }]), { timeoutMs: 3000 });
  assert.equal(result.value, 'a,b');
  assert.equal(reads, 1);
});

test('an authorization failure rejects an open before binding a call subject', { timeout: 5000 }, async (t) => {
  const { connection } = await serve(
    t,
    {},
    {
      interceptors: [
        () => async () => {
          throw new ConnectError('denied', Code.PermissionDenied);
        },
      ],
    },
  );
  const subscribe = t.mock.method(connection, 'subscribe');
  const client = createClient(descriptor, createNatsTransport({ connection }));
  await assert.rejects(client.say(createAsyncIterable([])), { code: Code.PermissionDenied });
  assert.equal(
    subscribe.mock.calls.some((call) => call.arguments[0].includes('._rpc.')),
    false,
  );
});

for (const read of [false, true]) {
  test(
    `cancel ${read ? 'after' : 'before'} an interceptor reads input frees its stream slot`,
    { timeout: 5000 },
    async (t) => {
      const entered = Promise.withResolvers();
      const resume = Promise.withResolvers();
      const exited = Promise.withResolvers();
      t.after(() => resume.resolve());
      let handled = false;
      const { connection } = await serve(
        t,
        {
          async say() {
            handled = true;
            return { value: 'late' };
          },
          async *watch() {},
        },
        {
          maxConcurrentStreams: 1,
          interceptors: [
            (next) => async (req) => {
              if (req.method.name !== 'Say') return next(req);
              if (read) await req.message[Symbol.asyncIterator]().next();
              entered.resolve(req.signal);
              await resume.promise;
              try {
                return await next(req);
              } finally {
                exited.resolve();
              }
            },
          ],
        },
      );
      const client = createClient(descriptor, createNatsTransport({ connection, timeoutMs: 30_000 }));
      const abort = new AbortController();
      const first = client.say(createAsyncIterable([{ value: 'first' }]), { signal: abort.signal });
      const signal = await entered.promise;
      abort.abort();
      await assert.rejects(first, { code: Code.Canceled });
      await connection.flush();
      assert.deepEqual(await Array.fromAsync(client.watch(createAsyncIterable([]))), []);
      assert.equal(signal.reason?.code, Code.Canceled);
      resume.resolve();
      await exited.promise;
      assert.equal(handled, false);
    },
  );
}

test('cancel before ack on a secondary subject frees the shared slot', { timeout: 5000 }, async (t) => {
  const say = t.mock.fn(async () => ({ value: 'ok' }));
  const server = await startNats(t);
  const subscribe = t.mock.method(server, 'subscribe');
  const multi = fixture({ streamingInput: true, subjects: ['echo.say', 'legacy.echo.say'] });
  const service = await registerNatsService({ connection: server, maxConcurrentStreams: 1 }, multi, { say });
  t.after(() => service.stop());
  const connection = await connect({ servers: server.getServer() });
  t.after(() => connection.close());
  const client = createClient(multi, createNatsTransport({ connection, selectSubject: () => 'legacy.echo.say' }));

  // Let the broker confirm the call subscription, then hold the responder's ack.
  const bound = Promise.withResolvers();
  const resume = Promise.withResolvers();
  t.after(() => resume.resolve());
  const flush = server.flush.bind(server);
  t.mock.method(
    server,
    'flush',
    async () => {
      await flush();
      bound.resolve();
      await resume.promise;
    },
    { times: 1 },
  );

  const abort = new AbortController();
  const first = client.say(createAsyncIterable([]), { signal: abort.signal });
  await bound.promise;
  const calls = subscribe.mock.calls.filter(
    ({ arguments: [subject] }) =>
      subject.startsWith('legacy.echo.say._rpc.') && subject !== 'legacy.echo.say._rpc.cancel',
  );
  assert.equal(calls.length, 1);
  const call = calls[0].result;
  assert.equal(call.isClosed(), false);
  abort.abort();
  await assert.rejects(first, { code: Code.Canceled });
  await call.closed;
  assert.equal(say.mock.callCount(), 0);
  resume.resolve();
  const other = createClient(multi, createNatsTransport({ connection, selectSubject: () => 'echo.say' }));
  assert.equal((await other.say(createAsyncIterable([]))).value, 'ok');
  assert.equal(say.mock.callCount(), 1);
});

test(
  'a pending open accepts only a matching cancel and closes a late interceptor reply',
  { timeout: 5000 },
  async (t) => {
    const entered = Promise.withResolvers();
    const resume = Promise.withResolvers();
    const closed = Promise.withResolvers();
    t.after(() => resume.resolve());
    async function* lateReply() {
      try {
        yield create(StringValueSchema, { value: 'late' });
      } finally {
        closed.resolve();
      }
    }
    const connection = await startNats(t);
    const subscribe = t.mock.method(connection, 'subscribe');
    const { service } = await serve(
      t,
      {},
      {
        connection,
        interceptors: [
          () => async (req) => {
            entered.resolve(req.signal);
            await resume.promise;
            return { ...req, message: lateReply(), trailer: new Headers() };
          },
        ],
      },
    );
    const id = crypto.randomUUID();
    const token = crypto.randomUUID();
    function frame(verb, value = token) {
      const h = headers();
      h.set('Nats-Rpc-Stream', verb);
      h.set('Nats-Rpc-Call', id);
      h.set('Nats-Rpc-Token', value);
      return h;
    }
    const open = frame('open');
    open.set('Nats-Rpc-Window', '1');
    const reply = connection.request('echo.say', undefined, { headers: open, timeout: 3000 });
    const signal = await entered.promise;
    const subject = 'echo.say._rpc.cancel';
    const repeated = frame('cancel');
    repeated.append('Nats-Rpc-Token', token);
    connection.publish(subject, undefined, { headers: repeated });
    connection.publish(subject, undefined, { headers: frame('cancel', crypto.randomUUID()) });
    connection.publish(subject, Uint8Array.of(1), { headers: frame('cancel') });
    connection.publish('example.echo.v1.Watch._rpc.cancel', undefined, { headers: frame('cancel') });
    await connection.flush();
    assert.equal(signal.aborted, false);
    connection.publish(subject, undefined, { headers: frame('cancel') });
    assert.equal((await reply).headers.get('Nats-Service-Error-Code'), String(Code.Canceled));
    resume.resolve();
    await closed.promise;
    await service.stop();
    const listeners = subscribe.mock.calls.filter((call) => call.arguments[0].endsWith('._rpc.cancel'));
    assert.equal(listeners.length, 2);
    assert.ok(listeners.every((call) => !call.arguments[1].queue && call.result.isClosed()));
  },
);

test('an interceptor can read input before delegating and can return its own reply', { timeout: 5000 }, async (t) => {
  const { connection } = await serve(
    t,
    {
      async say(inputs) {
        return (await inputs[Symbol.asyncIterator]().next()).value;
      },
    },
    {
      interceptors: [
        (next) => async (req) => {
          if (req.method.name === 'Watch') {
            return { ...req, message: createAsyncIterable([]), trailer: new Headers() };
          }
          const first = await req.message[Symbol.asyncIterator]().next();
          assert.equal(first.value.value, 'first');
          return next(req);
        },
      ],
    },
  );
  const client = createClient(descriptor, createNatsTransport({ connection }));
  assert.equal((await client.say(createAsyncIterable([{ value: 'first' }, { value: 'second' }]))).value, 'second');
  assert.deepEqual(await Array.fromAsync(client.watch(createAsyncIterable([]))), []);
});

test(
  'the service caps concurrent request streams before authorization and releases slots',
  { timeout: 5000 },
  async (t) => {
    const entered = Promise.withResolvers();
    const resume = Promise.withResolvers();
    t.after(() => resume.resolve());
    const connection = await startNats(t);
    const mixed = fixture({ includeJoinAndChat: true });
    const admitted = [];
    const service = await registerNatsService(
      {
        connection,
        maxConcurrentStreams: 1,
        interceptors: [
          (next) => async (req) => {
            admitted.push(req.method.name);
            if (req.method.name === 'Join') {
              entered.resolve();
              await resume.promise;
            }
            return next(req);
          },
        ],
      },
      mixed,
      {
        say: (input) => input,
        async join() {
          return { value: 'done' };
        },
        async *chat() {},
      },
    );
    t.after(() => service.stop());
    const client = createClient(mixed, createNatsTransport({ connection, timeoutMs: 3000 }));
    const first = client.join(createAsyncIterable([]));
    await entered.promise;
    const subscribe = t.mock.method(connection, 'subscribe');
    try {
      await assert.rejects(Array.fromAsync(client.chat(createAsyncIterable([]))), { code: Code.ResourceExhausted });
      assert.equal((await client.say({ value: 'unary' })).value, 'unary');
      assert.deepEqual(admitted, ['Join', 'Say']);
      assert.equal(
        subscribe.mock.calls.some((call) => call.arguments[0].includes('._rpc.')),
        false,
      );
    } finally {
      resume.resolve();
      assert.equal((await first).value, 'done');
    }
    assert.deepEqual(await Array.fromAsync(client.chat(createAsyncIterable([]))), []);
  },
);

test('allowlisted metadata cannot override stream controls or expose them to handlers', async (t) => {
  const controls = ['Nats-Rpc-Stream', 'Nats-Rpc-Call', 'Nats-Rpc-Token', 'Nats-Rpc-Window', 'Nats-Rpc-Credit'];
  const allowedHeaders = [...controls, 'X-Trace'];
  let received;
  const { client } = await serve(
    t,
    {
      async *watch(inputs, context) {
        received = [...context.requestHeader];
        for (const name of controls) {
          context.responseHeader.set(name, 'cancel');
          context.responseTrailer.set(name, 'cancel');
        }
        context.responseHeader.set('x-trace', 'response');
        context.responseTrailer.set('x-trace', 'done');
        yield* inputs;
      },
    },
    { allowedHeaders, maxPendingMessages: 1 },
  );
  const headers = new Headers({ 'x-trace': 'request', 'x-other': 'unlisted' });
  for (const name of controls) headers.set(name.toUpperCase(), 'cancel');
  const metadata = [];
  const replies = client.watch(createAsyncIterable([{ value: 'one' }, { value: 'two' }]), {
    headers,
    timeoutMs: 3000,
    onHeader: (header) => metadata.push([...header]),
    onTrailer: (trailer) => metadata.push([...trailer]),
  });
  assert.deepEqual(await Array.fromAsync(replies, (item) => item.value), ['one', 'two']);
  assert.deepEqual(received, [['x-trace', 'request']]);
  assert.deepEqual(metadata, [[['x-trace', 'response']], [['x-trace', 'done']]]);
});
