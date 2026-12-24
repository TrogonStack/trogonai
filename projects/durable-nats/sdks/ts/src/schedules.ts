/**
 * Schedule namespace: create, get, and delete durable schedules.
 *
 * A schedule creates a durable promise on a cron expression. The server fires
 * execute messages for each scheduled invocation.
 */

import type { Network } from "./network.js";
import { defaultCodec, isProtectedCodec, type Codec } from "./codec.js";
import { UnsupportedEnvelope } from "./errors.js";
import type {
  Schedule,
  ScheduleCreateData,
  RequestEnvelope,
  Value,
  Tags,
} from "./wire.js";

export interface ScheduleCreateOptions {
  /** Unique schedule ID. */
  id: string;
  /** Cron expression (5 fields: min hour dom mon dow). */
  cron: string;
  /**
   * Promise ID template. Supports `{{.id}}` and `{{.timestamp}}` placeholders.
   * Defaults to `<id>/{{.timestamp}}`.
   */
  promiseId?: string;
  /** Timeout (ms from epoch) for each fired promise. */
  promiseTimeout: number;
  /** Encoded param to attach to each fired promise. */
  promiseParam?: Value;
  /** Tags to attach to each fired promise. */
  promiseTags?: Tags;
}

export class ScheduleNamespace {
  private readonly network: Network;
  private readonly codec: Codec;

  constructor(network: Network, codec: Codec = defaultCodec) {
    this.network = network;
    this.codec = codec;
  }

  /** Create a durable schedule (idempotent). */
  async create(opts: ScheduleCreateOptions): Promise<Schedule> {
    if (isProtectedCodec(this.codec)) {
      throw new UnsupportedEnvelope({
        reason: "schedule_binding_unsupported",
        origin: this.codec.origin,
        field: "param",
      });
    }
    this.codec.validateTags?.(opts.promiseTags);
    const data: ScheduleCreateData = {
      id: opts.id,
      cron: opts.cron,
      promiseId: opts.promiseId ?? `${opts.id}/{{.timestamp}}`,
      promiseTimeout: opts.promiseTimeout,
      ...(opts.promiseParam !== undefined ? { promiseParam: opts.promiseParam } : {}),
      ...(opts.promiseTags !== undefined ? { promiseTags: opts.promiseTags } : {}),
    };

    const env: RequestEnvelope<ScheduleCreateData> = {
      kind: "schedule.create",
      head: { corrId: "", version: "" },
      data,
    };

    const resp = await this.network.send<ScheduleCreateData, { schedule: Schedule }>(env);
    return resp.data.schedule;
  }

  /** Get a schedule by ID. */
  async get(id: string): Promise<Schedule> {
    const env: RequestEnvelope<{ id: string }> = {
      kind: "schedule.get",
      head: { corrId: "", version: "" },
      data: { id },
    };

    const resp = await this.network.send<{ id: string }, { schedule: Schedule }>(env);
    return resp.data.schedule;
  }

  /** Delete a schedule by ID. */
  async delete(id: string): Promise<void> {
    const env: RequestEnvelope<{ id: string }> = {
      kind: "schedule.delete",
      head: { corrId: "", version: "" },
      data: { id },
    };

    await this.network.send(env);
  }
}
