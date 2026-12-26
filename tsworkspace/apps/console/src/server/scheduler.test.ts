import { createServer, type Server } from 'node:http';
import type { AddressInfo } from 'node:net';

import { create, fromBinary, toBinary, type DescMessage, type MessageInitShape } from '@bufbuild/protobuf';
import { anyPack, anyUnpack } from '@bufbuild/protobuf/wkt';
import {
  CreateScheduleSchema,
  DecideRequestSchema,
  DecideResponseSchema,
  ErrorInfoSchema,
  GetScheduleRequestSchema,
  GetScheduleResponseSchema,
  ListSchedulesRequestSchema,
  ListSchedulesResponseSchema,
  PauseScheduleSchema,
  RemoveScheduleSchema,
  ResumeScheduleSchema,
  StatusSchema,
} from '@trogonai/proto';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { emptyScheduleDraft } from '@/features/schedules/draft';
import { commandFromDraft } from '@/features/schedules/model';
import { ownedScheduleId } from '@/features/schedules/schedule-id';

import { scheduleOwnerPrefix, schedulerBridge, schedulerConfigFromEnv } from './scheduler';
import {
  subjectPrincipalToken,
  type ServiceBridgeConfig,
  type ServiceReply,
  type ServiceRequest,
  type SessionLookup,
} from './service-bridge';

const config: ServiceBridgeConfig = { natsUrl: 'nats://127.0.0.1:4222', principalOverride: 'alice', timeoutMs: 1000 };
const id = ownedScheduleId(scheduleOwnerPrefix('person:alice'));

const servers: Server[] = [];
afterEach(() => {
  for (const server of servers.splice(0)) server.close();
});

async function serve(service: ServiceRequest, cfg: ServiceBridgeConfig | undefined = config, lookup?: SessionLookup) {
  const bridge = schedulerBridge(cfg, service, lookup);
  return listen(bridge);
}

async function listen(bridge: ReturnType<typeof schedulerBridge>) {
  const server = createServer((req, res) => bridge.middleware(req, res, () => res.writeHead(404).end()));
  servers.push(server);
  await new Promise<void>((resolve) => server.listen(0, '127.0.0.1', resolve));
  return `http://127.0.0.1:${(server.address() as AddressInfo).port}/__console/scheduler`;
}

const encode = <S extends DescMessage>(schema: S, value: MessageInitShape<S>) =>
  toBinary(schema, create(schema, value));

const decideBody = <S extends DescMessage>(schema: S, value: MessageInitShape<S>) =>
  encode(DecideRequestSchema, {
    commandId: '2b1f0f3e-5d0c-4a53-8f0a-3f6f0d6f4f11',
    command: anyPack(schema, create(schema, value)),
  });

const post = (base: string, route: string, body: Uint8Array, contentType = 'application/protobuf') =>
  fetch(`${base}/${route}`, { method: 'POST', headers: { 'Content-Type': contentType }, body: body as BodyInit });

const accepted: ServiceRequest = async () => ({ data: encode(DecideResponseSchema, { streamPosition: 7n }) });

const refusal = (code: number, reason: string): ServiceReply => ({
  errorCode: String(code),
  data: encode(StatusSchema, {
    code,
    message: 'refused',
    details: [anyPack(ErrorInfoSchema, create(ErrorInfoSchema, { reason, domain: 'scheduler.schedules' }))],
  }),
});

describe('schedule ownership', () => {
  it('derives the same ids as ScheduleOwner in Rust', () => {
    // The vector pinned by trogon-scheduler/src/schedule_owner/tests.rs.
    const office = scheduleOwnerPrefix('service:office');
    expect(ownedScheduleId(office, new Uint8Array([0, 0, 0, 0, 0, 0, 0, 42]))).toBe(
      'sch_c64426e3-d61c-3925-0000-00000000002a',
    );
    expect(scheduleOwnerPrefix('person:alice')).toBe('bc2ce38e6a0c5811');
  });
});

describe('configuration', () => {
  const env = { TROGONAI_SCHEDULER_NATS_URL: 'nats://x' };

  it('is absent without a NATS url and demands one source for the person', () => {
    expect(schedulerConfigFromEnv({})).toBeUndefined();
    expect(() => schedulerConfigFromEnv(env)).toThrow(/TROGONAI_SCHEDULER_SESSION_URL must name/);
    expect(() =>
      schedulerConfigFromEnv({
        ...env,
        TROGONAI_SCHEDULER_PRINCIPAL_ID: 'alice',
        TROGONAI_SCHEDULER_SESSION_URL: 'https://console.example',
      }),
    ).toThrow(/cannot be combined/);
  });

  it('reads every setting', () => {
    expect(
      schedulerConfigFromEnv({
        ...env,
        TROGONAI_SCHEDULER_SESSION_URL: 'https://console.example/',
        TROGONAI_SCHEDULER_NATS_CREDS: '/run/console.creds',
        TROGONAI_SCHEDULER_TIMEOUT_MS: '2500',
      }),
    ).toEqual({
      natsUrl: 'nats://x',
      sessionUrl: 'https://console.example',
      natsCredsFile: '/run/console.creds',
      timeoutMs: 2500,
    });
    expect(() =>
      schedulerConfigFromEnv({
        ...env,
        TROGONAI_SCHEDULER_PRINCIPAL_ID: 'alice',
        TROGONAI_SCHEDULER_TIMEOUT_MS: '0',
      }),
    ).toThrow(/TROGONAI_SCHEDULER_TIMEOUT_MS/);
  });
});

