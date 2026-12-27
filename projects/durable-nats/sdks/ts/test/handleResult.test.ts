import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  Handle,
  InterruptedError,
  PromiseNamespace,
  defaultCodec,
  type DurablePromise,
  type Network,
  type RequestEnvelope,
  type ResponseEnvelope,
} from "../src/index.ts";

interface Deferred<T> {
  promise: Promise<T>;
  resolve(value: T): void;
}

function deferred<T>(): Deferred<T> {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((done) => { resolve = done; });
  return { promise, resolve };
}

function storedPromise(state: DurablePromise["state"]): DurablePromise {
  return {
    id: "handle-result",
    state,
    param: {},
    value: defaultCodec.encode("result"),
    tags: { "workflow:external": "true" },
    timeoutAt: Date.now() + 60_000,
    createdAt: Date.now(),
  };
}

class ControlledResultNetwork implements Network {
  readonly firstRead = deferred<DurablePromise>();
  readonly subscription = deferred<() => void>();
  readState: DurablePromise["state"] = "pending";
  getCount = 0;
  registrationCount = 0;
  unsubscribeCount = 0;
  private callback: ((raw: Uint8Array) => void) | undefined;

  async send<D, R>(env: RequestEnvelope<D>): Promise<ResponseEnvelope<R>> {
    let promise: DurablePromise;
    if (env.kind === "promise.get") {
      this.getCount++;
      promise = this.getCount === 1 ? await this.firstRead.promise : storedPromise(this.readState);
    } else if (env.kind === "promise.register_listener") {
      this.registrationCount++;
      promise = storedPromise("pending");
    } else {
      throw new Error(`Unexpected result request: ${env.kind}`);
    }
    return {
      kind: env.kind,
      head: { corrId: env.head.corrId, status: 200, version: env.head.version },
      data: { promise } as R,
    };
  }

  async subscribe(_subject: string, callback: (raw: Uint8Array) => void): Promise<() => void> {
    this.callback = callback;
    return this.subscription.promise;
  }

  async publish(_subject: string, data: Uint8Array): Promise<void> {
    this.callback?.(data);
  }

  async close(): Promise<void> {}

  finishSubscription(): void {
    this.subscription.resolve(() => {
      this.unsubscribeCount++;
      this.callback = undefined;
    });
  }

  async pushResult(): Promise<void> {
    await this.publish("result-inbox", new TextEncoder().encode(JSON.stringify({
      data: { promise: storedPromise("resolved") },
    })));
  }

  handle(): Handle<string> {
    return new Handle("handle-result", new PromiseNamespace(this, defaultCodec), defaultCodec, this);
  }
}

beforeEach(() => {
  vi.useFakeTimers();
});

afterEach(() => {
  vi.clearAllTimers();
  vi.useRealTimers();
});

