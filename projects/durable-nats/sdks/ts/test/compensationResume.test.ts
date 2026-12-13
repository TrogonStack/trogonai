import { describe, expect, it } from "vitest";
import {
  AuthenticationFailed,
  Client,
  CompensationPlan,
  Context,
  FunctionRegistry,
  InfrastructureError,
  Never,
  PayloadProtection,
  ProtectedCodec,
  runCoroutine,
  type CoroutineResult,
  type LocalNetwork,
  type Value,
} from "../src/index.js";

const ORIGIN = "orders";
const SENTINEL = "RESUME-PROTECTED-SECRET";

function key(value: number): Uint8Array {
  return new Uint8Array(32).fill(value);
}

function config(): PayloadProtection {
  return new PayloadProtection({
    origins: {
      [ORIGIN]: {
        current: "k2",
        keys: {
          k2: { encryptionKey: key(3), fingerprintKey: key(4) },
        },
      },
    },
  });
}

function codec(protection: PayloadProtection = config()): ProtectedCodec {
  return new ProtectedCodec(ORIGIN, protection);
}

function clientNetwork(client: Client): LocalNetwork {
  return (client as unknown as { network: LocalNetwork }).network;
}

async function startRun(client: Client, runId: string): Promise<void> {
  await client.promises.create(runId, {
    timeoutAt: Date.now() + 60_000,
    param: [],
    tags: {
      "workflow:fn": "workflow",
      "workflow:target": "workers.test",
      "workflow:branch": runId,
    },
  });
}

async function acquire(client: Client, runId: string, version: number) {
  const response = await clientNetwork(client).send<
    unknown,
    { task: { version: number } }
  >({
    kind: "task.acquire",
    head: { corrId: "", version: "" },
    data: { id: runId, version, pid: "worker", ttl: 30_000 },
  });
  return response.data.task.version;
}

function registryFor(
  release: (ctx: Context) => unknown,
  failureChild: "charge" | "reserve",
): { registry: FunctionRegistry; workflow: (ctx: Context) => Generator<any, unknown, unknown> } {
  const reserve = () => "seat";
  const charge = () => {
    throw new Error(SENTINEL);
  };
  const workflow = function* (ctx: Context): Generator<any, unknown, unknown> {
    const reserveChildId = ctx.nextChildId();
    yield* ctx.step(reserve);
    const chargeChildId = ctx.nextChildId();
    try {
      yield* ctx.step(charge);
    } catch (failure) {
      const plan = CompensationPlan.empty().add({
        actionKey: "release",
        targetChildId: reserveChildId,
        run: release,
      });
      return yield* ctx.compensate(plan, {
        failure,
        failureChildId:
          failureChild === "charge" ? chargeChildId : reserveChildId,
      });
    }
    return "booked";
  };
  const registry = new FunctionRegistry();
  registry.register("reserve", reserve);
  registry.register("charge", charge, { retry: new Never() });
  registry.register("release", release);
  registry.register("workflow", workflow);
  return { registry, workflow };
}

async function runAttempt(
  client: Client,
  runId: string,
  registry: FunctionRegistry,
  workflow: (ctx: Context) => Generator<any, unknown, unknown>,
  taskVersion: number,
): Promise<CoroutineResult> {
  const network = clientNetwork(client);
  const protectedCodec = codec();
  const ctx = new Context({
    corrId: runId,
    network,
    codec: protectedCodec,
    pid: "worker",
    ttl: 30_000,
    group: ORIGIN,
    registry,
  });
  return runCoroutine(runId, workflow(ctx), {
    network,
    codec: protectedCodec,
    pid: "worker",
    ttl: 30_000,
    group: ORIGIN,
    registry,
    taskVersion,
  });
}

function tamper(value: Value): Value {
  const envelope = JSON.parse(
    Buffer.from(value.data!, "base64url").toString("utf8"),
  ) as { ciphertext: string };
  envelope.ciphertext = `${envelope.ciphertext.startsWith("A") ? "B" : "A"}${envelope.ciphertext.slice(1)}`;
  return {
    ...value,
    data: Buffer.from(JSON.stringify(envelope), "utf8").toString("base64url"),
  };
}