describe('identity', () => {
  it('names the person and the two prefixes they may use, and nothing else', async () => {
    const response = await fetch(`${await serve(accepted)}/identity`);
    expect(await response.json()).toEqual({
      principalId: 'alice',
      source: 'local-override',
      scheduleIdPrefix: 'bc2ce38e6a0c5811',
      deliveryPrefix: 't3code.due.v1.person.alice.',
    });
  });

  it('derives both prefixes from the subject token, not from the display id', async () => {
    const token = subjectPrincipalToken('alice@example.com');
    const base = await serve(
      accepted,
      { natsUrl: 'nats://x', sessionUrl: 'https://console.example', timeoutMs: 1000 },
      async () => ({ principalId: 'alice@example.com', subject: token, source: 'session' }),
    );
    expect(token).toMatch(/^~/);
    expect(await (await fetch(`${base}/identity`)).json()).toEqual({
      principalId: 'alice@example.com',
      source: 'session',
      scheduleIdPrefix: scheduleOwnerPrefix(`person:${token}`),
      deliveryPrefix: `t3code.due.v1.person.${token}.`,
    });
  });

  it('is refused for another site', async () => {
    const response = await fetch(`${await serve(accepted)}/identity`, { headers: { Origin: 'https://evil.example' } });
    expect(response.status).toBe(403);
  });
});

describe('relaying', () => {
  it('sends each method to the subject of the resolved person', async () => {
    const subjects: string[] = [];
    const base = await serve(async (subject) => {
      subjects.push(subject);
      return {
        data: subject.endsWith('Decide') ? encode(DecideResponseSchema, { streamPosition: 1n }) : new Uint8Array(),
      };
    });
    await post(base, 'decide', decideBody(PauseScheduleSchema, { scheduleId: id }));
    await post(base, 'list', encode(ListSchedulesRequestSchema, {}));
    await post(base, 'get', encode(GetScheduleRequestSchema, { scheduleId: id }));
    expect(subjects).toEqual([
      't3code.scheduler.v1.person.alice.DeciderService.Decide',
      't3code.scheduler.v1.person.alice.ScheduleQueryService.ListSchedules',
      't3code.scheduler.v1.person.alice.ScheduleQueryService.GetSchedule',
    ]);
  });

  it('relays the four schedule commands with their id and bytes intact', async () => {
    const seen: Uint8Array[] = [];
    const base = await serve(async (_subject, payload, timeout) => {
      seen.push(payload);
      return accepted('', payload, timeout);
    });
    const definition = commandFromDraft({
      ...emptyScheduleDraft(),
      scheduleId: id,
      subject: 't3code.due.v1.person.alice.a',
    });
    const bodies = [
      decideBody(CreateScheduleSchema, definition),
      decideBody(PauseScheduleSchema, { scheduleId: id }),
      decideBody(ResumeScheduleSchema, { scheduleId: id }),
      decideBody(RemoveScheduleSchema, { scheduleId: id }),
    ];
    for (const body of bodies) {
      const response = await post(base, 'decide', body);
      expect(response.status).toBe(200);
      expect(fromBinary(DecideResponseSchema, new Uint8Array(await response.arrayBuffer())).streamPosition).toBe(7n);
    }
    expect(seen.map((payload) => Array.from(payload))).toEqual(bodies.map((body) => Array.from(body)));
    const create = fromBinary(DecideRequestSchema, seen[0]!);
    expect(anyUnpack(create.command!, CreateScheduleSchema)?.scheduleId).toBe(id);
  });

  it('refuses any other command, a missing one and an unreadable one before NATS', async () => {
    let reached = 0;
    const base = await serve(async (...call) => {
      reached += 1;
      return accepted(...call);
    });
    const refused = [
      [decideBody(GetScheduleRequestSchema, { scheduleId: id }), 'COMMAND_NOT_ALLOWED'],
      [
        encode(DecideRequestSchema, {
          command: { typeUrl: 'evil/trogonai.scheduler.schedules.v1.PauseSchedule' } as never,
        }),
        'COMMAND_NOT_ALLOWED',
      ],
      [
        encode(DecideRequestSchema, {
          command: {
            typeUrl: 'type.googleapis.com/trogonai.scheduler.schedules.v1.PauseSchedule',
            value: new Uint8Array([0xff]),
          } as never,
        }),
        'COMMAND_INVALID',
      ],
      [new Uint8Array(), 'COMMAND_NOT_ALLOWED'],
    ] as const;
    for (const [body, reason] of refused) {
      const response = await post(base, 'decide', body);
      expect(response.status).toBe(400);
      expect(await response.json()).toMatchObject({ error: { reason } });
    }
    expect(reached).toBe(0);
  });

  it('returns query replies the scheduler sent', async () => {
    const base = await serve(async (subject) => ({
      data: subject.endsWith('ListSchedules')
        ? encode(ListSchedulesResponseSchema, { schedules: [{ scheduleId: id, enabled: true, completed: false }] })
        : encode(GetScheduleResponseSchema, { schedule: { scheduleId: id, enabled: false, completed: false } }),
    }));
    const list = await post(base, 'list', encode(ListSchedulesRequestSchema, {}));
    expect(
      fromBinary(ListSchedulesResponseSchema, new Uint8Array(await list.arrayBuffer())).schedules[0],
    ).toMatchObject({ scheduleId: id, enabled: true });
    const get = await post(base, 'get', encode(GetScheduleRequestSchema, { scheduleId: id }));
    expect(fromBinary(GetScheduleResponseSchema, new Uint8Array(await get.arrayBuffer())).schedule).toMatchObject({
      scheduleId: id,
      enabled: false,
    });
  });

  it('refuses an oversized body without asking the scheduler', async () => {
    let reached = 0;
    const base = await serve(async (...call) => {
      reached += 1;
      return accepted(...call);
    });
    expect((await post(base, 'decide', new Uint8Array(8 * 1024 * 1024))).status).toBe(413);
    expect(reached).toBe(0);
  });

  it('refuses a wrong content type, method and path', async () => {
    const base = await serve(accepted);
    const body = encode(ListSchedulesRequestSchema, {});
    expect((await post(base, 'list', body, 'application/json')).status).toBe(415);
    expect((await fetch(`${base}/decide`)).status).toBe(405);
    expect((await post(base, 'toString', body)).status).toBe(404);
  });
});

