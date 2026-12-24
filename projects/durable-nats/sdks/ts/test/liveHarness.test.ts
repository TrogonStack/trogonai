import { spawn as spawnProcess } from "node:child_process";
import { EventEmitter } from "node:events";
import { appendFileSync, existsSync, readFileSync } from "node:fs";
import { createServer } from "node:net";
import { mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, describe, expect, it } from "vitest";
import {
  ANONYMOUS_ENV,
  BINARY_ENV,
  DOCKER_ENV,
  IMAGE_ENV,
  ENGINE_TERM_GRACE_MS,
  LiveCleanupError,
  LiveHarness,
  LivePrerequisiteError,
  LiveRequiredError,
  NATS_URL_ENV,
  RECORD_ENV,
  REQUIRED_ENV,
  cleanupRecord,
  defaultDeps,
  engineResources,
  inspectOwnedContainer,
  loadCredentials,
  newRunId,
  processMatches,
  readRunRecord,
  redactUrl,
  removeOwnedContainer,
  skipOrFail,
  stopEngineRecord,
  terminatePid,
  watchdogMain,
  writeRunRecord,
  type HarnessDeps,
  type HarnessEnv,
  type LiveRunRecord,
} from "./helpers/liveHarness.ts";
import {
  ENGINE_KV_STREAM,
  ENGINE_STREAM,
  SNAPSHOT_LIMITS,
  cleanupExistingRecord,
  cleanupExistingState,
  listConsumers,
  readMessages,
  snapshotAccount,
  snapshotDiff,
  snapshotDigest,
  type AccountSnapshot,
  type NatsLike,
} from "./helpers/liveSnapshot.ts";
import {
  DockerCommands,
  LIVE_RUN_LABEL,
  NatsFixture,
  type FixtureOptions,
} from "./helpers/natsFixture.ts";

const temporaryDirectories: string[] = [];
const FAKE_DOCKER = fileURLToPath(
  new URL("./fixtures/fakeLiveDocker.mjs", import.meta.url),
);

afterEach(async () => {
  await Promise.all(
    temporaryDirectories.splice(0).map((directory) =>
      rm(directory, { recursive: true, force: true }),
    ),
  );
});

async function temporaryDirectory(prefix = "live-harness-test-"): Promise<string> {
  const directory = await mkdtemp(join(tmpdir(), prefix));
  temporaryDirectories.push(directory);
  return directory;
}

async function fakeDocker(state: Record<string, unknown> = {}): Promise<{
  options: FixtureOptions;
  docker: DockerCommands;
  read(): Promise<{
    containers: Record<string, { name: string; labels: Record<string, string>; running: boolean }>;
    calls: { command: string; args: string[] }[];
  }>;
}> {
  const directory = await temporaryDirectory("fake-live-docker-");
  const statePath = join(directory, "state.json");
  await writeFile(
    statePath,
    JSON.stringify({ containers: {}, calls: [], ...state }),
  );
  const options: FixtureOptions = {
    command: { executable: process.execPath, prefixArgs: [FAKE_DOCKER, statePath] },
    cleanupTimeoutMs: 5_000,
    receiptRoot: directory,
  };
  return {
    options,
    docker: new DockerCommands(options),
    read: async () => JSON.parse(await readFile(statePath, "utf8")),
  };
}

function testDeps(overrides: Partial<HarnessDeps> = {}): HarnessDeps {
  let clock = 0;
  return {
    now: () => 1_700_000_000_000,
    monotonic: () => {
      clock += 100;
      return clock;
    },
    sleep: async () => undefined,
    processAlive: async () => false,
    processCommand: async () => "",
    signalGroup: () => undefined,
    connect: async () => {
      throw new Error("no broker");
    },
    spawn: (() => {
      throw new Error("no spawn");
    }) as unknown as HarnessDeps["spawn"],
    ...overrides,
  };
}

function fakeChild(pid: number, exitCode: number | null = null): EventEmitter & {
  pid: number;
  exitCode: number | null;
  signalCode: string | null;
  unref(): void;
  kill(): boolean;
} {
  const child = new EventEmitter() as EventEmitter & {
    pid: number;
    exitCode: number | null;
    signalCode: string | null;
    unref(): void;
    kill(): boolean;
  };
  child.pid = pid;
  child.exitCode = exitCode;
  child.signalCode = null;
  child.unref = () => undefined;
  child.kill = () => true;
  return child;
}

function waitableChild(
  pid: number,
  onWait: () => void,
  exitOnWait: boolean,
): EventEmitter & {
  pid: number;
  exitCode: number | null;
  signalCode: string | null;
  unref(): void;
  kill(): boolean;
} {
  const child = fakeChild(pid, null);
  let exited = false;
  let callbacks: (() => void)[] = [];
  child.once = ((event: string, callback: () => void) => {
    if (event === "exit") {
      if (exited) queueMicrotask(callback);
      else callbacks.push(callback);
    }
    return child;
  }) as typeof child.once;
  child.kill = () => {
    exited = true;
    for (const callback of callbacks.splice(0)) callback();
    return true;
  };
  const originalOnce = child.once;
  child.once = ((event: string, callback: () => void) => {
    if (event === "exit" && !exited) {
      onWait();
      if (exitOnWait) {
        exited = true;
        queueMicrotask(callback);
        return child;
      }
    }
    return originalOnce(event, callback);
  }) as typeof child.once;
  return child;
}

type FakeStream = {
  config: Record<string, unknown>;
  consumers: Record<string, Record<string, unknown>>;
  messages: { seq: number; data: string }[];
};

