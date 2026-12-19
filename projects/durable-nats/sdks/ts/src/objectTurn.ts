import { randomUUID } from "node:crypto";
import { setTimeout as delay } from "node:timers/promises";
import type { Network } from "./network.js";
import type { ObjectTurnData, ObjectTurnResponseData } from "./wire.js";

export interface ObjectTurnOptions {
  commandId?: string;
  leaseMs?: number;
  waitTimeoutMs?: number;
  signal?: AbortSignal;
}

export class ObjectTurnBusyError extends Error {
  readonly code = "turn_busy";
  readonly status = 409;
  constructor() {
    super("An exclusive turn is in progress");
    this.name = "ObjectTurnBusyError";
  }
}

export class ObjectTurnLostError extends Error {
  readonly code = "turn_lost";
  readonly status = 409;
  constructor() {
    super("The exclusive object turn is no longer owned");
    this.name = "ObjectTurnLostError";
  }
}

export class ObjectTurnTimeoutError extends Error {
  constructor() {
    super("Timed out waiting for an exclusive object turn");
    this.name = "ObjectTurnTimeoutError";
  }
}

async function request(network: Network, data: ObjectTurnData, signal?: AbortSignal): Promise<ObjectTurnResponseData> {
  const reply = await network.send<ObjectTurnData, ObjectTurnResponseData>({
    kind: "object.turn",
    head: { corrId: "", version: "" },
    data,
  }, { signal });
  const { granted, turnToken, position } = reply.data;
  if (typeof granted !== "boolean" ||
    (position !== undefined && (granted || (data.action !== "enqueue" && data.action !== "poll") ||
      !Number.isInteger(position) || position < 1 || position > 0xffffffff)) ||
    (!granted && data.action === "enqueue" && position === undefined) ||
    (granted && data.action !== "release" && data.action !== "withdraw"
      ? typeof turnToken !== "string" || !turnToken || turnToken.includes("\0") ||
        (data.action === "renew" && data.turnToken !== turnToken)
      : turnToken !== undefined)
  ) throw new Error("Invalid object turn reply");
  return reply.data;
}

type Address = { name: string; key: string };

/** Shared heartbeat and conservative local expiry for both kinds of exclusive turn. */
export class TurnLease {
  private readonly lost = new AbortController();
  private timer?: NodeJS.Timeout;
  private expiry?: NodeJS.Timeout;
  private closed = false;
  readonly signal: AbortSignal;

  constructor(
    private readonly leaseMs: number,
    private deadline: number,
    private readonly heartbeat: () => Promise<void>,
    signal?: AbortSignal,
  ) {
    this.signal = signal ? AbortSignal.any([signal, this.lost.signal]) : this.lost.signal;
    this.schedule();
  }

  check(): void {
    if (this.closed) throw new ObjectTurnLostError();
    this.signal.throwIfAborted();
    // A suspended event loop may miss a renewal while another process takes over.
    if (performance.now() >= this.deadline) throw new ObjectTurnLostError();
  }

  private schedule(): void {
    if (this.closed || this.signal.aborted) return;
    const remaining = this.deadline - performance.now();
    if (remaining <= 0) {
      this.lost.abort(new ObjectTurnLostError());
      return;
    }
    clearTimeout(this.expiry);
    this.expiry = setTimeout(() => this.lost.abort(new ObjectTurnLostError()), remaining);
    this.timer = setTimeout(() => void this.renew(), remaining / 3);
  }

  private async renew(): Promise<void> {
    try {
      this.check();
      const start = performance.now();
      await this.heartbeat();
      if (this.closed || this.signal.aborted) return;
      this.deadline = start + this.leaseMs;
      this.schedule();
    } catch (error) {
      if (!this.closed) this.lost.abort(error);
    }
  }

  stop(): void {
    this.closed = true;
    clearTimeout(this.timer);
    clearTimeout(this.expiry);
  }
}

export class ObjectTurn extends TurnLease {
  private committed = false;

  private constructor(
    private readonly network: Network,
    private readonly address: Address,
    readonly token: string,
    leaseMs: number,
    deadline: number,
    signal?: AbortSignal,
  ) {
    super(leaseMs, deadline, async () => {
      const response = await request(network, { ...address, action: "renew", leaseMs, turnToken: token });
      if (!response.granted) throw new ObjectTurnLostError();
    }, signal);
  }

  static async acquire(
    network: Network, address: Address, options: ObjectTurnOptions,
  ): Promise<ObjectTurn> {
    const { leaseMs = 30_000, waitTimeoutMs = 60_000, signal } = options;
    if (!Number.isInteger(leaseMs) || leaseMs < 1000 || leaseMs > 300_000) {
      throw new RangeError("leaseMs must be an integer between 1000 and 300000");
    }
    if (!Number.isSafeInteger(waitTimeoutMs) || waitTimeoutMs < 0) {
      throw new RangeError("waitTimeoutMs must be a nonnegative safe integer");
    }
    signal?.throwIfAborted();
    const waiterId = randomUUID();
    const until = performance.now() + waitTimeoutMs;
    // A zero budget still permits a single immediate attempt.
    const timeout = waitTimeoutMs > 0 && waitTimeoutMs <= 0x7fffffff
      ? AbortSignal.timeout(waitTimeoutMs) : undefined;
    const waiting = timeout && signal ? AbortSignal.any([signal, timeout]) : timeout ?? signal;
    let action: "enqueue" | "poll" = "enqueue";
    try {
      do {
        const start = performance.now();
        const { turnToken, position } = await request(network, {
          ...address, action, waiterId, leaseMs,
        }, waiting);
        if (turnToken) {
          const turn = new ObjectTurn(network, address, turnToken, leaseMs, start + leaseMs, signal);
          if (!signal?.aborted && (!waitTimeoutMs || performance.now() < until)) return turn;
          await turn.close();
          signal?.throwIfAborted();
          throw new ObjectTurnTimeoutError();
        }
        if (position === undefined) throw new ObjectTurnLostError();
        action = "poll";
        const left = until - performance.now();
        if (left <= 0) break;
        await delay(Math.min(50, left), undefined, { signal: waiting });
      } while (performance.now() < until);
      throw new ObjectTurnTimeoutError();
    } catch (error) {
      // An unconfirmed grant can only be recovered by lease expiry.
      await request(network, { ...address, action: "withdraw", waiterId },
        AbortSignal.timeout(1000)).catch(() => undefined);
      if (timeout?.aborted && !signal?.aborted) throw new ObjectTurnTimeoutError();
      throw error;
    }
  }

  markCommitted(): void {
    this.committed = true;
  }

  async close(): Promise<void> {
    this.stop();
    if (!this.committed) {
      // An ambiguous commit or a failed release is recovered by receipt or expiry.
      await request(this.network, {
        ...this.address, action: "release", turnToken: this.token,
      }).catch(() => undefined);
    }
  }
}