describe("Handle.result resource retirement", () => {
  it.each([undefined, 25])("recovers a lost push after the configured poll delay (%s)", async (pollIntervalMs) => {
    const network = new ControlledResultNetwork();
    const result = network.handle().result(pollIntervalMs === undefined ? {} : { pollIntervalMs });
    network.finishSubscription();
    network.firstRead.resolve(storedPromise("pending"));
    await vi.advanceTimersByTimeAsync(0);
    expect(network.registrationCount).toBe(1);
    network.readState = "resolved";
    await vi.advanceTimersByTimeAsync((pollIntervalMs ?? 500) - 1);
    expect(network.getCount).toBe(1);
    await vi.advanceTimersByTimeAsync(1);
    await expect(result).resolves.toBe("result");
    expect(network.getCount).toBe(2);
    expect(network.unsubscribeCount).toBe(1);
    expect(vi.getTimerCount()).toBe(0);
  });

  it.each([0, -1, 0.5, NaN, Infinity, 2 ** 31])("rejects invalid poll delay %s before starting work", async (pollIntervalMs) => {
    const network = new ControlledResultNetwork();
    await expect(network.handle().result({ pollIntervalMs })).rejects.toThrow(RangeError);
    expect(network.getCount).toBe(0);
    expect(vi.getTimerCount()).toBe(0);
  });

  it("cleans up an established subscription when polling returns the result", async () => {
    const network = new ControlledResultNetwork();
    const result = network.handle().result();
    network.finishSubscription();
    await vi.advanceTimersByTimeAsync(0);
    expect(network.registrationCount).toBe(1);

    network.firstRead.resolve(storedPromise("resolved"));

    await expect(result).resolves.toBe("result");
    expect(network.unsubscribeCount).toBe(1);
    expect(vi.getTimerCount()).toBe(0);
  });

  it.each(["resolved", "rejected"] as const)(
    "retires a late subscription without registering a listener after polling returns %s",
    async (state) => {
      const network = new ControlledResultNetwork();
      const result = network.handle().result();
      const outcome = state === "resolved"
        ? expect(result).resolves.toBe("result")
        : expect(result).rejects.toThrow('settled with state "rejected"');
      network.firstRead.resolve(storedPromise(state));
      await outcome;
      expect(network.registrationCount).toBe(0);

      network.finishSubscription();
      await vi.advanceTimersByTimeAsync(0);

      expect.soft(network.unsubscribeCount).toBe(1);
      expect.soft(network.registrationCount).toBe(0);
      expect(vi.getTimerCount()).toBe(0);
    },
  );

  it("does not resume polling when an outstanding read returns after a push result", async () => {
    const network = new ControlledResultNetwork();
    const result = network.handle().result();
    network.finishSubscription();
    await vi.advanceTimersByTimeAsync(0);
    expect(network.getCount).toBe(1);
    expect(network.registrationCount).toBe(1);

    await network.pushResult();
    await expect(result).resolves.toBe("result");
    expect(network.unsubscribeCount).toBe(1);

    network.firstRead.resolve(storedPromise("pending"));
    await vi.advanceTimersByTimeAsync(500);

    expect.soft(network.getCount).toBe(1);
    expect.soft(vi.getTimerCount()).toBe(0);
  });

  it("retires the pending poll delay when a push returns the result", async () => {
    const network = new ControlledResultNetwork();
    const result = network.handle().result();
    network.finishSubscription();
    network.firstRead.resolve(storedPromise("pending"));
    await vi.advanceTimersByTimeAsync(0);
    expect(network.getCount).toBe(1);
    expect(vi.getTimerCount()).toBe(2); // Wait deadline and poll delay.

    await network.pushResult();
    await expect(result).resolves.toBe("result");
    expect(network.unsubscribeCount).toBe(1);
    expect.soft(vi.getTimerCount()).toBe(0);

    await vi.advanceTimersByTimeAsync(500);

    expect(network.getCount).toBe(1);
  });
});

describe("Handle.result interruption", () => {
  it("preserves the interrupted run identity from the stored rejection", async () => {
    const network = new ControlledResultNetwork();
    const result = network.handle().result();
    const outcome = expect(result).rejects.toBeInstanceOf(InterruptedError);
    network.firstRead.resolve({
      ...storedPromise("rejected"),
      value: { headers: { "workflow:error": "interrupted" } },
    });
    await outcome;
    await expect(result).rejects.toMatchObject({ childId: "handle-result" });
  });

  it.each(["rejected", "rejected_canceled", "rejected_timedout"] as const)(
    "preserves ordinary %s reporting",
    async (state) => {
      const network = new ControlledResultNetwork();
      const result = network.handle().result();
      const outcome = expect(result).rejects.toThrow(`settled with state "${state}"`);
      network.firstRead.resolve(storedPromise(state));
      await outcome;
      await expect(result).rejects.not.toBeInstanceOf(InterruptedError);
    },
  );
});

it("bounds the wait when both the initial read and subscription stall", async () => {
  const network = new ControlledResultNetwork();
  const result = network.handle().result();
  const finished = vi.fn();
  void result.then(finished, finished);

  await vi.advanceTimersByTimeAsync(59_999);
  expect(finished).not.toHaveBeenCalled();
  await vi.advanceTimersByTimeAsync(1);
  expect(finished).toHaveBeenCalledOnce();
  await expect(result).rejects.toThrow("timed out polling promise");

  network.finishSubscription();
  network.firstRead.resolve(storedPromise("pending"));
  await vi.advanceTimersByTimeAsync(500);
  expect(network.getCount).toBe(1);
  expect(network.unsubscribeCount).toBe(1);
  expect(network.registrationCount).toBe(0);
  expect(vi.getTimerCount()).toBe(0);
});