function fakeBroker(
  initial: Record<
    string,
    { subjects?: string[]; consumers?: string[]; messages?: { seq: number; data: string }[] }
  > = {},
): {
  nc: NatsLike;
  streams: Map<string, FakeStream>;
  deletions: string[];
} {
  const streams = new Map<string, FakeStream>();
  for (const [name, init] of Object.entries(initial)) {
    streams.set(name, {
      config: { name, subjects: init.subjects ?? [] },
      consumers: Object.fromEntries(
        (init.consumers ?? []).map((consumer) => [consumer, { durable_name: consumer }]),
      ),
      messages: init.messages ?? [],
    });
  }
  const deletions: string[] = [];
  const reply = (value: unknown) => ({
    data: new TextEncoder().encode(JSON.stringify(value)),
  });
  const nc: NatsLike = {
    async request(subject, payload) {
      const body = payload
        ? JSON.parse(typeof payload === "string" ? payload : new TextDecoder().decode(payload))
        : {};
      if (subject === "$JS.API.INFO") return reply({});
      if (subject === "$JS.API.STREAM.NAMES") {
        return reply({ streams: [...streams.keys()], total: streams.size });
      }
      if (subject.startsWith("$JS.API.STREAM.INFO.")) {
        const name = subject.slice("$JS.API.STREAM.INFO.".length);
        const stream = streams.get(name);
        if (!stream) return reply({ error: { code: 404, description: "not found" } });
        return reply({
          config: stream.config,
          state: {
            messages: stream.messages.length,
            bytes: 0,
            first_seq: stream.messages[0]?.seq ?? 0,
            last_seq: stream.messages.at(-1)?.seq ?? 0,
            consumer_count: Object.keys(stream.consumers).length,
          },
        });
      }
      if (subject.startsWith("$JS.API.CONSUMER.NAMES.")) {
        const name = subject.slice("$JS.API.CONSUMER.NAMES.".length);
        const stream = streams.get(name);
        if (!stream) return reply({ error: { code: 404, description: "not found" } });
        const consumers = Object.keys(stream.consumers);
        return reply({ consumers, total: consumers.length });
      }
      if (subject.startsWith("$JS.API.CONSUMER.INFO.")) {
        const rest = subject.slice("$JS.API.CONSUMER.INFO.".length);
        const separator = rest.indexOf(".");
        const streamName = rest.slice(0, separator);
        const consumerName = rest.slice(separator + 1);
        const consumer = streams.get(streamName)?.consumers[consumerName];
        if (!consumer) return reply({ error: { code: 404, description: "not found" } });
        return reply({ config: consumer });
      }
      if (subject.startsWith("$JS.API.STREAM.MSG.GET.")) {
        const name = subject.slice("$JS.API.STREAM.MSG.GET.".length);
        const message = streams
          .get(name)
          ?.messages.find((entry) => entry.seq === body.seq);
        return message ? reply({ message }) : reply({ error: { code: 404 } });
      }
      if (subject.startsWith("$JS.API.STREAM.DELETE.")) {
        const name = subject.slice("$JS.API.STREAM.DELETE.".length);
        if (!streams.delete(name)) return reply({ error: { code: 404 } });
        deletions.push(`stream:${name}`);
        return reply({ success: true });
      }
      if (subject.startsWith("$JS.API.CONSUMER.DELETE.")) {
        const rest = subject.slice("$JS.API.CONSUMER.DELETE.".length);
        const separator = rest.indexOf(".");
        const streamName = rest.slice(0, separator);
        const consumerName = rest.slice(separator + 1);
        const stream = streams.get(streamName);
        if (!stream || !(consumerName in stream.consumers)) {
          return reply({ error: { code: 404 } });
        }
        delete stream.consumers[consumerName];
        deletions.push(`consumer:${streamName}:${consumerName}`);
        return reply({ success: true });
      }
      throw new Error(`unexpected subject ${subject}`);
    },
    async close() {},
  };
  return { nc, streams, deletions };
}

function record(overrides: Partial<LiveRunRecord> = {}): LiveRunRecord {
  return {
    run_id: "run-1",
    profile: "existing",
    parent_pid: 0,
    created_at_ms: 0,
    container_name: null,
    container_id: null,
    fixture_directory: null,
    engine_pid: null,
    engine_pgid: null,
    http_addr: null,
    binary: "",
    nats_url: null,
    broker_port: null,
    phase: "new",
    cleanup_complete: false,
    cleanup_attempts: 0,
    record_directory_owned: false,
    watchdog_pid: null,
    ...overrides,
  };
}

