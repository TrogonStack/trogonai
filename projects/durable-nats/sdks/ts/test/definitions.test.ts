import { describe, expect, it, vi } from "vitest";
import { z } from "zod";
import {
  Client,
  Exponential,
  FunctionRegistry,
  LocalNetwork,
  Worker,
  defaultCodec,
  defineWorkflow,
} from "../src/index.ts";
import type { DurablePromise, PromiseCreateData, Value } from "../src/wire.ts";
import type { Network } from "../src/network.ts";
import { executeMessage, getPromise, SpyNetwork } from "./helpers/replayHarness.ts";

describe("typed workflow registration", () => {
  it("keeps the first handler when the same definition object is registered twice", () => {
    const registry = new FunctionRegistry();
    const definition = defineWorkflow<number, number>("typed.same");
    const first = (): string => "first";

    registry.registerDefinition(definition, first);
    registry.registerDefinition(definition, () => "second");

    expect(registry.get(definition.name)?.fn).toBe(first);
  });

  it("rejects two different definitions with the same name", () => {
    const registry = new FunctionRegistry();
    const first = defineWorkflow<number, number>("typed.conflict");
    const second = defineWorkflow<number, number>("typed.conflict");

    registry.registerDefinition(first, () => 1);

    expect(() => registry.registerDefinition(second, () => 2)).toThrow(
      /a different workflow definition is already registered/,
    );
  });

  it("rejects a typed definition under a string-registered name", () => {
    const registry = new FunctionRegistry();
    const definition = defineWorkflow<number, number>("typed.string-collision");

    registry.register(definition.name, () => 1);

    expect(() => registry.registerDefinition(definition, () => 2)).toThrow(
      /already used by a string-based registration/,
    );
  });

  it("rejects a string registration under a typed definition name", () => {
    const registry = new FunctionRegistry();
    const definition = defineWorkflow<number, number>("typed.reverse-collision");

    registry.registerDefinition(definition, () => 1);

    expect(() => registry.register(definition.name, () => 2)).toThrow(
      /a typed workflow definition is already registered/,
    );
  });

  it("preserves string registration overwrite behavior", () => {
    const registry = new FunctionRegistry();

    registry.register("legacy.overwrite", () => 1);
    registry.register("legacy.overwrite", () => 2);

    expect(registry.get("legacy.overwrite")?.fn()).toBe(2);
  });

  it("applies the same duplicate semantics through Worker.register", () => {
    const worker = Worker.createLocal(new LocalNetwork(), "typed-duplicates", "pid");
    const definition = defineWorkflow<number, number>("typed.worker-duplicate");
    const other = defineWorkflow<number, number>("typed.worker-duplicate");
    const handler = (): number => 1;

    worker.register(definition, handler);

    expect(() => worker.register(definition, handler)).not.toThrow();
    expect(() => worker.register(other, handler)).toThrow(
      /a different workflow definition is already registered/,
    );
  });
});

describe("typed workflow compatibility", () => {
  it("runs string starts against typed registrations", async () => {
    const client = Client.local();
    const definition = defineWorkflow({
      name: "typed.string-start",
      handler: async (_ctx, input: { value: number }) => input.value * 2,
    });
    client.register(definition);

    try {
      const handle = await client.workflows.start(
        "string-to-typed",
        definition.name,
        [{ value: 21 }],
      );
      await expect(handle.result()).resolves.toBe(42);
    } finally {
      await client.close();
    }
  });

  it("runs typed starts against string registrations", async () => {
    const client = Client.local();
    const definition = defineWorkflow<{ value: number }, number>("typed.dynamic-start");
    client.register(definition.name, async (_ctx, input: unknown) => {
      return (input as { value: number }).value + 1;
    });

    try {
      const handle = await client.workflows.start("typed-to-string", definition, { value: 41 });
      await expect(handle.result()).resolves.toBe(42);
    } finally {
      await client.close();
    }
  });

  it("passes parsed schema output to the handler", async () => {
    const client = Client.local();
    const schema = z.object({
      value: z.string().transform((value) => value.trim()),
    });
    const definition = defineWorkflow({
      name: "typed.schema",
      validate: schema,
      handler: async (_ctx, input) => input.value,
    });
    client.register(definition);

    try {
      const handle = await client.workflows.start("schema-input", definition, {
        value: "  normalized  ",
      });
      await expect(handle.result()).resolves.toBe("normalized");
    } finally {
      await client.close();
    }
  });

  it("does not reject at the client before the local execution boundary", async () => {
    const client = Client.local();
    const definition = defineWorkflow<{ value: string }, string>("typed.client-boundary", {
      validate: () => false,
    });
    client.register(definition, async (_ctx, input) => input.value);

    try {
      const handle = await client.workflows.start(
        "client-boundary",
        definition,
        { value: 123 } as unknown as { value: string },
      );
      await expect(handle.result()).rejects.toThrow(/input validation failed/);
    } finally {
      await client.close();
    }
  });
});

describe("typed workflow input boundary", () => {
  it("rejects invalid wire input before user code without releasing the task", async () => {
    const network = new SpyNetwork();
    const group = "typed-validation";
    const id = "typed-validation-1";
    let calls = 0;
    const definition = defineWorkflow({
      name: "typed.validated",
      validate: (input): input is { orderId: string } =>
        typeof input === "object"
        && input !== null
        && typeof (input as { orderId?: unknown }).orderId === "string",
      handler: async (_ctx, input) => {
        calls++;
        return input.orderId;
      },
    });
    const worker = Worker.createLocal(network, group, "typed-validation-pid");
    worker.register(definition, {
      retry: new Exponential({ maxAttempts: 3, baseDelayMs: 0 }),
    });
    await worker.start();

    try {
      await createReleasedTask(
        network,
        id,
        definition.name,
        group,
        defaultCodec.encode([{ orderId: 123 }]),
      );
      network.kinds.length = 0;
      network.publish(`workers.${group}`, executeMessage(id, 1));

      await vi.waitFor(async () => {
        expect((await getPromise(network, id))?.state).toBe("rejected");
      });

      const settled = await getPromise(network, id);
      expect(settled?.value.headers?.["workflow:error"]).toBe("invalid_input");
      expect(JSON.parse(settled?.value.headers?.["error"] ?? "{}")).toMatchObject({
        name: "WorkflowInputValidationError",
      });
      expect(calls).toBe(0);
      expect(network.kinds).not.toContain("task.release");
    } finally {
      await worker.stop();
    }
  });
});

async function createReleasedTask(
  network: Network,
  id: string,
  functionName: string,
  group: string,
  param: Value,
): Promise<void> {
  const action = {
    kind: "promise.create",
    head: { corrId: "", version: "" },
    data: {
      id,
      timeoutAt: Date.now() + 60_000,
      param,
      tags: {
        "workflow:fn": functionName,
        "workflow:target": `workers.${group}`,
      },
    },
  } satisfies { kind: string; head: { corrId: string; version: string }; data: PromiseCreateData };
  const response = await network.send<unknown, { task: { version: number } }>({
    kind: "task.create",
    head: { corrId: "", version: "" },
    data: { pid: "typed-starter", ttl: 30_000, action },
  });
  await network.send({
    kind: "task.release",
    head: { corrId: "", version: "" },
    data: { id, version: response.data.task.version },
  });
}
