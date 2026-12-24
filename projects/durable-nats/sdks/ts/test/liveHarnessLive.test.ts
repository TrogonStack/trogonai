import { spawn, type ChildProcess } from "node:child_process";
import { randomUUID } from "node:crypto";
import { closeSync, existsSync, openSync } from "node:fs";
import { mkdtemp, readFile, rm } from "node:fs/promises";
import { createServer } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { connect as natsConnect } from "@nats-io/transport-node";
import { afterEach, describe, expect, it } from "vitest";
import { Client } from "../src/index.js";
import {
  ANONYMOUS_ENV,
  CREDS_ENV,
  DOCKER_ENV,
  NATS_URL_ENV,
  RECORD_ENV,
  LiveHarness,
  defaultDeps,
  inspectOwnedContainer,
  waitForJetStream,
  type HarnessEnv,
} from "./helpers/liveHarness.ts";
import {
  DockerCommands,
  NatsFixture,
  type FixtureOptions,
} from "./helpers/natsFixture.ts";

const E2E = process.env["DURABLE_NATS_E2E"] === "1";
const SDK_ROOT = fileURLToPath(new URL("../", import.meta.url));
const VITEST = fileURLToPath(new URL("../node_modules/vitest/vitest.mjs", import.meta.url));
const PROBE_CONFIG = fileURLToPath(new URL("../vitest.probe.config.ts", import.meta.url));
const temporaryDirectories: string[] = [];

afterEach(async () => {
  await Promise.all(
    temporaryDirectories.splice(0).map((directory) =>
      rm(directory, { recursive: true, force: true }),
    ),
  );
});

async function temporaryDirectory(prefix: string): Promise<string> {
  const directory = await mkdtemp(join(tmpdir(), prefix));
  temporaryDirectories.push(directory);
  return directory;
}

function freePort(): Promise<number> {
  return new Promise((resolve, reject) => {
    const server = createServer();
    server.once("error", reject);
    server.listen(0, "127.0.0.1", () => {
      const address = server.address();
      if (!address || typeof address === "string") {
        server.close(() => reject(new Error("missing broker port")));
        return;
      }
      const port = address.port;
      server.close((error) => (error ? reject(error) : resolve(port)));
    });
  });
}

function disposableEnv(extra: HarnessEnv = {}): HarnessEnv {
  const env: HarnessEnv = { ...process.env, ...extra };
  delete env[NATS_URL_ENV];
  delete env[CREDS_ENV];
  delete env[ANONYMOUS_ENV];
  return env;
}

function probeEnv(extra: HarnessEnv): Record<string, string> {
  const env: Record<string, string> = {};
  for (const [name, value] of Object.entries(disposableEnv(extra))) {
    if (value !== undefined) env[name] = value;
  }
  env["DURABLE_NATS_E2E"] = "1";
  env["DURABLE_NATS_LIVE_REQUIRED"] = "1";
  return env;
}

function dockerForEnv(env: HarnessEnv): DockerCommands {
  const options: FixtureOptions = {
    command: { executable: env[DOCKER_ENV] || "docker", prefixArgs: [] },
  };
  return new DockerCommands(options);
}

async function waitFor(
  predicate: () => boolean | Promise<boolean>,
  timeoutMs: number,
  message: string,
): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (await predicate()) return;
    await new Promise((resolve) => setTimeout(resolve, 100));
  }
  throw new Error(`timed out waiting for ${message}`);
}

async function assertPidGone(pid: number | null, timeoutMs = 30_000): Promise<void> {
  if (!pid) return;
  await waitFor(async () => !(await defaultDeps.processAlive(pid)), timeoutMs, `pid ${pid} to exit`);
}

function spawnProbe(env: Record<string, string>, logPath: string): ChildProcess {
  const fd = openSync(logPath, "a");
  const child = spawn(process.execPath, [VITEST, "run", "--config", PROBE_CONFIG], {
    cwd: SDK_ROOT,
    env,
    detached: true,
    stdio: ["ignore", fd, fd],
  });
  closeSync(fd);
  return child;
}

function waitForExit(child: ChildProcess): Promise<number | null> {
  return new Promise((resolve) => {
    if (child.exitCode !== null || child.signalCode !== null) {
      resolve(child.exitCode);
      return;
    }
    child.once("exit", (code) => resolve(code));
  });
}

async function readJson(path: string): Promise<Record<string, any>> {
  return JSON.parse(await readFile(path, "utf8"));
}