describe("live harness identity and records", () => {
  it("run id uniqueness and name and label format", async () => {
    expect(newRunId(1, 2, "aaaa")).not.toBe(newRunId(1, 2, "bbbb"));
    expect(newRunId(1, 2, "aaaa")).toMatch(/^[a-z0-9-]+$/);
    const directory = await temporaryDirectory();
    const harness = new LiveHarness({
      runId: "abc123",
      env: { [RECORD_ENV]: join(directory, "run.json") },
    });
    expect(harness.currentRecord.container_name).toBe("durable-ts-live-abc123");
    expect(LIVE_RUN_LABEL).toBe("durable-ts-live-run");
    expect(harness.currentRecord).toMatchObject({
      run_id: "abc123",
      profile: "disposable",
      phase: "new",
      cleanup_complete: false,
      cleanup_attempts: 0,
      engine_pid: null,
      container_id: null,
      record_directory_owned: false,
    });
  });

  it("engine start recovers when its port is taken by another listener", async () => {
    const directory = await temporaryDirectory();
    const recordPath = join(directory, "run.json");
    const attempts: string[] = [];
    const thieves: ReturnType<typeof createServer>[] = [];
    const deps = testDeps({
      spawn: ((_command: string, args: string[]) => {
        const address = args[args.indexOf("--http-addr") + 1]!;
        attempts.push(address);
        if (attempts.length === 1) {
          // Another process holds the port, so the engine exits on its failed bind.
          const thief = createServer();
          thieves.push(thief);
          thief.listen(Number(address.split(":")[1]), "127.0.0.1");
          return fakeChild(222_222, 1);
        }
        appendFileSync(
          `${recordPath}.engine.log`,
          `Server started. NATS transport + Connect-RPC HTTP on ${address}.\n`,
        );
        return fakeChild(222_223);
      }) as unknown as HarnessDeps["spawn"],
    });
    const harness = new LiveHarness({
      runId: "stolen-port",
      env: { [RECORD_ENV]: recordPath, [BINARY_ENV]: process.execPath },
      deps,
    });
    try {
      await (
        harness as unknown as { startEngine(binary: string, url: string): Promise<void> }
      ).startEngine(process.execPath, "nats://127.0.0.1:4222");
    } finally {
      await Promise.all(
        thieves.map((thief) => new Promise((resolve) => thief.close(resolve))),
      );
    }
    expect(attempts).toHaveLength(2);
    expect(attempts[1]).not.toBe(attempts[0]);
    expect(harness.currentRecord.http_addr).toBe(attempts[1]);
    expect(harness.currentRecord.engine_pid).toBe(222_223);
  });

  it("record contents and update order", async () => {
    const directory = await temporaryDirectory();
    const recordPath = join(directory, "run.json");
    const docker = await fakeDocker();
    const writes: LiveRunRecord[] = [];
    const engineChild = fakeChild(222_222, 0);
    const watchdogChild = fakeChild(111_111, 0);
    let recordOnDiskAtWatchdog = false;
    let harness: LiveHarness;
    const deps = testDeps({
      spawn: ((command: string, args: string[]) => {
        if (args.includes("connect-serve")) {
          expect(harness.currentRecord.http_addr).not.toBeNull();
          expect(harness.currentRecord.engine_pid).toBeNull();
          return engineChild;
        }
        recordOnDiskAtWatchdog = existsSync(recordPath) &&
          JSON.parse(readFileSync(recordPath, "utf8")).container_id === null;
        expect(harness.currentRecord.container_id).toBeNull();
        return watchdogChild;
      }) as unknown as HarnessDeps["spawn"],
      connect: async () => fakeBroker().nc,
    });
    harness = new LiveHarness({
      runId: "order",
      env: {
        [RECORD_ENV]: recordPath,
        [IMAGE_ENV]: "nats:custom",
        // Any executable passes the binary check; spawn is faked, so no engine build is needed.
        [BINARY_ENV]: process.execPath,
      },
      docker: docker.options,
      deps,
    });
    const originalWrite = harness.writeRecord.bind(harness);
    harness.writeRecord = async () => {
      writes.push(structuredClone(harness.currentRecord));
      await originalWrite();
    };
    await expect(harness.start()).rejects.toThrow("engine failed to start");
    expect(writes[0]).toMatchObject({
      phase: "starting-broker",
      container_name: "durable-ts-live-order",
      container_id: null,
    });
    expect(recordOnDiskAtWatchdog).toBe(true);
    const beforeEngine = writes.find(
      (entry) => entry.http_addr !== null && entry.engine_pid === null,
    );
    expect(beforeEngine).toBeDefined();
    const afterEngine = writes.find((entry) => entry.engine_pid === 222_222);
    expect(afterEngine).toBeDefined();
    expect(writes.indexOf(beforeEngine!)).toBeLessThan(writes.indexOf(afterEngine!));
    const saved = await readRunRecord(recordPath);
    expect(saved?.engine_pid).toBe(222_222);
    const create = (await docker.read()).calls.find((call) => call.command === "create");
    expect(create?.args).toContain("nats:custom");
  });

  it("broker image is passed to the fixture", async () => {
    const docker = await fakeDocker();
    const fixture = await NatsFixture.start(
      { name: "image-test", port: 33_000, runId: "image-run", image: "nats:custom" },
      docker.options,
    );
    await fixture.dispose();
    const create = (await docker.read()).calls.find((call) => call.command === "create");
    expect(create?.args).toContain("nats:custom");
  });
});

