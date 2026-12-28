import { LocalNetwork } from "../../src/network.js";
import { Worker } from "../../src/worker.js";
import { Context } from "../../src/context.js";
import { defaultCodec } from "../../src/codec.js";
import { FunctionRegistry } from "../../src/registry.js";
import { runCoroutine, type CoroutineResult, type Effect } from "../../src/coroutine.js";
import type {
  DurablePromise,
  PromiseCreateData,
  RequestEnvelope,
  ResponseEnvelope,
  Tags,
  Value,
} from "../../src/wire.js";

export type Workflow = (ctx: Context, ...args: unknown[]) => Generator<Effect, unknown, unknown>;

/** Records every request kind that reaches the in-process server. */
export class SpyNetwork extends LocalNetwork {
  readonly kinds: string[] = [];
  /** IDs passed to `promise.create`, in order. */
  readonly created: string[] = [];
  private interceptor: ((env: RequestEnvelope<unknown>) => ResponseEnvelope<unknown> | undefined) | undefined;

  intercept(fn: (env: RequestEnvelope<unknown>) => ResponseEnvelope<unknown> | undefined): void {
    this.interceptor = fn;
  }

  override async send<D, R>(env: RequestEnvelope<D>): Promise<ResponseEnvelope<R>> {
    this.kinds.push(env.kind);
    if (env.kind === "promise.create") this.created.push((env.data as PromiseCreateData).id);
    const replaced = this.interceptor?.(env as RequestEnvelope<unknown>);
    if (replaced) return replaced as ResponseEnvelope<R>;
    return super.send(env);
  }
}

export async function getPromise(network: LocalNetwork, id: string): Promise<DurablePromise | undefined> {
  try {
    const resp = await network.send<{ id: string }, { promise: DurablePromise }>({
      kind: "promise.get",
      head: { corrId: "", version: "" },
      data: { id },
    });
    return resp.data.promise;
  } catch {
    return undefined;
  }
}

export async function createPromise(
  network: LocalNetwork,
  id: string,
  tags: Tags,
  param: Value = defaultCodec.encode([]),
): Promise<DurablePromise> {
  const data: PromiseCreateData = { id, timeoutAt: Date.now() + 60_000, param, tags };
  const resp = await network.send<PromiseCreateData, { promise: DurablePromise }>({
    kind: "promise.create",
    head: { corrId: "", version: "" },
    data,
  });
  return resp.data.promise;
}

export async function settlePromise(
  network: LocalNetwork,
  id: string,
  state: "resolved" | "rejected",
  value: Value,
): Promise<void> {
  await network.send({
    kind: "promise.settle",
    head: { corrId: "", version: "" },
    data: { id, state, value },
  });
}

/** Runs a registered generator against the network the way a live attempt does. */
export async function attempt(
  network: LocalNetwork,
  registry: FunctionRegistry,
  rootId: string,
  fnName: string,
  args: unknown[] = [],
): Promise<CoroutineResult> {
  if (!(await getPromise(network, rootId))) {
    await createPromise(network, rootId, { "workflow:fn": fnName, "workflow:invoke": fnName }, defaultCodec.encode(args));
  }
  const ctx = new Context({
    corrId: rootId,
    attempt: 0,
    network,
    codec: defaultCodec,
    pid: "test",
    ttl: 30_000,
    group: "test",
    registry,
  });
  const fn = registry.get(fnName)!.fn as unknown as Workflow;
  return runCoroutine(rootId, fn(ctx, ...args), {
    network,
    codec: defaultCodec,
    pid: "test",
    ttl: 30_000,
    group: "test",
    registry,
  });
}

/** Runs an attempt and settles the root the way a worker does. */
export async function runToSettlement(
  network: LocalNetwork,
  registry: FunctionRegistry,
  rootId: string,
  fnName: string,
  args: unknown[] = [],
): Promise<CoroutineResult> {
  const result = await attempt(network, registry, rootId, fnName, args);
  if (result.type === "done") {
    await settlePromise(network, rootId, "resolved", defaultCodec.encode(result.value));
  } else if (result.type === "error") {
    const error = result.error instanceof Error ? { message: result.error.message } : result.error;
    await settlePromise(network, rootId, "rejected", defaultCodec.encode(error));
  }
  return result;
}

const te = new TextEncoder();

export function executeMessage(taskId: string, version: number): Uint8Array {
  return te.encode(
    JSON.stringify({ kind: "execute", head: { serverUrl: "" }, data: { task: { id: taskId, version } } }),
  );
}

/** Creates the promise and task for a root, leaving the task pending for a worker. */
export async function setupTask(
  network: LocalNetwork,
  taskId: string,
  fnName: string,
  pid: string,
  group: string,
): Promise<void> {
  const data: PromiseCreateData = {
    id: taskId,
    timeoutAt: Date.now() + 60_000,
    param: defaultCodec.encode([]),
    tags: { "workflow:fn": fnName, "workflow:target": `workers.${group}` },
  };
  const resp = await network.send<unknown, { task: { version: number } }>({
    kind: "task.create",
    head: { corrId: "", version: "" },
    data: {
      pid,
      ttl: 30_000,
      action: { kind: "promise.create", head: { corrId: "", version: "" }, data },
    },
  });
  await network.send({
    kind: "task.release",
    head: { corrId: "", version: "" },
    data: { id: taskId, version: resp.data.task.version },
  });
}

export function sleep(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

export async function startWorker(
  network: LocalNetwork,
  group: string,
  register: (worker: Worker) => void,
): Promise<Worker> {
  const worker = Worker.createLocal(network, group, `${group}-pid`, { ttl: 2_000 });
  register(worker);
  await worker.start();
  return worker;
}
