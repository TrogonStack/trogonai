import {
  create,
  fromBinary,
  toBinary,
  type DescMessage,
  type MessageInitShape,
  type MessageShape,
} from '@bufbuild/protobuf';
import { anyPack } from '@bufbuild/protobuf/wkt';
import {
  CreateScheduleSchema,
  DecideRequestSchema,
  DecideResponseSchema,
  GetScheduleRequestSchema,
  GetScheduleResponseSchema,
  ListSchedulesRequestSchema,
  ListSchedulesResponseSchema,
  PauseScheduleSchema,
  RemoveScheduleSchema,
  ResumeScheduleSchema,
  type CreateSchedule,
  type GetScheduleResponse,
  type ScheduleProjection,
  type ScheduleSummary,
} from '@trogonai/proto';

import { parseBridgeError, protobufContentType, rpcCode, type BridgeError } from '@/lib/service-bridge';

import type { SchedulerService, SchedulesClient, SchedulesClients } from '../client';
import { SchedulerServiceError, toSchedulerError } from '../faults';
import { projectionFromCommand } from '../model';
import { parseSchedulerIdentity, schedulerBridgePath, type SchedulerIdentity } from './wire';

type Fetch = (input: string, init?: RequestInit) => Promise<Response>;

export interface HttpSchedulesOptions {
  /** Defaults to the page's `fetch`. */
  readonly fetch?: Fetch;
  /** Defaults to `/__console/scheduler`. */
  readonly basePath?: string;
  /** How long to wait for an accepted command to show in the read model. */
  readonly settleTimeoutMs?: number;
  readonly settleIntervalMs?: number;
}

const DEFAULT_SETTLE_TIMEOUT_MS = 5_000;
const DEFAULT_SETTLE_INTERVAL_MS = 250;

const sleep = (ms: number) => new Promise<void>((resolve) => setTimeout(resolve, ms));

/** What the bridge answered when it was not a reply. */
class BridgeRefusal extends Error {
  constructor(readonly failure: BridgeError) {
    super(failure.message);
  }
}

const unreachable = () =>
  new SchedulerServiceError('BRIDGE_UNAVAILABLE', 'The console dev server could not be reached.');

function malformed(): SchedulerServiceError {
  return new SchedulerServiceError('MALFORMED_REPLY', 'The scheduler sent a reply this console cannot read.');
}

/** The projection the screens show. A schedule without a definition comes from a scheduler that predates it. */
function projection(
  summary: ScheduleSummary | undefined,
  message?: GetScheduleResponse['message'],
): ScheduleProjection {
  if (!summary) throw malformed();
  if (!summary.schedule || !summary.delivery) {
    throw new SchedulerServiceError(
      'SCHEDULER_TOO_OLD',
      'This scheduler does not report when a schedule runs or where it delivers. Upgrade the scheduler to see your schedules here.',
    );
  }
  if (!summary.schedule.kind.case || !summary.delivery.kind.case) throw malformed();
  try {
    const row = projectionFromCommand(
      create(CreateScheduleSchema, {
        scheduleId: summary.scheduleId,
        status: { kind: { case: summary.enabled ? 'scheduled' : 'paused', value: {} } },
        schedule: summary.schedule,
        delivery: summary.delivery,
        message: message ?? { content: {} },
      }),
    );
    // Lists never carry the message, and an older scheduler does not carry it either.
    if (!message) row.message = undefined;
    row.completed = summary.completed;
    row.nextOccurrenceAt = summary.nextOccurrenceAt;
    row.lastOccurrenceAt = summary.lastOccurrenceAt;
    return row;
  } catch {
    throw malformed();
  }
}

/**
 * Schedules over the console's bridge. The bridge names the caller, so this
 * client never does. The scheduler has no projects: one person's schedules are
 * the same in all of them.
 */
export class HttpSchedulesClient implements SchedulesClient, SchedulerService {
  private readonly send: Fetch;
  private readonly base: string;
  private readonly settleTimeoutMs: number;
  private readonly settleIntervalMs: number;

  constructor(options: HttpSchedulesOptions = {}) {
    this.send = options.fetch ?? ((input, init) => fetch(input, init));
    this.base = options.basePath ?? schedulerBridgePath;
    this.settleTimeoutMs = options.settleTimeoutMs ?? DEFAULT_SETTLE_TIMEOUT_MS;
    this.settleIntervalMs = options.settleIntervalMs ?? DEFAULT_SETTLE_INTERVAL_MS;
  }

  private async exchange(route: string, init: RequestInit): Promise<Response> {
    let response: Response;
    try {
      response = await this.send(`${this.base}/${route}`, init);
    } catch {
      throw unreachable();
    }
    if (response.ok) return response;
    if (response.status === 413) {
      throw new SchedulerServiceError('MESSAGE_TOO_LARGE', 'The message is too large to schedule.');
    }
    const failure = parseBridgeError(await response.json().catch(() => undefined));
    if (failure) throw new BridgeRefusal(failure);
    throw new SchedulerServiceError(
      'BRIDGE_UNAVAILABLE',
      'The scheduler bridge did not answer as expected. Check the output of the console dev server.',
    );
  }