describe("live harness ownership", () => {
  it("process ownership requires binary and marker", async () => {
    const binary = "/opt/durable-nats";
    const address = "127.0.0.1:45678";
    const command = `${binary} connect-serve --http-addr ${address}`;
    expect(await processMatches(1, binary, address, testDeps({ processCommand: async () => command }))).toBe(true);
    expect(await processMatches(1, binary, address, testDeps({ processCommand: async () => binary }))).toBe(false);
    expect(
      await processMatches(
        1,
        binary,
        address,
        testDeps({ processCommand: async () => `other connect-serve --http-addr ${address}` }),
      ),
    ).toBe(false);
    expect(
      await processMatches(
        1,
        binary,
        address,
        testDeps({ processCommand: async () => `${binary} other --http-addr ${address}` }),
      ),
    ).toBe(false);
    expect(
      await processMatches(
        1,
        binary,
        address,
        testDeps({ processCommand: async () => `${binary} connect-serve --http-addr 127.0.0.1:1` }),
      ),
    ).toBe(false);
  });

  it("stop engine leaves foreign process", async () => {
    const signals: string[] = [];
    const deps = testDeps({
      processAlive: async () => true,
      processCommand: async () => "sleep 60",
      signalGroup: (_pgid, signal) => signals.push(signal),
    });
    await stopEngineRecord(
      record({
        engine_pid: 4242,
        binary: "/nonexistent/durable-nats",
        http_addr: "127.0.0.1:1",
      }),
      deps,
    );
    expect(signals).toEqual([]);
  });

  it("stop engine does not signal without full identity", async () => {
    const records = [
      record({ engine_pid: 4242, binary: "", http_addr: "127.0.0.1:1" }),
      record({ engine_pid: 4242, binary: "/bin/engine", http_addr: null }),
      record({ engine_pid: null, binary: "/bin/engine", http_addr: "127.0.0.1:1" }),
    ];
    for (const entry of records) {
      const signals: string[] = [];
      await stopEngineRecord(
        entry,
        testDeps({
          processAlive: async () => true,
          processCommand: async () =>
            "/bin/engine connect-serve --http-addr 127.0.0.1:1",
          signalGroup: (_pgid, signal) => signals.push(signal),
        }),
      );
      expect(signals).toEqual([]);
    }
  });

  it("engine exits on a plain terminate signal", async () => {
    const signals: string[] = [];
    let alive = true;
    const deps = testDeps({
      processAlive: async () => alive,
      signalGroup: (_pgid, signal) => {
        signals.push(signal);
        alive = false;
      },
    });
    await terminatePid(10, 10, deps);
    expect(signals).toEqual(["SIGTERM"]);
  });

  it("engine is escalated when it ignores terminate", async () => {
    const signals: string[] = [];
    const deps = testDeps({
      processAlive: async () => true,
      signalGroup: (_pgid, signal) => signals.push(signal),
    });
    await expect(terminatePid(10, 10, deps)).rejects.toThrow(LiveCleanupError);
    expect(signals).toEqual(["SIGTERM", "SIGKILL"]);
  });

  it("container ownership requires exact name and run label", async () => {
    const id = "a".repeat(64);
    const docker = await fakeDocker({
      containers: {
        [id]: {
          id,
          name: "owned",
          labels: { [LIVE_RUN_LABEL]: "run-1" },
          running: true,
        },
      },
    });
    expect(await inspectOwnedContainer("owned", "run-1", docker.docker)).toMatchObject({
      id,
      name: "owned",
      label: "run-1",
    });
    expect(await inspectOwnedContainer("owned", "run-2", docker.docker)).toBeUndefined();
    expect(await inspectOwnedContainer("other", "run-1", docker.docker)).toBeUndefined();
    const mismatchedName = {
      run: async () => ({
        stage: "inspectNamed",
        target: null,
        status: 0,
        signal: null,
        pid: 1,
        elapsedMs: 0,
        stdout: `${id}\t/other\trun-1\n`,
        stderr: "",
        timedOut: false,
        outputExceeded: false,
        error: null,
      }),
    } as unknown as DockerCommands;
    expect(await inspectOwnedContainer("owned", "run-1", mismatchedName)).toBeUndefined();
  });

  it("remove owned container leaves a foreign container", async () => {
    const id = "b".repeat(64);
    const docker = await fakeDocker({
      containers: {
        [id]: {
          id,
          name: "owned",
          labels: { [LIVE_RUN_LABEL]: "foreign" },
          running: true,
        },
      },
    });
    const removed = await removeOwnedContainer("owned", "run-1", docker.docker, testDeps());
    expect(removed).toBe(false);
    expect((await docker.read()).containers[id]).toBeDefined();
    expect((await docker.read()).calls.some((call) => call.command === "rm")).toBe(false);
  });

  it("stop broker and start broker require ownership", async () => {
    const id = "c".repeat(64);
    const docker = await fakeDocker({
      containers: {
        [id]: {
          id,
          name: "owned",
          labels: { [LIVE_RUN_LABEL]: "foreign" },
          running: false,
        },
      },
    });
    const directory = await temporaryDirectory();
    const harness = new LiveHarness({
      runId: "run-1",
      env: { [RECORD_ENV]: join(directory, "run.json") },
      docker: docker.options,
      deps: testDeps(),
    });
    harness.currentRecord.container_name = "owned";
    await expect(harness.stopBroker()).rejects.toThrow("broker container is missing");
    await expect(harness.startBroker()).rejects.toThrow("broker container is missing");
    expect((await docker.read()).containers[id]?.running).toBe(false);
  });

  it("close leaves foreign container", async () => {
    const id = "d".repeat(64);
    const directory = await temporaryDirectory();
    const docker = await fakeDocker({
      containers: {
        [id]: {
          id,
          name: "durable-ts-live-foreign",
          labels: { [LIVE_RUN_LABEL]: "someone-else" },
          running: true,
        },
      },
    });
    const harness = new LiveHarness({
      runId: "foreign",
      env: { [RECORD_ENV]: join(directory, "run.json") },
      docker: docker.options,
      deps: testDeps(),
    });
    harness.currentRecord.container_name = "durable-ts-live-foreign";
    await harness.close();
    expect((await docker.read()).containers[id]).toBeDefined();
  });

  it("watchdog cleanup leaves a foreign container", async () => {
    const id = "e".repeat(64);
    const docker = await fakeDocker({
      containers: {
        [id]: {
          id,
          name: "durable-ts-live-foreign",
          labels: { [LIVE_RUN_LABEL]: "someone-else" },
          running: true,
        },
      },
    });
    await cleanupRecord(
      record({
        profile: "disposable",
        run_id: "another-run",
        container_name: "durable-ts-live-foreign",
      }),
      { env: {}, deps: testDeps(), docker: docker.docker },
    );
    expect((await docker.read()).containers[id]).toBeDefined();
    expect((await docker.read()).calls.some((call) => call.command === "rm")).toBe(false);
  });

  it("watchdog cleanup leaves a foreign process", async () => {
    const signals: string[] = [];
    await cleanupRecord(
      record({
        profile: "existing",
        run_id: "other",
        engine_pid: 4242,
        engine_pgid: 4242,
        binary: "/nonexistent/durable-nats",
        http_addr: "127.0.0.1:1",
      }),
      {
        env: {},
        deps: testDeps({
          processAlive: async () => true,
          processCommand: async () => "sleep 60",
          signalGroup: (_pgid, signal) => signals.push(signal),
        }),
        docker: new DockerCommands({}),
      },
    );
    expect(signals).toEqual([]);
  });

  it("cleanup record stops the engine and removes the owned container", async () => {
    const id = "a".repeat(64);
    const docker = await fakeDocker({
      containers: {
        [id]: {
          id,
          name: "durable-ts-live-owned",
          labels: { [LIVE_RUN_LABEL]: "run-1" },
          running: true,
        },
      },
    });
    let alive = true;
    const signals: string[] = [];
    await cleanupRecord(
      record({
        profile: "disposable",
        run_id: "run-1",
        container_name: "durable-ts-live-owned",
        engine_pid: 4242,
        engine_pgid: 4242,
        binary: "/bin/engine",
        http_addr: "127.0.0.1:1",
      }),
      {
        env: {},
        deps: testDeps({
          processAlive: async () => alive,
          processCommand: async () =>
            "/bin/engine connect-serve --http-addr 127.0.0.1:1",
          signalGroup: (_pgid, signal) => {
            signals.push(signal);
            alive = false;
          },
        }),
        docker: docker.docker,
      },
    );
    expect(signals).toEqual(["SIGTERM"]);
    expect((await docker.read()).containers[id]).toBeUndefined();
  });
});

