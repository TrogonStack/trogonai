import assert from 'node:assert/strict';
import test from 'node:test';

import { ErrorInfoSchema } from '@buf/googleapis_googleapis.bufbuild_es/google/rpc/error_details_pb.js';
import { StatusSchema } from '@buf/googleapis_googleapis.bufbuild_es/google/rpc/status_pb.js';
import { create, createRegistry } from '@bufbuild/protobuf';
import { anyUnpack, EmptySchema, TimestampSchema } from '@bufbuild/protobuf/wkt';
import { Code, ConnectError } from '@connectrpc/connect';
import { headers } from '@nats-io/nats-core';
import {
  decode,
  encode,
  filterHeaders,
  fromNatsHeaders,
  readError,
  toNatsHeaders,
  writeError,
} from '@trogonstack/connect-nats';

const protobuf = 'application/protobuf';
const json = 'application/json';
const codeHeader = 'Nats-Service-Error-Code';
const messageHeader = 'Nats-Service-Error';

test('the same descriptor accepts empty binary protobuf and canonical protobuf JSON', () => {
  assert.deepEqual(encode(EmptySchema, create(EmptySchema), protobuf), new Uint8Array());
  assert.deepEqual(decode(EmptySchema, new Uint8Array(), protobuf), create(EmptySchema));
  const instant = create(TimestampSchema, { seconds: 1n });
  const data = encode(TimestampSchema, instant, json);
  assert.equal(new TextDecoder().decode(data), '"1970-01-01T00:00:01Z"');
  assert.deepEqual(decode(TimestampSchema, data, json), instant);
  assert.throws(() => decode(EmptySchema, Uint8Array.of(255), protobuf));
  assert.throws(() => decode(EmptySchema, Uint8Array.of(255), json));
});

test('application metadata is opt-in by exact name in both directions', () => {
  const names = ['authorization', 'x-user-id', 'x-token-count', 'content-language', 'grpc-status-label', 'connect-id'];
  const options = { allowedHeaders: names.map((name) => name.toUpperCase()) };
  const source = new Headers({ 'x-user-id-extra': 'unlisted' });
  const incoming = headers();
  incoming.set('X-User-Id-Extra', 'unlisted');
  for (const name of names) {
    source.set(name, 'example');
    incoming.append(name, 'example');
    incoming.append(name.toUpperCase(), 'second');
  }

  assert.deepEqual([...filterHeaders(source, {})], []);
  assert.equal(toNatsHeaders(source, {}).size(), 0);
  assert.deepEqual([...fromNatsHeaders(incoming, {})], []);
  const filtered = filterHeaders(source, options);
  const outgoing = toNatsHeaders(source, options);
  const received = fromNatsHeaders(incoming, options);
  for (const name of names) {
    assert.equal(filtered.get(name), 'example', name);
    assert.equal(outgoing.get(name), 'example', name);
    assert.equal(received.get(name), 'example, second', name);
  }
  assert.equal(filtered.has('x-user-id-extra'), false);
  assert.equal(outgoing.has('x-user-id-extra'), false);
  assert.equal(received.has('x-user-id-extra'), false);
});

test('transport headers stay reserved even when explicitly allowed', () => {
  const names = [
    'Content-Type',
    'Grpc-Status',
    'Grpc-Timeout',
    'Nats-Request-Info',
    codeHeader,
    messageHeader,
    'Trailer-X-Trace',
  ];
  const options = { allowedHeaders: names };
  const source = new Headers();
  const incoming = headers();
  for (const name of names) {
    source.set(name, 'ignored');
    incoming.set(name.toUpperCase(), 'ignored');
  }
  assert.deepEqual([...filterHeaders(source, options)], []);
  assert.equal(toNatsHeaders(source, options).size(), 0);
  assert.deepEqual([...fromNatsHeaders(incoming, options)], []);
});

