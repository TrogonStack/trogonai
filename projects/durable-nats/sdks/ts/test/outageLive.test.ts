import { spawn } from "node:child_process";
import { closeSync, openSync } from "node:fs";
import { connect as netConnect } from "node:net";
import { fileURLToPath } from "node:url";
import { afterAll, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import { Client, NatsNetwork, Worker } from "../src/index.js";
import type { RequestEnvelope } from "../src/index.js";
import {
  createLiveRun,
  readRunRecord,
  stopEngineRecord,
  writeRunRecord,
  type LiveEngine,
  type LiveRunRecord,
} from "./helpers/liveHarness.ts";

const E2E = process.env["DURABLE_NATS_E2E"] === "1";
const REPO_ROOT = fileURLToPath(new URL("../../../", import.meta.url));

interface LogEntry {
  level: "debug" | "info" | "warn" | "error";
  message: string;
}

function captureLogs(): LogEntry[] {
  const entries: LogEntry[] = [];
  for (const level of ["debug", "info", "warn", "error"] as const) {
    vi.spyOn(console, level).mockImplementation((...args: unknown[]) => {
      entries.push({ level, message: args.map((arg) => String(arg)).join(" ") });
    });
  }
  return entries;
}

function messages(entries: LogEntry[], level: LogEntry["level"]): string[] {
  return entries.filter((entry) => entry.level === level).map((entry) => entry.message);
}

function sleep(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

async function waitForPort(port: number, timeoutMs: number): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    const open = await new Promise<boolean>((resolve) => {
      const socket = netConnect({ host: "127.0.0.1", port });
      socket.once("connect", () => {
        socket.end();
        resolve(true);
      });
      socket.once("error", () => resolve(false));
    });
    if (open) return;
    await sleep(50);
  }
  throw new Error(`engine HTTP listener did not open on port ${port}`);
}

async function stopRequestPath(engine: LiveEngine): Promise<LiveRunRecord> {
  const record = await readRunRecord(engine.recordPath);
  if (!record) throw new Error("live run record is missing");
  await stopEngineRecord(record);
  return record;
}

async function startRequestPath(
  engine: LiveEngine,
  record: LiveRunRecord,
): Promise<void> {
  const fd = openSync(engine.logPath, "a");
  let child;
  try {
    child = spawn(
      engine.binary,
      [
        "connect-serve",
        "--nats-url",
        engine.natsUrl,
        "--http-addr",
        engine.httpAddr,
        "--partitions",
        "1",
      ],
      {
        cwd: REPO_ROOT,
        env: { ...process.env },
        detached: true,
        stdio: ["ignore", fd, fd],
      },
    );
    child.once("error", () => undefined);
  } finally {
    closeSync(fd);
  }
  if (!child.pid) throw new Error("engine failed to restart");
  record.engine_pid = child.pid;
  record.engine_pgid = child.pid;
  await writeRunRecord(engine.recordPath, record);
  const port = Number(engine.httpAddr.slice(engine.httpAddr.lastIndexOf(":") + 1));
  await waitForPort(port, 30_000);
}

async function waitForResult(
  client: Client,
  id: string,
  timeoutMs: number,
): Promise<string> {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    const promise = await client.promises.get(id);
    if (promise.state === "resolved") return "resolved";
    if (promise.state !== "pending") return promise.state;
    await sleep(100);
  }
  throw new Error(`run ${id} did not settle`);
}

describe.skipIf(!E2E)("live request-path outage", () => {
  const live = createLiveRun();
  let client: Client | undefined;
  let worker: Worker | undefined;

  beforeAll(async () => {
    const engine = await live.start();
    if (!engine) return;
    const group = `outage-live-${engine.runId}`;
    client = await Client.connect({
      natsUrl: engine.natsUrl,
      httpUrl: engine.httpUrl,
      group,
      origin: group,
    });
    worker = await Worker.connect({
      url: engine.natsUrl,
      group,
      pid: "outage-live-worker",
      ttl: 1_000,
      origin: group,
      requiredCapabilities: ["engine.info.v1"],
    });
    worker.register("echo", async (_ctx, value: unknown) => value);
    await worker.start();
    await vi.waitFor(
      () => expect(worker?.readiness()).toEqual({ state: "healthy" }),
      { timeout: 20_000, interval: 50 },
    );
  }, 120_000);

  beforeEach((context) => live.skipIfUnavailable(context));

  afterAll(async () => {
    await worker?.stop();
    await client?.close();
    await live.close();
  }, 60_000);

  it("bounds probes and logs, summarizes recovery, and serves new work", async () => {
    const engine = live.engine;
    const activeWorker = worker!;
    const activeClient = client!;
    const logs = captureLogs();
    const requests: Array<{ kind: string; at: number }> = [];
    const send = NatsNetwork.prototype.send;
    vi.spyOn(NatsNetwork.prototype, "send").mockImplementation(function (env, options) {
      requests.push({ kind: env.kind, at: Date.now() });
      return send.call(this, env, options);
    });

    try {
      logs.length = 0;
      requests.length = 0;
      const record = await stopRequestPath(engine);
      const stoppedAt = Date.now();
      await sleep(7_000);
      const outageRequests = requests.filter((request) => request.kind === "promise.get");
      const spacing = outageRequests
        .slice(1)
        .map((request, index) => request.at - outageRequests[index]!.at);

      expect(outageRequests.length).toBeGreaterThan(0);
      expect(outageRequests.length).toBeLessThanOrEqual(8);
      for (const delay of spacing) expect(delay).toBeGreaterThanOrEqual(900);
      expect(messages(logs, "warn")).toHaveLength(1);
      expect(messages(logs, "warn")[0]).toContain(
        "request transport unavailable operation=promise.get",
      );
      expect(messages(logs, "error")).toHaveLength(0);
      expect(messages(logs, "info")).toHaveLength(0);

      await startRequestPath(engine, record);
      await vi.waitFor(
        () => expect(activeWorker.readiness()).toEqual({ state: "healthy" }),
        { timeout: 30_000, interval: 100 },
      );
      const recovery = messages(logs, "info");
      expect(recovery).toHaveLength(1);
      expect(recovery[0]).toMatch(
        /^\[worker\] request transport restored duration_ms=\d+ failures=promise\.get:\d+$/,
      );
      expect(Number(/duration_ms=(\d+)/.exec(recovery[0]!)![1])).toBeGreaterThanOrEqual(
        Date.now() - stoppedAt - 7_000,
      );
      expect(messages(logs, "error")).toHaveLength(0);

      const runId = `outage-live-run-${engine.runId}`;
      await activeClient.workflows.start(runId, "echo", ["recovered"]);
      await expect(waitForResult(activeClient, runId, 30_000)).resolves.toBe("resolved");
      const handle = await activeClient.workflows.get(runId);
      expect(handle.state).toBe("resolved");
      expect(activeWorker.readiness()).toEqual({ state: "healthy" });
    } finally {
      vi.restoreAllMocks();
    }
  }, 120_000);
});
