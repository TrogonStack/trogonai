#!/usr/bin/env node
// Run one compatibility operation against a TypeScript SDK build.

import { appendFileSync } from "node:fs";
import { pathToFileURL } from "node:url";

function parseArgs(argv) {
  const args = {};
  for (let index = 0; index < argv.length; index += 2) {
    const key = argv[index];
    if (!key.startsWith("--")) throw new Error(`unexpected argument: ${key}`);
    args[key.slice(2)] = argv[index + 1];
  }
  return args;
}

function emit(payload) {
  process.stdout.write(`${JSON.stringify(payload)}\n`);
}

function required(args, name) {
  const value = args[name];
  if (!value) throw new Error(`--${name} is required`);
  return value;
}

function noteInvocation(logPath, event, fn, detail) {
  if (!logPath) return;
  const suffix = detail === undefined ? "" : `:${detail}`;
  appendFileSync(logPath, `${event}:${fn}${suffix}\n`);
}

async function loadSdk(args) {
  return import(pathToFileURL(required(args, "sdk-dist")).href);
}

async function connect(sdk, args) {
  return sdk.Client.connect({
    natsUrl: required(args, "nats-url"),
    httpUrl: required(args, "http-url"),
    group: required(args, "group"),
    pid: required(args, "pid"),
  });
}

async function taskRecord(sdk, client, taskId) {
  const response = await client.network.send({
    kind: "task.get",
    head: { corrId: "", version: sdk.VERSION },
    data: { id: taskId },
  });
  return response.data.task;
}

async function waitFor(predicate, timeoutMs, description) {
  const deadline = Date.now() + timeoutMs;
  let lastError;
  while (Date.now() < deadline) {
    try {
      const value = await predicate();
      if (value) return value;
    } catch (error) {
      lastError = error;
    }
    await new Promise((resolve) => setTimeout(resolve, 100));
  }
  if (lastError) throw lastError;
  throw new Error(`timed out waiting for ${description}`);
}

async function runWorker(sdk, args) {
  const mode = required(args, "mode");
  const label = required(args, "worker-label");
  const logPath = args["invocation-log"];
  const worker = await sdk.Worker.connect({
    url: required(args, "nats-url"),
    group: required(args, "group"),
    pid: required(args, "pid"),
    requiredCapabilities:
      mode === "gated" || mode === "mixed-gated"
        ? [sdk.ENGINE_INFO_CAPABILITY]
        : [],
    discoveryRetry: false,
  });

  async function compat_step(_ctx, value) {
    return Number(value) * 2;
  }

  async function compat_child(_ctx, value) {
    return { child: value };
  }

  worker.register("compat_step", compat_step);
  worker.register("compat_child", compat_child);
  worker.register("compat_mixed", async (_ctx, value) => {
    noteInvocation(logPath, "complete", "compat_mixed", String(value));
    return { worker: label, value };
  });
  worker.register("compat_gated", async () => {
    noteInvocation(logPath, "user-code", "compat_gated");
    return "gated";
  });
  worker.register("compat_simple", function* (ctx, value) {
    noteInvocation(logPath, "start", "compat_simple");
    const stepped = yield* ctx.step(compat_step, value);
    const child = yield* ctx.rpc("compat_child", stepped);
    noteInvocation(logPath, "complete", "compat_simple");
    return { worker: label, value, stepped, child };
  });
  worker.register("compat_external", function* (ctx, waitId) {
    noteInvocation(logPath, "start", "compat_external");
    const decision = yield* ctx.external(waitId);
    noteInvocation(logPath, "complete", "compat_external");
    return { decision, completedBy: label };
  });
  worker.register("compat_timer", function* (ctx, ms) {
    noteInvocation(logPath, "start", "compat_timer");
    yield* ctx.sleep(Number(ms));
    noteInvocation(logPath, "complete", "compat_timer");
    return { timer: "fired", completedBy: label };
  });

  try {
    await worker.start();
  } catch (error) {
    emit({
      event: "startup-error",
      role: "worker",
      mode,
      sdkVersion: sdk.VERSION,
      type: error?.constructor?.name ?? typeof error,
      message: String(error?.message ?? error),
      status: error?.status ?? null,
      missingCapabilities: [...(error?.missingCapabilities ?? [])],
      userCodeCalls: 0,
    });
    process.exit(0);
    return;
  }

  const engineInfo = worker.engineInfo;
  emit({
    event: "ready",
    role: "worker",
    mode,
    sdkVersion: sdk.VERSION,
    workerDiscoveryProbe: engineInfo !== undefined,
    workerDiscovery:
      engineInfo === undefined
        ? null
        : {
            protocolVersion: engineInfo.protocolVersion,
            capabilities: [...engineInfo.capabilities].sort(),
          },
    workerSubscribed: true,
  });
  await new Promise(() => {});
}

