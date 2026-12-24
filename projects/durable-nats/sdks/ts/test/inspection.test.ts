import { afterEach, describe, expect, it, vi } from "vitest";
import { z } from "zod";
import {
  Handle,
  LocalNetwork,
  PromiseNamespace,
  defaultCodec,
  type DurablePromise,
  type Network,
  type RequestEnvelope,
  type ResponseEnvelope,
} from "../src/index.ts";

const head = { corrId: "", version: "" };

const reasonSchema = z.object({
  kind: z.enum(["terminal", "timer", "approval", "interrupted", "child", "unknown"]),
  action: z.enum([
    "none",
    "wait_for_timer",
    "settle_approval",
    "reconcile_effect",
    "inspect_child",
    "check_workers",
    "inspect_run",
  ]),
  authority: z.enum(["authoritative", "observed", "unknown"]),
  detail: z.string(),
  state: z.string().optional(),
  outcome: z.string().optional(),
  childId: z.string().optional(),
  function: z.string().optional(),
  waitId: z.string().optional(),
  waitIds: z.array(z.string()).optional(),
  timerId: z.string().optional(),
  dueAt: z.number().optional(),
  markerId: z.string().optional(),
});

const inspectionSchema = z.object({
  root: z.object({
    id: z.string(),
    state: z.string(),
    function: z.string().nullable(),
    createdAt: z.number(),
    timeoutAt: z.number(),
    value: z.string(),
  }),
  observedAt: z.number(),
  reason: reasonSchema,
  observations: z.object({
    children: z.array(z.unknown()),
    timers: z.array(z.unknown()),
    waits: z.array(z.unknown()),
    inflight: z.array(z.unknown()),
    taskState: z.string().optional(),
  }),
  missingEvidence: z.array(z.string()),
  truncated: z.boolean(),
});

async function create(
  network: LocalNetwork,
  id: string,
  tags: Record<string, string>,
  timeoutAt = Date.now() + 60_000,
): Promise<void> {
  await network.send({
    kind: "promise.create",
    head,
    data: { id, timeoutAt, param: defaultCodec.encode([]), tags },
  });
}

function handle(network: LocalNetwork, id: string): Handle<unknown> {
  return new Handle(id, new PromiseNamespace(network, defaultCodec), defaultCodec, network);
}

async function inspect(network: LocalNetwork, id: string) {
  return inspectionSchema.parse(await handle(network, id).inspect());
}

class TrackingNetwork extends LocalNetwork {
  unsubscribeCount = 0;

  override async subscribe(
    subject: string,
    callback: (raw: Uint8Array) => void,
  ): Promise<() => void> {
    const unsubscribe = await super.subscribe(subject, callback);
    let active = true;
    return () => {
      if (active) {
        active = false;
        this.unsubscribeCount++;
      }
      unsubscribe();
    };
  }
}

class StallingNetwork implements Network {
  send<D, R>(_env: RequestEnvelope<D>): Promise<ResponseEnvelope<R>> {
    return new Promise(() => {});
  }

  subscribe(): Promise<() => void> {
    return new Promise(() => {});
  }

  publish(): Promise<void> {
    return Promise.resolve();
  }

  close(): Promise<void> {
    return Promise.resolve();
  }
}

afterEach(() => {
  vi.useRealTimers();
});

