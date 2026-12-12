import { execFile, fork, type ChildProcess } from "node:child_process";
import { randomUUID } from "node:crypto";
import { mkdir, mkdtemp, readFile, rm } from "node:fs/promises";
import { join } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { promisify } from "node:util";
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it } from "vitest";
import { z } from "zod";
import { Handle, InterruptedError, NatsNetwork, NetworkError, PromiseNamespace, ScheduleNamespace, defaultCodec, workerSubject } from "../src/index.ts";
import type { DurablePromise, PromiseCreateData, RequestEnvelope, Task } from "../src/index.ts";
import type { Schedule, ScheduleCreateData, TaskAcquireData } from "../src/wire.ts";
import { cleanupFixture } from "./helpers/natsFixture.ts";
import { createLiveRun } from "./helpers/liveHarness.ts";

const SDK_ROOT = fileURLToPath(new URL("../", import.meta.url));
const ENGINE = fileURLToPath(new URL("../../../target/debug/durable-nats", import.meta.url));
const WORKER = fileURLToPath(new URL("./helpers/recoveryWorker.mjs", import.meta.url));
const WAIT = { timeout: 15_000, interval: 50 };
const HEAD = { corrId: "", version: "" };
const ROOT_TTL = 60_000;
const SHORT_LEASE = 3_000;
const LONG_LEASE = 15_000;
const DISCARDED_REPLY = "fixture discarded successful mutation reply";
const EXTERNAL_BROKER_URL = z.string().url().optional().parse(process.env["DURABLE_WORKER_RECOVERY_NATS_URL"]);
if (EXTERNAL_BROKER_URL) {
  process.env["DURABLE_NATS_LIVE_NATS_URL"] = EXTERNAL_BROKER_URL;
  process.env["DURABLE_NATS_LIVE_NATS_ANONYMOUS"] ??= "1";
}

const taskVersion = z.object({ id: z.string(), version: z.number().int() });
const workerEvent = z.discriminatedUnion("event", [
  z.object({ event: z.literal("ready") }),
  z.object({ event: z.literal("handler") }),
  z.object({ event: z.literal("effect") }),
  taskVersion.extend({ event: z.literal("acquired") }),
  taskVersion.extend({ event: z.literal("fulfill"), status: z.number().int(), dropped: z.boolean() }),
]);
type WorkerEvent = z.infer<typeof workerEvent>;
type WorkerMode = "stale" | "replacement" | "drop-reply" | "unsafe";

function trackWorker(process: ChildProcess) {
  const events: WorkerEvent[] = [];
  let diagnostics = "";
  let failure: Error | undefined;
  process.stderr?.on("data", (bytes: Buffer) => { diagnostics = (diagnostics + bytes.toString()).slice(-4096); });
  process.on("error", (error) => { failure = error; });
  process.on("message", (message) => {
    const result = workerEvent.safeParse(message);
    if (result.success) events.push(result.data);
    else failure = result.error;
  });
  return {
    process,
    events,
    async waitFor<E extends WorkerEvent["event"]>(type: E): Promise<Extract<WorkerEvent, { event: E }>> {
      const find = () => events.find((event): event is Extract<WorkerEvent, { event: E }> => event.event === type);
      await expect.poll(() => {
        if (failure) throw failure;
        if (process.exitCode !== null || process.signalCode !== null) {
          throw new Error(`worker exited while waiting for ${type}: ${diagnostics}`);
        }
        return find();
      }, { ...WAIT, message: `worker ${process.pid} should report ${type}` }).toBeDefined();
      return find()!;
    },
    finish() { process.send("finish"); },
  };
}

async function discardSuccessfulReply<D>(network: NatsNetwork, request: RequestEnvelope<D>): Promise<never> {
  const response = await network.send(request);
  z.object({ head: z.object({ status: z.literal(200) }) }).parse(response);
  throw new NetworkError(DISCARDED_REPLY);
}

