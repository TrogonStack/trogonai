import assert from 'node:assert/strict';
import test from 'node:test';

import {
  ContentType,
  SubjectLayout,
} from '@buf/trogonstack_trogon-proto.bufbuild_es/trogon/nats/micro/v1alpha1/options_pb.js';
import { Code } from '@connectrpc/connect';
import { resolveSubject, resolveSubjects, selectEncoding, validateRoutes } from '@trogonstack/connect-nats';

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

test('overrides replace all derived routes and selection is independent of declaration order', () => {
  const layouts = [SubjectLayout.PREFIX_SERVICE_METHOD, SubjectLayout.PACKAGE_METHOD];
  const choices = ['echo.say', 'legacy.echo.say'];
  for (const subjects of [choices, choices.toReversed(), [...choices, choices[0]]]) {
    const descriptor = fixture({ layouts, subjects });
    validateRoutes([descriptor]);
    const { say, watch } = descriptor.method;
    assert.deepEqual(resolveSubjects(say), choices);
    assert.deepEqual(resolveSubjects(watch, { subjectPrefix: 'api' }), [
      'api.EchoService.Watch',
      'example.echo.v1.Watch',
    ]);
    assert.throws(() => resolveSubject(watch), invalid);
    assert.throws(() => resolveSubject(say), invalid);
    assert.equal(
      resolveSubject(say, {
        selectSubject(method, candidates) {
          assert.equal(method, say);
          assert.deepEqual(candidates, choices);
          assert.ok(Object.isFrozen(candidates));
          return 'legacy.echo.say';
        },
      }),
      'legacy.echo.say',
    );
    assert.throws(() => resolveSubject(say, { selectSubject: () => 'example.echo.v1.Say' }), invalid);
  }
});

test('equivalent layouts and duplicate literal subjects resolve once', () => {
  const descriptor = fixture({
    layouts: [SubjectLayout.UNSPECIFIED, SubjectLayout.PACKAGE_METHOD],
    subjects: ['echo.say', 'echo.say'],
  });
  assert.equal(resolveSubject(descriptor.method.say), 'echo.say');
  assert.equal(resolveSubject(descriptor.method.say, { selectSubject: () => undefined }), 'echo.say');
  assert.equal(resolveSubject(descriptor.method.watch, { defaultLayout: 'package-method' }), 'example.echo.v1.Watch');
  assert.throws(() => resolveSubject(descriptor.method.say, { selectSubject: () => 'other.say' }), invalid);
});

test('discovery orders non-ASCII subjects by UTF-8 bytes', () => {
  const subjects = ['echo.𐀀', 'echo.Ａ', 'echo.A'];
  assert.deepEqual(resolveSubjects(fixture({ subjects }).method.say), ['echo.A', 'echo.Ａ', 'echo.𐀀']);
});

test('stream controls cannot overlap any endpoint, regardless of declaration order', () => {
  const multi = fixture({ streamingInput: true, subjects: ['echo.say', 'legacy.echo.say'] });
  for (const child of ['cancel', 'abcd1234']) {
    const subject = `legacy.echo.say._rpc.${child}`;
    const conflicting = fixture({ pkg: 'other.v1', subjects: ['other.say', subject] });
    assert.throws(() => validateRoutes([multi, conflicting]), invalid);
    assert.throws(() => validateRoutes([conflicting, multi]), invalid);
    assert.throws(
      () => resolveSubjects(fixture({ streamingInput: true, subjects: ['legacy.echo.say', subject] }).method.say),
      invalid,
    );
  }
  const separate = fixture({ pkg: 'other.v1', subjects: ['other.say._rpc.cancel', 'echo.say._rpc.extra.detail'] });
  validateRoutes([multi, separate]);
  validateRoutes([
    echo,
    fixture({ pkg: 'another.v1', subjects: ['echo.say._rpc.cancel', 'example.echo.v1.Watch._rpc.cancel'] }),
  ]);
});

test('refuses unknown layouts, nonliteral candidates and collisions even without lint', () => {
  for (const layouts of [[99], [SubjectLayout.PACKAGE_METHOD, 99]]) {
    assert.throws(() => resolveSubject(fixture({ layouts }).method.say), invalid);
  }
  for (const subjects of [
    ['echo.say', 'a.*'],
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
    assert.throws(() => resolveSubjects(fixture({ subjects }).method.say), invalid);
  }
  assert.equal(resolveSubject(fixture({ subjects: ['s'] }).method.say, { subjectLimits: { minTokens: 1 } }), 's');
  assert.throws(() => validateRoutes([echo, fixture({ name: 'Other', subjects: ['other.say'] })]), invalid);
  assert.throws(() => validateRoutes([fixture({ subjects: ['example.echo.v1.Watch'] })]), invalid);
  assert.throws(() => validateRoutes([fixture({ subjects: ['echo.say', 'example.echo.v1.Watch'] })]), invalid);
  const other = fixture({ pkg: 'other.v1', subjects: ['other.say', 'echo.say'] });
  assert.throws(() => validateRoutes([echo, other]), invalid);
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