describe("live harness snapshots and isolation", () => {
  it("engine resource detection covers fixed names subjects and consumers", () => {
    const snapshot: AccountSnapshot = {
      streams: {
        WORKFLOW: { config: { subjects: [] }, state: {}, consumers: {}, messages: [] },
        KV_WORKFLOW_STATE: { config: { subjects: [] }, state: {}, consumers: {}, messages: [] },
        OTHER: {
          config: { subjects: ["workflow.requests.>"] },
          state: {},
          consumers: { "workflow-consumer-0": {} },
          messages: [],
        },
      },
    };
    const found = engineResources(snapshot);
    expect(found).toContain("stream WORKFLOW");
    expect(found).toContain("stream KV_WORKFLOW_STATE");
    expect(found).toContain("subjects on stream OTHER");
    expect(found).toContain("consumer workflow-consumer-0 on stream OTHER");
  });

  it("engine resource reporting is bounded", () => {
    const streams: AccountSnapshot["streams"] = {};
    for (let index = 0; index < 60; index++) {
      streams[`S${index}`] = {
        config: { subjects: ["workflow.requests.*"] },
        state: {},
        consumers: {},
        messages: [],
      };
    }
    const found = engineResources({ streams });
    expect(found).toHaveLength(SNAPSHOT_LIMITS.reportedResources + 1);
    expect(found.at(-1)).toBe("and 10 more engine resources");
  });

  it("snapshot diff names changes without values", () => {
    const before: AccountSnapshot = {
      streams: {
        A: {
          config: { subjects: ["a"] },
          state: {},
          consumers: {},
          messages: [{ data: "c2VjcmV0" }],
        },
      },
    };
    const after: AccountSnapshot = {
      streams: {
        A: {
          config: { subjects: ["a"] },
          state: {},
          consumers: {},
          messages: [{ data: "b3RoZXI=" }],
        },
      },
    };
    const diff = snapshotDiff(before, after);
    expect(diff).toContain("stream A changed");
    expect(diff).not.toContain("c2VjcmV0");
    expect(diff).not.toContain("b3RoZXI=");
  });

  it("snapshot stream and consumer bounds are enforced", async () => {
    const tooManyStreams: NatsLike = {
      request: async () => ({
        data: new TextEncoder().encode(JSON.stringify({ streams: [], total: 501 })),
      }),
      close: async () => undefined,
    };
    await expect(snapshotAccount(tooManyStreams)).rejects.toThrow("too large");
    const tooManyConsumers: NatsLike = {
      request: async () => ({
        data: new TextEncoder().encode(JSON.stringify({ consumers: [], total: 501 })),
      }),
      close: async () => undefined,
    };
    await expect(listConsumers(tooManyConsumers, "A")).rejects.toThrow("too large");
    const broker = fakeBroker({
      A: { consumers: Array.from({ length: 501 }, (_, index) => `c${index}`) },
    });
    await expect(snapshotAccount(broker.nc)).rejects.toThrow("too large");
  });

  // A broker that omits or understates its total must still be bounded by the names it returns.
  it("snapshot bounds hold when the broker understates its totals", async () => {
    const names = (count: number) => Array.from({ length: count }, (_, index) => `s${index}`);
    const unreportedStreams: NatsLike = {
      request: async () => ({
        data: new TextEncoder().encode(JSON.stringify({ streams: names(501) })),
      }),
      close: async () => undefined,
    };
    await expect(snapshotAccount(unreportedStreams)).rejects.toThrow("more than 500 streams");
    const understatedConsumers: NatsLike = {
      request: async () => ({
        data: new TextEncoder().encode(JSON.stringify({ consumers: names(501), total: 1 })),
      }),
      close: async () => undefined,
    };
    await expect(listConsumers(understatedConsumers, "A")).rejects.toThrow(
      "more than 500 consumers",
    );
  });

  it("snapshot message bounds are enforced", async () => {
    const broker = fakeBroker();
    await expect(
      readMessages(
        broker.nc,
        "A",
        { messages: SNAPSHOT_LIMITS.messagesPerStream + 1, first_seq: 1, last_seq: 10_001 },
        SNAPSHOT_LIMITS.totalMessages,
      ),
    ).rejects.toThrow("too large");
    await expect(
      readMessages(broker.nc, "A", { messages: 1, first_seq: 1, last_seq: 1 }, 0),
    ).rejects.toThrow("too large");
  });

  it("snapshot message range rejects an inverted sequence", async () => {
    const broker = fakeBroker();
    await expect(
      readMessages(
        broker.nc,
        "A",
        { messages: 1, first_seq: 5, last_seq: 4 },
        SNAPSHOT_LIMITS.totalMessages,
      ),
    ).rejects.toThrow("too large");
  });

  it("cleanup existing removes created engine consumers", async () => {
    const beforeBroker = fakeBroker({
      A: { consumers: ["keep"], messages: [{ seq: 1, data: "c2VjcmV0" }] },
    });
    const before = await snapshotAccount(beforeBroker.nc);
    const afterBroker = fakeBroker({
      A: {
        consumers: ["keep", "workflow-consumer-0"],
        messages: [{ seq: 1, data: "c2VjcmV0" }],
      },
      WORKFLOW: {},
      KV_WORKFLOW_STATE: {},
      FOREIGN: {},
    });
    await expect(
      cleanupExistingState(before, "nats://x", undefined, async () => afterBroker.nc),
    ).rejects.toThrow("streams added=FOREIGN");
    expect(afterBroker.deletions.sort()).toEqual([
      "consumer:A:workflow-consumer-0",
      "stream:KV_WORKFLOW_STATE",
      "stream:WORKFLOW",
    ]);
    expect(afterBroker.streams.has("FOREIGN")).toBe(true);
  });

  it("cleanup existing leaves earlier and foreign resources", async () => {
    const before: AccountSnapshot = {
      streams: {
        A: {
          config: {},
          state: {},
          consumers: { keep: {}, "workflow-consumer-7": {} },
          messages: [],
        },
        WORKFLOW: { config: {}, state: {}, consumers: {}, messages: [] },
      },
    };
    const afterBroker = fakeBroker({
      A: { consumers: ["keep", "workflow-consumer-7", "someone-else"] },
      WORKFLOW: {},
    });
    await expect(
      cleanupExistingState(before, "nats://x", undefined, async () => afterBroker.nc),
    ).rejects.toThrow("existing broker state changed");
    expect(afterBroker.deletions).toEqual([]);
  });

  it("cleanup existing record removes only created engine resources", async () => {
    const broker = fakeBroker({
      A: { consumers: ["keep", "workflow-consumer-7", "workflow-consumer-0"] },
      WORKFLOW: {},
      FOREIGN: {},
    });
    await cleanupExistingRecord(
      {
        before_streams: ["A"],
        before_consumers: { A: ["keep", "workflow-consumer-7"] },
      },
      "nats://x",
      undefined,
      async () => broker.nc,
    );
    expect(broker.deletions.sort()).toEqual([
      "consumer:A:workflow-consumer-0",
      "stream:WORKFLOW",
    ]);
    expect(broker.streams.has("A")).toBe(true);
    expect(broker.streams.has("FOREIGN")).toBe(true);
    expect(broker.streams.get("A")?.consumers["keep"]).toBeDefined();
    expect(broker.streams.get("A")?.consumers["workflow-consumer-7"]).toBeDefined();
  });

  // A record written against a broker that already held the engine stream must not delete it.
  it("cleanup existing record keeps engine streams that existed before the run", async () => {
    const broker = fakeBroker({ WORKFLOW: {}, KV_WORKFLOW_STATE: {} });
    await cleanupExistingRecord(
      { before_streams: ["WORKFLOW"], before_consumers: { WORKFLOW: [] } },
      "nats://x",
      undefined,
      async () => broker.nc,
    );
    expect(broker.deletions).toEqual(["stream:KV_WORKFLOW_STATE"]);
    expect(broker.streams.has("WORKFLOW")).toBe(true);
  });

  it("cleanup existing record verifies unchanged account state", async () => {
    const beforeBroker = fakeBroker({
      A: { consumers: ["keep", "workflow-consumer-7"] },
    });
    const before = await snapshotAccount(beforeBroker.nc);
    const broker = fakeBroker({
      A: { consumers: ["keep", "workflow-consumer-7"] },
      WORKFLOW: {},
      KV_WORKFLOW_STATE: {},
    });
    await cleanupExistingRecord(
      {
        before_streams: ["A"],
        before_consumers: { A: ["keep", "workflow-consumer-7"] },
        before_digest: snapshotDigest(before),
      },
      "nats://x",
      undefined,
      async () => broker.nc,
    );
    expect(broker.deletions.sort()).toEqual([
      "stream:KV_WORKFLOW_STATE",
      "stream:WORKFLOW",
    ]);
  });

  it("watchdog cleanup detects an existing account state change", async () => {
    const beforeBroker = fakeBroker({
      A: { consumers: [], messages: [{ seq: 1, data: "c2VjcmV0" }] },
    });
    const before = await snapshotAccount(beforeBroker.nc);
    const afterBroker = fakeBroker({
      A: { consumers: [], messages: [{ seq: 1, data: "b3RoZXI=" }] },
    });
    await expect(
      cleanupExistingRecord(
        {
          before_streams: ["A"],
          before_consumers: { A: [] },
          before_digest: snapshotDigest(before),
        },
        "nats://x",
        undefined,
        async () => afterBroker.nc,
      ),
    ).rejects.toThrow("account snapshot differs");
    expect(afterBroker.streams.get("A")?.messages).toEqual([
      { seq: 1, data: "b3RoZXI=" },
    ]);
  });

  it("cleanup existing record without before does nothing", async () => {
    let connections = 0;
    await cleanupExistingRecord({}, "nats://x", undefined, async () => {
      connections++;
      return fakeBroker().nc;
    });
    expect(connections).toBe(0);
  });
});