test('allowed names still require printable values on every message', () => {
  const options = { allowedHeaders: ['X-Trace', 'x-trace'] };
  const incoming = headers();
  incoming.append('X-Trace', 'first');
  incoming.append('X-Trace', 'café');
  incoming.append('x-trace', 'last');
  assert.deepEqual([...fromNatsHeaders(incoming, options)], [['x-trace', 'first, last']]);

  const outgoing = new Headers({ 'x-trace': 'a\tb' });
  assert.deepEqual([...filterHeaders(outgoing, options)], []);
  assert.equal(toNatsHeaders(outgoing, options).size(), 0);
  outgoing.set('x-trace', 'next');
  assert.deepEqual([...toNatsHeaders(outgoing, options)], [['x-trace', ['next']]]);
});

for (const encoding of [protobuf, json]) {
  test(`a declared ${encoding} Status overrides the request encoding`, () => {
    const options = { registry: createRegistry(ErrorInfoSchema) };
    const detail = create(ErrorInfoSchema, { reason: 'EXPIRED' });
    const failure = new ConnectError('expired', Code.Unauthenticated, undefined, [
      { desc: ErrorInfoSchema, value: detail },
    ]);
    const { headers: reply, data } = writeError(failure, encoding, options);
    reply.delete(messageHeader);
    reply.delete('Content-Type');
    assert.deepEqual(readError(reply, data, encoding, options).findDetails(ErrorInfoSchema), [detail]);

    reply.set('cOnTeNt-TyPe', encoding);
    const parsed = readError(reply, data, encoding === json ? protobuf : json, options);
    assert.equal(parsed.code, Code.Unauthenticated);
    assert.equal(parsed.rawMessage, 'expired');
    assert.deepEqual(parsed.findDetails(ErrorInfoSchema), [detail]);
  });

  test(`only the header mirror flattens a multiline ${encoding} error`, () => {
    const message = ' denied\r\ngrpc-status: 0 ';
    const { headers: reply, data } = writeError(new ConnectError(message, Code.PermissionDenied), encoding, {});
    assert.equal(reply.get(messageHeader), 'denied grpc-status: 0');
    assert.equal(reply.has('grpc-status'), false);
    assert.equal(decode(StatusSchema, data, encoding).message, message);
    assert.equal(readError(reply, data, encoding, {}).rawMessage, message);

    reply.delete(messageHeader);
    assert.equal(readError(reply, data, encoding, {}).rawMessage, message);
    reply.set(messageHeader, 'denied  grpc-status: 0');
    assert.equal(readError(reply, data, encoding, {}).rawMessage, message);

    reply.set(messageHeader, 'denied grpc-status:  0');
    assert.equal(readError(reply, data, encoding, {}).rawMessage, 'denied grpc-status:  0');
    reply.set(messageHeader, 'access revoked');
    assert.equal(readError(reply, data, encoding, {}).rawMessage, 'access revoked');
  });

  test(`service error headers, Status and Connect details round-trip over ${encoding}`, () => {
    const options = { registry: createRegistry(ErrorInfoSchema), allowedHeaders: ['x-trace'] };
    const detail = create(ErrorInfoSchema, { reason: 'EXPIRED' });
    const failure = new ConnectError('denied', Code.PermissionDenied, { 'X-Trace': '123', cookie: 'ignored' }, [
      { desc: ErrorInfoSchema, value: detail },
    ]);
    const { headers: reply, data } = writeError(failure, encoding, options);
    assert.equal(reply.get('Content-Type'), encoding);
    assert.equal(reply.get(codeHeader), '7');
    assert.equal(reply.get(messageHeader), 'denied');
    assert.equal(reply.has('grpc-status'), false);
    const status = decode(StatusSchema, data, encoding, options.registry);
    assert.equal(status.code, 7);
    assert.equal(status.message, 'denied');
    assert.deepEqual(anyUnpack(status.details[0], ErrorInfoSchema), detail);

    reply.set(codeHeader, '16');
    reply.set(messageHeader, 'expired');
    reply.set('grpc-status', '0');
    const parsed = readError(reply, data, encoding, options);
    assert.equal(parsed.code, Code.Unauthenticated);
    assert.equal(parsed.rawMessage, 'expired');
    assert.deepEqual([...parsed.metadata], [['x-trace', '123']]);
    assert.deepEqual(parsed.findDetails(ErrorInfoSchema), [detail]);
    const forwarded = writeError(parsed, encoding, options);
    assert.deepEqual(readError(forwarded.headers, forwarded.data, encoding, options).findDetails(ErrorInfoSchema), [
      detail,
    ]);
  });
}

