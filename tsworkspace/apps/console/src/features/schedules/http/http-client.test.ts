import { create, fromBinary, toBinary, type DescMessage, type MessageInitShape } from '@bufbuild/protobuf';
import { anyUnpack, timestampFromDate } from '@bufbuild/protobuf/wkt';
import {
  CreateScheduleSchema,
  DecideRequestSchema,
  DecideResponseSchema,
  GetScheduleRequestSchema,
  GetScheduleResponseSchema,
  ListSchedulesResponseSchema,
  PauseScheduleSchema,
  RemoveScheduleSchema,
  ResumeScheduleSchema,
  ScheduleSummarySchema,
} from '@trogonai/proto';
import { describe, expect, it, onTestFinished } from 'vitest';

import { createFakeBackend } from '@/fake-backend';
import { mintProjectId } from '@/features/projects/domain/project-id';

import { selectSchedulesClients } from '.';
import { emptyScheduleDraft } from '../draft';
import { commandFromDraft } from '../model';
import { createHttpSchedulesClients, HttpSchedulesClient } from './http-client';

const id = 'sch_bc2ce38e-6a0c-5811-0000-000000000001';
const subject = 't3code.due.v1.person.alice.refresh';
const command = commandFromDraft({ ...emptyScheduleDraft(), scheduleId: id, subject });

interface Call {
  readonly route: string;
  readonly body: Uint8Array;
}

const reply = <S extends DescMessage>(schema: S, value: MessageInitShape<S>) =>
  new Response(toBinary(schema, create(schema, value)) as BodyInit);
const accepted = () => reply(DecideResponseSchema, { streamPosition: 1n });
const failure = (code: number, reason: string, message = 'no') =>
  Response.json({ error: { code, reason, message } }, { status: 500 });
const notFound = () => failure(5, 'SCHEDULE_NOT_FOUND');
const late = () => failure(4, 'SERVICE_TIMEOUT');

const summary = (overrides: MessageInitShape<typeof ScheduleSummarySchema> = {}) =>
  create(ScheduleSummarySchema, {
    scheduleId: id,
    enabled: true,
    completed: false,
    schedule: command.schedule,
    delivery: command.delivery,
    ...overrides,
  });
const found = (overrides: MessageInitShape<typeof ScheduleSummarySchema> = {}, message = command.message) =>
  reply(GetScheduleResponseSchema, { schedule: summary(overrides), message });

/** Each route answers from its queue; the last answer repeats. */
function harness(routes: Partial<Record<'identity' | 'decide' | 'get' | 'list', (() => Response)[]>>) {
  const calls: Call[] = [];
  const client = new HttpSchedulesClient({
    settleTimeoutMs: 60,
    settleIntervalMs: 5,
    fetch: async (url, init) => {
      const route = url.replace('/__console/scheduler/', '') as keyof typeof routes;
      calls.push({ route, body: new Uint8Array((init?.body as Uint8Array | undefined) ?? []) });
      const answers = routes[route];
      if (!answers) throw new Error(`Unexpected ${route}`);
      const nth = calls.filter((call) => call.route === route).length - 1;
      return answers[Math.min(nth, answers.length - 1)]!();
    },
  });
  const sent = (route: string) => calls.filter((call) => call.route === route);
  return { client, calls, sent };
}

