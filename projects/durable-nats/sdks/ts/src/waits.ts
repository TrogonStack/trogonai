import { isNotFound } from "./errors.js";
import type { PromiseNamespace } from "./client.js";
import type { DurablePromise, PromiseCreateData } from "./wire.js";

/** Far-future deadline used when an external wait has no application deadline. */
export const EXTERNAL_WAIT_TIMEOUT_AT = Number.MAX_SAFE_INTEGER;
export const EXTERNAL_WAIT_TAG = "workflow:external";

export interface ExternalWaitOptions {
  /** Epoch milliseconds after which the wait rejects as timed out. */
  timeoutAt?: number;
}

type ExternalWaitCreateData = PromiseCreateData & {
  tags: Record<string, string>;
};

/** The single create shape shared by the context and client helpers. */
export function externalWaitCreateData(
  id: string,
  timeoutAt: number = EXTERNAL_WAIT_TIMEOUT_AT,
): ExternalWaitCreateData {
  if (id.length === 0) {
    throw new TypeError("external wait id must not be empty");
  }
  if (!Number.isSafeInteger(timeoutAt)) {
    throw new RangeError(`external wait timeoutAt must be a safe integer, got ${timeoutAt}`);
  }
  return {
    id,
    timeoutAt,
    param: { headers: {}, data: "" },
    tags: { [EXTERNAL_WAIT_TAG]: "true" },
  };
}

/**
 * Client-side settlement for one-time external waits.
 *
 * Resolving or rejecting creates the external promise first when necessary,
 * which makes an approval that arrives before the workflow starts durable.
 * Settlement is first-write-wins: later calls return the already stored
 * outcome without changing it.
 */
export class WaitNamespace {
  constructor(private readonly promises: PromiseNamespace) {}

  /** Fetch the promise backing an external wait. */
  async get(id: string): Promise<DurablePromise> {
    return this.promises.get(id);
  }

  /** Resolve a wait. Alias for resolve(), matching the wire operation name. */
  async settle<T>(id: string, value?: T, opts: ExternalWaitOptions = {}): Promise<DurablePromise> {
    return this.write(id, "resolved", value, opts);
  }

  /** Resolve a wait with a value. */
  async resolve<T>(id: string, value?: T, opts: ExternalWaitOptions = {}): Promise<DurablePromise> {
    return this.write(id, "resolved", value, opts);
  }

  /** Reject a wait with a reason. */
  async reject(id: string, reason?: unknown, opts: ExternalWaitOptions = {}): Promise<DurablePromise> {
    return this.write(id, "rejected", reason, opts);
  }

  private async write(
    id: string,
    state: "resolved" | "rejected",
    value: unknown,
    opts: ExternalWaitOptions,
  ): Promise<DurablePromise> {
    const createReq = externalWaitCreateData(id, opts.timeoutAt);
    let existing = await this.find(id);
    if (!existing) {
      await this.promises.create(id, {
        timeoutAt: createReq.timeoutAt,
        tags: createReq.tags,
      });
      existing = await this.promises.get(id);
    }

    if (existing.tags[EXTERNAL_WAIT_TAG] !== "true") {
      throw new Error(`promise "${id}" is not an external wait`);
    }

    return state === "resolved"
      ? this.promises.resolve(id, value)
      : this.promises.reject(id, value);
  }

  private async find(id: string): Promise<DurablePromise | undefined> {
    try {
      return await this.promises.get(id);
    } catch (err) {
      if (isNotFound(err)) return undefined;
      throw err;
    }
  }
}
