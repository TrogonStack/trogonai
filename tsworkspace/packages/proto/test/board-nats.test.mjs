import assert from 'node:assert/strict';
import { test } from 'node:test';

import { getOption } from '@bufbuild/protobuf';
import { createJiti } from 'jiti';

const jiti = createJiti(import.meta.url);
const { board } = await jiti.import('@trogonai/proto');
const { http } = await jiti.import('../src/gen/google/api/annotations_pb.ts');
const natsMicro = await jiti.import('../src/gen/trogon/nats/micro/v1alpha1/options_pb.ts');
const { getBoard, tail } = board.BoardService.method;

test('Board declares package-method and service-qualified NATS subjects', () => {
  const { subjectLayouts } = getOption(board.BoardService, natsMicro.service);
  assert.deepEqual(
    new Set(subjectLayouts),
    new Set([natsMicro.SubjectLayout.PACKAGE_METHOD, natsMicro.SubjectLayout.PREFIX_SERVICE_METHOD]),
  );
});

test('only NarrowHandle overrides the service layouts to keep one credential route', () => {
  assert.equal(natsMicro.MethodOptionsSchema.field.endpointSubjects.fieldKind, 'list');
  const overrides = board.BoardService.methods
    .map((method) => [method.name, getOption(method, natsMicro.method).endpointSubjects])
    .filter(([, subjects]) => subjects.length > 0);
  assert.deepEqual(overrides, [['NarrowHandle', ['trogonai.board.v1alpha1.NarrowHandle']]]);
});

test('GetBoard keeps its unary RPC path and supports both NATS subjects', () => {
  assert.deepEqual(getOption(getBoard, http).pattern, { case: 'get', value: '/v1alpha1/boards/{board_id}' });
  assert.equal(`/${getBoard.parent.typeName}/${getBoard.name}`, '/trogonai.board.v1alpha1.BoardService/GetBoard');
  assert.equal(`${getBoard.parent.file.proto.package}.${getBoard.name}`, 'trogonai.board.v1alpha1.GetBoard');
  assert.equal(`${getBoard.parent.typeName}.${getBoard.name}`, 'trogonai.board.v1alpha1.BoardService.GetBoard');
  assert.equal(getBoard.methodKind, 'unary');
  assert.equal(getBoard.input, board.GetBoardRequestSchema);
  assert.equal(getBoard.output, board.BoardSchema);
});

test('Tail keeps its server-streaming RPC path and supports both NATS subjects', () => {
  const rule = getOption(tail, http);
  assert.deepEqual(rule.pattern, { case: 'post', value: '/v1alpha1/boards/{board_id}/events:tail' });
  assert.equal(rule.body, '*');
  assert.equal(`/${tail.parent.typeName}/${tail.name}`, '/trogonai.board.v1alpha1.BoardService/Tail');
  assert.equal(`${tail.parent.file.proto.package}.${tail.name}`, 'trogonai.board.v1alpha1.Tail');
  assert.equal(`${tail.parent.typeName}.${tail.name}`, 'trogonai.board.v1alpha1.BoardService.Tail');
  assert.equal(tail.methodKind, 'server_streaming');
  assert.equal(tail.input, board.TailRequestSchema);
  assert.equal(tail.output, board.EventSchema);
});
