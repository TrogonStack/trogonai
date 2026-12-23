import assert from 'node:assert/strict';
import { createHash, randomBytes, randomUUID } from 'node:crypto';
import { test } from 'node:test';

import { create, fromBinary, toBinary } from '@bufbuild/protobuf';
import { anyPack, anyUnpack, timestampFromDate } from '@bufbuild/protobuf/wkt';
import { connect, headers, Match } from '@nats-io/transport-node';
import { createJiti } from 'jiti';

const api = await createJiti(import.meta.url).import('@trogonai/proto');

function required(name) {
  const value = process.env[name];
  assert.ok(value, `Missing ${name}`);
  return value;
}

function header(msg, name) {
  return msg.headers?.get(name, Match.IgnoreCase);
}

test('a scheduler client can retry a command, query the due time and identify the delivered occurrence', async (t) => {
  const kind = required('SCHEDULER_PRINCIPAL_KIND');
  const id = required('SCHEDULER_PRINCIPAL_ID');
  const prefix = `${required('SCHEDULER_PREFIX')}.${kind}.${id}`;
  const subject = required('SCHEDULER_TARGET');
  const owner = createHash('sha256').update(`${kind}:${id}`).digest('hex').slice(0, 16);
  const uuid = (owner + randomBytes(8).toString('hex')).replace(/^(.{8})(.{4})(.{4})(.{4})/, '$1-$2-$3-$4-');
  const scheduleId = `schedule_${uuid}`;
  const nc = await connect({ servers: required('NATS_URL'), reconnect: false });
  t.after(() => nc.close());

  async function rpc(method, schema, input, responseSchema) {
    const h = headers();
    h.set('Content-Type', 'application/protobuf');
    const reply = await nc.request(`${prefix}.${method}`, toBinary(schema, create(schema, input)), {
      headers: h,
      timeout: 3000,
    });
    assert.equal(header(reply, 'Content-Type'), 'application/protobuf');
    const code = header(reply, 'Nats-Service-Error-Code');
    if (code) {
      const status = fromBinary(api.StatusSchema, reply.data);
      assert.equal(String(status.code), code);
      assert.equal(header(reply, 'Nats-Service-Error'), status.message);
      throw status;
    }
    return fromBinary(responseSchema, reply.data);
  }

  const get = () =>
    rpc(
      'ScheduleQueryService.GetSchedule',
      api.GetScheduleRequestSchema,
      { scheduleId },
      api.GetScheduleResponseSchema,
    );
  await assert.rejects(get(), { $typeName: 'google.rpc.Status', code: 5 });

  const deliveries = nc.subscribe(subject, { max: 1, timeout: 15000 });
  await nc.flush();
  const due = new Date(Date.now() + 6000);
  const at = timestampFromDate(due);
  const command = create(api.CreateScheduleSchema, {
    scheduleId,
    status: { kind: { case: 'scheduled', value: {} } },
    schedule: { kind: { case: 'at', value: { at } }, catchupWindow: { seconds: 600n } },
    delivery: { kind: { case: 'natsMessage', value: { subject } } },
    message: {
      content: { contentType: 'application/json', data: new TextEncoder().encode(JSON.stringify({ scheduleId })) },
    },
  });
  const request = { commandId: randomUUID(), command: anyPack(api.CreateScheduleSchema, command) };
  const decide = () => rpc('DeciderService.Decide', api.DecideRequestSchema, request, api.DecideResponseSchema);
  const accepted = await decide();
  assert.ok(accepted.streamPosition > 0n);
  assert.equal(accepted.events.length, 1);
  assert.equal(anyUnpack(accepted.events[0].event, api.ScheduleCreatedSchema).scheduleId, scheduleId);
  assert.deepEqual(await decide(), accepted);

  await t.waitFor(async () => assert.deepEqual((await get()).schedule.nextOccurrenceAt, at), { timeout: 5000 });
  const list = await rpc(
    'ScheduleQueryService.ListSchedules',
    api.ListSchedulesRequestSchema,
    {},
    api.ListSchedulesResponseSchema,
  );
  assert.deepEqual(list.schedules.find((s) => s.scheduleId === scheduleId)?.nextOccurrenceAt, at);

  const { value: delivery } = await deliveries[Symbol.asyncIterator]().next();
  assert.equal(header(delivery, 'Trogon-Schedule-Id'), scheduleId);
  assert.equal(header(delivery, 'Trogon-Schedule-Occurrence-Sequence'), '1');
  assert.equal(Date.parse(header(delivery, 'Trogon-Schedule-Occurrence-At')), due.getTime());
  assert.deepEqual(delivery.json(), { scheduleId });
  await t.waitFor(
    async () => {
      const { schedule } = await get();
      assert.equal(schedule.completed, true);
      assert.equal(schedule.nextOccurrenceAt, undefined);
      assert.deepEqual(schedule.lastOccurrenceAt, at);
    },
    { timeout: 5000 },
  );
});
