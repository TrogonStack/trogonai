# Testing

## `Client.local()` for unit tests

`Client.local()` creates an in-process instance backed by `LocalNetwork`.
No NATS server or Docker is required. Functions execute inline in the same
Node.js process.

The pattern for every test is:

1. Create `Client.local()`.
2. Register handlers.
3. Call `client.workflows.start()`.
4. Await `handle.result()`.

```ts
import { describe, it, expect } from "vitest";
import { Client } from "@durable-nats/sdk";

describe("add function", () => {
  it("returns the sum", async () => {
    const client = Client.local({ group: "test" });

    client.register("add", async (_ctx, a: unknown, b: unknown) => {
      return (a as number) + (b as number);
    });

    const handle = await client.workflows.start("add-1", "add", [3, 4]);
    const result = await handle.result();

    expect(result).toBe(7);
  });
});
```

Each `Client.local()` call creates a fresh, isolated store. Tests do not
share state.

Local behavior is bounded by the capability flags on `LocalNetwork`. See
[local and live parity](local-parity.md) for the flags, the gaps local tests
cannot cover, and the shared recovery cases.

## Testing generator workflows

Generator workflows work identically on `LocalNetwork`. The engine runs child
functions inline.

```ts
// Runnable source: docs/samples/order-workflow.ts
import { describe, it, expect } from "vitest";
import { Client } from "@durable-nats/sdk";
import type { Context } from "@durable-nats/sdk";

describe("order workflow", () => {
  it("validates and ships", async () => {
    const client = Client.local({ group: "wf-test" });

    client.register("validate", async (_ctx, id: unknown) => id !== null);
    client.register("ship", async (_ctx, id: unknown) => ({ shipped: id }));

    client.register(
      "orderWorkflow",
      function* (ctx: Context, orderId: unknown) {
        const ok: boolean = yield* ctx.step(
          async (_c, id: unknown) => id !== null,
          orderId,
        );
        if (!ok) return { error: "invalid" };
        return yield* ctx.step(
          async (_c, id: unknown) => ({ shipped: id }),
          orderId,
        );
      },
    );

    const handle = await client.workflows.start("order-99", "orderWorkflow", ["order-99"]);
    const result = await handle.result();

    expect(result).toEqual({ shipped: "order-99" });
  });
});
```

## Mocking dependencies

Registered handlers are plain closures, so swap in a test double by
capturing it in the closure passed to `client.register()`.

```ts
// Runnable source: docs/samples/mocking-dependencies.ts
import { describe, it, expect } from "vitest";
import { Client } from "@durable-nats/sdk";

describe("mocking dependencies", () => {
  it("uses the injected db client", async () => {
    const client = Client.local({ group: "di-test" });

    // A test double, captured by the closure below.
    const mockDb = {
      find: async (id: string) => ({ id, name: "Alice" }),
    };

    client.register("fetchUser", async (_ctx, userId: unknown) => {
      return mockDb.find(userId as string);
    });

    const handle = await client.workflows.start("fetch-alice", "fetchUser", ["alice"]);
    const result = await handle.result();

    expect(result).toEqual({ id: "alice", name: "Alice" });
  });
});
```

## Trace assertions with `RecordingCollector`

Pass a custom `TraceCollector` to `Client.local({ trace: collector })` to
assert what the engine observed during execution. The `src/trace.ts` module
defines the `TraceCollector` interface.