describe("live harness required mode", () => {
  it("required mode uses the same reason for skip and fail", () => {
    const reason = "engine binary missing or not executable";
    let skipped: string | undefined;
    expect(() =>
      skipOrFail(
        {
          skip(note?: string): never {
            skipped = note;
            throw new Error("skipped");
          },
        },
        reason,
        {},
      ),
    ).toThrow("skipped");
    expect(skipped).toBe(reason);
    expect(() =>
      skipOrFail(
        {
          skip(): never {
            throw new Error("skipped");
          },
        },
        reason,
        { [REQUIRED_ENV]: "1" },
      ),
    ).toThrow(LiveRequiredError);
  });

  it("missing engine binary fails or skips with its reason", async () => {
    const directory = await temporaryDirectory();
    const harness = new LiveHarness({
      runId: "missing-binary",
      env: {
        [BINARY_ENV]: "/nonexistent/durable-nats",
        [RECORD_ENV]: join(directory, "run.json"),
      },
      deps: testDeps(),
    });
    await expect(harness.start()).rejects.toThrow(LivePrerequisiteError);
    await expect(harness.start()).rejects.toThrow("DURABLE_NATS_E2E_BINARY");
  });

  it("missing container runtime fails or skips with its reason", async () => {
    const directory = await temporaryDirectory();
    const harness = new LiveHarness({
      runId: "missing-docker",
      env: {
        [BINARY_ENV]: process.execPath,
        [DOCKER_ENV]: "/nonexistent/docker",
        [RECORD_ENV]: join(directory, "run.json"),
      },
      deps: testDeps(),
    });
    await expect(harness.start()).rejects.toThrow("container runtime unavailable");
  });

  it("unreachable broker fails or skips with its reason", async () => {
    const directory = await temporaryDirectory();
    const harness = new LiveHarness({
      runId: "unreachable",
      env: {
        [BINARY_ENV]: process.execPath,
        [NATS_URL_ENV]: "nats://127.0.0.1:1",
        [ANONYMOUS_ENV]: "1",
        [RECORD_ENV]: join(directory, "run.json"),
      },
    });
    await expect(harness.start()).rejects.toThrow("broker unreachable");
  });

  it("missing existing-broker isolation configuration fails or skips", async () => {
    const directory = await temporaryDirectory();
    const harness = new LiveHarness({
      runId: "isolation",
      env: {
        [BINARY_ENV]: process.execPath,
        [NATS_URL_ENV]: "nats://127.0.0.1:4222",
        [RECORD_ENV]: join(directory, "run.json"),
      },
    });
    await expect(harness.start()).rejects.toThrow("isolation not satisfiable");
  });

  it("pre-existing engine resources are refused before engine start", async () => {
    const directory = await temporaryDirectory();
    const broker = fakeBroker({ WORKFLOW: {} });
    const harness = new LiveHarness({
      runId: "preexisting",
      env: {
        [BINARY_ENV]: process.execPath,
        [NATS_URL_ENV]: "nats://127.0.0.1:4222",
        [ANONYMOUS_ENV]: "1",
        [RECORD_ENV]: join(directory, "run.json"),
      },
      deps: testDeps({ connect: async () => broker.nc }),
    });
    await expect(harness.start()).rejects.toThrow("already has engine resources");
    const saved = await readRunRecord(join(directory, "run.json"));
    expect(saved?.engine_pid).toBeNull();
  });
});