// Set DURABLE_WORKER_RECOVERY_NATS_URL to an isolated JetStream broker when
// Docker's bridge address pool is unavailable. The test owns only the engine,
// workers, and connections in that mode.
describe.skipIf(process.env["DURABLE_NATS_E2E"] !== "1")("durable worker recovery through JetStream", () => {
  const live = createLiveRun();
  let workspace: string | undefined;
  let sdk: string;
  let url: string;
  const workers: ChildProcess[] = [];
  const connections: NatsNetwork[] = [];

  beforeAll(async () => {
    await mkdir(join(SDK_ROOT, ".worker-tests"), { recursive: true });
    workspace = await mkdtemp(join(SDK_ROOT, ".worker-tests", "worker-recovery-"));
    const outDir = join(workspace, "sdk");
    await promisify(execFile)(process.execPath, ["node_modules/typescript/bin/tsc", "--outDir", outDir], {
      cwd: SDK_ROOT,
      timeout: 20_000,
    });
    sdk = pathToFileURL(join(outDir, "index.js")).href;

    const engine = await live.start();
    if (!engine) return;
    url = engine.natsUrl;
  });

  beforeEach((context) => live.skipIfUnavailable(context));

  afterEach(async () => {
    await cleanupFixture({ servers: workers.splice(0), connections: connections.splice(0).map((network) => () => network.close()) });
  });

  afterAll(async () => {
    try {
      await live.close();
    } finally {
      if (workspace) await rm(workspace, { recursive: true, force: true });
    }
  });

  async function startWorker(group: string, pid: string, mode: WorkerMode, ttl: number) {
    const receipt = join(workspace!, `${group}.receipt`);
    const child = fork(WORKER, [JSON.stringify({ sdk, url, group, pid, mode, ttl, receipt })], {
      execArgv: [],
      stdio: ["ignore", "ignore", "pipe", "ipc"],
    });
    workers.push(child);
    const worker = trackWorker(child);
    await worker.waitFor("ready");
    return { ...worker, receipt };
  }

  async function connect(group: string): Promise<NatsNetwork> {
    const network = await NatsNetwork.connect({ url }, group);
    connections.push(network);
    return network;
  }

  async function workflow(group: string) {
    const network = await connect(group);
    const id = `${group}-workflow`;
    const promises = new PromiseNamespace(network, defaultCodec);
    await network.send<PromiseCreateData, { promise: DurablePromise }>({
      kind: "promise.create",
      head: HEAD,
      data: {
        id,
        timeoutAt: Date.now() + ROOT_TTL,
        param: defaultCodec.encode([]),
        tags: { "workflow:target": `nats://${workerSubject(group)}`, "workflow:fn": "recover" },
      },
    });
    return {
      id,
      network,
      get: () => promises.get(id),
      getMarker: () => promises.get(`${id}.inflight.0`),
      async task() {
        const response = await network.send<{ id: string }, { task: Task }>({ kind: "task.get", head: HEAD, data: { id } });
        return response.data.task;
      },
    };
  }

  it("rejects late fulfillment from a worker after a replacement takes its lease", async () => {
    const group = "stale-worker";
    const old = await startWorker(group, "old", "stale", SHORT_LEASE);
    const run = await workflow(group);
    const original = await old.waitFor("acquired");
    await old.waitFor("handler");
    expect(original.id).toBe(run.id);

    const replacement = await startWorker(group, "new", "replacement", LONG_LEASE);
    const current = await replacement.waitFor("acquired");
    await replacement.waitFor("handler");
    expect(current).toMatchObject({ id: run.id, version: original.version + 1 });
    expect(await run.task()).toMatchObject({ state: "acquired", version: current.version, pid: "new" });

    old.finish();
    expect(await old.waitFor("fulfill")).toMatchObject({ id: run.id, version: original.version, status: 409 });
    expect((await run.get()).state).toBe("pending");

    replacement.finish();
    expect(await replacement.waitFor("fulfill")).toMatchObject({ id: run.id, version: current.version, status: 200 });
    const result = await run.get();
    expect(result.state).toBe("resolved");
    expect(defaultCodec.decode(result.value)).toBe("new");
  });

  it("completes on the surviving worker after the lease holder is killed", async () => {
    const group = "abrupt-worker-loss";
    const original = await startWorker(group, "first", "replacement", SHORT_LEASE);
    const run = await workflow(group);
    const acquired = await original.waitFor("acquired");
    await original.waitFor("handler");

    const survivor = await startWorker(group, "survivor", "replacement", LONG_LEASE);
    expect(original.process.kill("SIGKILL")).toBe(true);
    await expect.poll(() => original.process.signalCode, WAIT).toBe("SIGKILL");

    const recovered = await survivor.waitFor("acquired");
    expect(recovered).toMatchObject({ id: run.id, version: acquired.version + 1 });
    await survivor.waitFor("handler");
    survivor.finish();

    expect(await survivor.waitFor("fulfill")).toMatchObject({
      id: run.id,
      version: recovered.version,
      status: 200,
    });
    const result = await run.get();
    expect(result.state).toBe("resolved");
    expect(defaultCodec.decode(result.value)).toBe("survivor");
  });

  it("recovers the committed result by promise ID when the worker's reply is lost", async () => {
    const group = "lost-fulfillment";
    const worker = await startWorker(group, "committed", "drop-reply", LONG_LEASE);
    const run = await workflow(group);
    const acquired = await worker.waitFor("acquired");
    await worker.waitFor("handler");
    worker.finish();
    expect(await worker.waitFor("fulfill")).toMatchObject({ id: run.id, version: acquired.version, status: 200, dropped: true });

    const committed = await run.get();
    expect(committed.state).toBe("resolved");
    expect(defaultCodec.decode(committed.value)).toBe("committed");
    await expect(run.network.send({
      kind: "task.fulfill",
      head: HEAD,
      data: {
        id: run.id,
        version: acquired.version,
        action: {
          kind: "promise.settle",
          head: HEAD,
          data: { id: run.id, state: "resolved", value: defaultCodec.encode("overwrite") },
        },
      },
    })).rejects.toMatchObject({ response: { head: { status: 409 } } });
    expect(await run.get()).toEqual(committed);
    expect(await run.task()).toMatchObject({ state: "fulfilled", version: acquired.version });
    expect(worker.events.filter(({ event }) => event === "handler")).toHaveLength(1);
  });

  it("reads a committed promise create after reply loss and returns its record for either retry intent", async () => {
    const group = "lost-promise-create";
    const network = await connect(group);
    const reader = new PromiseNamespace(await connect(group), defaultCodec);
    const data: PromiseCreateData = {
      id: "promise",
      timeoutAt: Date.now() + ROOT_TTL,
      param: defaultCodec.encode("original"),
      tags: { intent: "original" },
    };
    const request: RequestEnvelope<PromiseCreateData> = { kind: "promise.create", head: HEAD, data };
    await expect(discardSuccessfulReply(network, request)).rejects.toThrow(DISCARDED_REPLY);

    const original = await reader.get(data.id);
    expect(original).toMatchObject({ ...data, state: "pending" });
    const conflicting = { ...data, param: defaultCodec.encode("conflict"), tags: { intent: "conflict" } };
    expect((await network.send<PromiseCreateData, { promise: DurablePromise }>(request)).data.promise).toEqual(original);
    const retry = await network.send<PromiseCreateData, { promise: DurablePromise }>({ ...request, data: conflicting });
    expect(retry.head.status).toBe(200);
    expect(retry.data.promise).toEqual(original);
    expect(await reader.get(data.id)).toEqual(original);
  });

  it("reads the committed task owner after acquire reply loss and rejects retries using the offered version", async () => {
    const group = "lost-task-acquire";
    const run = await workflow(group);
    const owner = await connect(group);
    const offered = await run.task();
    expect(offered.state).toBe("pending");
    const data: TaskAcquireData = { id: run.id, version: offered.version, pid: "original", ttl: LONG_LEASE };
    const request: RequestEnvelope<TaskAcquireData> = { kind: "task.acquire", head: HEAD, data };
    await expect(discardSuccessfulReply(owner, request)).rejects.toThrow(DISCARDED_REPLY);

    const acquired = await run.task();
    expect(acquired).toMatchObject({ id: run.id, state: "acquired", version: offered.version + 1, pid: data.pid });
    await expect(owner.send(request)).rejects.toMatchObject({ response: { head: { status: 409 } } });
    await expect(owner.send({ ...request, data: { ...data, pid: "conflict" } })).rejects.toMatchObject({ response: { head: { status: 409 } } });
    expect(await run.task()).toEqual(acquired);
    expect((await run.get()).state).toBe("pending");
  });

  it("reads a committed schedule create or delete after the corresponding reply is lost", async () => {
    const group = "lost-schedule-mutation";
    const network = await connect(group);
    const reader = new ScheduleNamespace(await connect(group));
    const data: ScheduleCreateData = {
      id: "schedule",
      cron: "0 0 1 1 *",
      promiseId: "original/{{.timestamp}}",
      promiseTimeout: ROOT_TTL,
      promiseParam: defaultCodec.encode("original"),
      promiseTags: { intent: "original" },
    };
    const create: RequestEnvelope<ScheduleCreateData> = { kind: "schedule.create", head: HEAD, data };
    await expect(discardSuccessfulReply(network, create)).rejects.toThrow(DISCARDED_REPLY);

    const original = await reader.get(data.id);
    expect(original).toMatchObject(data);
    const conflicting = { ...data, cron: "0 0 2 1 *", promiseId: "conflict/{{.timestamp}}" };
    expect((await network.send<ScheduleCreateData, { schedule: Schedule }>(create)).data.schedule).toEqual(original);
    const retry = await network.send<ScheduleCreateData, { schedule: Schedule }>({ ...create, data: conflicting });
    expect(retry.head.status).toBe(200);
    expect(retry.data.schedule).toEqual(original);
    expect(await reader.get(data.id)).toEqual(original);

    const remove = { kind: "schedule.delete", head: HEAD, data: { id: data.id } };
    await expect(discardSuccessfulReply(network, remove)).rejects.toThrow(DISCARDED_REPLY);
    await expect(reader.get(data.id)).rejects.toMatchObject({ response: { head: { status: 404 } } });
    await expect(network.send(remove)).rejects.toMatchObject({ response: { head: { status: 404 } } });
  });

  it("interrupts an unsafe delivery after process loss without repeating its effect", async () => {
    const group = "interrupted-effect";
    const original = await startWorker(group, "first", "unsafe", SHORT_LEASE);
    const run = await workflow(group);
    const acquired = await original.waitFor("acquired");
    await original.waitFor("effect");
    expect(await readFile(original.receipt, "utf8")).toBe("first\n");
    expect((await run.getMarker()).state).toBe("pending");
    expect((await run.get()).state).toBe("pending");

    expect(original.process.kill("SIGKILL")).toBe(true);
    await expect.poll(() => original.process.signalCode, WAIT).toBe("SIGKILL");

    const replacement = await startWorker(group, "second", "unsafe", LONG_LEASE);
    expect(await replacement.waitFor("acquired")).toMatchObject({ id: run.id, version: acquired.version + 1 });
    expect(await replacement.waitFor("fulfill")).toMatchObject({ id: run.id, version: acquired.version + 1, status: 200 });
    const result = await run.get();
    expect(result.state).toBe("rejected");
    expect(result.value.headers?.["workflow:error"]).toBe("interrupted");
    const promises = new PromiseNamespace(run.network, defaultCodec);
    const handle = new Handle(run.id, promises, defaultCodec, run.network);
    const waiting = handle.result();
    await expect(waiting).rejects.toBeInstanceOf(InterruptedError);
    await expect(waiting).rejects.toMatchObject({ childId: run.id });
    await expect.poll(async () => (await run.getMarker()).state, WAIT).toBe("resolved");
    expect(replacement.events.some(({ event }) => event === "handler" || event === "effect")).toBe(false);
    expect(await readFile(original.receipt, "utf8")).toBe("first\n");
  });
});