  private async post<O extends DescMessage>(route: string, body: Uint8Array, output: O): Promise<MessageShape<O>> {
    const response = await this.exchange(route, {
      method: 'POST',
      headers: { 'Content-Type': protobufContentType },
      body: body as BodyInit,
    });
    try {
      return fromBinary(output, new Uint8Array(await response.arrayBuffer()));
    } catch {
      throw malformed();
    }
  }

  private static surface(error: unknown): never {
    throw error instanceof BridgeRefusal ? toSchedulerError(error.failure) : error;
  }

  async whoAmI(): Promise<SchedulerIdentity> {
    const response = await this.exchange('identity', { headers: { Accept: 'application/json' } }).catch(
      HttpSchedulesClient.surface,
    );
    const identity = parseSchedulerIdentity(await response.json().catch(() => undefined));
    if (!identity) throw malformed();
    return identity;
  }

  private async lookup(scheduleId: string): Promise<GetScheduleResponse | undefined> {
    const request = toBinary(GetScheduleRequestSchema, create(GetScheduleRequestSchema, { scheduleId }));
    try {
      return await this.post('get', request, GetScheduleResponseSchema);
    } catch (error) {
      if (error instanceof BridgeRefusal && error.failure.code === rpcCode.notFound) return undefined;
      return HttpSchedulesClient.surface(error);
    }
  }

  async list(): Promise<readonly ScheduleProjection[]> {
    const request = toBinary(ListSchedulesRequestSchema, create(ListSchedulesRequestSchema));
    const reply = await this.post('list', request, ListSchedulesResponseSchema).catch(HttpSchedulesClient.surface);
    return reply.schedules.map((summary) => projection(summary));
  }

  async get(id: string): Promise<ScheduleProjection | undefined> {
    const reply = await this.lookup(id);
    return reply && projection(reply.schedule, reply.message);
  }

  /**
   * Sends one command. The scheduler recognizes a repeated command id, so a
   * command that timed out is sent once more, byte for byte.
   */
  private async decide<C extends DescMessage>(schema: C, command: MessageInitShape<C>): Promise<void> {
    const request = toBinary(
      DecideRequestSchema,
      create(DecideRequestSchema, {
        commandId: crypto.randomUUID(),
        command: anyPack(schema, create(schema, command)),
      }),
    );
    const attempt = () => this.post('decide', request, DecideResponseSchema);
    try {
      await attempt();
      return;
    } catch (error) {
      const timedOut = error instanceof BridgeRefusal && error.failure.code === rpcCode.deadlineExceeded;
      if (!timedOut) HttpSchedulesClient.surface(error);
    }
    try {
      await attempt();
    } catch (error) {
      const answered =
        error instanceof BridgeRefusal &&
        error.failure.code !== rpcCode.deadlineExceeded &&
        error.failure.code !== rpcCode.unavailable;
      if (answered) HttpSchedulesClient.surface(error);
      throw new SchedulerServiceError(
        'NOT_CONFIRMED',
        'The scheduler did not confirm the change in time. It may still have been accepted: check the schedule before you try again.',
      );
    }
  }

  /**
   * Waits a bounded time for the read model to show an accepted command. The
   * command stands either way, so running out of time or failing to look is
   * not an error.
   */
  private async settle(
    id: string,
    visible: (reply: GetScheduleResponse | undefined) => boolean,
  ): Promise<GetScheduleResponse | undefined> {
    const deadline = Date.now() + this.settleTimeoutMs;
    for (;;) {
      const remaining = deadline - Date.now();
      if (remaining <= 0) return undefined;
      const looked = await Promise.race([
        this.lookup(id).then(
          (reply) => ({ reply }),
          () => undefined,
        ),
        sleep(remaining).then(() => undefined),
      ]);
      if (looked && visible(looked.reply)) return looked.reply;
      await sleep(Math.min(this.settleIntervalMs, Math.max(0, deadline - Date.now())));
    }
  }

  async create(command: CreateSchedule): Promise<ScheduleProjection> {
    await this.decide(CreateScheduleSchema, command);
    const reply = await this.settle(command.scheduleId, (seen) => seen !== undefined);
    try {
      if (reply) return projection(reply.schedule, reply.message);
    } catch {
      // The schedule exists, so what was asked for stands in for an unreadable read.
    }
    return projectionFromCommand(command);
  }

  async pause(id: string): Promise<void> {
    await this.decide(PauseScheduleSchema, { scheduleId: id });
    await this.settle(id, (seen) => seen?.schedule?.enabled !== true);
  }

  async resume(id: string): Promise<void> {
    await this.decide(ResumeScheduleSchema, { scheduleId: id });
    await this.settle(id, (seen) => seen?.schedule?.enabled !== false);
  }

  async remove(id: string): Promise<void> {
    await this.decide(RemoveScheduleSchema, { scheduleId: id });
    await this.settle(id, (seen) => seen === undefined);
  }
}

export function createHttpSchedulesClients(options: HttpSchedulesOptions = {}): SchedulesClients {
  const client = new HttpSchedulesClient(options);
  return { forProject: () => client, service: client };
}