```ts
// Runnable source: docs/samples/trace-collector.ts
import { describe, it, expect } from "vitest";
import { Client } from "@durable-nats/sdk";
import type { Context, LocalOptions } from "@durable-nats/sdk";

type TraceCollector = NonNullable<LocalOptions["trace"]>;

class RecordingCollector implements TraceCollector {
  readonly events: Array<{ kind: string; id: string }> = [];

  spawn(id: string, fn: string, _args: unknown[]): void {
    this.events.push({ kind: "spawn", id });
  }
  run(id: string): void {
    this.events.push({ kind: "run", id });
  }
  rpc(id: string): void {
    this.events.push({ kind: "rpc", id });
  }
  suspend(id: string, _awaitedIds: string[]): void {
    this.events.push({ kind: "suspend", id });
  }
  resume(id: string): void {
    this.events.push({ kind: "resume", id });
  }
  return(id: string, _value: unknown): void {
    this.events.push({ kind: "return", id });
  }
  reject(id: string, _err: unknown): void {
    this.events.push({ kind: "reject", id });
  }

  kinds(): string[] {
    return this.events.map((e) => e.kind);
  }
}

describe("trace events", () => {
  it("emits spawn and return events for nested step", async () => {
    const collector = new RecordingCollector();
    const client = Client.local({ group: "trace-test", trace: collector });

    client.register(
      "parent",
      function* (ctx: Context, x: unknown) {
        return yield* ctx.step(async (_c, v: unknown) => (v as number) * 2, x);
      },
    );

    const handle = await client.workflows.start("trace-root", "parent", [5]);
    await handle.result();

    const kinds = collector.kinds();
    expect(kinds).toContain("spawn");  // child was spawned
    expect(kinds).toContain("return"); // child and parent returned

    // Child ID is deterministic.
    const spawnEvent = collector.events.find(
      (e) => e.kind === "spawn" && e.id === "trace-root.0",
    );
    expect(spawnEvent).toBeDefined();
  });

  it("emits reject event on function error", async () => {
    const collector = new RecordingCollector();
    const client = Client.local({ group: "err-test", trace: collector });

    client.register("boom", async () => {
      throw new Error("kaboom");
    });

    const handle = await client.workflows.start("err-root", "boom", []);
    await expect(handle.result()).rejects.toThrow();

    expect(collector.kinds()).toContain("reject");
  });
});
```

## Testing retry behavior

```ts
import { describe, it, expect } from "vitest";
import { Client, Constant } from "@durable-nats/sdk";

describe("retry", () => {
  it("retries on failure and succeeds on third attempt", async () => {
    const client = Client.local({ group: "retry-test" });
    let attempts = 0;

    client.register(
      "flaky",
      async () => {
        attempts++;
        if (attempts < 3) throw new Error(`attempt ${attempts} failed`);
        return `ok on attempt ${attempts}`;
      },
      { retry: new Constant({ maxAttempts: 5, delayMs: 0 }) },
    );

    const handle = await client.workflows.start("flaky-1", "flaky", []);
    const result = await handle.result();

    expect(attempts).toBe(3);
    expect(result).toBe("ok on attempt 3");
  });
});
```

## Testing schedules

```ts
import { describe, it, expect } from "vitest";
import { Client } from "@durable-nats/sdk";

describe("schedules", () => {
  it("creates, retrieves, and deletes a schedule", async () => {
    const client = Client.local({ group: "sched-test" });

    const s = await client.schedules.create({
      id: "daily-job",
      cron: "0 2 * * *",
      promiseTimeout: Date.now() + 86400_000,
    });

    expect(s.id).toBe("daily-job");
    expect(s.cron).toBe("0 2 * * *");

    const fetched = await client.schedules.get("daily-job");
    expect(fetched.id).toBe("daily-job");

    await client.schedules.delete("daily-job");
    await expect(client.schedules.get("daily-job")).rejects.toThrow();
  });
});
```

## Live server tests

Tests gated by `DURABLE_NATS_E2E=1` use a real NATS broker and the
`durable-nats` binary (`cargo build` at the workspace root). They are skipped
by default. `test/helpers/liveHarness.ts` owns the broker and engine for each
run and cleans them up on failure, termination, or SIGKILL. See
[live tests](live-tests.md) for the disposable and existing-broker profiles,
the environment variables, the ownership rules, and the tests that pin them.

```sh
DURABLE_NATS_E2E=1 pnpm exec vitest run test/liveSearch.test.ts
```

`liveSearch.test.ts` drives `promise.search` (state filter, tag filter, cursor
paging) and `replayPending` through `ConnectNetwork` against a real server.

`resourceBoundsLive.test.ts` runs the fixed suspend/resume workload against a
real engine and checks that SDK-side counters return to their starting values.
The offline counterpart and the retained-count fixture are described in
[resource bounds](resource-bounds.md).

`workerRecovery.test.ts` exercises lost mutation replies, matching and
conflicting retries, worker replacement, and interrupted effects. Set
`DURABLE_WORKER_RECOVERY_NATS_URL` to an isolated JetStream broker to run it
through the existing-broker profile without Docker bridge allocation.

```sh
DURABLE_NATS_E2E=1 DURABLE_WORKER_RECOVERY_NATS_URL=nats://127.0.0.1:4225 \
  pnpm exec vitest run test/workerRecovery.test.ts
```
