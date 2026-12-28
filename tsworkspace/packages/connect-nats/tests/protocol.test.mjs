import assert from 'node:assert/strict';
import test from 'node:test';

import { Code, ConnectError } from '@connectrpc/connect';
import { headers } from '@nats-io/nats-core';
import { connect } from '@nats-io/transport-node';

import { replies } from '../dist/inbox.js';
import {
  callRequestSubject,
  controlHeaders,
  createCallId,
  readCallId,
  readControl,
  readCredit,
  readWindow,
} from '../dist/protocol.js';
import { acceptServerStream, streamRequests } from '../dist/session.js';
import { startNats } from './server.mjs';

function fields(values) {
  const result = headers();
  for (const [key, value] of Object.entries(values)) result.set(key, value);
  return result;
}

test('call ids stay in a single safe token and never accept a reply-supplied subject', () => {
  const callId = createCallId();
  assert.match(callId, /^[A-Za-z0-9_-]{8,64}$/);
  assert.equal(callRequestSubject('echo.say', callId), `echo.say._rpc.${callId}`);
  assert.throws(() => callRequestSubject('echo.say', 'bad.id'), { code: Code.InvalidArgument });
  assert.throws(() => callRequestSubject('echo.say', '*'), { code: Code.InvalidArgument });
  assert.equal(readCallId(fields({ 'Nats-Rpc-Call': callId })), callId);
  assert.throws(() => readCallId(fields({ 'Nats-Rpc-Call': 'echo.say' })), { code: Code.InvalidArgument });
});

test('empty protobuf bodies stay distinct from stream controls', () => {
  assert.equal(readControl(headers(), new Uint8Array()), undefined);
  assert.equal(readControl(fields({ 'Content-Type': 'application/protobuf' }), new Uint8Array()), undefined);
  assert.equal(readControl(controlHeaders('end'), new Uint8Array()), 'end');
  assert.throws(() => readControl(controlHeaders('end'), Uint8Array.of(1)), { code: Code.DataLoss });
  assert.throws(() => readControl(fields({ 'Nats-Rpc-Stream': 'open', 'nats-rpc-stream': 'open' }), new Uint8Array()), {
    code: Code.DataLoss,
  });
  assert.throws(() => readControl(fields({ 'Nats-Rpc-Stream': 'redirect' }), new Uint8Array()), {
    code: Code.DataLoss,
  });
  assert.equal(readWindow(fields({ 'Nats-Rpc-Window': '8' })), 8);
  assert.equal(readCredit(fields({ 'Nats-Rpc-Credit': '1' })), 1);
  assert.throws(() => readWindow(fields({ 'Nats-Rpc-Window': '0' })), { code: Code.DataLoss });
});

function exchange(connection, input, { maxPendingMessages = 1, signal = AbortSignal.timeout(3000), timeout } = {}) {
  const options = { connection, maxPendingMessages };
  const request = headers();
  if (timeout) request.set('grpc-timeout', timeout);
  const session = streamRequests(options, 'echo.say', input, 'application/protobuf', request);
  const responses = replies(options, 'echo.say', new Uint8Array(), request, signal, true, session);
  return { session, responses };
}

test(
  'one credit gates each direction independently and a full window admits a final status',
  { timeout: 5000 },
  async (t) => {
    const connection = await startNats(t);
    const opens = connection.subscribe('echo.say')[Symbol.asyncIterator]();
    let produced = 0;
    async function* input() {
      produced++;
      yield new Uint8Array();
      produced++;
      yield Uint8Array.of(2);
    }
    const { session, responses } = exchange(connection, input());
    const firstReply = responses.next();
    const { value: open } = await opens.next();
    assert.equal(produced, 0, 'the producer must wait for the handshake');
    assert.equal(session.subject, callRequestSubject('echo.say', readCallId(open.headers)));
    const stream = await acceptServerStream(
      { connection },
      open,
      'echo.say',
      'application/protobuf',
      new AbortController(),
    );
    t.after(() => stream.close());
    const inputs = stream.inputs();
    assert.equal((await inputs.next()).value.byteLength, 0);
    await connection.flush();
    assert.equal(produced, 1);
    await stream.takeCredit();
    open.respond(Uint8Array.of(1));
    assert.equal((await firstReply).value.data[0], 1);
    let granted = false;
    const ready = stream.takeCredit().then(() => {
      granted = true;
    });
    assert.deepEqual([...(await inputs.next()).value], [2]);
    assert.equal((await inputs.next()).done, true);
    assert.equal(granted, false, 'input consumption must not grant output credit');
    const secondReply = responses.next();
    await ready;
    open.respond(Uint8Array.of(2));
    open.respond(undefined, { headers: fields({ 'grpc-status': '0' }) });
    assert.equal((await secondReply).value.data[0], 2);
    assert.equal((await responses.next()).value.status, '0');
    assert.equal((await responses.next()).done, true);
  },
);