test('an unknown or repeated Status content type never falls back to the request encoding', () => {
  const { headers: reply, data } = writeError(new ConnectError('denied', Code.PermissionDenied), protobuf, {});
  reply.set('Content-Type', 'text/plain');
  assert.equal(readError(reply, data, protobuf, {}).code, Code.DataLoss);
  reply.set('Content-Type', protobuf);
  reply.append('content-type', protobuf);
  assert.equal(readError(reply, data, protobuf, {}).code, Code.DataLoss);
});

test('a service error depends on the code header, including when the Status is absent or corrupt', () => {
  const reply = headers();
  const body = encode(StatusSchema, create(StatusSchema, { code: 13, message: 'failure' }), protobuf);
  assert.equal(readError(undefined, body, protobuf, {}), undefined);
  reply.set('grpc-status', '0');
  reply.set(messageHeader, 'message');
  assert.equal(readError(reply, body, protobuf, {}), undefined);
  reply.set('nats-service-error-code', '5');
  reply.set('Content-Type', protobuf);
  const corrupt = readError(reply, Uint8Array.of(255), json, {});
  assert.equal(corrupt.code, Code.NotFound);
  assert.equal(corrupt.rawMessage, 'message');
  reply.delete(messageHeader);
  assert.equal(readError(reply, body, protobuf, {}).rawMessage, 'failure');
  reply.set(codeHeader, '5');
  assert.equal(readError(reply, body, protobuf, {}).code, Code.DataLoss);
  reply.delete('nats-service-error-code');
  for (const invalid of ['', '-1', '0', '17', '3.0', '01', '4x']) {
    reply.set(codeHeader, invalid);
    assert.equal(readError(reply, body, protobuf, {}).code, Code.DataLoss);
  }
});

test('a JSON peer without the detail schema still receives an explicit error', () => {
  const failure = new ConnectError('expired', Code.Unauthenticated, undefined, [
    { desc: ErrorInfoSchema, value: { reason: 'EXPIRED' } },
  ]);
  const { headers: reply, data } = writeError(failure, json, {});
  const parsed = readError(reply, data, json, {});
  assert.equal(parsed.code, Code.Unauthenticated);
  assert.equal(parsed.rawMessage, 'expired');
  assert.deepEqual(parsed.details, []);
});

test('binary forwarding preserves an unknown detail and its non-minimal varint without a registry', () => {
  const typeUrl = 'type.googleapis.com/example.Opaque';
  const value = Uint8Array.of(0x08, 0x81, 0x00);
  const status = create(StatusSchema, { code: Code.Internal, details: [{ typeUrl, value }] });
  const reply = headers();
  reply.set(codeHeader, String(status.code));
  const incoming = readError(reply, encode(StatusSchema, status, protobuf), protobuf, {});
  const forwarded = writeError(incoming, protobuf, {});
  assert.deepEqual(decode(StatusSchema, forwarded.data, protobuf).details, status.details);
});

test('forwarding raw error details requires their schema only for JSON', () => {
  const detail = create(ErrorInfoSchema, { reason: 'EXPIRED' });
  const failure = new ConnectError('expired', Code.Unauthenticated, undefined, [
    { desc: ErrorInfoSchema, value: detail },
  ]);
  const { headers: reply, data } = writeError(failure, json, {});
  const options = { registry: createRegistry(ErrorInfoSchema) };
  const incoming = readError(reply, data, json, options);
  assert.deepEqual(incoming.findDetails(ErrorInfoSchema), [detail]);

  const binary = writeError(incoming, protobuf, {});
  assert.deepEqual(readError(binary.headers, binary.data, protobuf, {}).findDetails(ErrorInfoSchema), [detail]);
  const forwarded = writeError(incoming, json, options);
  assert.deepEqual(readError(forwarded.headers, forwarded.data, json, options).findDetails(ErrorInfoSchema), [detail]);
  assert.throws(
    () => writeError(incoming, json, {}),
    (error) => error instanceof ConnectError && error.code === Code.Internal,
  );
});