describe("live harness cleanup and directories", () => {
  it("a finished cleanup removes the run directory it created", async () => {
    const harness = new LiveHarness({
      runId: "owned",
      env: {},
      deps: testDeps(),
    });
    harness.currentRecord.container_name = null;
    const directory = dirname(harness.recordPath);
    expect(existsSync(directory)).toBe(true);
    await harness.close();
    expect(existsSync(directory)).toBe(false);
  });

  it("a configured record is kept after a finished cleanup", async () => {
    const directory = await temporaryDirectory();
    const recordPath = join(directory, "run.json");
    const harness = new LiveHarness({
      runId: "configured",
      env: { [RECORD_ENV]: recordPath },
      deps: testDeps(),
    });
    harness.currentRecord.container_name = null;
    await harness.close();
    const saved = await readRunRecord(recordPath);
    expect(saved?.cleanup_complete).toBe(true);
    expect(saved?.record_directory_owned).toBe(false);
    expect(existsSync(directory)).toBe(true);
  });

  it("a failed cleanup keeps the run directory", async () => {
    const harness = new LiveHarness({
      runId: "failed-cleanup",
      env: {},
      deps: testDeps({
        processAlive: async () => true,
        processCommand: async () =>
          "/bin/engine connect-serve --http-addr 127.0.0.1:1",
      }),
    });
    harness.currentRecord.container_name = null;
    harness.currentRecord.engine_pid = 4242;
    harness.currentRecord.engine_pgid = 4242;
    harness.currentRecord.binary = "/bin/engine";
    harness.currentRecord.http_addr = "127.0.0.1:1";
    const directory = dirname(harness.recordPath);
    await expect(harness.close()).rejects.toThrow("did not exit");
    expect(existsSync(directory)).toBe(true);
    const saved = await readRunRecord(harness.recordPath);
    expect(saved?.cleanup_complete).toBe(false);
    await rm(directory, { recursive: true, force: true });
  });

  it("cleanup runs once per harness", async () => {
    const harness = new LiveHarness({
      runId: "once",
      env: {},
      deps: testDeps(),
    });
    harness.currentRecord.container_name = null;
    await harness.close();
    await harness.close();
    expect(harness.currentRecord.cleanup_attempts).toBe(1);
  });

  it("watchdog starts only once", async () => {
    const directory = await temporaryDirectory();
    const child = fakeChild(4242, 0);
    let spawns = 0;
    const harness = new LiveHarness({
      runId: "watchdog-once",
      env: { [RECORD_ENV]: join(directory, "run.json") },
      deps: testDeps({
        spawn: (() => {
          spawns++;
          return child;
        }) as unknown as HarnessDeps["spawn"],
      }),
    });
    await harness.startWatchdog();
    await harness.startWatchdog();
    expect(spawns).toBe(1);
    expect(harness.watchdogStarts).toBe(1);
    expect(await readFile(join(directory, "run.json.watchdog.pid"), "utf8")).toBe("4242");
  });

  it("clean close waits for the watchdog before removing the directory", async () => {
    const directory = await temporaryDirectory();
    const recordPath = join(directory, "run.json");
    let seenDirectory = false;
    const child = waitableChild(
      4242,
      () => {
        seenDirectory = existsSync(directory);
      },
      true,
    );
    const harness = new LiveHarness({
      runId: "wait-watchdog",
      env: { [RECORD_ENV]: recordPath },
      deps: testDeps({
        spawn: (() => child) as unknown as HarnessDeps["spawn"],
      }),
    });
    harness.currentRecord.container_name = null;
    await harness.startWatchdog();
    await harness.close();
    expect(seenDirectory).toBe(true);
    expect(harness.watchdogPid).toBeNull();
  });

  it("clean close kills a watchdog that does not exit", async () => {
    const directory = await temporaryDirectory();
    const recordPath = join(directory, "run.json");
    let killed = false;
    const child = waitableChild(4242, () => undefined, false);
    const originalKill = child.kill;
    child.kill = () => {
      killed = true;
      return originalKill();
    };
    const harness = new LiveHarness({
      runId: "kill-watchdog",
      env: { [RECORD_ENV]: recordPath },
      deps: testDeps({
        spawn: (() => child) as unknown as HarnessDeps["spawn"],
      }),
    });
    harness.currentRecord.container_name = null;
    await harness.startWatchdog();
    await harness.close();
    expect(killed).toBe(true);
    expect(harness.watchdogPid).toBeNull();
  }, 15_000);

  it("failed cleanup keeps the watchdog", async () => {
    const directory = await temporaryDirectory();
    const recordPath = join(directory, "run.json");
    const child = fakeChild(4242, 0);
    const harness = new LiveHarness({
      runId: "keep-watchdog",
      env: { [RECORD_ENV]: recordPath },
      deps: testDeps({
        spawn: (() => child) as unknown as HarnessDeps["spawn"],
        processAlive: async () => true,
        processCommand: async () =>
          "/bin/engine connect-serve --http-addr 127.0.0.1:1",
      }),
    });
    harness.currentRecord.container_name = null;
    harness.currentRecord.engine_pid = 4242;
    harness.currentRecord.engine_pgid = 4242;
    harness.currentRecord.binary = "/bin/engine";
    harness.currentRecord.http_addr = "127.0.0.1:1";
    await harness.startWatchdog();
    await expect(harness.close()).rejects.toThrow("did not exit");
    expect(harness.watchdogPid).toBe(4242);
    await rm(directory, { recursive: true, force: true });
  });

  // An exited child that its parent has not reaped still accepts signal 0, so liveness
  // must also read the process state or cleanup waits on a process that is already gone.
  it("a zombie process is not reported alive", async () => {
    const parent = spawnProcess("sh", ["-c", "sleep 0 & echo $!; exec sleep 10"], {
      stdio: ["ignore", "pipe", "ignore"],
    });
    try {
      const pid = await new Promise<number>((resolve, reject) => {
        parent.stdout!.once("data", (chunk: Buffer) => resolve(Number(chunk.toString().trim())));
        parent.once("error", reject);
      });
      let state = "";
      for (let attempt = 0; attempt < 50 && !state.startsWith("Z"); attempt += 1) {
        await new Promise((resolve) => setTimeout(resolve, 20));
        state = await new Promise<string>((resolve) => {
          const ps = spawnProcess("ps", ["-p", String(pid), "-o", "stat="]);
          let out = "";
          ps.stdout.on("data", (chunk: Buffer) => (out += chunk.toString()));
          ps.on("close", () => resolve(out.trim()));
        });
      }
      expect(state.startsWith("Z")).toBe(true);
      expect(await defaultDeps.processAlive(pid)).toBe(false);
    } finally {
      parent.kill("SIGKILL");
    }
  }, 15_000);

  it("clean close reaps a real watchdog and leaves no directory", async () => {
    const harness = new LiveHarness({
      runId: "real-watchdog",
      env: {},
      deps: { ...testDeps(), spawn: defaultDeps.spawn },
    });
    harness.currentRecord.container_name = null;
    const directory = dirname(harness.recordPath);
    await harness.startWatchdog();
    const watchdogPid = harness.watchdogPid;
    expect(watchdogPid).not.toBeNull();
    await harness.close();
    expect(harness.watchdogPid).toBeNull();
    expect(await defaultDeps.processAlive(watchdogPid!)).toBe(false);
    expect(existsSync(directory)).toBe(false);
  }, 15_000);

  it("watchdog waits for parent exit before cleanup", async () => {
    const directory = await temporaryDirectory();
    const recordPath = join(directory, "run.json");
    await writeRunRecord(
      recordPath,
      record({ profile: "existing", record_directory_owned: false }),
    );
    let checks = 0;
    const code = await watchdogMain(
      recordPath,
      999_999,
      testDeps({
        processAlive: async () => {
          checks++;
          return checks < 3;
        },
      }),
      {},
    );
    expect(code).toBe(0);
    expect(checks).toBeGreaterThanOrEqual(3);
    expect((await readRunRecord(recordPath))?.cleanup_complete).toBe(true);
  });

  it("watchdog exits when cleanup already complete", async () => {
    const directory = await temporaryDirectory();
    const recordPath = join(directory, "run.json");
    await writeRunRecord(recordPath, record({ cleanup_complete: true }));
    let checks = 0;
    const code = await watchdogMain(
      recordPath,
      999_999,
      testDeps({
        processAlive: async () => {
          checks++;
          return true;
        },
      }),
      {},
    );
    expect(code).toBe(0);
    expect(checks).toBe(0);
  });

  it("watchdog removes a run directory the run created", async () => {
    const directory = await temporaryDirectory();
    const recordPath = join(directory, "run.json");
    await writeRunRecord(
      recordPath,
      record({ profile: "existing", record_directory_owned: true }),
    );
    const code = await watchdogMain(
      recordPath,
      999_999,
      testDeps({ processAlive: async () => false }),
      {},
    );
    expect(code).toBe(0);
    expect(existsSync(directory)).toBe(false);
    temporaryDirectories.splice(temporaryDirectories.indexOf(directory), 1);
  });

  it("watchdog keeps the run directory when cleanup fails", async () => {
    const directory = await temporaryDirectory();
    const recordPath = join(directory, "run.json");
    await writeRunRecord(
      recordPath,
      record({
        profile: "disposable",
        container_name: "durable-ts-live-run-1",
        engine_pid: 4242,
        engine_pgid: 4242,
        binary: "/bin/engine",
        http_addr: "127.0.0.1:1",
        record_directory_owned: true,
      }),
    );
    const code = await watchdogMain(
      recordPath,
      999_999,
      testDeps({
        processAlive: async (pid) => pid === 4242,
        processCommand: async () => "/bin/engine connect-serve --http-addr 127.0.0.1:1",
      }),
      {},
    );
    expect(code).toBe(1);
    expect((await readRunRecord(recordPath))?.cleanup_complete).toBe(false);
    expect(existsSync(directory)).toBe(true);
  });

  it("watchdog keeps a configured record", async () => {
    const directory = await temporaryDirectory();
    const recordPath = join(directory, "run.json");
    await writeRunRecord(
      recordPath,
      record({ profile: "existing", record_directory_owned: false }),
    );
    const code = await watchdogMain(
      recordPath,
      999_999,
      testDeps({ processAlive: async () => false }),
      {},
    );
    expect(code).toBe(0);
    expect((await readRunRecord(recordPath))?.cleanup_complete).toBe(true);
    expect(existsSync(directory)).toBe(true);
  });
});