describe('reading', () => {
  it('maps a schedule with its message', async () => {
    const next = timestampFromDate(new Date('2027-01-15T09:00:00Z'));
    const { client, sent } = harness({ get: [() => found({ nextOccurrenceAt: next })] });
    const row = await client.get(id);
    expect(row).toMatchObject({ scheduleId: id, completed: false, status: { kind: { case: 'scheduled' } } });
    expect(row?.nextOccurrenceAt).toEqual(next);
    expect(row?.lastOccurrenceAt).toBeUndefined();
    expect(row?.schedule?.kind).toMatchObject({ case: 'every', value: { every: { seconds: 300n } } });
    expect(row?.delivery?.kind.value?.subject).toBe(subject);
    expect(new TextDecoder().decode(row?.message?.content?.data)).toBe('{}');
    expect(fromBinary(GetScheduleRequestSchema, sent('get')[0]!.body).scheduleId).toBe(id);
  });

  it('keeps nanoseconds, the interval start and the catch-up window', async () => {
    const startsAt = { seconds: 1_800_000_000n, nanos: 123_456_789 };
    const { client } = harness({
      get: [
        () =>
          found({
            schedule: {
              kind: { case: 'every', value: { every: { seconds: 60n, nanos: 5 }, startsAt } },
              catchupWindow: { seconds: 600n },
            },
            lastOccurrenceAt: startsAt,
          }),
      ],
    });
    const row = await client.get(id);
    expect(row?.schedule).toMatchObject({
      kind: { value: { every: { seconds: 60n, nanos: 5 }, startsAt } },
      catchupWindow: { seconds: 600n },
    });
    expect(row?.lastOccurrenceAt).toMatchObject(startsAt);
  });

  it('lists paused and completed schedules without a message', async () => {
    const { client } = harness({
      list: [
        () =>
          reply(ListSchedulesResponseSchema, {
            schedules: [summary({ enabled: false }), summary({ completed: true })],
          }),
      ],
    });
    const rows = await client.list();
    expect(rows.map((row) => row.status?.kind.case)).toEqual(['paused', 'scheduled']);
    expect(rows.map((row) => row.completed)).toEqual([false, true]);
    expect(rows[0]?.message).toBeUndefined();
  });

  it('answers undefined for a schedule that does not exist', async () => {
    expect(await harness({ get: [notFound] }).client.get(id)).toBeUndefined();
  });

  it('explains a scheduler that does not report definitions', async () => {
    const bare = { schedule: undefined, delivery: undefined };
    const { client } = harness({
      get: [() => reply(GetScheduleResponseSchema, { schedule: summary(bare) })],
      list: [() => reply(ListSchedulesResponseSchema, { schedules: [summary(bare)] })],
    });
    await expect(client.get(id)).rejects.toMatchObject({ reason: 'SCHEDULER_TOO_OLD' });
    await expect(client.list()).rejects.toMatchObject({ reason: 'SCHEDULER_TOO_OLD' });
  });

  it('rejects a reply it cannot read', async () => {
    const { client } = harness({
      list: [() => new Response(new Uint8Array([0xff]))],
      identity: [() => Response.json({ principalId: 'alice' })],
    });
    await expect(client.list()).rejects.toMatchObject({ reason: 'MALFORMED_REPLY' });
    await expect(client.whoAmI()).rejects.toMatchObject({ reason: 'MALFORMED_REPLY' });
  });
});

