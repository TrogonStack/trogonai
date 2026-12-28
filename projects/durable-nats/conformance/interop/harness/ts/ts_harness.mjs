#!/usr/bin/env node
// Interoperability harness for the TypeScript SDK.
//
// worker --nats URL --http URL --group GROUP
// client --nats URL --http URL --group GROUP --worker-sdk SDK --scenario SCENARIO --id ID
//        [--codec native|standard] [--request-transport connect]
// replay --nats URL --http URL --root-id ID
// signal --nats URL --http URL --group GROUP --steps JSON
// actor|object|turn --nats URL --http URL --group GROUP --steps JSON [--request-transport connect|nats]

import { appendFile } from "node:fs/promises";
import { parseArgs } from "node:util";
import {
  ActorClient,
  ActorWorker,
  Client,
  Worker,
  ConnectNetwork,
  FunctionRegistry,
  NatsNetwork,
  ObjectCommandConflictError,
  ObjectHandle,
  defaultCodec,
  object,
  replay,
  signalErrorCode,
  workerSubject,
} from "../../../../sdks/ts/dist/index.js";

const emit = (payload) => {
  process.stdout.write(`${JSON.stringify(payload)}\n`);
};

class StandardJsonCodec {
  encode(value) {
    return { data: Buffer.from(JSON.stringify(value), "utf8").toString("base64") };
  }
  decode(value) {
    if (value.data === undefined || value.data === "") return undefined;
    return JSON.parse(Buffer.from(value.data, "base64").toString("utf8"));
  }
}

const standardCodec = new StandardJsonCodec();
const standardValue = (value) => standardCodec.encode(value);

function signalError(error) {
  return {
    ok: false,
    status: error?.response?.head?.status,
    code: signalErrorCode(error),
    error: String(error),
  };
}

const gate = async () => {
  await new Promise((resolve) => setTimeout(resolve, 120_000));
  return "late";
};

const slow = async () => {
  await new Promise((resolve) => setTimeout(resolve, 120_000));
  return "late";
};

function* wait(ctx) {
  yield* ctx.rpc("gate");
  return "awake";
}

const FUNCTIONS = {
  echo: async (_ctx, value) => value,
  fail: async () => {
    throw new Error("interop-boom");
  },
  gate,
  slow,
  wait,
};

function registerAll(register) {
  for (const [name, fn] of Object.entries(FUNCTIONS)) register(name, fn);
}

async function runWorker(opts) {
  const worker = await Worker.connect({
    url: opts.nats,
    group: opts.group,
    pid: "interop-typescript-worker",
    ttl: 30_000,
    origin: opts.group,
  });
  registerAll((name, fn) => worker.register(name, fn));
  await worker.start();
  emit({ event: "ready", sdk: "typescript", group: opts.group });
  await new Promise(() => {});
}

function paramFor(workerSdk, fn, value, codecMode) {
  if (workerSdk === "python") return { func: fn, args: [value], kwargs: {} };
  if (workerSdk === "rust") {
    return codecMode === "standard" ? [standardValue(value)] : [value];
  }
  return [value];
}

function childId(rootId, workerSdk) {
  return `${rootId}${workerSdk === "typescript" ? "." : "/"}0`;
}

async function start(client, workerSdk, fn, rootId, value, codecMode) {
  if (workerSdk === "typescript") {
    return client.workflows.start(rootId, fn, [value]);
  }
  return client.promises.create(rootId, {
    timeoutAt: Date.now() + 60_000,
    param: paramFor(workerSdk, fn, value, codecMode),
    tags: {
      "workflow:fn": fn,
      "workflow:target": `nats://${workerSubject(client.group)}`,
    },
  });
}

async function waitForChild(client, id, timeoutMs = 15_000) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    try {
      await client.promises.get(id);
      return true;
    } catch {
      await new Promise((resolve) => setTimeout(resolve, 100));
    }
  }
  return false;
}

