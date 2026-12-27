import assert from 'node:assert/strict';
import test from 'node:test';

import {
  ContentType,
  SubjectLayout,
} from '@buf/trogonstack_trogon-proto.bufbuild_es/trogon/nats/micro/v1alpha1/options_pb.js';
import { Code } from '@connectrpc/connect';
import { resolveSubject, selectEncoding, validateRoutes } from '@trogonstack/connect-nats';

import { echo, fixture } from './fixture.mjs';

const invalid = { code: Code.InvalidArgument };

test('an unannotated service uses its protobuf package as the default prefix', () => {
  const plain = fixture({ annotated: false });
  const services = [plain, fixture({ annotated: false, pkg: 'other.v2' })];
  validateRoutes(services);
  assert.throws(() => validateRoutes(services, { subjectPrefix: 'shared' }), invalid);
  assert.equal(resolveSubject(plain.method.say), 'example.echo.v1.EchoService.Say');
  assert.equal(resolveSubject(plain.method.say, { defaultLayout: 'package-method' }), 'example.echo.v1.Say');
  assert.throws(() => resolveSubject(plain.method.say, { subjectPrefix: '' }), invalid);
});

test('prefix-based routes use the service package unless a prefix is supplied', () => {
  for (const layouts of [[], [SubjectLayout.UNSPECIFIED], [SubjectLayout.PREFIX_SERVICE_METHOD]]) {
    const rpc = fixture({ layouts, subjects: [], pkg: 'other.v2' }).method.say;
    assert.equal(resolveSubject(rpc), 'other.v2.EchoService.Say');
    assert.equal(resolveSubject(rpc, { subjectPrefix: 'api.v1' }), 'api.v1.EchoService.Say');
  }
});

test('a service without a package needs a prefix or an explicit subject', () => {
  const rpc = fixture({ annotated: false, pkg: '' }).method.say;
  assert.throws(() => resolveSubject(rpc), invalid);
  assert.equal(resolveSubject(rpc, { subjectPrefix: 'api.v1' }), 'api.v1.EchoService.Say');
  assert.equal(resolveSubject(fixture({ layouts: [], pkg: '' }).method.say), 'echo.say');
  assert.throws(() => resolveSubject(fixture({ pkg: '' }).method.watch), invalid);
});

test('the grpc-nats-micro Echo prefix applies only to prefix-based routes', () => {
  const options = { subjectPrefix: 'echo.v1' };
  const derived = fixture({ layouts: [], subjects: [] });
  assert.equal(resolveSubject(derived.method.say, options), 'echo.v1.EchoService.Say');
  assert.equal(resolveSubject(echo.method.say), 'echo.say');
  assert.equal(resolveSubject(echo.method.watch), 'example.echo.v1.Watch');
  assert.equal(resolveSubject(echo.method.say, options), 'echo.say');
  assert.equal(resolveSubject(echo.method.watch, options), 'example.echo.v1.Watch');
});

test('refuses ambiguous, unknown, and nonliteral routes even without lint', () => {
  for (const layouts of [[99], [1, 2], [0, 0]]) {
    assert.throws(() => resolveSubject(fixture({ layouts }).method.say), invalid);
  }
  for (const subjects of [
    ['a.b', 'c.d'],
    [''],
    ['a'],
    ['a.b.'],
    ['a..b'],
    ['a.*'],
    ['a.>'],
    ['a.\0b'],
    ['a.\nb'],
    ['a. b'],
    ['a.' + 'é'.repeat(128)],
    ['a.'.repeat(16) + 'b'],
  ]) {
    assert.throws(() => resolveSubject(fixture({ subjects }).method.say), invalid);
  }
  assert.equal(resolveSubject(fixture({ subjects: ['s'] }).method.say, { subjectLimits: { minTokens: 1 } }), 's');
  assert.throws(() => validateRoutes([echo, fixture({ name: 'Other', subjects: ['other.say'] })]), invalid);
  assert.throws(() => validateRoutes([fixture({ subjects: ['example.echo.v1.Watch'] })]), invalid);
});

test('honors the service encoding restriction and the binary default', () => {
  const json = fixture({ contentType: ContentType.JSON });
  assert.equal(selectEncoding(json), 'application/json');
  assert.equal(selectEncoding(echo), 'application/protobuf');
  assert.equal(selectEncoding(echo, 'application/json'), 'application/json');
  assert.throws(() => selectEncoding(json, 'application/protobuf'), invalid);
  assert.throws(() => selectEncoding(fixture({ contentType: ContentType.PROTOBUF }), 'application/json'), invalid);
  assert.throws(() => selectEncoding(echo, 'text/plain'), invalid);
  assert.throws(() => selectEncoding(fixture({ contentType: 234 })), invalid);
});