describe("Handle.inspect", () => {
  it("reports the retained timer and its due time", async () => {
    const network = new LocalNetwork({ now: () => 1_500 });
    await create(network, "run", { "workflow:fn": "wf" });
    await create(
      network,
      "run.0",
      { "workflow:timer": "true", "workflow:parent": "run" },
      2_000,
    );

    const inspection = await inspect(network, "run");

    expect(inspection.observedAt).toBe(1_500);
    expect(inspection.reason).toMatchObject({
      kind: "timer",
      action: "wait_for_timer",
      authority: "authoritative",
      timerId: "run.0",
      dueAt: 2_000,
    });
  });

  it("finds an arbitrary approval ID through the retained callback edge", async () => {
    const network = new LocalNetwork();
    await create(network, "run", {
      "workflow:fn": "wf",
      "workflow:target": "nats://workers.orders",
    });
    await create(network, "approval-7", { "workflow:external": "true" });
    await network.send({
      kind: "promise.register_callback",
      head,
      data: { awaiter: "run", awaited: "approval-7" },
    });

    const inspection = await inspect(network, "run");

    expect(inspection.observations.children).toEqual([]);
    expect(inspection.reason).toMatchObject({
      kind: "approval",
      action: "settle_approval",
      authority: "authoritative",
      waitId: "approval-7",
      waitIds: ["approval-7"],
    });
  });

  it("reports a nested in-flight charge as an unknown effect outcome", async () => {
    const network = new LocalNetwork();
    await create(network, "run", { "workflow:fn": "wf" });
    await create(network, "run.0", { "workflow:fn": "charge", "workflow:parent": "run" });
    await create(network, "run.0/inflight/0", {
      "workflow:marker": "inflight",
      "workflow:parent": "run",
    });

    const inspection = await inspect(network, "run");

    expect(inspection.reason).toMatchObject({
      kind: "interrupted",
      action: "reconcile_effect",
      authority: "unknown",
      childId: "run.0",
      markerId: "run.0/inflight/0",
    });
  });

  it("classifies recorded UUID children", async () => {
    const network = new LocalNetwork();
    await create(network, "run", { "workflow:fn": "wf" });
    await create(network, "run.0", {
      "workflow:fn": "durable-nats:uuid",
      "workflow:parent": "run",
    });
    await create(network, "run.1", {
      "workflow:fn": "durable-nats:random",
      "workflow:parent": "run",
    });

    const inspection = await handle(network, "run").inspect();

    expect(inspection.observations.children).toMatchObject([
      { id: "run.0", kind: "uuid", function: "durable-nats:uuid" },
      { id: "run.1", kind: "random", function: "durable-nats:random" },
    ]);
  });

  it("reports an already classified interrupted child", async () => {
    const network = new LocalNetwork();
    await create(network, "run", { "workflow:fn": "wf" });
    await create(network, "run.0", { "workflow:fn": "charge", "workflow:parent": "run" });
    await network.send({
      kind: "promise.settle",
      head,
      data: {
        id: "run.0",
        state: "rejected",
        value: { headers: { "workflow:error": "interrupted" } },
      },
    });

    const inspection = await inspect(network, "run");

    expect(inspection.reason).toMatchObject({
      kind: "interrupted",
      childId: "run.0",
      function: "charge",
    });
  });

  it("reports the terminal root state as authoritative", async () => {
    const network = new LocalNetwork();
    const promises = new PromiseNamespace(network, defaultCodec);
    await promises.create("run", { timeoutAt: Date.now() + 60_000 });
    await promises.resolve("run", "done");

    const inspection = await inspect(network, "run");

    expect(inspection.reason).toMatchObject({
      kind: "terminal",
      action: "none",
      authority: "authoritative",
      state: "resolved",
      outcome: "resolved",
    });
    expect(inspection.root.state).toBe("resolved");
  });

  it("uses explicit unknown when registration and capacity are not retained", async () => {
    const network = new LocalNetwork();
    await network.send({
      kind: "task.create",
      head,
      data: {
        pid: "test",
        ttl: 30_000,
        action: {
          kind: "promise.create",
          head,
          data: {
            id: "run",
            timeoutAt: Date.now() + 60_000,
            param: defaultCodec.encode([]),
            tags: { "workflow:fn": "wf", "workflow:target": "nats://workers.orders" },
          },
        },
      },
    });

    const inspection = await inspect(network, "run");

    expect(inspection.reason).toMatchObject({
      kind: "unknown",
      action: "check_workers",
      authority: "unknown",
    });
    expect(inspection.observations.taskState).toBe("acquired");
    expect(inspection.missingEvidence).toContain("worker registration and capacity");
  });
});

describe("Handle.result caller deadline", () => {
  it("leaves the run pending and retires the losing listener", async () => {
    vi.useFakeTimers();
    const network = new TrackingNetwork();
    const promises = new PromiseNamespace(network, defaultCodec);
    const pending = await promises.create("run", { timeoutAt: Date.now() + 60_000 });
    const result = pending.result({ timeoutMs: 50 });
    const outcome = expect(result).rejects.toThrow("timed out polling promise");

    await vi.advanceTimersByTimeAsync(50);

    await outcome;
    expect(network.unsubscribeCount).toBe(1);
    const after: DurablePromise = await promises.get("run");
    expect(after.state).toBe("pending");
  });
});

describe("Handle.inspect caller deadline", () => {
  it("bounds a stalled read and clears its timer", async () => {
    vi.useFakeTimers();
    const network = new StallingNetwork();
    const inspection = new Handle(
      "run",
      new PromiseNamespace(network, defaultCodec),
      defaultCodec,
      network,
    ).inspect({ timeoutMs: 50 });
    const outcome = expect(inspection).rejects.toThrow("timed out after 50 ms");

    await vi.advanceTimersByTimeAsync(50);

    await outcome;
    expect(vi.getTimerCount()).toBe(0);
  });

  it("cancels only the local read", async () => {
    vi.useFakeTimers();
    const network = new StallingNetwork();
    const controller = new AbortController();
    const inspection = new Handle(
      "run",
      new PromiseNamespace(network, defaultCodec),
      defaultCodec,
      network,
    ).inspect({ signal: controller.signal });
    controller.abort();

    await expect(inspection).rejects.toMatchObject({ name: "AbortError" });
    expect(vi.getTimerCount()).toBe(0);
  });
});