async function runClient(opts) {
  const started = Date.now();
  if (opts["request-transport"] && opts["request-transport"] !== "connect") {
    throw new Error("This TypeScript client uses Connect for requests");
  }
  const codecMode = opts.codec ?? "native";
  const codec = codecMode === "standard" ? standardCodec : defaultCodec;
  const client = await Client.connect({
    natsUrl: opts.nats,
    httpUrl: opts.http,
    group: opts.group,
    origin: opts.group,
    codec,
  });

  const fn = {
    resolve: "echo",
    reject: "fail",
    unknown: "slow",
    external: "wait",
  }[opts.scenario];
  const value = "interop-value";
  const result = {
    client: "typescript",
    worker: opts["worker-sdk"],
    scenario: opts.scenario,
    transport: {
      request: "connect",
      delivery: "nats",
    },
    codec: codecMode,
    rootId: opts.id,
  };

  try {
    const handle = await start(client, opts["worker-sdk"], fn, opts.id, value, codecMode);
    if (opts.scenario === "external") {
      const child = childId(opts.id, opts["worker-sdk"]);
      if (!(await waitForChild(client, child))) {
        result.outcome = "error";
        result.error = `wait child ${child} did not appear`;
        emit(result);
        return;
      }
      await new Promise((resolve) => setTimeout(resolve, 250));
      await client.promises.resolve(child, { approved: true });
    }

    if (opts.scenario === "unknown") {
      const deadline = Date.now() + 2_000;
      let promise = await client.promises.get(opts.id);
      while (promise.state === "pending" && Date.now() < deadline) {
        await new Promise((resolve) => setTimeout(resolve, Math.min(100, deadline - Date.now())));
        promise = await client.promises.get(opts.id);
      }
      result.observedState = promise.state;
      result.outcome = promise.state === "pending" ? "unknown" : promise.state;
    } else {
      try {
        const decoded = await Promise.race([
          handle.result(),
          new Promise((_, reject) => setTimeout(() => reject(new Error("deadline")), 20_000).unref()),
        ]);
        result.outcome = "resolved";
        result.value = decoded;
      } catch (error) {
        const promise = await client.promises.get(opts.id);
        result.outcome = promise.state === "rejected" ? "rejected" : "error";
        result.observedState = promise.state;
        result.error = String(error);
        if (promise.state === "rejected") {
          result.rejectionDetail = promise.value.headers?.error ?? codec.decode(promise.value);
        }
      }
    }
  } catch (error) {
    result.outcome = "error";
    result.error = String(error);
  } finally {
    result.durationMs = Date.now() - started;
    await client.close();
  }
  emit(result);
}

async function runReplay(opts) {
  const network = new ConnectNetwork(opts.nats, opts.http, opts.group ?? "replay");
  const registry = new FunctionRegistry();
  registerAll((name, fn) => registry.register(name, fn));
  try {
    const report = await replay({ network, registry, rootId: opts["root-id"] });
    emit({
      reader: "typescript",
      rootId: opts["root-id"],
      outcome: report.outcome.type,
      detail: JSON.stringify(report.outcome),
      calls: report.calls.length,
    });
  } catch (error) {
    emit({ reader: "typescript", rootId: opts["root-id"], outcome: "error", detail: String(error) });
  } finally {
    await network.close();
  }
}

async function runSignalStep(client, step, capture) {
  const op = step.op;
  const base = { op };
  try {
    if (op === "send") {
      const sent = await client.signals.send({
        inbox: step.inbox,
        signal: step.signal,
        messageId: step.messageId,
        payload: step.payload ?? {},
        ...(step.generation !== undefined ? { generation: step.generation } : {}),
      });
      return {
        ...base,
        ok: true,
        receipt: sent.receipt,
        duplicate: sent.duplicate,
        activeGeneration: sent.activeGeneration,
      };
    }
    if (op === "receive") {
      capture.value = undefined;
      const received = await client.signals.receive({
        inbox: step.inbox,
        signal: step.signal,
        ...(step.generation !== undefined ? { generation: step.generation } : {}),
        ...(step.cursor !== undefined ? { cursor: step.cursor } : {}),
        ...(step.taskId !== undefined ? { taskId: step.taskId } : {}),
      });
      const message = received.message === null
        ? null
        : {
            receipt: received.message.receipt,
            payload: received.message.payload,
            wirePayload: capture.value ?? null,
          };
      return {
        ...base,
        ok: true,
        message,
        replay: received.replay,
        activeGeneration: received.activeGeneration,
        compacted: received.compacted,
      };
    }
    if (op === "bind") {
      const bound = await client.signals.bind({
        inbox: step.inbox,
        generation: step.generation,
        taskId: step.taskId,
      });
      return {
        ...base,
        ok: true,
        inbox: bound.inbox,
        activeGeneration: bound.activeGeneration,
        taskId: bound.taskId,
      };
    }
    if (op === "receipt") {
      const found = await client.signals.receipt({
        inbox: step.inbox,
        signal: step.signal,
        messageId: step.messageId,
      });
      return {
        ...base,
        ok: true,
        receipt: found.receipt,
        activeGeneration: found.activeGeneration,
      };
    }
    if (op === "close") {
      const closed = await client.signals.close({ inbox: step.inbox });
      return { ...base, ok: true, inbox: closed.inbox, state: closed.state };
    }
    return { ...base, ok: false, error: `unknown op: ${op}` };
  } catch (error) {
    return { ...base, ...signalError(error) };
  }
}

async function runSignal(opts) {
  const steps = JSON.parse(opts.steps);
  const results = [];
  for (const step of steps) {
    const baseCodec = step.codec === "standard" ? standardCodec : defaultCodec;
    const headers = step.headers ?? {};
    const capture = { value: undefined };
    const codec = {
      encode(value) {
        const encoded = baseCodec.encode(value);
        return Object.keys(headers).length > 0 ? { ...encoded, headers } : encoded;
      },
      decode(value) {
        capture.value = value;
        return baseCodec.decode(value);
      },
    };
    const client = await Client.connect({
      natsUrl: opts.nats,
      httpUrl: opts.http,
      group: opts.group,
      origin: opts.group,
      codec,
    });
    try {
      results.push(await runSignalStep(client, step, capture));
    } finally {
      await client.close();
    }
  }
  emit({ sdk: "typescript", steps: results });
}

