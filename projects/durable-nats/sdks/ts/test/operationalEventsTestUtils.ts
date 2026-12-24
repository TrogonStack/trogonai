import { performance } from "node:perf_hooks";
import { defaultCodec } from "../src/codec.js";
import type { Network, NetworkRequestOptions } from "../src/network.js";
import { LocalNetwork } from "../src/network.js";
import type { WorkerOperationalEvent } from "../src/operationalEvents.js";
import { externalWaitCreateData } from "../src/waits.js";
import type {
  DurablePromise,
  RequestEnvelope,
  ResponseEnvelope,
} from "../src/wire.js";

export const HEAD = { corrId: "", version: "" };

const decoder = new TextDecoder();

export function executeMessage(id: string, version: number): Uint8Array {
  return new TextEncoder().encode(JSON.stringify({
    kind: "execute",
    head: { serverUrl: "" },
    data: { task: { id, version } },
  }));
}

export async function createReleasedTask(
  network: Network,
  id: string,
  functionName: string,
  group: string,
): Promise<number> {
  const action = {
    kind: "promise.create",
    head: HEAD,
    data: {
      id,
      timeoutAt: 4_000_000_000_000,
      param: defaultCodec.encode([]),
      tags: {
        "workflow:fn": functionName,
        "workflow:target": `workers.${group}`,
      },
    },
  };
  const response = await network.send<unknown, { task: { version: number } }>({
    kind: "task.create",
    head: HEAD,
    data: { pid: "starter", ttl: 60_000, action },
  });
  await network.send({
    kind: "task.release",
    head: HEAD,
    data: { id, version: response.data.task.version },
  });
  return response.data.task.version;
}

export async function createPendingWait(network: Network, id: string): Promise<void> {
  await network.send({
    kind: "promise.create",
    head: HEAD,
    data: externalWaitCreateData(id),
  });
}

export async function settleWait(
  network: Network,
  id: string,
  value: unknown,
): Promise<void> {
  await network.send({
    kind: "promise.settle",
    head: HEAD,
    data: { id, state: "resolved", value: defaultCodec.encode(value) },
  });
}

export async function readPromise(
  network: Network,
  id: string,
): Promise<DurablePromise> {
  const response = await network.send<{ id: string }, { promise: DurablePromise }>({
    kind: "promise.get",
    head: HEAD,
    data: { id },
  });
  return response.data.promise;
}

export async function waitForOperationalEvent(
  events: readonly WorkerOperationalEvent[],
  predicate: (event: WorkerOperationalEvent) => boolean,
): Promise<void> {
  const deadline = performance.now() + 2_000;
  while (!events.some(predicate)) {
    if (performance.now() >= deadline) {
      throw new Error("timed out waiting for operational event");
    }
    await new Promise((resolve) => setTimeout(resolve, 5));
  }
}

export class RecordingNetwork implements Network {
  readonly requests: RequestEnvelope[] = [];

  constructor(protected readonly inner: Network) {}

  async send<D, R>(
    env: RequestEnvelope<D>,
    options?: NetworkRequestOptions,
  ): Promise<ResponseEnvelope<R>> {
    this.requests.push(env as RequestEnvelope);
    return this.inner.send<D, R>(env, options);
  }

  subscribe(subject: string, cb: (raw: Uint8Array) => void): Promise<() => void> {
    return this.inner.subscribe(subject, cb);
  }

  publish(subject: string, data: Uint8Array): Promise<void> {
    return this.inner.publish(subject, data);
  }

  close(): Promise<void> {
    return this.inner.close();
  }
}

export class LimitedExecuteNetwork extends RecordingNetwork {
  private executeCount = 0;

  constructor(
    inner: LocalNetwork,
    private readonly maxExecutes: number,
  ) {
    super(inner);
  }

  override subscribe(
    subject: string,
    cb: (raw: Uint8Array) => void,
  ): Promise<() => void> {
    return super.subscribe(subject, (raw) => {
      let kind: string | undefined;
      try {
        kind = (JSON.parse(decoder.decode(raw)) as { kind?: string }).kind;
      } catch {
        cb(raw);
        return;
      }
      if (kind !== "execute") {
        cb(raw);
        return;
      }
      if (this.executeCount >= this.maxExecutes) return;
      this.executeCount++;
      cb(raw);
    });
  }
}
