import assert from 'node:assert/strict';
import test from 'node:test';

import { SubjectLayout } from '@buf/trogonstack_trogon-proto.bufbuild_es/trogon/nats/micro/v1alpha1/options_pb.js';
import { StringValueSchema } from '@bufbuild/protobuf/wkt';
import { Code, ConnectError, createClient } from '@connectrpc/connect';
import { createAsyncIterable } from '@connectrpc/connect/protocol';
import { connect } from '@nats-io/transport-node';
import { createNatsTransport, registerNatsService } from '@trogonstack/connect-nats';

import { fixture } from './fixture.mjs';
import { startNats } from './server.mjs';

const echo = fixture({ streamingInput: true });
const deadline = { timeoutMs: 3000 };

function requests(values) {
  return createAsyncIterable(values);
}

async function open(t, connection) {
  const peer = await connect({ servers: connection.getServer() });
  t.after(() => peer.close());
  return peer;
}

async function serve(t, connection, implementation) {
  const service = await registerNatsService({ connection }, echo, implementation);
  t.after(() => service.stop());
  await connection.flush();
}

function client(connection) {
  return createClient(echo, createNatsTransport({ connection }));
}

const collect = {
  async say(inputs) {
    const values = [];
    for await (const input of inputs) values.push(input.value);
    return { value: values.join(',') };
  },
  async *watch(inputs) {
    for await (const input of inputs) yield input;
  },
};

test('one JSON service exposes all four RPC kinds and preserves call metadata', { timeout: 5000 }, async (t) => {
  const connection = await startNats(t);
  const descriptor = fixture({ includeJoinAndChat: true });
  const allowedHeaders = ['x-request-id', 'x-count'];
  async function* chat(inputs, context) {
    context.responseHeader.set('x-request-id', context.requestHeader.get('x-request-id'));
    let count = 0;
    for await (const input of inputs) {
      count++;
      yield input;
    }
    context.responseTrailer.set('x-count', String(count));
  }
  const service = await registerNatsService({ connection, allowedHeaders }, descriptor, {
    say: (input) => input,
    async *watch(input) {
      yield input;
    },
    join: (inputs, context) => collect.say(chat(inputs, context)),
    chat,
  });
  t.after(() => service.stop());
  const rpc = createClient(
    descriptor,
    createNatsTransport({ connection, allowedHeaders, encoding: 'application/json' }),
  );
  const received = [];
  const options = {
    ...deadline,
    headers: { 'x-request-id': 'example' },
    onHeader: (header) => received.push(header.get('x-request-id')),
    onTrailer: (trailer) => received.push(trailer.get('x-count')),
  };
  assert.equal((await rpc.say({ value: 'hello' }, deadline)).value, 'hello');
  assert.deepEqual(await Array.fromAsync(rpc.watch({ value: 'one' }, deadline), (item) => item.value), ['one']);
  assert.equal((await rpc.join(requests([{ value: 'a' }, { value: 'b' }]), options)).value, 'a,b');
  assert.deepEqual(await Array.fromAsync(rpc.chat(requests([{ value: 'hi' }]), options), (item) => item.value), ['hi']);
  assert.deepEqual(await Array.fromAsync(rpc.chat(requests([]), options)), []);
  assert.deepEqual(received, ['example', '2', 'example', '1', 'example', '0']);
  const stats = await service.stats();
  assert.deepEqual(
    stats.endpoints.map((endpoint) => endpoint.num_requests),
    [1, 1, 1, 2],
  );
});

test('client and bidirectional streams carry empty inputs and empty messages', { timeout: 5000 }, async (t) => {
  const broker = await startNats(t);
  await serve(t, broker, collect);
  const rpc = client(await open(t, broker));
  assert.equal((await rpc.say(requests([]), deadline)).value, '');
  assert.equal((await rpc.say(requests([{ value: '' }, { value: 'ok' }]), deadline)).value, ',ok');
  assert.deepEqual(await Array.fromAsync(rpc.watch(requests([]), deadline), (item) => item.value), []);
  assert.deepEqual(
    await Array.fromAsync(rpc.watch(requests([{ value: '' }, { value: 'ok' }]), deadline), (item) => item.value),
    ['', 'ok'],
  );
});

test('a bidirectional stream replies before the client half-closes', { timeout: 5000 }, async (t) => {
  const broker = await startNats(t);
  await serve(t, broker, collect);
  const rpc = client(await open(t, broker));
  const next = Promise.withResolvers();
  t.after(() => next.resolve());
  async function* input() {
    yield { value: 'ping' };
    await next.promise;
    yield { value: 'pong' };
  }
  const stream = rpc.watch(input(), deadline)[Symbol.asyncIterator]();
  assert.equal((await stream.next()).value.value, 'ping');
  next.resolve();
  assert.equal((await stream.next()).value.value, 'pong');
  assert.equal((await stream.next()).done, true);
});

test('the server can speak first while the client waits for a greeting', { timeout: 5000 }, async (t) => {
  const hold = Promise.withResolvers();
  t.after(() => hold.resolve());
  const broker = await startNats(t);
  await serve(t, broker, {
    ...collect,
    async *watch(inputs) {
      yield { value: 'ready' };
      yield* inputs;
    },
  });
  const rpc = client(await open(t, broker));
  async function* input() {
    await hold.promise;
    yield { value: 'hello' };
  }
  const stream = rpc.watch(input(), deadline)[Symbol.asyncIterator]();
  assert.equal((await stream.next()).value.value, 'ready');
  hold.resolve();
  assert.equal((await stream.next()).value.value, 'hello');
  assert.equal((await stream.next()).done, true);
});