test('knowing the call subject alone cannot send data or control the stream', { timeout: 5000 }, async (t) => {
  const connection = await startNats(t);
  const other = await connect({ servers: connection.getServer() });
  t.after(() => other.close());
  const opens = connection.subscribe('echo.say')[Symbol.asyncIterator]();
  const ready = Promise.withResolvers();
  t.after(() => ready.resolve());
  async function* input() {
    await ready.promise;
    yield Uint8Array.of(7);
  }
  const { session, responses } = exchange(connection, input());
  const completed = Array.fromAsync(responses);
  const { value: open } = await opens.next();
  const controller = new AbortController();
  const stream = await acceptServerStream({ connection }, open, 'echo.say', 'application/protobuf', controller);
  t.after(() => stream.close());
  const wrong = { 'Nats-Rpc-Token': crypto.randomUUID() };
  other.publish(session.subject, Uint8Array.of(1));
  other.publish(session.subject, Uint8Array.of(2), { headers: fields(wrong) });
  const token = open.headers.get('Nats-Rpc-Token');
  const repeated = fields({ 'Nats-Rpc-Token': token, 'nats-rpc-token': token });
  other.publish(session.subject, Uint8Array.of(3), { headers: repeated });
  for (const verb of ['end', 'cancel', 'credit']) {
    other.publish(session.subject, undefined, { headers: controlHeaders(verb, wrong) });
  }
  await other.flush();
  ready.resolve();
  const received = await Array.fromAsync(stream.inputs(), (data) => data[0]);
  assert.deepEqual(received, [7]);
  open.respond(undefined, { headers: fields({ 'grpc-status': '0' }) });
  await completed;
});

test('an open needs a separate continuation token before subscribing', async (t) => {
  const connection = await startNats(t);
  const opens = connection.subscribe('echo.say')[Symbol.asyncIterator]();
  const subscribe = t.mock.method(connection, 'subscribe');
  const id = createCallId();
  const valid = crypto.randomUUID();
  for (const tokens of [[], ['invalid'], [id], [valid, valid], [valid, crypto.randomUUID()]]) {
    const request = controlHeaders('open', { 'Nats-Rpc-Window': '1', 'Nats-Rpc-Call': id });
    for (const token of tokens) request.append('Nats-Rpc-Token', token);
    connection.publish('echo.say', undefined, { headers: request, reply: '_INBOX.test' });
    const { value: open } = await opens.next();
    await assert.rejects(
      acceptServerStream({ connection }, open, 'echo.say', 'application/protobuf', new AbortController()),
      {
        code: Code.InvalidArgument,
      },
    );
  }
  assert.equal(subscribe.mock.callCount(), 0);
});

test('the ack cannot redirect inputs to another subject', { timeout: 5000 }, async (t) => {
  const connection = await startNats(t);
  const opens = connection.subscribe('echo.say')[Symbol.asyncIterator]();
  const observed = [];
  for (const name of ['stolen.subject', 'echo.say._rpc.*']) {
    connection.subscribe(name, {
      callback: (_error, msg) => {
        observed.push(msg.subject);
        if (msg.headers?.get('Nats-Rpc-Stream') === 'end') {
          open.respond(undefined, { headers: fields({ 'grpc-status': '0' }) });
        }
      },
    });
  }
  async function* input() {
    yield Uint8Array.of(9);
  }
  const { session, responses } = exchange(connection, input(), { maxPendingMessages: 2 });
  const result = Array.fromAsync(responses);
  const { value: open } = await opens.next();
  open.respond(undefined, {
    headers: controlHeaders('ack', { 'Nats-Rpc-Window': '2', 'Nats-Rpc-Subject': 'stolen.subject' }),
  });
  assert.equal((await result)[0].status, '0');
  assert.deepEqual(observed, [session.subject, session.subject]);
});