describe('failures', () => {
  const listBody = encode(ListSchedulesRequestSchema, {});

  it.each([
    [9, 'SCHEDULE_ALREADY_PAUSED', 409],
    [5, 'SCHEDULE_NOT_FOUND', 404],
    [7, 'PRINCIPAL_UNAUTHORIZED', 403],
    [8, 'SCHEDULE_REPLY_TOO_LARGE', 429],
    [3, 'COMMAND_REQUEST_MALFORMED', 400],
    [14, 'STORAGE_UNAVAILABLE', 503],
  ])('maps scheduler code %i %s to HTTP %i', async (code, reason, status) => {
    const response = await post(await serve(async () => refusal(code, reason)), 'list', listBody);
    expect(response.status).toBe(status);
    expect(await response.json()).toEqual({ error: { code, reason, message: 'refused' } });
  });

  it('tells signed out, unconfigured, unreachable and late apart', async () => {
    const session = { natsUrl: 'nats://x', sessionUrl: 'https://console.example', timeoutMs: 1000 };
    let reached = 0;
    const signedOut = await serve(
      async (...call) => {
        reached += 1;
        return accepted(...call);
      },
      session,
      async () => undefined,
    );
    const answer = async (base: string) => {
      const response = await post(base, 'list', listBody);
      return { status: response.status, ...((await response.json()) as object) };
    };
    expect(await answer(signedOut)).toMatchObject({ status: 401, error: { reason: 'SIGNED_OUT' } });
    expect(reached).toBe(0);
    expect(await answer(await listen(schedulerBridge(undefined)))).toMatchObject({
      status: 503,
      error: { message: expect.stringContaining('not configured') },
    });
    const down = await serve(async () => {
      throw new Error('connection refused to nats://secret-host');
    });
    const unreachable = await answer(down);
    expect(unreachable).toMatchObject({ status: 503, error: { message: 'The scheduler could not be reached.' } });
    expect(JSON.stringify(unreachable)).not.toContain('secret-host');
    const late = await serve(async () => {
      throw Object.assign(new Error('t'), { name: 'TimeoutError' });
    });
    expect(await answer(late)).toMatchObject({ status: 504, error: { reason: 'SERVICE_TIMEOUT' } });
  });

  it('logs nothing, whatever the outcome', async () => {
    const spies = (['log', 'info', 'warn', 'error', 'debug'] as const).map((level) =>
      vi.spyOn(console, level).mockImplementation(() => undefined),
    );
    await post(await serve(accepted), 'decide', decideBody(PauseScheduleSchema, { scheduleId: id }));
    await post(await serve(async () => refusal(7, 'PRINCIPAL_UNAUTHORIZED')), 'list', listBody);
    for (const spy of spies) {
      expect(spy).not.toHaveBeenCalled();
      spy.mockRestore();
    }
  });
});