describe.skipIf(!E2E)("live harness live coverage", () => {
  it("disposable run cleans its own resources", async () => {
    const directory = await temporaryDirectory("durable-ts-live-test-disposable-");
    const recordPath = join(directory, "run.json");
    const harness = new LiveHarness({
      env: disposableEnv({ [RECORD_ENV]: recordPath }),
    });
    const engine = await harness.start();
    const client = await Client.connect({
      natsUrl: engine.natsUrl,
      httpUrl: engine.httpUrl,
      group: "harness-disposable",
    });
    try {
      const handle = await client.promises.create(`harness-${Date.now()}`, {
        timeoutAt: Date.now() + 30_000,
        param: { ok: true },
      });
      expect(handle.id).toBeTruthy();
    } finally {
      await client.close();
    }
    await harness.close();

    const record = await readJson(recordPath);
    expect(record["cleanup_complete"]).toBe(true);
    expect(record["broker_resources"]).toEqual(
      expect.arrayContaining(["WORKFLOW", "KV_WORKFLOW_STATE"]),
    );
    await assertPidGone(engine.enginePid);
    const docker = dockerForEnv(process.env);
    expect(
      await inspectOwnedContainer(engine.containerName!, engine.runId, docker),
    ).toBeUndefined();
  }, 120_000);

  it("two disposable runs are isolated in parallel", async () => {
    const firstDirectory = await temporaryDirectory("durable-ts-live-test-parallel-a-");
    const secondDirectory = await temporaryDirectory("durable-ts-live-test-parallel-b-");
    const firstLog = join(firstDirectory, "probe.log");
    const secondLog = join(secondDirectory, "probe.log");
    const first = spawnProbe(
      probeEnv({
        PROBE_MODE: "pass",
        PROBE_OUT: join(firstDirectory, "out.json"),
        [RECORD_ENV]: join(firstDirectory, "run.json"),
      }),
      firstLog,
    );
    const second = spawnProbe(
      probeEnv({
        PROBE_MODE: "pass",
        PROBE_OUT: join(secondDirectory, "out.json"),
        [RECORD_ENV]: join(secondDirectory, "run.json"),
      }),
      secondLog,
    );
    const [firstCode, secondCode] = await Promise.all([
      waitForExit(first),
      waitForExit(second),
    ]);
    expect(firstCode, await readFile(firstLog, "utf8")).toBe(0);
    expect(secondCode, await readFile(secondLog, "utf8")).toBe(0);
    const firstOut = await readJson(join(firstDirectory, "out.json"));
    const secondOut = await readJson(join(secondDirectory, "out.json"));
    expect(firstOut["runId"]).not.toBe(secondOut["runId"]);
    expect(firstOut["containerName"]).not.toBe(secondOut["containerName"]);
    for (const directory of [firstDirectory, secondDirectory]) {
      const record = await readJson(join(directory, "run.json"));
      expect(record["cleanup_complete"]).toBe(true);
      await assertPidGone(record["engine_pid"]);
      expect(
        await inspectOwnedContainer(
          record["container_name"],
          record["run_id"],
          dockerForEnv(process.env),
        ),
      ).toBeUndefined();
    }
  }, 180_000);

  it("a deliberately failing test cleans up", async () => {
    const directory = await temporaryDirectory("durable-ts-live-test-failure-");
    const child = spawnProbe(
      probeEnv({
        PROBE_MODE: "fail",
        PROBE_OUT: join(directory, "out.json"),
        [RECORD_ENV]: join(directory, "run.json"),
      }),
      join(directory, "probe.log"),
    );
    const code = await waitForExit(child);
    expect(code, await readFile(join(directory, "probe.log"), "utf8")).not.toBe(0);
    const record = await readJson(join(directory, "run.json"));
    expect(record["cleanup_complete"]).toBe(true);
    await assertPidGone(record["engine_pid"]);
    expect(
      await inspectOwnedContainer(
        record["container_name"],
        record["run_id"],
        dockerForEnv(process.env),
      ),
    ).toBeUndefined();
  }, 180_000);

  it("a killed test process is cleaned by the watchdog", async () => {
    const directory = await temporaryDirectory("durable-ts-live-test-killed-");
    const output = join(directory, "out.json");
    const recordPath = join(directory, "run.json");
    const child = spawnProbe(
      probeEnv({
        PROBE_MODE: "hang",
        PROBE_OUT: output,
        [RECORD_ENV]: recordPath,
      }),
      join(directory, "probe.log"),
    );
    try {
      await waitFor(() => existsSync(output), 120_000, "probe readiness");
      const info = await readJson(output);
      const before = await readJson(recordPath);
      expect(before["container_id"]).toBeTruthy();
      expect(before["engine_pid"]).toBeTruthy();
      expect(before["watchdog_pid"]).toBeTruthy();
      if (!child.pid) throw new Error("probe did not start");
      process.kill(-child.pid, "SIGKILL");
      await waitForExit(child);
      await waitFor(
        async () => (await readJson(recordPath))["cleanup_complete"] === true,
        60_000,
        "watchdog cleanup",
      );
      await assertPidGone(info["enginePid"]);
      await assertPidGone(before["watchdog_pid"]);
      expect(
        await inspectOwnedContainer(
          info["containerName"],
          info["runId"],
          dockerForEnv(process.env),
        ),
      ).toBeUndefined();
    } finally {
      if (child.exitCode === null && child.signalCode === null && child.pid) {
        try {
          process.kill(-child.pid, "SIGKILL");
        } catch {
          // Already gone.
        }
      }
    }
  }, 180_000);

  it("existing broker profile preserves a foreign stream", async () => {
    const directory = await temporaryDirectory("durable-ts-live-test-existing-");
    const broker = await NatsFixture.start({
      name: `durable-ts-foreign-${randomUUID()}`,
      port: await freePort(),
    });
    const recordPath = join(directory, "existing.json");
    const harness = new LiveHarness({
      env: {
        ...disposableEnv(),
        [NATS_URL_ENV]: broker.url,
        [ANONYMOUS_ENV]: "1",
        [RECORD_ENV]: recordPath,
      },
    });
    try {
      // The fixture returns once the container starts, before NATS listens.
      await waitForJetStream(broker.url, 60_000, defaultDeps);
      const admin = await natsConnect({ servers: broker.url });
      await admin.request(
        "$JS.API.STREAM.CREATE.FOREIGN_STREAM",
        JSON.stringify({ name: "FOREIGN_STREAM", subjects: ["foreign.events"] }),
        { timeout: 5_000 },
      );
      admin.publish("foreign.events", new TextEncoder().encode("protected-payload"));
      await admin.flush();
      await admin.close();

      await harness.start();
      await harness.close();

      const record = await readJson(recordPath);
      expect(record["cleanup_complete"]).toBe(true);
      expect(record["broker_resources_removed"]).toEqual(
        expect.arrayContaining(["WORKFLOW", "KV_WORKFLOW_STATE"]),
      );

      const check = await natsConnect({ servers: broker.url });
      try {
        const info = await check.request(
          "$JS.API.STREAM.INFO.FOREIGN_STREAM",
          JSON.stringify({}),
          { timeout: 5_000 },
        );
        const infoBody = info.json<Record<string, unknown>>();
        expect(infoBody["error"]).toBeUndefined();
        const message = await check.request(
          "$JS.API.STREAM.MSG.GET.FOREIGN_STREAM",
          JSON.stringify({ seq: 1 }),
          { timeout: 5_000 },
        );
        const messageBody = message.json<{
          message?: { data?: string };
        }>();
        expect(new TextDecoder().decode(
          Uint8Array.from(atob(messageBody.message?.data ?? ""), (char) => char.charCodeAt(0)),
        )).toBe("protected-payload");
        const workflow = await check.request(
          "$JS.API.STREAM.INFO.WORKFLOW",
          JSON.stringify({}),
          { timeout: 5_000 },
        );
        expect(workflow.json<Record<string, unknown>>()["error"]).toBeDefined();
      } finally {
        await check.close();
      }
    } finally {
      await harness.close().catch(() => undefined);
      await broker.dispose();
    }
  }, 180_000);

  it("existing broker profile refuses pre-existing engine resources", async () => {
    const directory = await temporaryDirectory("durable-ts-live-test-refusal-");
    const broker = await NatsFixture.start({
      name: `durable-ts-refusal-${randomUUID()}`,
      port: await freePort(),
    });
    const recordPath = join(directory, "refusal.json");
    try {
      await waitForJetStream(broker.url, 60_000, defaultDeps);
      const admin = await natsConnect({ servers: broker.url });
      await admin.request(
        "$JS.API.STREAM.CREATE.WORKFLOW",
        JSON.stringify({ name: "WORKFLOW", subjects: ["workflow.requests.*"] }),
        { timeout: 5_000 },
      );
      await admin.close();

      const harness = new LiveHarness({
        env: {
          ...disposableEnv(),
          [NATS_URL_ENV]: broker.url,
          [ANONYMOUS_ENV]: "1",
          [RECORD_ENV]: recordPath,
        },
      });
      await expect(harness.start()).rejects.toThrow("already has engine resources");
      const record = await readJson(recordPath);
      expect(record["engine_pid"]).toBeNull();

      const check = await natsConnect({ servers: broker.url });
      try {
        const info = await check.request(
          "$JS.API.STREAM.INFO.WORKFLOW",
          JSON.stringify({}),
          { timeout: 5_000 },
        );
        expect(info.json<Record<string, unknown>>()["error"]).toBeUndefined();
      } finally {
        await check.close();
      }
    } finally {
      await broker.dispose();
    }
  }, 120_000);

  it("engine startup failure cleans the disposable broker", async () => {
    const directory = await temporaryDirectory("durable-ts-live-test-engine-start-");
    const script = join(directory, "failing-engine");
    await import("node:fs/promises").then(({ writeFile, chmod }) =>
      writeFile(script, "#!/bin/sh\nexit 9\n").then(() => chmod(script, 0o755)),
    );
    const recordPath = join(directory, "run.json");
    const harness = new LiveHarness({
      env: disposableEnv({
        DURABLE_NATS_E2E_BINARY: script,
        [RECORD_ENV]: recordPath,
      }),
    });
    await expect(harness.start()).rejects.toThrow("exit status 9");
    const record = await readJson(recordPath);
    expect(record["cleanup_complete"]).toBe(true);
    await assertPidGone(record["engine_pid"]);
    expect(
      await inspectOwnedContainer(
        record["container_name"],
        record["run_id"],
        dockerForEnv(process.env),
      ),
    ).toBeUndefined();
  }, 120_000);
});