async function runSimple(sdk, args) {
  const client = await connect(sdk, args);
  try {
    const rootId = required(args, "root-id");
    const value = JSON.parse(required(args, "value-json"));
    const handle = await client.workflows.start(rootId, "compat_simple", [value]);
    const result = await handle.result({ timeoutMs: 30_000 });
    const finalPromise = await client.workflows.get(rootId);
    const task = await taskRecord(sdk, client, rootId);
    emit({
      role: "run-simple",
      sdkVersion: sdk.VERSION,
      result,
      finalState: finalPromise.state,
      taskState: task.state,
    });
  } finally {
    await client.close();
  }
}

async function runMixed(sdk, args) {
  const client = await connect(sdk, args);
  try {
    const rootId = required(args, "root-id");
    const value = JSON.parse(required(args, "value-json"));
    const handle = await client.workflows.start(rootId, "compat_mixed", [value]);
    const result = await handle.result({ timeoutMs: 30_000 });
    const finalPromise = await client.workflows.get(rootId);
    const task = await taskRecord(sdk, client, rootId);
    emit({
      role: "run-mixed",
      sdkVersion: sdk.VERSION,
      result,
      finalState: finalPromise.state,
      taskState: task.state,
    });
  } finally {
    await client.close();
  }
}

async function startRetained(sdk, args, kind) {
  const client = await connect(sdk, args);
  try {
    const rootId = required(args, "root-id");
    const fnName = kind === "timer" ? "compat_timer" : "compat_external";
    const fnArg = kind === "timer" ? Number(required(args, "sleep-ms")) : required(args, "wait-id");
    await client.workflows.start(rootId, fnName, [fnArg]);
    const task = await waitFor(async () => {
      const current = await taskRecord(sdk, client, rootId);
      return current.state === "suspended" ? current : null;
    }, 20_000, "task suspension");
    if (kind === "external") {
      const waitId = required(args, "wait-id");
      const wait = await waitFor(async () => {
        const current = await client.waits.get(waitId);
        return current.state === "pending" ? current : null;
      }, 10_000, "external wait");
      const workflow = await client.workflows.get(rootId);
      emit({
        role: "start-retained",
        sdkVersion: sdk.VERSION,
        taskState: task.state,
        waitState: wait.state,
        workflowState: workflow.state,
      });
    } else {
      const timerId = required(args, "timer-id");
      const timer = await client.promises.get(timerId);
      const workflow = await client.workflows.get(rootId);
      emit({
        role: "start-timer",
        sdkVersion: sdk.VERSION,
        taskState: task.state,
        timerState: timer.state,
        workflowState: workflow.state,
      });
    }
  } finally {
    await client.close();
  }
}

async function inspectRetained(sdk, args, kind) {
  const client = await connect(sdk, args);
  try {
    const rootId = required(args, "root-id");
    const task = await taskRecord(sdk, client, rootId);
    const workflow = await client.workflows.get(rootId);
    const payload = {
      role: "inspect-retained",
      sdkVersion: sdk.VERSION,
      taskState: task.state,
      taskResumes: task.resumes,
      workflowState: workflow.state,
    };
    if (kind === "timer") {
      const timer = await client.promises.get(required(args, "timer-id"));
      payload.timerState = timer.state;
      payload.timerSettledAt = timer.settledAt ?? null;
    } else {
      const wait = await client.waits.get(required(args, "wait-id"));
      payload.waitState = wait.state;
    }
    emit(payload);
  } finally {
    await client.close();
  }
}

async function settleWait(sdk, args) {
  const client = await connect(sdk, args);
  try {
    const wait = await client.waits.resolve(
      required(args, "wait-id"),
      JSON.parse(required(args, "value-json")),
    );
    emit({
      role: "settle-wait",
      sdkVersion: sdk.VERSION,
      waitState: wait.state,
    });
  } finally {
    await client.close();
  }
}

async function awaitResult(sdk, args) {
  const client = await connect(sdk, args);
  try {
    const rootId = required(args, "root-id");
    const finalPromise = await waitFor(async () => {
      const current = await client.workflows.get(rootId);
      return current.state === "resolved" ? current : null;
    }, 45_000, "workflow resolution");
    const task = await taskRecord(sdk, client, rootId);
    emit({
      role: "await-result",
      sdkVersion: sdk.VERSION,
      result: sdk.defaultCodec.decode(finalPromise.value),
      finalState: finalPromise.state,
      taskState: task.state,
    });
  } finally {
    await client.close();
  }
}

async function main() {
  const args = parseArgs(process.argv.slice(2));
  const role = required(args, "role");
  const sdk = await loadSdk(args);
  if (role === "worker") return runWorker(sdk, args);
  if (role === "run-simple") return runSimple(sdk, args);
  if (role === "run-mixed") return runMixed(sdk, args);
  if (role === "start-retained") return startRetained(sdk, args, "external");
  if (role === "start-timer") return startRetained(sdk, args, "timer");
  if (role === "inspect-retained") return inspectRetained(sdk, args, "external");
  if (role === "inspect-timer") return inspectRetained(sdk, args, "timer");
  if (role === "settle-wait") return settleWait(sdk, args);
  if (role === "await-result") return awaitResult(sdk, args);
  throw new Error(`unknown role: ${role}`);
}

main().catch((error) => {
  process.stderr.write(`${error?.stack ?? error}\n`);
  process.exit(1);
});