describe("protected compensation resume", () => {
  it("reuses the stored child failure when a resumed attempt begins again", async () => {
    const client = Client.local({ group: ORIGIN, payloadProtection: config() });
    const runId = "run-resume-child";
    await startRun(client, runId);
    expect(await acquire(client, runId, 0)).toBe(1);
    const childId = `${runId}.1`;
    await client.promises.create(childId, { timeoutAt: Date.now() + 60_000 });
    await client.promises.reject(childId, new Error(SENTINEL));
    const { registry, workflow } = registryFor(() => undefined, "charge");

    const first = await runAttempt(client, runId, registry, workflow, 1);
    expect(first.type).not.toBe("error");
    const stored = (await client.getCompensation(runId)).record.originalFailure;
    expect(stored.childId).toBe(childId);

    const second = await runAttempt(client, runId, registry, workflow, 2);
    expect(second.type).not.toBe("error");
    const current = (await client.getCompensation(runId)).record.originalFailure;
    expect(current.childId).toBe(stored.childId);
    expect(current.value).toEqual(stored.value);
    await expect(codec().decodeAsync(current.value, {
      promiseId: runId,
      field: "value",
      outcome: "rejected",
    })).resolves.toEqual(expect.objectContaining({
      message: expect.stringContaining(SENTINEL),
    }));
    await client.close();
  });

  it("reuses the stored workflow failure on the fallback path", async () => {
    const client = Client.local({ group: ORIGIN, payloadProtection: config() });
    const runId = "run-resume-fallback";
    await startRun(client, runId);
    await acquire(client, runId, 0);
    const { registry, workflow } = registryFor(() => undefined, "reserve");

    const first = await runAttempt(client, runId, registry, workflow, 1);
    expect(first.type).not.toBe("error");
    const stored = (await client.getCompensation(runId)).record.originalFailure;
    expect(stored.childId).toBe(`${runId}.0`);

    const second = await runAttempt(client, runId, registry, workflow, 2);
    expect(second.type).not.toBe("error");
    const current = (await client.getCompensation(runId)).record.originalFailure;
    expect(current.childId).toBe(stored.childId);
    expect(current.value).toEqual(stored.value);
    await client.close();
  });

  it("reuses the stored failure when the coroutine resumes in the same lease", async () => {
    const client = Client.local({ group: ORIGIN, payloadProtection: config() });
    const runId = "run-resume-same-lease";
    await startRun(client, runId);
    await acquire(client, runId, 0);
    const childId = `${runId}.1`;
    await client.promises.create(childId, { timeoutAt: Date.now() + 60_000 });
    await client.promises.reject(childId, new Error(SENTINEL));
    const { registry, workflow } = registryFor(() => undefined, "charge");

    const first = await runAttempt(client, runId, registry, workflow, 1);
    expect(first.type).not.toBe("error");
    const stored = (await client.getCompensation(runId)).record.originalFailure;

    const second = await runAttempt(client, runId, registry, workflow, 1);
    expect(second.type).not.toBe("error");
    const current = (await client.getCompensation(runId)).record.originalFailure;
    expect(current.value).toEqual(stored.value);
    await client.close();
  });

  it("propagates a non-not-found compensation read failure", async () => {
    const client = Client.local({ group: ORIGIN, payloadProtection: config() });
    const runId = "run-resume-read-error";
    await startRun(client, runId);
    await acquire(client, runId, 0);
    const childId = `${runId}.1`;
    await client.promises.create(childId, { timeoutAt: Date.now() + 60_000 });
    await client.promises.reject(childId, new Error(SENTINEL));
    const { registry, workflow } = registryFor(() => undefined, "charge");
    expect((await runAttempt(client, runId, registry, workflow, 1)).type).not.toBe(
      "error",
    );

    const network = clientNetwork(client);
    const originalSend = network.send.bind(network);
    const readFailure = Object.assign(new Error("compensation read failed"), {
      status: 500,
    });
    let beginCalls = 0;
    network.send = (async (env: { kind: string }, options?: unknown) => {
      if (env.kind === "compensation.get") throw readFailure;
      if (env.kind === "compensation.begin") beginCalls += 1;
      return originalSend(env as never, options as never);
    }) as typeof network.send;
    try {
      const rejection = await runAttempt(
        client,
        runId,
        registry,
        workflow,
        2,
      ).catch((error: unknown) => error);
      expect(rejection).toBeInstanceOf(InfrastructureError);
      expect((rejection as Error).cause).toBe(readFailure);
      expect(beginCalls).toBe(0);
    } finally {
      network.send = originalSend;
    }
    await client.close();
  });

  it("authenticates the reused failure under the root run id", async () => {
    const client = Client.local({ group: ORIGIN, payloadProtection: config() });
    const runId = "run-resume-auth";
    await startRun(client, runId);
    await acquire(client, runId, 0);
    const childId = `${runId}.1`;
    await client.promises.create(childId, { timeoutAt: Date.now() + 60_000 });
    await client.promises.reject(childId, new Error(SENTINEL));
    const { registry, workflow } = registryFor(() => undefined, "charge");
    expect((await runAttempt(client, runId, registry, workflow, 1)).type).not.toBe(
      "error",
    );

    const network = clientNetwork(client);
    const internals = network as unknown as {
      compensations: Map<string, { originalFailure: { value: Value } }>;
    };
    const stored = internals.compensations.get(runId);
    expect(stored).toBeDefined();
    stored!.originalFailure.value = tamper(stored!.originalFailure.value);

    await expect(
      runAttempt(client, runId, registry, workflow, 2),
    ).rejects.toBeInstanceOf(AuthenticationFailed);
    await client.close();
  });
});