test('premature data, duplicate acks, excess credit and excess data fail closed', async (t) => {
  const connection = await startNats(t);
  const opens = connection.subscribe('echo.say')[Symbol.asyncIterator]();
  const ack = controlHeaders('ack', { 'Nats-Rpc-Window': '1' });
  const extra = controlHeaders('credit', { 'Nats-Rpc-Credit': '2' });
  for (const [frames, code] of [
    [[headers()], Code.DataLoss],
    [[ack, ack], Code.DataLoss],
    [[ack, extra], Code.DataLoss],
    [[ack, headers(), headers()], Code.ResourceExhausted],
  ]) {
    const { responses } = exchange(connection, (async function* () {})());
    const result = assert.rejects(
      async () => {
        await responses.next();
        await connection.flush();
        await responses.next();
      },
      { code },
    );
    const { value: open } = await opens.next();
    for (const frame of frames) open.respond(undefined, { headers: frame });
    await result;
  }
});

test('a service error wins over a conflicting control even before the handshake', async (t) => {
  const connection = await startNats(t);
  connection.subscribe('echo.say', {
    callback: (_, msg) => {
      msg.respond(Uint8Array.of(1), { headers: fields({ 'Nats-Rpc-Stream': 'ack', 'Nats-Service-Error-Code': '7' }) });
    },
  });
  const { responses } = exchange(connection, (async function* () {})());
  const [error] = await Array.fromAsync(responses);
  assert.equal(error.failed, true);
  assert.equal(error.headers.get('Nats-Service-Error-Code'), '7');
});

test('a deadline interrupts a stalled subscription flush before the stream ack', { timeout: 3000 }, async (t) => {
  const connection = await startNats(t);
  const opens = connection.subscribe('echo.say')[Symbol.asyncIterator]();
  const { responses } = exchange(connection, (async function* () {})());
  const client = responses.next();
  const { value: open } = await opens.next();
  const gate = Promise.withResolvers();
  t.after(() => gate.resolve());
  const flush = t.mock.method(connection, 'flush', () => gate.promise);
  const controller = new AbortController();
  const accepting = acceptServerStream({ connection }, open, 'echo.say', 'application/protobuf', controller);
  assert.equal(flush.mock.callCount(), 1);
  controller.abort(new ConnectError('stream deadline', Code.DeadlineExceeded));
  await assert.rejects(accepting, { code: Code.DeadlineExceeded });
  gate.resolve();
  flush.mock.restore();
  open.respond(undefined, { headers: fields({ 'Nats-Service-Error-Code': '4' }) });
  assert.equal((await client).value.failed, true);
});

for (const earlyAbort of [false, true]) {
  const timing = earlyAbort ? 'before disconnect notification' : 'on disconnect';
  test(`a reconnect delivers cancellation ${timing} to the original responder`, { timeout: 5000 }, async (t) => {
    const server = await startNats(t);
    let abort;
    const client = await connect({
      servers: server.getServer(),
      reconnectDelayHandler() {
        // NATS starts its dial loop before the async status iterator reports the disconnect.
        if (earlyAbort) abort?.abort(new ConnectError('stopped', Code.Canceled));
        return 10;
      },
    });
    abort = new AbortController();
    t.after(() => client.close());
    const opens = server.subscribe('echo.say')[Symbol.asyncIterator]();
    await server.flush();
    const { responses } = exchange(client, (async function* () {})(), { signal: abort.signal });
    const first = responses.next();
    const { value: open } = await opens.next();
    const controller = new AbortController();
    const canceled = Promise.withResolvers();
    controller.signal.addEventListener('abort', () => canceled.resolve(controller.signal.reason), { once: true });
    const stream = await acceptServerStream(
      { connection: server },
      open,
      'echo.say',
      'application/protobuf',
      controller,
    );
    t.after(() => stream.close());
    assert.equal((await stream.inputs().next()).done, true);
    open.respond(Uint8Array.of(1));
    assert.equal((await first).value.data[0], 1);
    const interrupted = assert.rejects(responses.next(), { code: earlyAbort ? Code.Canceled : Code.Unavailable });
    await client.reconnect();
    await interrupted;
    assert.equal((await canceled.promise).code, Code.Canceled);
  });
}

test('cancel before ack names the open on the method cancellation subject', { timeout: 5000 }, async (t) => {
  const connection = await startNats(t);
  const opens = connection.subscribe('echo.say')[Symbol.asyncIterator]();
  const cancels = connection.subscribe('echo.say._rpc.*')[Symbol.asyncIterator]();
  const abort = new AbortController();
  const { responses } = exchange(connection, (async function* () {})(), { signal: abort.signal });
  const stopped = assert.rejects(responses.next(), { code: Code.Canceled });
  const { value: open } = await opens.next();
  abort.abort();
  await stopped;
  const { value: cancel } = await cancels.next();
  assert.equal(cancel.subject, 'echo.say._rpc.cancel');
  assert.equal(readControl(cancel.headers, cancel.data), 'cancel');
  assert.equal(readCallId(cancel.headers), readCallId(open.headers));
  assert.ok(cancel.headers.get('Nats-Rpc-Token') === open.headers.get('Nats-Rpc-Token'));
});