describe("live harness utility boundaries", () => {
  it("credentials are read by path and never rendered", async () => {
    const directory = await temporaryDirectory();
    const path = join(directory, "credentials.json");
    await writeFile(path, JSON.stringify({ user: "run", password: "secret-value" }));
    const credentials = await loadCredentials("nats://127.0.0.1:4222", path);
    expect(credentials?.user).toBe("run");
    expect(JSON.stringify(credentials)).toContain("secret-value");
    expect(redactUrl("nats://run:secret-value@127.0.0.1:4222")).toBe(
      "nats://127.0.0.1:4222",
    );
    expect(redactUrl("nats://127.0.0.1:4222")).toBe("nats://127.0.0.1:4222");
  });

  it("cleanup record without a broker URL does nothing", async () => {
    await cleanupRecord(record({ profile: "existing" }), {
      env: {},
      deps: testDeps(),
      docker: new DockerCommands({}),
    });
  });

  it("cleanup record removes the fixture directory", async () => {
    const directory = await temporaryDirectory();
    const fixtureDirectory = join(directory, "fixtures");
    await import("node:fs/promises").then(({ mkdir, writeFile }) =>
      mkdir(fixtureDirectory, { recursive: true }).then(() =>
        writeFile(join(fixtureDirectory, "custody.json"), "{}"),
      ),
    );
    await cleanupRecord(
      record({
        profile: "disposable",
        fixture_directory: fixtureDirectory,
      }),
      { env: {}, deps: testDeps(), docker: new DockerCommands({}) },
    );
    expect(existsSync(fixtureDirectory)).toBe(false);
  });

  it("close removes the fixture directory", async () => {
    const directory = await temporaryDirectory();
    const fixtureDirectory = join(directory, "fixtures");
    await import("node:fs/promises").then(({ mkdir, writeFile }) =>
      mkdir(fixtureDirectory, { recursive: true }).then(() =>
        writeFile(join(fixtureDirectory, "custody.json"), "{}"),
      ),
    );
    const harness = new LiveHarness({
      runId: "fixture-cleanup",
      env: { [RECORD_ENV]: join(directory, "run.json") },
      deps: testDeps(),
    });
    harness.currentRecord.container_name = null;
    harness.currentRecord.fixture_directory = fixtureDirectory;
    await harness.close();
    expect(existsSync(fixtureDirectory)).toBe(false);
  });

  it("default process checks treat missing pids as dead", async () => {
    expect(await defaultDeps.processAlive(0)).toBe(false);
    expect(await defaultDeps.processAlive(-1)).toBe(false);
  });
});