async function runActor(opts) {
  const { actorSteps, actorResults, delegate } = await import("../../../../sdks/ts/test/helpers/actorInterop.ts");
  const steps = actorSteps.parse(JSON.parse(opts.steps));
  const nats = opts["request-transport"] === "nats";
  const connection = nats
    ? await NatsNetwork.connect({ url: opts.nats }, opts.group)
    : await Client.connect({ natsUrl: opts.nats, httpUrl: opts.http, group: opts.group });
  const results = [];
  try {
    for (const step of steps) {
      if (step.op === "work" || step.op === "delegate") {
        const options = step.op === "work" ? { leaseMs: 2000 } : {};
        const worker = nats
          ? new ActorWorker(connection, "counter", 0, options)
          : connection.actorWorker("counter", 0, options);
        if (step.op === "delegate") worker.register("delegate", delegate);
        else worker.register("add", async (ctx, input) => {
          for (let i = (ctx.progress ?? 0) + 1; i <= input; i++) {
            await appendFile(step.ledger, [ctx.invocationId, ctx.attempt, i].join(" ") + "\n");
            ctx.state++;
            await ctx.checkpoint(i);
            if (step.hold && i === 3) {
              emit({ checkpointed: true });
              await new Promise(resolve => setTimeout(resolve, 60000));
            }
          }
          return ctx.state;
        });
        results.push({ worked: !!await worker.runOnce() });
        continue;
      }
      const actor = nats
        ? new ActorClient(connection, "counter", step.key)
        : connection.actor("counter", step.key);
      if (step.op === "inspect") {
        const { entries: [entry], nextSequence } = await actor.inspect({ limit: 1 });
        const { status, attempt, checkpointIndex, pendingInstructions, leaseExpirations, child } = entry;
        results.push({
          status, attempt, checkpointIndex, pendingInstructions, leaseExpirations,
          child: child ? [child.name, child.key, child.invocationId] : null,
          nextSequence: nextSequence ?? null,
        });
        continue;
      }
      const { status, sequence, attempt, checkpointIndex, result } = step.op === "submit"
        ? await actor.submit(step.method, step.input, { invocationId: step.id })
        : step.op === "steer"
          ? await actor.steer(step.id, step.value, { instructionId: step.instructionId })
          : await actor.get(step.id);
      results.push({ status, sequence, attempt, checkpointIndex, result });
    }
  } finally {
    await connection.close();
  }
  emit({ sdk: "typescript", steps: actorResults.parse(results) });
}

async function runObject(opts, exclusive) {
  let delayMs;
  function deposit(ctx, { amount, memo }) {
    ctx.state.balance += amount;
    ctx.state.memo = memo;
    return ctx.state;
  }
  const account = object({
    name: "account",
    initialState: { balance: 0, memo: "" },
    handlers: exclusive ? {} : { deposit },
    exclusiveHandlers: exclusive ? {
      async deposit(ctx, input) {
        if (delayMs !== undefined) {
          emit({ entered: true });
          await new Promise((resolve) => setTimeout(resolve, delayMs));
        }
        return deposit(ctx, input);
      },
    } : {},
    views: { snapshot: (ctx) => ctx.state },
  });
  const transport = opts["request-transport"] ?? "connect";
  if (!["connect", "nats"].includes(transport)) throw new Error("unknown object transport");
  const connection = transport === "nats"
    ? await NatsNetwork.connect({ url: opts.nats }, opts.group)
    : await Client.connect({ natsUrl: opts.nats, httpUrl: opts.http, group: opts.group });
  const results = [];
  try {
    for (const step of JSON.parse(opts.steps)) {
      const { op, key, input, commandId, leaseMs } = step;
      delayMs = step.delayMs;
      const handle = transport === "nats"
        ? new ObjectHandle(connection, account, key)
        : connection.object(account, key);
      try {
        const value = op === "view"
          ? await handle.view("snapshot")
          : exclusive
            ? await handle.callExclusive(op, input, { commandId, leaseMs })
            : await handle.call(op, input, { commandId });
        results.push({ ok: true, value });
      } catch (error) {
        if (!(error instanceof ObjectCommandConflictError)) throw error;
        results.push({ ok: false, code: error.code });
      }
    }
  } finally {
    await connection.close();
  }
  emit({ sdk: "typescript", steps: results });
}

const { values, positionals } = parseArgs({
  allowPositionals: true,
  strict: false,
  options: {
    nats: { type: "string" },
    http: { type: "string" },
    group: { type: "string" },
    "worker-sdk": { type: "string" },
    scenario: { type: "string" },
    id: { type: "string" },
    codec: { type: "string" },
    "request-transport": { type: "string" },
    "root-id": { type: "string" },
    steps: { type: "string" },
  },
});

const command = positionals[0];
if (command === "worker") await runWorker(values);
else if (command === "client") await runClient(values);
else if (command === "replay") await runReplay(values);
else if (command === "signal") await runSignal(values);
else if (command === "actor") await runActor(values);
else if (command === "object" || command === "turn") await runObject(values, command === "turn");
else throw new Error(`unknown command: ${command}`);