function canceledSubjects(publish) {
  return publish.mock.calls
    .filter(({ arguments: args }) => args[2]?.headers.get('Nats-Rpc-Stream') === 'cancel')
    .map(({ arguments: args }) => {
      assert.equal(args[0], 'echo.say._rpc.cancel');
      return callRequestSubject('echo.say', readCallId(args[2].headers));
    });
}

async function retryAfterDisconnect(t, timeouts, elapsed, interruptRetry = false) {
  const connection = await startNats(t);
  connection.subscribe('echo.say');
  const disconnect = Promise.withResolvers();
  const reconnect = Promise.withResolvers();
  const replayed = Promise.withResolvers();
  t.mock.method(connection, 'status', async function* () {
    await disconnect.promise;
    yield { type: 'disconnect' };
    await reconnect.promise;
    yield { type: 'reconnect' };
    // A second disconnect may arrive before the broker confirms the first retry.
    if (!interruptRetry) await connection.flush();
    yield { type: 'disconnect' };
    yield { type: 'reconnect' };
    await connection.flush();
    yield { type: 'disconnect' };
    yield { type: 'reconnect' };
    replayed.resolve();
  });
  let now = performance.now();
  t.mock.method(performance, 'now', () => now);
  const publish = t.mock.method(connection, 'publish');

  const controller = new AbortController();
  const confirmed = exchange(connection, (async function* () {})(), { signal: controller.signal });
  const stopped = assert.rejects(confirmed.responses.next(), { code: Code.Canceled });
  controller.abort(new ConnectError('stopped', Code.Canceled));
  await stopped;
  await connection.flush();
  assert.deepEqual(canceledSubjects(publish), [confirmed.session.subject]);

  const calls = timeouts.map((timeout) => {
    const { session, responses } = exchange(connection, (async function* () {})(), { timeout });
    return { subject: session.subject, stopped: assert.rejects(responses.next(), { code: Code.Unavailable }) };
  });
  disconnect.resolve();
  await Promise.all(calls.map((call) => call.stopped));
  now += elapsed;
  reconnect.resolve();
  await replayed.promise;
  const subjects = calls.map((call) => call.subject);
  return canceledSubjects(publish)
    .slice(1)
    .map((subject) => subjects.indexOf(subject));
}

test('reconnect retries only unconfirmed cancels before their deadline', async (t) => {
  assert.deepEqual(await retryAfterDisconnect(t, ['100m', '5S'], 101), [1]);
});

test('a second disconnect before the retry is confirmed keeps the cancel pending', async (t) => {
  assert.deepEqual(await retryAfterDisconnect(t, ['5S'], 0, true), [0, 0]);
});

test('a stale flush cannot block confirmation of a new cancel after reconnect', { timeout: 5000 }, async (t) => {
  const server = await startNats(t);
  server.subscribe('echo.say');
  await server.flush();
  const connection = await connect({ servers: server.getServer(), reconnectDelayHandler: () => 10 });
  t.after(() => connection.close());
  const stale = Promise.withResolvers();
  t.after(() => stale.resolve());
  const flush = connection.flush.bind(connection);
  t.mock.method(connection, 'flush', () => stale.promise, { times: 1 });
  const publish = t.mock.method(connection, 'publish');

  async function cancel() {
    const controller = new AbortController();
    const { session, responses } = exchange(connection, (async function* () {})(), { signal: controller.signal });
    const stopped = assert.rejects(responses.next(), { code: Code.Canceled });
    controller.abort(new ConnectError('stopped', Code.Canceled));
    await stopped;
    return session.subject;
  }

  async function reconnect() {
    const status = connection.status();
    await connection.reconnect();
    for await (const event of status) {
      if (event.type === 'reconnect') break;
    }
    await flush();
  }

  const original = await cancel();
  await reconnect();
  const fresh = await cancel();
  await flush();
  await reconnect();
  assert.deepEqual(canceledSubjects(publish), [original, original, fresh]);
});

test('reconnect drops cancels older than 30 seconds even for long calls', async (t) => {
  assert.deepEqual(await retryAfterDisconnect(t, ['1H'], 30_001), []);
});

test('reconnect retains at most the latest 256 cancels per connection', async (t) => {
  const retried = await retryAfterDisconnect(t, Array(258).fill('5S'), 0);
  assert.deepEqual(
    retried,
    Array.from({ length: 256 }, (_, i) => i + 2),
  );
});
