import { describe, expect, it, vi } from "vitest";
import {
  Client,
  Context,
  FunctionRegistry,
  inspectRetained,
  KeyEntry,
  LocalNetwork,
  Never,
  PayloadProtection,
  ProtectedCodec,
  SignalNamespace,
  Worker,
  base64UrlEncode,
  canonicalEncode,
  redactedReplayPendingSummary,
  replay,
  restoreReceipt,
  runCoroutine,
  type DurablePromise,
  type Effect,
  type PayloadProtectionOptions,
  type RequestEnvelope,
  type ResponseEnvelope,
  type Value,
} from "../src/index.js";
import { AuthenticationFailed, KeyNotFound, UnsupportedEnvelope } from "../src/index.js";
import { VERSION, type PromiseCreateData, type SignalSendData } from "../src/wire.js";
import { workerSubject } from "../src/network.js";

const ORIGIN = "orders";
const SENTINEL = "PROTECTED-SENTINEL-7f3a9c";
const encoder = new TextEncoder();

function key(value: number): Uint8Array {
  return new Uint8Array(32).fill(value);
}

function config(overrides: Partial<PayloadProtectionOptions> = {}): PayloadProtection {
  return new PayloadProtection({
    origins: {
      [ORIGIN]: {
        current: "k2",
        keys: {
          k1: { encryptionKey: key(1), fingerprintKey: key(2), readOnly: true },
          k2: { encryptionKey: key(3), fingerprintKey: key(4) },
        },
      },
    },
    ...overrides,
  });
}

function codec(protection: PayloadProtection = config()): ProtectedCodec {
  return new ProtectedCodec(ORIGIN, protection);
}

function clientNetwork(client: Client): LocalNetwork {
  return (client as unknown as { network: LocalNetwork }).network;
}

async function seedTask(
  network: LocalNetwork,
  taskId: string,
  functionName: string,
  args: unknown[],
  protection: PayloadProtection = config(),
): Promise<number> {
  const protectedCodec = codec(protection);
  const param = await protectedCodec.encodeAsync(args, {
    promiseId: taskId,
    field: "param",
  });
  const action = {
    kind: "promise.create",
    head: { corrId: "", version: VERSION },
    data: {
      id: taskId,
      timeoutAt: Date.now() + 60_000,
      param,
      tags: {
        "workflow:fn": functionName,
        "workflow:target": workerSubject(ORIGIN),
        "workflow:branch": taskId,
        "workflow:origin": ORIGIN,
      },
    },
  };
  const response = await network.send<unknown, { task: { version: number } }>({
    kind: "task.create",
    head: { corrId: "", version: "" },
    data: { pid: "seeder", ttl: 30_000, action },
  });
  await network.send({
    kind: "task.release",
    head: { corrId: "", version: "" },
    data: { id: taskId, version: response.data.task.version },
  });
  return response.data.task.version;
}

function executeMessage(taskId: string, version: number): Uint8Array {
  return encoder.encode(JSON.stringify({
    kind: "execute",
    head: { serverUrl: "" },
    data: { task: { id: taskId, version } },
  }));
}

async function getPromise(
  network: LocalNetwork,
  id: string,
): Promise<DurablePromise> {
  const response = await network.send<{ id: string }, { promise: DurablePromise }>({
    kind: "promise.get",
    head: { corrId: "", version: "" },
    data: { id },
  });
  return response.data.promise;
}

async function startProtectedWorker(
  network: LocalNetwork,
  protection: PayloadProtection,
  register: (worker: Worker) => void,
): Promise<Worker> {
  const worker = Worker.createLocal(network, ORIGIN, "worker", {
    ttl: 2_000,
    payloadProtection: protection,
  });
  register(worker);
  await worker.start();
  return worker;
}

function noClearSentinel(value: unknown): void {
  const rendered = JSON.stringify(value);
  expect(rendered).not.toContain(SENTINEL);
  expect(rendered).not.toContain(base64UrlEncode(encoder.encode(SENTINEL)));
}

