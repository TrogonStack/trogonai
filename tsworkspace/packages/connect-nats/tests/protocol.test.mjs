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

function exchange(connection, input, maxPendingMessages = 1) {
  const options = { connection, maxPendingMessages };
  const request = headers();
  const session = streamRequests(options, 'echo.say', input, 'application/protobuf', request);
  const responses = replies(options, 'echo.say', new Uint8Array(), request, AbortSignal.timeout(3000), true, session);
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
  const { session, responses } = exchange(connection, input(), 2);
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

test('a reconnect cancels the abandoned call on its original responder', { timeout: 5000 }, async (t) => {
  const server = await startNats(t);
  const client = await connect({ servers: server.getServer(), reconnectTimeWait: 10 });
  t.after(() => client.close());
  const opens = server.subscribe('echo.say')[Symbol.asyncIterator]();
  await server.flush();
  const { responses } = exchange(client, (async function* () {})());
  const first = responses.next();
  const { value: open } = await opens.next();
  const controller = new AbortController();
  const canceled = Promise.withResolvers();
  controller.signal.addEventListener('abort', () => canceled.resolve(controller.signal.reason), { once: true });
  const stream = await acceptServerStream({ connection: server }, open, 'echo.say', 'application/protobuf', controller);
  t.after(() => stream.close());
  assert.equal((await stream.inputs().next()).done, true);
  open.respond(Uint8Array.of(1));
  assert.equal((await first).value.data[0], 1);
  const interrupted = assert.rejects(responses.next(), { code: Code.Unavailable });
  await client.reconnect();
  await interrupted;
  assert.equal((await canceled.promise).code, Code.Canceled);
});