describe('commands', () => {
  const sentCommand = (call: Call | undefined) => fromBinary(DecideRequestSchema, call!.body);

  it('creates with a command id and answers once the read model shows the schedule', async () => {
    const { client, sent } = harness({ decide: [accepted], get: [notFound, notFound, () => found()] });
    const row = await client.create(command);
    expect(row.scheduleId).toBe(id);
    expect(sent('get')).toHaveLength(3);
    const request = sentCommand(sent('decide')[0]);
    expect(request.commandId).toMatch(/^[0-9a-f-]{36}$/);
    expect(anyUnpack(request.command!, CreateScheduleSchema)).toEqual(command);
  });

  it('answers from the command when an accepted schedule does not show in time or cannot be read', async () => {
    for (const get of [notFound, () => failure(14, 'STORAGE_UNAVAILABLE'), () => found({ schedule: undefined })]) {
      const row = await harness({ decide: [accepted], get: [get] }).client.create(command);
      expect(row).toMatchObject({ scheduleId: id, status: { kind: { case: 'scheduled' } } });
      expect(row.delivery?.kind.value?.subject).toBe(subject);
    }
  });

  it('bounds the wait even when a look never answers', async () => {
    const client = new HttpSchedulesClient({
      settleTimeoutMs: 30,
      fetch: (url) => (url.endsWith('decide') ? Promise.resolve(accepted()) : new Promise<Response>(() => undefined)),
    });
    await expect(client.pause(id)).resolves.toBeUndefined();
  });

  it.each([
    ['pause', PauseScheduleSchema, () => found(), () => found({ enabled: false })],
    ['resume', ResumeScheduleSchema, () => found({ enabled: false }), () => found()],
    ['remove', RemoveScheduleSchema, () => found(), notFound],
  ] as const)('%s waits until the change is visible', async (action, schema, before, after) => {
    const { client, sent } = harness({ decide: [accepted], get: [before, before, after] });
    await client[action](id);
    expect(sent('get')).toHaveLength(3);
    expect(anyUnpack(sentCommand(sent('decide')[0]).command!, schema)).toMatchObject({ scheduleId: id });
  });

  it('repeats a timed out command once, byte for byte', async () => {
    const { client, sent } = harness({ decide: [late, accepted], get: [() => found({ enabled: false })] });
    await client.pause(id);
    const [first, second, ...more] = sent('decide');
    expect(more).toHaveLength(0);
    expect(Array.from(second!.body)).toEqual(Array.from(first!.body));
  });

  it('gives each command its own id', async () => {
    const { client, sent } = harness({ decide: [accepted], get: [() => found({ enabled: false })] });
    await client.pause(id);
    await client.pause(id);
    const ids = sent('decide').map((call) => sentCommand(call).commandId);
    expect(new Set(ids).size).toBe(2);
  });

  it('says the outcome is unknown when the repeat gets no answer either', async () => {
    for (const second of [late, () => failure(14, 'SERVICE_UNAVAILABLE')]) {
      const { client, sent } = harness({ decide: [late, second] });
      await expect(client.pause(id)).rejects.toMatchObject({ reason: 'NOT_CONFIRMED' });
      expect(sent('decide')).toHaveLength(2);
      expect(sent('get')).toHaveLength(0);
    }
  });

  it('does not repeat a refusal and explains it', async () => {
    const { client, sent } = harness({ decide: [() => failure(9, 'SCHEDULE_ALREADY_PAUSED')] });
    await expect(client.pause(id)).rejects.toMatchObject({
      reason: 'SCHEDULE_ALREADY_PAUSED',
      message: 'The schedule is already paused.',
    });
    expect(sent('decide')).toHaveLength(1);
  });

  it('keeps what the scheduler said about a definition it refused', async () => {
    const { client } = harness({
      decide: [() => failure(3, 'COMMAND_REQUEST_MALFORMED', 'cron expression is invalid')],
    });
    await expect(client.create(command)).rejects.toThrow('cron expression is invalid');
  });
});

describe('reaching the bridge', () => {
  it('tells an unreachable, a misbehaving and an unconfigured bridge apart', async () => {
    const offline = new HttpSchedulesClient({
      fetch: async () => {
        throw new TypeError('Failed to fetch');
      },
    });
    await expect(offline.list()).rejects.toThrow('The Console server could not be reached.');
    const html = harness({ list: [() => new Response('<html>', { status: 500 })] }).client;
    await expect(html.list()).rejects.toMatchObject({ reason: 'BRIDGE_UNAVAILABLE' });
    const off = harness({
      list: [() => failure(14, 'SERVICE_UNAVAILABLE', 'The scheduler is not configured.')],
    }).client;
    await expect(off.list()).rejects.toThrow('The scheduler is not configured.');
    const large = harness({ decide: [() => new Response(null, { status: 413 })] }).client;
    await expect(large.create(command)).rejects.toMatchObject({ reason: 'MESSAGE_TOO_LARGE' });
  });
});

describe('selectSchedulesClients', () => {
  it('uses the service only when asked and keeps the demo otherwise', () => {
    const fake = createFakeBackend({ latencyMs: 0 }).schedules;
    expect(selectSchedulesClients(undefined, fake)).toBe(fake);
    expect(selectSchedulesClients('demo', fake)).toBe(fake);
    expect(selectSchedulesClients('service', fake).service).toBeInstanceOf(HttpSchedulesClient);
  });

  it('follows the page when its server hosts the scheduler, whatever the build says', () => {
    const fake = createFakeBackend({ latencyMs: 0 }).schedules;
    const marker = document.createElement('meta');
    marker.name = 'trogonai-scheduler';
    marker.content = 'service';
    document.head.append(marker);
    onTestFinished(() => marker.remove());
    expect(selectSchedulesClients(undefined, fake).service).toBeInstanceOf(HttpSchedulesClient);
    marker.content = 'other';
    expect(selectSchedulesClients(undefined, fake)).toBe(fake);
  });

  it('serves every project the same schedules', () => {
    const clients = createHttpSchedulesClients();
    expect(clients.forProject(mintProjectId('proj-a'))).toBe(clients.forProject(mintProjectId('proj-b')));
  });
});