describe("protected payload paths", () => {
  it("protects workflow and child params, results, and argument fingerprints", async () => {
    const network = new LocalNetwork();
    const protection = config();
    const childFn = (_ctx: unknown, value: unknown) => ({ echo: value });
    const worker = await startProtectedWorker(network, protection, (current) => {
      current.register("child", childFn);
      current.register("workflow", function* (ctx: any, value: unknown) {
        const childResult = yield* ctx.step(childFn, value);
        return { child: childResult, empty: "", none: null };
      });
    });
    const version = await seedTask(network, "run", "workflow", [SENTINEL]);
    network.publish(workerSubject(ORIGIN), executeMessage("run", version));

    await vi.waitFor(async () => {
      expect((await getPromise(network, "run")).state).toBe("resolved");
    });
    const root = await getPromise(network, "run");
    const child = await getPromise(network, "run.0");
    expect(root.param.headers?.["durable-nats:key-alias"]).toBe("k2");
    expect(root.value.headers?.["durable-nats:key-alias"]).toBe("k2");
    expect(child.param.headers?.["durable-nats:key-alias"]).toBe("k2");
    expect(child.value.headers?.["durable-nats:key-alias"]).toBe("k2");
    expect(child.tags["workflow:args"]).toMatch(/^v1\.k2\./);
    noClearSentinel({ root, child });

    const protectedCodec = codec(protection);
    await expect(protectedCodec.decodeAsync(root.param, {
      promiseId: "run",
      field: "param",
    })).resolves.toEqual([SENTINEL]);
    await expect(protectedCodec.decodeAsync(root.value, {
      promiseId: "run",
      field: "value",
      outcome: "resolved",
    })).resolves.toEqual({ child: { echo: SENTINEL }, empty: "", none: null });
    await expect(protectedCodec.decodeAsync(child.param, {
      promiseId: "run.0",
      field: "param",
    })).resolves.toEqual([SENTINEL]);
    await worker.stop();
  });

  it("protects workflow and child failures", async () => {
    const network = new LocalNetwork();
    const protection = config();
    const logs: string[] = [];
    const spy = vi.spyOn(console, "error").mockImplementation((...args: unknown[]) => {
      logs.push(args.map(String).join(" "));
    });
    const childFn = () => {
      throw new Error(SENTINEL);
    };
    const worker = await startProtectedWorker(network, protection, (current) => {
      current.register("child", childFn, { retry: new Never() });
      current.register("workflow", function* (ctx: any) {
        yield* ctx.step(childFn);
      }, { retry: new Never() });
    });
    const version = await seedTask(network, "run", "workflow", []);
    network.publish(workerSubject(ORIGIN), executeMessage("run", version));

    await vi.waitFor(async () => {
      expect((await getPromise(network, "run")).state).toBe("rejected");
    });
    const root = await getPromise(network, "run");
    const child = await getPromise(network, "run.0");
    expect(root.value.headers?.["workflow:error"]).toBe("application");
    expect(child.value.headers?.["workflow:error"]).toBe("application");
    noClearSentinel({ root: root.value, child: child.value });
    const protectedCodec = codec(protection);
    await expect(protectedCodec.decodeAsync(root.value, {
      promiseId: "run",
      field: "value",
      outcome: "rejected",
    })).resolves.toEqual({ name: "Error", message: SENTINEL });
    await expect(protectedCodec.decodeAsync(child.value, {
      promiseId: "run.0",
      field: "value",
      outcome: "rejected",
    })).resolves.toEqual({ name: "Error", message: SENTINEL });
    expect(logs.join("\n")).not.toContain(SENTINEL);
    spy.mockRestore();
    await worker.stop();
  });

  it("encrypts omitted and explicit null, empty string, object, and array values", async () => {
    const client = Client.local({ group: ORIGIN, payloadProtection: config() });
    const protectedCodec = codec();
    for (const [id, value] of [
      ["null", null],
      ["empty-string", ""],
      ["empty-object", {}],
      ["empty-array", []],
    ] as const) {
      await client.promises.create(id, { timeoutAt: Date.now() + 60_000 });
      await client.promises.resolve(id, value);
      const stored = await client.promises.get(id);
      expect(stored.value.data).toBeTruthy();
      await expect(protectedCodec.decodeAsync(stored.value, {
        promiseId: id,
        field: "value",
        outcome: "resolved",
      })).resolves.toEqual(value);
    }
    await client.close();
  });

  it("seals a create without a param as null and resolves omitted values as null", async () => {
    const client = Client.local({ group: ORIGIN, payloadProtection: config() });
    await client.promises.create("run", { timeoutAt: Date.now() + 60_000 });
    const created = await client.promises.get("run");
    expect(created.param.data).toBeTruthy();
    await expect(codec().decodeAsync(created.param, {
      promiseId: "run",
      field: "param",
    })).resolves.toBeNull();

    await client.promises.resolve("run");
    const resolved = await client.promises.get("run");
    await expect(codec().decodeAsync(resolved.value, {
      promiseId: "run",
      field: "value",
      outcome: "resolved",
    })).resolves.toBeNull();
    await client.close();
  });

  it("seals absent workflow and step results as null", async () => {
    const protection = config();
    const protectedCodec = codec(protection);
    const opened = (promise: DurablePromise) => protectedCodec.decodeAsync(promise.value, {
      promiseId: promise.id,
      field: "value",
      outcome: "resolved",
    });

    const client = Client.local({ group: ORIGIN, payloadProtection: protection });
    client.register("local-void", async () => undefined);
    const handle = await client.run("local-void-run", "local-void", []);
    await expect(handle.result()).resolves.toBeNull();
    await expect(opened(await getPromise(clientNetwork(client), "local-void-run"))).resolves.toBeNull();

    const network = new LocalNetwork();
    const voidChild = () => undefined;
    const worker = await startProtectedWorker(network, protection, (current) => {
      current.register("plain-void", () => undefined);
      current.register("void-child", voidChild);
      current.register("generator-void", function* (ctx: any) {
        yield* ctx.step(voidChild);
      });
    });
    for (const [id, fn] of [["plain-run", "plain-void"], ["generator-run", "generator-void"]]) {
      const version = await seedTask(network, id!, fn!, [], protection);
      network.publish(workerSubject(ORIGIN), executeMessage(id!, version));
    }
    await vi.waitFor(async () => {
      expect((await getPromise(network, "plain-run")).state).toBe("resolved");
      expect((await getPromise(network, "generator-run")).state).toBe("resolved");
    });
    for (const id of ["plain-run", "generator-run", "generator-run.0"]) {
      const promise = await getPromise(network, id);
      expect(promise.state).toBe("resolved");
      await expect(opened(promise)).resolves.toBeNull();
    }
    await worker.stop();
  });

  it("opens a client-created param with the param field", async () => {
    const client = Client.local({ group: ORIGIN, payloadProtection: config() });
    await client.promises.create("run-created", {
      timeoutAt: Date.now() + 60_000,
      param: { func: "workflow", args: [SENTINEL] },
    });
    const stored = await client.promises.get("run-created");
    await expect(codec().decodeAsync(stored.param, {
      promiseId: "run-created",
      field: "param",
    })).resolves.toEqual({ func: "workflow", args: [SENTINEL] });
    await expect(codec().decodeAsync(stored.param, {
      promiseId: "run-created",
      field: "value",
      outcome: "resolved",
    })).rejects.toBeInstanceOf(AuthenticationFailed);
    await client.close();
  });

  it("refuses protected schedule creation before writing", async () => {
    class SpyNetwork extends LocalNetwork {
      readonly kinds: string[] = [];
      override async send<D, R>(env: RequestEnvelope<D>): Promise<ResponseEnvelope<R>> {
        this.kinds.push(env.kind);
        return super.send(env);
      }
    }
    const network = new SpyNetwork();
    const client = Client.local({ group: ORIGIN, payloadProtection: config() });
    const scheduleClient = (client as unknown as {
      schedules: { create(options: unknown): Promise<unknown> };
    }).schedules;
    const networkForClient = clientNetwork(client);
    void networkForClient;
    await expect(scheduleClient.create({
      id: "schedule",
      cron: "* * * * *",
      promiseTimeout: 1000,
      promiseParam: { data: "clear" },
    })).rejects.toMatchObject({ reason: "schedule_binding_unsupported" });
    expect(network.kinds).not.toContain("schedule.create");
    await client.close();
  });

  it("uses deterministic protected signal payloads and refuses prebuilt Values", async () => {
    const payloads: Value[] = [];
    class SignalNetwork extends LocalNetwork {
      override async send<D, R>(env: RequestEnvelope<D>): Promise<ResponseEnvelope<R>> {
        if (env.kind === "signal.send") {
          const data = env.data as SignalSendData;
          payloads.push(data.payload!);
          return {
            kind: env.kind,
            head: { corrId: "", status: 200, version: VERSION },
            data: {
              receipt: {
                inbox: data.inbox,
                signal: data.signal,
                messageId: data.messageId,
                state: "pending",
                payloadHash: "hash",
                sequence: 1,
                deliveryCount: 0,
                generation: 1,
              },
              duplicate: false,
              activeGeneration: 1,
            },
          } as ResponseEnvelope<R>;
        }
        return super.send(env);
      }
    }
    const network = new SignalNetwork();
    const signals = new SignalNamespace(network, codec());
    const options = {
      inbox: "inbox",
      signal: "approval",
      messageId: "message",
      payload: { token: SENTINEL },
    };
    await signals.send(options);
    await signals.send(options);
    expect(payloads).toHaveLength(2);
    expect(payloads[0]).toEqual(payloads[1]);
    noClearSentinel(payloads[0]);
    await expect(signals.send({ ...options, payload: { data: "clear" } }))
      .rejects.toBeInstanceOf(UnsupportedEnvelope);
  });

  it("parks a run when the old read key is missing", async () => {
    const network = new LocalNetwork();
    const oldProtection = new PayloadProtection({
      origins: {
        [ORIGIN]: {
          current: "k1",
          keys: {
            k1: { encryptionKey: key(1), fingerprintKey: key(2) },
            k2: { encryptionKey: key(3), fingerprintKey: key(4), readOnly: true },
          },
        },
      },
    });
    const workerProtection = new PayloadProtection({
      origins: {
        [ORIGIN]: {
          current: "k2",
          keys: { k2: { encryptionKey: key(3), fingerprintKey: key(4) } },
        },
      },
    });
    let calls = 0;
    const worker = await startProtectedWorker(network, workerProtection, (current) => {
      current.register("workflow", () => {
        calls++;
        return "done";
      });
    });
    const version = await seedTask(network, "run", "workflow", [], oldProtection);
    network.publish(workerSubject(ORIGIN), executeMessage("run", version));

    await vi.waitFor(() => {
      expect(worker.parkedTaskReason("run")).toBe("key_not_found");
    });
    expect((await getPromise(network, "run")).state).toBe("pending");
    expect(calls).toBe(0);
    expect(worker.retryAttempt("run")).toBe(0);
    await worker.stop();
  });

  it("parks a run for a wrong key under a known alias", async () => {
    const network = new LocalNetwork();
    const workerProtection = new PayloadProtection({
      origins: {
        [ORIGIN]: {
          current: "k2",
          keys: { k2: { encryptionKey: key(9), fingerprintKey: key(8) } },
        },
      },
    });
    let calls = 0;
    const worker = await startProtectedWorker(network, workerProtection, (current) => {
      current.register("workflow", () => {
        calls++;
      });
    });
    const version = await seedTask(network, "run", "workflow", []);
    network.publish(workerSubject(ORIGIN), executeMessage("run", version));

    await vi.waitFor(() => {
      expect(worker.parkedTaskReason("run")).toBe("authentication_failed");
    });
    expect(calls).toBe(0);
    expect(worker.retryAttempt("run")).toBe(0);
    await worker.stop();
  });

  it("replays with the configured keyring and preserves canonical equality", async () => {
    const client = Client.local({ group: ORIGIN, payloadProtection: config() });
    const registry = new FunctionRegistry();
    const childFn = (_ctx: unknown, value: unknown) => (value as number) + 1;
    const workflow = function* (ctx: any, value: number) {
      return yield* ctx.step(childFn, value);
    };
    registry.register("child", childFn);
    registry.register("workflow", workflow);
    client.register("child", childFn);
    client.register("workflow", workflow);

    const handle = await client.workflows.start("run", "workflow", [1]);
    await expect(handle.result({ timeoutMs: 2_000 })).resolves.toBe(2);
    const report = await import("../src/replay.js").then(({ replay }) => replay({
      network: clientNetwork(client),
      registry,
      rootId: "run",
      payloadProtection: config(),
      origin: ORIGIN,
    }));
    expect(report.outcome).toMatchObject({ type: "completed", value: 2, matchesStored: true });
    await client.close();
  });

  it("throws a typed key error when a client reads an old result without the old key", async () => {
    const oldProtection = new PayloadProtection({
      origins: {
        [ORIGIN]: {
          current: "k1",
          keys: { k1: { encryptionKey: key(1), fingerprintKey: key(2) } },
        },
      },
    });
    const oldCodec = codec(oldProtection);
    const value = await oldCodec.encodeAsync(
      { name: "Interrupted", message: "effect interrupted" },
      {
        promiseId: "run",
        field: "value",
        outcome: "rejected",
        headers: { "workflow:error": "interrupted" },
      },
    );
    const client = Client.local({
      group: ORIGIN,
      payloadProtection: new PayloadProtection({
        origins: {
          [ORIGIN]: {
            current: "k2",
            keys: { k2: { encryptionKey: key(3), fingerprintKey: key(4) } },
          },
        },
      }),
    });
    const handle = await client.promises.create("run", {
      timeoutAt: Date.now() + 60_000,
    });
    const network = clientNetwork(client);
    const promise = await client.promises.get("run");
    await network.send({
      kind: "promise.settle",
      head: { corrId: "", version: "" },
      data: { id: "run", state: "rejected", value },
    });
    expect(promise.state).toBe("pending");
    await expect(handle.result({ timeoutMs: 1_000 }))
      .rejects.toBeInstanceOf(KeyNotFound);
    await client.close();
  });

  it("parks a parent when a preloaded child value was sealed under a missing key", async () => {
    const network = new LocalNetwork();
    const oldProtection = new PayloadProtection({
      origins: {
        [ORIGIN]: {
          current: "k1",
          keys: { k1: { encryptionKey: key(1), fingerprintKey: key(2) } },
        },
      },
    });
    const oldCodec = codec(oldProtection);
    const childParam = await oldCodec.encodeAsync([], {
      promiseId: "run.0",
      field: "param",
    });
    const childValue = await oldCodec.encodeAsync({ secret: SENTINEL }, {
      promiseId: "run.0",
      field: "value",
      outcome: "resolved",
    });
    const now = Date.now();
    await network.send({
      kind: "promise.create",
      head: { corrId: "", version: "" },
      data: {
        id: "run.0",
        timeoutAt: now + 60_000,
        param: childParam,
        tags: {
          "workflow:fn": "childFn",
          "workflow:parent": "run",
          "workflow:branch": "run.0",
        },
      },
    });
    await network.send({
      kind: "promise.settle",
      head: { corrId: "", version: "" },
      data: { id: "run.0", state: "resolved", value: childValue },
    });

    let calls = 0;
    const childFn = () => {
      calls++;
      return "child";
    };
    const worker = await startProtectedWorker(network, new PayloadProtection({
      origins: {
        [ORIGIN]: {
          current: "k2",
          keys: { k2: { encryptionKey: key(3), fingerprintKey: key(4) } },
        },
      },
    }), (current) => {
      current.register("child", childFn);
      current.register("workflow", function* (ctx: any) {
        return yield* ctx.step(childFn);
      });
    });
    const version = await seedTask(network, "run", "workflow", []);
    network.publish(workerSubject(ORIGIN), executeMessage("run", version));

    await vi.waitFor(() => {
      expect(worker.parkedTaskReason("run")).toBe("key_not_found");
    });
    expect(calls).toBe(0);
    expect((await getPromise(network, "run")).state).toBe("pending");
    await worker.stop();
  });

  it("keeps old values readable after rotation and records restore keys", async () => {
    const oldProtection = new PayloadProtection({
      origins: {
        [ORIGIN]: {
          current: "k1",
          keys: {
            k1: { encryptionKey: key(1), fingerprintKey: key(2) },
            k2: { encryptionKey: key(3), fingerprintKey: key(4), readOnly: true },
          },
        },
      },
    });
    const oldCodec = codec(oldProtection);
    const oldValue = await oldCodec.encodeAsync(
      { secret: SENTINEL },
      { promiseId: "old", field: "value" },
    );
    const oldWire = JSON.stringify(oldValue);
    const rotated = codec();
    await expect(rotated.decodeAsync(oldValue, {
      promiseId: "old",
      field: "value",
    })).resolves.toEqual({ secret: SENTINEL });
    expect(JSON.stringify(oldValue)).toBe(oldWire);

    const newValue = await rotated.encodeAsync(
      { secret: "new" },
      { promiseId: "new", field: "value" },
    );
    expect(oldValue.headers?.["durable-nats:key-alias"]).toBe("k1");
    expect(newValue.headers?.["durable-nats:key-alias"]).toBe("k2");
    const receipt = restoreReceipt(ORIGIN, [
      { field: "value", value: oldValue },
      { field: "value", value: newValue },
    ]);
    expect(receipt["requiredKeys"]).toMatchObject([
      { alias: "k1", envelopeVersions: [1], algorithms: ["A256GCM"] },
      { alias: "k2", envelopeVersions: [1], algorithms: ["A256GCM"] },
    ]);
    expect(receipt["oldKeysReadOnly"]).toBe(true);
  });

  it("protects external wait values", async () => {
    const client = Client.local({ group: ORIGIN, payloadProtection: config() });
    await client.waits.resolve("approval", { token: SENTINEL });
    const wait = await client.promises.get("approval");
    expect(wait.value.headers?.["durable-nats:key-alias"]).toBe("k2");
    noClearSentinel(wait.value);
    await expect(codec().decodeAsync(wait.value, {
      promiseId: "approval",
      field: "value",
      outcome: "resolved",
    })).resolves.toEqual({ token: SENTINEL });
    await client.close();
  });

  it("decodes protected signal receive payloads with their receipt identity", async () => {
    const sealed = await codec().encodeAsync(
      { token: SENTINEL },
      {
        promiseId: "signal-context",
        field: "signal",
        signalBinding: (await import("../src/protection.js")).makeSignalBinding(
          "inbox",
          "approval",
          "message",
        ),
      },
    );
    class ReceiveNetwork extends LocalNetwork {
      override async send<D, R>(env: RequestEnvelope<D>): Promise<ResponseEnvelope<R>> {
        if (env.kind !== "signal.receive") return super.send(env);
        return {
          kind: env.kind,
          head: { corrId: "", status: 200, version: VERSION },
          data: {
            message: {
              inbox: "inbox",
              signal: "approval",
              messageId: "message",
              state: "delivered",
              payloadHash: "hash",
              sequence: 1,
              deliveryCount: 1,
              generation: 1,
              payload: sealed,
            },
            waiting: false,
            replay: false,
            activeGeneration: 1,
          },
        } as ResponseEnvelope<R>;
      }
    }
    const signals = new SignalNamespace(new ReceiveNetwork(), codec());
    const result = await signals.receive<{ token: string }>({
      inbox: "inbox",
      signal: "approval",
    });
    expect(result.message?.payload).toEqual({ token: SENTINEL });
  });

  it("keeps replay typed in process while redacting string and JSON output", async () => {
    const client = Client.local({
      group: ORIGIN,
      payloadProtection: config({ failureStacks: true }),
    });
    const registry = new FunctionRegistry();
    const childFn = () => {
      throw new Error("child-secret");
    };
    const workflow = function* (ctx: any) {
      try {
        yield* ctx.step(childFn);
      } catch {
        // The protected child failure is authenticated before it is caught.
      }
      return "root-secret";
    };
    registry.register("child", childFn);
    registry.register("workflow", workflow);
    client.register("child", childFn, { retry: new Never() });
    client.register("workflow", workflow, { retry: new Never() });
    const handle = await client.workflows.start("run", "workflow", []);
    await expect(handle.result({ timeoutMs: 2_000 })).resolves.toBe("root-secret");

    const report = await replay({
      network: clientNetwork(client),
      registry,
      rootId: "run",
      payloadProtection: config({ failureStacks: true }),
      origin: ORIGIN,
    });
    expect(report.outcome).toMatchObject({ type: "completed", value: "root-secret" });
    for (const rendered of [String(report), JSON.stringify(report)]) {
      expect(rendered).not.toContain("root-secret");
      expect(rendered).not.toContain("child-secret");
      expect(rendered).not.toContain("stack");
      expect(rendered).toContain("redacted");
    }
    const summary = redactedReplayPendingSummary({
      fnName: "workflow",
      runs: [report],
      counts: { completed: 1, failed: 0, diverged: 0, "new-effect": 0, frontier: 0 },
      safeToDeploy: true,
      truncated: false,
      inventoryUncertain: false,
    });
    for (const rendered of [String(summary), JSON.stringify(summary)]) {
      expect(rendered).not.toContain("root-secret");
      expect(rendered).not.toContain("child-secret");
      expect(rendered).toContain("redacted");
    }
    await client.close();
  });

  it("rejects a rejected sleep instead of treating it as a successful timer", async () => {
    const network = new LocalNetwork();
    const protectedCodec = codec();
    const rootId = "sleep-run";
    await network.send({
      kind: "promise.create",
      head: { corrId: "", version: "" },
      data: {
        id: rootId,
        timeoutAt: Date.now() + 60_000,
        param: await protectedCodec.encodeAsync([], {
          promiseId: rootId,
          field: "param",
        }),
        tags: { "workflow:fn": "sleeper" },
      },
    });
    const timerId = `${rootId}.0`;
    await network.send({
      kind: "promise.create",
      head: { corrId: "", version: "" },
      data: {
        id: timerId,
        timeoutAt: Date.now() + 60_000,
        param: {},
        tags: {
          "workflow:scope": "global",
          "workflow:branch": timerId,
          "workflow:parent": rootId,
          "workflow:timer": "true",
        },
      },
    });
    const rejection = await protectedCodec.encodeAsync(
      { name: "Error", message: "timer-rejected" },
      {
        promiseId: timerId,
        field: "value",
        outcome: "rejected",
        headers: { "workflow:error": "application" },
      },
    );
    await network.send({
      kind: "promise.settle",
      head: { corrId: "", version: "" },
      data: { id: timerId, state: "rejected", value: rejection },
    });

    const registry = new FunctionRegistry();
    const workflow = function* (ctx: Context): Generator<Effect, unknown, unknown> {
      yield* ctx.sleep(1);
      return "slept";
    };
    const context = new Context({
      corrId: rootId,
      network,
      codec: protectedCodec,
      pid: "pid",
      ttl: 1_000,
      group: ORIGIN,
      registry,
    });
    const result = await runCoroutine(rootId, workflow(context), {
      network,
      codec: protectedCodec,
      pid: "pid",
      ttl: 1_000,
      group: ORIGIN,
      registry,
    });
    expect(result.type).toBe("error");
    if (result.type === "error") {
      expect(String(result.error)).toContain("timer-rejected");
    }
  });

  it("treats lifecycle timeout markers as protocol outcomes without decoding them", async () => {
    const network = new LocalNetwork();
    const protectedCodec = codec();
    const rootId = "lifecycle-run";
    await network.send({
      kind: "promise.create",
      head: { corrId: "", version: "" },
      data: {
        id: rootId,
        timeoutAt: Date.now() + 60_000,
        param: await protectedCodec.encodeAsync([], {
          promiseId: rootId,
          field: "param",
        }),
        tags: { "workflow:fn": "workflow" },
      },
    });
    const childFn = () => "child";
    const childId = `${rootId}.0`;
    await network.send({
      kind: "promise.create",
      head: { corrId: "", version: "" },
      data: {
        id: childId,
        timeoutAt: Date.now() + 60_000,
        param: {},
        tags: {
          "workflow:fn": "childFn",
          "workflow:parent": rootId,
          "workflow:branch": childId,
        },
      },
    });
    const stored = await getPromise(network, childId);
    await network.send({
      kind: "promise.settle",
      head: { corrId: "", version: "" },
      data: { id: childId, state: "rejected", value: {} },
    });
    (stored as { state: string }).state = "rejected_timedout";
    const map = (network as unknown as { promises: Map<string, DurablePromise> }).promises;
    map.set(childId, { ...stored, state: "rejected_timedout", value: {} });

    const registry = new FunctionRegistry();
    registry.register("childFn", childFn);
    const workflow = function* (ctx: Context): Generator<Effect, unknown, unknown> {
      return yield* ctx.step(childFn);
    };
    const context = new Context({
      corrId: rootId,
      network,
      codec: protectedCodec,
      pid: "pid",
      ttl: 1_000,
      group: ORIGIN,
      registry,
    });
    const result = await runCoroutine(rootId, workflow(context), {
      network,
      codec: protectedCodec,
      pid: "pid",
      ttl: 1_000,
      group: ORIGIN,
      registry,
    });
    expect(result.type).toBe("error");
    if (result.type === "error") {
      expect(result.error).toBeInstanceOf(Error);
      expect(String(result.error)).not.toContain("durable-nats:key-alias");
    }
  });

  it("validates authenticated rejection shapes and recursion limits", async () => {
    const protectedCodec = codec();
    const malformed = protectedCodec.sealBytes(
      canonicalEncode({ name: "Broken", message: 7 }),
      {
        promiseId: "run",
        field: "value",
        nonce: new Uint8Array(12),
        extraHeaders: { "workflow:error": "application" },
      },
    );
    await expect(protectedCodec.decodeAsync(malformed.value, {
      promiseId: "run",
      field: "value",
      outcome: "rejected",
    })).rejects.toMatchObject({ reason: "invalid_plaintext" });

    const depth = 2000;
    const raw = new Uint8Array(depth * 5 + 1);
    for (let index = 0; index < depth; index++) {
      raw[index * 5] = 0x05;
      raw[index * 5 + 4] = 1;
    }
    raw[raw.length - 1] = 0x00;
    const deep = protectedCodec.sealBytes(raw, {
      promiseId: "run",
      field: "value",
      nonce: new Uint8Array(12),
    });
    await expect(protectedCodec.decodeAsync(deep.value, {
      promiseId: "run",
      field: "value",
      outcome: "resolved",
    })).rejects.toMatchObject({ reason: "invalid_plaintext" });
  });

  it("rejects a transport origin that differs from the protection origin", () => {
    const ClientConstructor = Client as unknown as new (
      network: LocalNetwork,
      codec: ProtectedCodec,
      group: string,
      pid: string,
      trace: unknown,
      origin: string,
      protection: PayloadProtection,
    ) => Client;
    const network = new LocalNetwork();
    (network as unknown as { origin: string }).origin = "transport";
    expect(() => new ClientConstructor(
      network,
      codec(),
      ORIGIN,
      "pid",
      {},
      ORIGIN,
      config(),
    )).toThrow(/transport origin/);
  });

  it("types failure normalization errors without exposing raw messages", async () => {
    class Unstringifiable extends Error {
      constructor() {
        super("placeholder");
        Object.defineProperty(this, "message", {
          get() {
            throw new Error("stringify-secret");
          },
        });
      }
    }
    const protectedCodec = codec();
    expect(() => protectedCodec.failureObject(new Unstringifiable()))
      .toThrow(expect.objectContaining({ reason: "invalid_plaintext" }));
    try {
      protectedCodec.failureObject(new Unstringifiable());
    } catch (error) {
      expect(String(error)).not.toContain("stringify-secret");
    }

    const network = new LocalNetwork();
    const worker = await startProtectedWorker(network, config(), (current) => {
      current.register("bad", () => {
        throw new Unstringifiable();
      }, { retry: new Never() });
    });
    const version = await seedTask(network, "run", "bad", []);
    network.publish(workerSubject(ORIGIN), executeMessage("run", version));
    await vi.waitFor(() => {
      expect(worker.parkedTaskReason("run")).toBe("invalid_plaintext");
    });
    expect((await getPromise(network, "run")).state).toBe("pending");
    await worker.stop();
  });

  it("uses canonical equality for protected replay results", async () => {
    const client = Client.local({ group: ORIGIN, payloadProtection: config() });
    const registry = new FunctionRegistry();
    const workflow = function* () {
      return 1;
    };
    registry.register("workflow", workflow);
    client.register("workflow", workflow);
    await client.promises.create("run", {
      timeoutAt: Date.now() + 60_000,
      param: [],
      tags: { "workflow:fn": "workflow" },
    });
    await client.promises.resolve("run", true);
    const report = await replay({
      network: clientNetwork(client),
      registry,
      rootId: "run",
      payloadProtection: config(),
      origin: ORIGIN,
    });
    expect(report.outcome).toMatchObject({
      type: "completed",
      matchesStored: false,
    });
    await client.close();
  });

  it("keeps an in-flight marker pending when protected result encoding fails", async () => {
    const network = new LocalNetwork();
    const worker = await startProtectedWorker(network, config(), (current) => {
      current.register("bad", () => {
        const cyclic: unknown[] = [];
        cyclic.push(cyclic);
        return cyclic;
      }, { idempotent: false });
    });
    const version = await seedTask(network, "run", "bad", []);
    network.publish(workerSubject(ORIGIN), executeMessage("run", version));

    await vi.waitFor(() => {
      expect(worker.parkedTaskReason("run")).toBe("invalid_plaintext");
    });
    expect((await getPromise(network, "run")).state).toBe("pending");
    expect((await getPromise(network, "run.inflight.0")).state).toBe("pending");
    await worker.stop();
  });

  it("uses the recorded argument alias when replay follows key rotation", async () => {
    const network = new LocalNetwork();
    const oldProtection = new PayloadProtection({
      origins: {
        [ORIGIN]: {
          current: "k1",
          keys: {
            k1: { encryptionKey: key(1), fingerprintKey: key(2) },
            k2: { encryptionKey: key(3), fingerprintKey: key(4), readOnly: true },
          },
        },
      },
    });
    const childA = (_ctx: unknown, value: unknown) => `a:${String(value)}`;
    const childB = (_ctx: unknown, value: unknown) => `b:${String(value)}`;
    const workflow = function* (ctx: any, value: string) {
      const result = yield* ctx.race([
        ctx.step(childA, value),
        ctx.step(childB, value),
      ]);
      return result.value;
    };
    const registry = new FunctionRegistry();
    registry.register("childA", childA);
    registry.register("childB", childB);
    registry.register("workflow", workflow);

    const oldWorker = await startProtectedWorker(network, oldProtection, (current) => {
      current.register("childA", childA);
      current.register("childB", childB);
      current.register("workflow", workflow);
    });
    const version = await seedTask(network, "run", "workflow", ["value"], oldProtection);
    network.publish(workerSubject(ORIGIN), executeMessage("run", version));
    await vi.waitFor(async () => {
      expect((await getPromise(network, "run")).state).toBe("resolved");
    });
    await oldWorker.stop();

    const report = await replay({
      network,
      registry,
      rootId: "run",
      payloadProtection: config(),
      origin: ORIGIN,
    });
    expect(report.outcome.type).toBe("completed");
    expect(report.outcome).toMatchObject({ matchesStored: true });
  });

  it("authenticates an interrupted child before classifying it", async () => {
    const oldProtection = new PayloadProtection({
      origins: {
        [ORIGIN]: {
          current: "k1",
          keys: { k1: { encryptionKey: key(1), fingerprintKey: key(2) } },
        },
      },
    });
    const oldCodec = codec(oldProtection);
    const interrupted = await oldCodec.encodeFailure(
      { name: "Interrupted", message: "effect interrupted" },
      { promiseId: "run.0", field: "value", errorKind: "interrupted" },
    );
    const network = new LocalNetwork();
    const rootId = "interrupted-run";
    await network.send({
      kind: "promise.create",
      head: { corrId: "", version: "" },
      data: {
        id: rootId,
        timeoutAt: Date.now() + 60_000,
        param: await codec().encodeAsync([], {
          promiseId: rootId,
          field: "param",
        }),
        tags: { "workflow:fn": "workflow" },
      },
    });
    await network.send({
      kind: "promise.create",
      head: { corrId: "", version: "" },
      data: {
        id: `${rootId}.0`,
        timeoutAt: Date.now() + 60_000,
        param: {},
        tags: {
          "workflow:fn": "childFn",
          "workflow:parent": rootId,
          "workflow:branch": `${rootId}.0`,
        },
      },
    });
    await network.send({
      kind: "promise.settle",
      head: { corrId: "", version: "" },
      data: { id: `${rootId}.0`, state: "rejected", value: interrupted },
    });
    const childFn = () => "child";
    const registry = new FunctionRegistry();
    registry.register("childFn", childFn);
    const workflow = function* (ctx: Context): Generator<Effect, unknown, unknown> {
      return yield* ctx.step(childFn);
    };
    const context = new Context({
      corrId: rootId,
      network,
      codec: codec(new PayloadProtection({
        origins: {
          [ORIGIN]: {
            current: "k2",
            keys: { k2: { encryptionKey: key(3), fingerprintKey: key(4) } },
          },
        },
      })),
      pid: "pid",
      ttl: 1_000,
      group: ORIGIN,
      registry,
    });
    await expect(runCoroutine(rootId, workflow(context), {
      network,
      codec: codec(new PayloadProtection({
        origins: {
          [ORIGIN]: {
            current: "k2",
            keys: { k2: { encryptionKey: key(3), fingerprintKey: key(4) } },
          },
        },
      })),
      pid: "pid",
      ttl: 1_000,
      group: ORIGIN,
      registry,
    })).rejects.toBeInstanceOf(KeyNotFound);
  });

  it("redacts inspection values and does not trust an unauthenticated error kind", () => {
    const root: DurablePromise = {
      id: "run",
      state: "rejected",
      param: {},
      value: {
        headers: {
          "durable-nats:key-alias": "k2",
          "workflow:error": "interrupted",
        },
        data: "e30",
      },
      tags: { "workflow:fn": "workflow" },
      timeoutAt: 1,
      createdAt: 0,
    };
    const inspection = inspectRetained({
      rootId: "run",
      observedAt: 0,
      source: {
        get: (id) => id === "run" ? root : undefined,
        callbacks: new Map(),
        taskState: () => undefined,
      },
      protected: true,
    });
    expect(inspection?.reason.outcome).toBe("rejected");
    expect(inspection?.root.value).toContain("redacted");
    expect(inspection?.root.value).not.toContain("e30");
  });

  it("matches protected replay failures structurally", async () => {
    const client = Client.local({ group: ORIGIN, payloadProtection: config() });
    const registry = new FunctionRegistry();
    const workflow = function* () {
      throw new Error("oops");
    };
    registry.register("workflow", workflow);
    client.register("workflow", workflow, { retry: new Never() });
    const handle = await client.workflows.start("run", "workflow", []);
    await expect(handle.result({ timeoutMs: 2_000 })).rejects.toThrow();
    const report = await replay({
      network: clientNetwork(client),
      registry,
      rootId: "run",
      payloadProtection: config(),
      origin: ORIGIN,
    });
    expect(report.outcome).toMatchObject({ type: "failed", matchesStored: true });
    await client.close();
  });
});
