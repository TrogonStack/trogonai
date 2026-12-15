import assert from 'node:assert/strict';
import { test } from 'node:test';

import { create, fromBinary, toBinary } from '@bufbuild/protobuf';
import { anyPack, anyUnpack } from '@bufbuild/protobuf/wkt';
import { createJiti } from 'jiti';

const api = await createJiti(import.meta.url).import('@trogonai/proto');

function roundTrip(schema, value) {
  const message = create(schema, value);
  return fromBinary(schema, toBinary(schema, message));
}

test('scheduler clients can pack commands, decode replies and read service errors', () => {
  assert.equal(api.DecideRequestSchema?.typeName, 'trogonai.decider.v1.DecideRequest');
  assert.equal(api.DecideResponseSchema?.typeName, 'trogonai.decider.v1.DecideResponse');
  assert.equal(api.DecidedEventSchema?.typeName, 'trogonai.decider.v1.DecidedEvent');
  assert.equal(api.StatusSchema?.typeName, 'google.rpc.Status');

  const pause = create(api.PauseScheduleSchema, { scheduleId: 's' });
  const request = roundTrip(api.DecideRequestSchema, { command: anyPack(api.PauseScheduleSchema, pause) });
  assert.deepEqual(anyUnpack(request.command, api.PauseScheduleSchema), pause);

  const streamPosition = 2n ** 60n + 1n;
  const response = roundTrip(api.DecideResponseSchema, { streamPosition, events: [] });
  assert.equal(response.streamPosition, streamPosition);
  assert.equal(roundTrip(api.StatusSchema, { code: 5, message: 'missing' }).code, 5);
});

test('scheduler queries preserve an optional next occurrence and a completed schedule', () => {
  for (const name of [
    'GetScheduleRequest',
    'GetScheduleResponse',
    'ListSchedulesRequest',
    'ListSchedulesResponse',
    'ScheduleSummary',
  ]) {
    assert.equal(api[`${name}Schema`]?.typeName, `trogonai.scheduler.schedules.queries.v1.${name}`);
  }
  const schedule = { scheduleId: 's', enabled: true, completed: false, nextOccurrenceAt: { seconds: 42n } };
  const row = roundTrip(api.GetScheduleResponseSchema, { schedule }).schedule;
  assert.equal(row.nextOccurrenceAt.seconds, 42n);
  assert.equal(row.lastOccurrenceAt, undefined);
  const list = roundTrip(api.ListSchedulesResponseSchema, {
    schedules: [{ scheduleId: 's', enabled: false, completed: true, lastOccurrenceAt: row.nextOccurrenceAt }],
  });
  assert.equal(list.schedules[0].completed, true);
  assert.equal(list.schedules[0].nextOccurrenceAt, undefined);
  assert.deepEqual(list.schedules[0].lastOccurrenceAt, row.nextOccurrenceAt);
});