test('simultaneous request streams stay isolated with one handler per RPC', { timeout: 5000 }, async (t) => {
  const invocations = { say: 0, watch: 0 };
  const broker = await startNats(t);
  await serve(t, broker, {
    async say(inputs) {
      invocations.say++;
      return collect.say(inputs);
    },
    async *watch(inputs) {
      invocations.watch++;
      yield* collect.watch(inputs);
    },
  });
  const rpc = client(await open(t, broker));
  const [left, right, joined] = await Promise.all([
    Array.fromAsync(rpc.watch(requests([{ value: 'a1' }, { value: 'a2' }]), deadline), (item) => item.value),
    Array.fromAsync(rpc.watch(requests([{ value: 'b1' }, { value: 'b2' }]), deadline), (item) => item.value),
    rpc.say(requests([{ value: 'c1' }, { value: 'c2' }]), deadline),
  ]);
  assert.deepEqual(left, ['a1', 'a2']);
  assert.deepEqual(right, ['b1', 'b2']);
  assert.equal(joined.value, 'c1,c2');
  assert.deepEqual(invocations, { say: 1, watch: 2 });
});

test('replicas sharing a queue invoke one handler per request stream', { timeout: 5000 }, async (t) => {
  const broker = await startNats(t);
  const descriptor = fixture({
    streamingInput: true,
    subjects: ['echo.say', 'legacy.echo.say'],
    layouts: [SubjectLayout.PACKAGE_METHOD, SubjectLayout.PREFIX_SERVICE_METHOD],
  });
  const hits = [];
  for (const connection of [broker, await open(t, broker)]) {
    const service = await registerNatsService({ connection }, descriptor, {
      async say(inputs, context) {
        hits.push(context.url);
        return collect.say(inputs);
      },
      async *watch(inputs, context) {
        hits.push(context.url);
        yield* collect.watch(inputs);
      },
    });
    t.after(() => service.stop());
  }
  const connection = await open(t, broker);
  const routedClient = (say, watch) =>
    createClient(
      descriptor,
      createNatsTransport({
        connection,
        selectSubject: (method) => (method === descriptor.method.say ? say : watch),
      }),
    );
  const rpc = routedClient('echo.say', 'example.echo.v1.Watch');
  const other = routedClient('legacy.echo.say', 'example.echo.v1.EchoService.Watch');
  const results = await Promise.all([
    rpc.say(requests([{ value: 's1' }, { value: 's2' }]), deadline),
    other.say(requests([{ value: 's3' }, { value: 's4' }]), deadline),
    Array.fromAsync(rpc.watch(requests([{ value: 'w1' }, { value: 'w2' }]), deadline), (item) => item.value),
    Array.fromAsync(other.watch(requests([{ value: 'w3' }, { value: 'w4' }]), deadline), (item) => item.value),
  ]);
  assert.deepEqual(
    results.map((result) => (Array.isArray(result) ? result.join(',') : result.value)),
    ['s1,s2', 's3,s4', 'w1,w2', 'w3,w4'],
  );
  assert.deepEqual(hits.sort(), [
    'nats:///echo.say',
    'nats:///example.echo.v1.EchoService.Watch',
    'nats:///example.echo.v1.Watch',
    'nats:///legacy.echo.say',
  ]);
});

test('deadline and abort clean up a pending request stream', { timeout: 5000 }, async (t) => {
  const hold = Promise.withResolvers();
  t.after(() => hold.resolve());
  const sayAborted = Promise.withResolvers();
  const watchAborted = Promise.withResolvers();
  const broker = await startNats(t);
  await serve(t, broker, {
    async say(inputs, context) {
      context.signal.addEventListener('abort', sayAborted.resolve, { once: true });
      const values = [];
      for await (const input of inputs) values.push(input.value);
      if (values[0] === 'one') await hold.promise;
      return { value: values.join(',') };
    },
    async *watch(inputs, context) {
      context.signal.addEventListener('abort', watchAborted.resolve, { once: true });
      for await (const input of inputs) {
        yield input;
        if (input.value === 'ready') await hold.promise;
      }
    },
  });
  const rpc = client(await open(t, broker));
  async function* blocked() {
    yield { value: 'one' };
    await hold.promise;
  }
  await assert.rejects(rpc.say(blocked(), { timeoutMs: 500 }), { code: Code.DeadlineExceeded });
  await sayAborted.promise;
  const abort = new AbortController();
  const stream = rpc
    .watch(requests([{ value: 'ready' }]), { timeoutMs: 30_000, signal: abort.signal })
    [Symbol.asyncIterator]();
  assert.equal((await stream.next()).value.value, 'ready');
  abort.abort();
  await assert.rejects(stream.next(), { code: Code.Canceled });
  await watchAborted.promise;
  hold.resolve();
  assert.equal((await rpc.say(requests([{ value: 'after' }]), deadline)).value, 'after');
});

test('a typed failure after a partial reply reaches the caller', { timeout: 5000 }, async (t) => {
  const broker = await startNats(t);
  await serve(t, broker, {
    ...collect,
    async *watch(inputs) {
      for await (const input of inputs) {
        yield input;
        throw new ConnectError('denied', Code.PermissionDenied, undefined, [
          { desc: StringValueSchema, value: { value: 'access revoked' } },
        ]);
      }
    },
  });
  const rpc = client(await open(t, broker));
  const stream = rpc.watch(requests([{ value: 'partial' }, { value: 'later' }]), deadline)[Symbol.asyncIterator]();
  assert.equal((await stream.next()).value.value, 'partial');
  await assert.rejects(stream.next(), (error) => {
    assert.equal(error.code, Code.PermissionDenied);
    assert.equal(error.rawMessage, 'denied');
    assert.equal(error.findDetails(StringValueSchema)[0]?.value, 'access revoked');
    return true;
  });
});
