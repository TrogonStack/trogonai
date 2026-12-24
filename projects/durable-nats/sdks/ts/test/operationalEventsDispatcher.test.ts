import { describe, expect, it, vi } from "vitest";
import {
  DEFAULT_WORKER_EVENT_QUEUE_CAPACITY,
  WorkerOperationalEventDispatcher,
} from "../src/operationalEvents.js";
import type { WorkerOperationalEvent } from "../src/operationalEvents.js";

const handlerAdmitted = {
  name: "handler_admitted",
  unit: "count",
} satisfies WorkerOperationalEvent;

const handlerCompleted = {
  name: "handler_finished",
  unit: "count",
  outcome: "completed",
} satisfies WorkerOperationalEvent;

function nextImmediate(): Promise<void> {
  return new Promise((resolve) => {
    setImmediate(resolve);
  });
}

describe("WorkerOperationalEventDispatcher", () => {
  it("delivers every operational event shape in emission order", async () => {
    const events = [
      handlerAdmitted,
      handlerCompleted,
      { name: "handler_finished", unit: "count", outcome: "failed" },
      { name: "handler_finished", unit: "count", outcome: "suspended" },
      { name: "handler_finished", unit: "count", outcome: "released" },
      { name: "handler_finished", unit: "count", outcome: "lost_ownership" },
      { name: "replay_performed", unit: "count", recordedSteps: 4, matched: true },
      { name: "replay_performed", unit: "count", recordedSteps: 0, matched: false },
      { name: "wait_latency", unit: "ms", waitMs: 25, resume: "immediate" },
      { name: "wait_latency", unit: "ms", waitMs: 50, resume: "redelivery" },
      { name: "ownership_lost", unit: "count", reason: "lease_conflict" },
    ] satisfies WorkerOperationalEvent[];
    const received: WorkerOperationalEvent[] = [];
    const dispatcher = new WorkerOperationalEventDispatcher(async (event) => {
      await Promise.resolve();
      received.push(event);
    });

    for (const event of events) {
      dispatcher.emit(event);
    }

    expect(received).toEqual([]);
    await nextImmediate();
    expect(received).toEqual(events);
    expect(dispatcher.stats()).toEqual({ dropped: 0, failed: 0 });
  });

  it("bounds queued events and counts drops", async () => {
    const received: WorkerOperationalEvent[] = [];
    const dispatcher = new WorkerOperationalEventDispatcher((event) => {
      received.push(event);
    }, 2);

    expect(DEFAULT_WORKER_EVENT_QUEUE_CAPACITY).toBe(1024);
    dispatcher.emit(handlerAdmitted);
    dispatcher.emit(handlerCompleted);
    dispatcher.emit({ name: "handler_finished", unit: "count", outcome: "failed" });

    expect(dispatcher.stats()).toEqual({ dropped: 1, failed: 0 });
    await nextImmediate();
    expect(received).toEqual([handlerAdmitted, handlerCompleted]);
  });

  it("continues with later observers and events after throwing and rejecting observers", async () => {
    const received: string[] = [];
    const dispatcher = new WorkerOperationalEventDispatcher([
      () => {
        throw new Error("synchronous observer failure");
      },
      async () => {
        throw new Error("asynchronous observer failure");
      },
      (event) => {
        received.push(event.name);
      },
    ]);

    dispatcher.emit(handlerAdmitted);
    dispatcher.emit(handlerCompleted);
    await nextImmediate();

    expect(received).toEqual(["handler_admitted", "handler_finished"]);
    expect(dispatcher.stats()).toEqual({ dropped: 0, failed: 4 });
  });

  it("does not create concurrent calls behind a never-resolving observer", async () => {
    let calls = 0;
    const dispatcher = new WorkerOperationalEventDispatcher(() => {
      calls += 1;
      return new Promise<void>(() => {});
    }, 2);

    dispatcher.emit(handlerAdmitted);
    await nextImmediate();
    expect(calls).toBe(1);

    dispatcher.emit(handlerCompleted);
    dispatcher.emit({ name: "handler_finished", unit: "count", outcome: "suspended" });
    dispatcher.emit({ name: "handler_finished", unit: "count", outcome: "released" });
    await nextImmediate();

    expect(calls).toBe(1);
    expect(dispatcher.stats()).toEqual({ dropped: 1, failed: 0 });

    dispatcher.shutdown();

    expect(dispatcher.stats()).toEqual({ dropped: 3, failed: 0 });
    expect(calls).toBe(1);
  });

  it("drops events emitted after shutdown", async () => {
    const received: WorkerOperationalEvent[] = [];
    const dispatcher = new WorkerOperationalEventDispatcher((event) => {
      received.push(event);
    });

    dispatcher.emit(handlerAdmitted);
    dispatcher.shutdown();
    expect(dispatcher.stats()).toEqual({ dropped: 1, failed: 0 });

    dispatcher.emit(handlerCompleted);
    expect(dispatcher.stats()).toEqual({ dropped: 2, failed: 0 });

    await nextImmediate();
    expect(received).toEqual([]);
  });

  it("does no queue work when there are no observers", () => {
    const dispatcher = new WorkerOperationalEventDispatcher([]);
    const internals = dispatcher as unknown as {
      queue: WorkerOperationalEvent[];
      scheduled: unknown;
    };

    dispatcher.emit(handlerAdmitted);

    expect(internals.queue).toHaveLength(0);
    expect(internals.scheduled).toBeUndefined();
    expect(dispatcher.stats()).toEqual({ dropped: 0, failed: 0 });
  });

  it("schedules one drain for a burst of emissions", () => {
    const schedule = vi.spyOn(globalThis, "setImmediate");
    try {
      const dispatcher = new WorkerOperationalEventDispatcher(() => {});

      dispatcher.emit(handlerAdmitted);
      dispatcher.emit(handlerCompleted);

      expect(schedule).toHaveBeenCalledTimes(1);
    } finally {
      schedule.mockRestore();
    }
  });

  it("does not schedule another drain while one is draining", async () => {
    let release!: () => void;
    const gate = new Promise<void>((resolve) => {
      release = resolve;
    });
    let first = true;
    const dispatcher = new WorkerOperationalEventDispatcher(async () => {
      if (!first) return;
      first = false;
      await gate;
    });
    dispatcher.emit(handlerAdmitted);
    await nextImmediate();

    const schedule = vi.spyOn(globalThis, "setImmediate");
    try {
      dispatcher.emit(handlerCompleted);
      expect(schedule).not.toHaveBeenCalled();
    } finally {
      schedule.mockRestore();
      release();
    }
    await nextImmediate();
  });

  it("does not start a reentrant drain", async () => {
    let active = 0;
    let maximum = 0;
    let calls = 0;
    let dispatcher: WorkerOperationalEventDispatcher;
    dispatcher = new WorkerOperationalEventDispatcher(async () => {
      calls++;
      active++;
      maximum = Math.max(maximum, active);
      if (calls === 1) {
        dispatcher.emit(handlerCompleted);
        await (dispatcher as unknown as { drain(): Promise<void> }).drain();
      }
      await Promise.resolve();
      active--;
    });

    dispatcher.emit(handlerAdmitted);
    await nextImmediate();

    expect(calls).toBe(2);
    expect(maximum).toBe(1);
  });

  it("accepts later events after a drain completes", async () => {
    const received: string[] = [];
    const dispatcher = new WorkerOperationalEventDispatcher((event) => {
      received.push(event.name);
    });

    dispatcher.emit(handlerAdmitted);
    await nextImmediate();
    dispatcher.emit(handlerCompleted);
    await nextImmediate();

    expect(received).toEqual(["handler_admitted", "handler_finished"]);
  });

  it("clears queued events and the scheduled drain on shutdown", () => {
    const dispatcher = new WorkerOperationalEventDispatcher(() => {});
    const internals = dispatcher as unknown as {
      queue: WorkerOperationalEvent[];
      scheduled: unknown;
    };
    dispatcher.emit(handlerAdmitted);
    expect(internals.scheduled).toBeDefined();
    const clear = vi.spyOn(globalThis, "clearImmediate");
    try {
      dispatcher.shutdown();

      expect(clear).toHaveBeenCalledTimes(1);
      expect(internals.queue).toHaveLength(0);
      expect(internals.scheduled).toBeUndefined();
    } finally {
      clear.mockRestore();
    }
  });

  it("does not clear a drain handle that was never scheduled", () => {
    const clear = vi.spyOn(globalThis, "clearImmediate");
    try {
      const dispatcher = new WorkerOperationalEventDispatcher(() => {});

      dispatcher.shutdown();

      expect(clear).not.toHaveBeenCalled();
    } finally {
      clear.mockRestore();
    }
  });

  it("freezes events before any observer can retain or mutate them", async () => {
    let received: WorkerOperationalEvent | undefined;
    const dispatcher = new WorkerOperationalEventDispatcher((event) => {
      received = event;
    });

    dispatcher.emit(handlerAdmitted);
    await nextImmediate();

    expect(Object.isFrozen(received)).toBe(true);
  });

  it("keeps a throwing mutation from changing later observer input", async () => {
    const units: string[] = [];
    const dispatcher = new WorkerOperationalEventDispatcher([
      (event) => {
        const mutable = event as unknown as { unit: string };
        mutable.unit = "ms";
      },
      (event) => {
        units.push(event.unit);
      },
    ]);

    dispatcher.emit(handlerAdmitted);
    await nextImmediate();

    expect(units).toEqual(["count"]);
    expect(dispatcher.stats()).toEqual({ dropped: 0, failed: 1 });
  });

  it("falls back to the bounded default for a non-finite capacity", () => {
    const dispatcher = new WorkerOperationalEventDispatcher(
      () => {},
      Number.NaN,
    );
    const internals = dispatcher as unknown as { capacity: number };

    expect(internals.capacity).toBe(DEFAULT_WORKER_EVENT_QUEUE_CAPACITY);
  });

  it("clamps the queue capacity to at least one event", () => {
    const dispatcher = new WorkerOperationalEventDispatcher(() => {}, 0);
    const internals = dispatcher as unknown as { capacity: number };

    expect(internals.capacity).toBe(1);
  });

  it("truncates a fractional queue capacity", () => {
    const dispatcher = new WorkerOperationalEventDispatcher(() => {}, 1.9);
    const internals = dispatcher as unknown as { capacity: number };

    expect(internals.capacity).toBe(1);
  });
});
