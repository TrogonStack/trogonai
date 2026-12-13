import { describe, expect, it, vi } from "vitest";
import {
  Context,
  LocalNetwork,
  Worker,
  defaultCodec,
  type Codec,
  type DurablePromise,
  type RequestEnvelope,
  type ResponseEnvelope,
} from "../src/index.ts";
import { VERSION } from "../src/wire.ts";

const MARKER = "unencodable-marker";
const ROOT_ID = "encode-input";

class RecordingNetwork extends LocalNetwork {
  readonly requests: RequestEnvelope[] = [];

  override async send<D, R>(env: RequestEnvelope<D>): Promise<ResponseEnvelope<R>> {
    this.requests.push(env);
    return super.send<D, R>(env);
  }
}

function markerCodec(failure: Error): Codec {
  return {
    encode(value) {
      if (Array.isArray(value) && value.includes(MARKER)) throw failure;
      return defaultCodec.encode(value);
    },
    decode(value) {
      return defaultCodec.decode(value);
    },
  };
}

async function runWorkflow(
  handler: (ctx: Context, ...args: unknown[]) => unknown,
  codec: Codec,
): Promise<{ requests: RequestEnvelope[]; root: DurablePromise }> {
  const network = new RecordingNetwork();
  const worker = Worker.createLocal(network, "encode", "encode-worker", { codec });
  worker.register("charge", handler);
  await worker.start();
  try {
    await network.send({
      kind: "task.create",
      head: { corrId: "", version: "" },
      data: {
        pid: "encode-worker",
        ttl: 30_000,
        action: {
          kind: "promise.create",
          head: { corrId: "", version: VERSION },
          data: {
            id: ROOT_ID,
            timeoutAt: Date.now() + 60_000,
            param: defaultCodec.encode([]),
            tags: { "workflow:target": "workers.encode", "workflow:fn": "charge" },
          },
        },
      },
    });
    await network.send({
      kind: "task.release",
      head: { corrId: "", version: "" },
      data: { id: ROOT_ID, version: 1 },
    });

    let root: DurablePromise | undefined;
    await vi.waitFor(async () => {
      const response = await network.send<{ id: string }, { promise: DurablePromise }>({
        kind: "promise.get",
        head: { corrId: "", version: "" },
        data: { id: ROOT_ID },
      });
      root = response.data.promise;
      expect(root.state).toBe("resolved");
    });
    return { requests: network.requests, root: root! };
  } finally {
    await worker.stop();
  }
}

function childRequests(requests: RequestEnvelope[], id: string): RequestEnvelope[] {
  return requests.filter((request) => {
    if (request.kind === "promise.create") {
      return (request.data as { id?: string }).id === id;
    }
    if (request.kind === "task.create") {
      const action = (request.data as {
        action?: { data?: { id?: string } };
      }).action;
      return action?.data?.id === id;
    }
    return false;
  });
}

async function markerChild() {
  return "marker";
}

async function laterChild() {
  return "later-ok";
}

describe("child argument encoding failures", () => {
  it("surfaces a ctx.step encoding failure without creating the child", async () => {
    const failure = new Error("marker cannot be encoded");
    let caught: unknown;
    const { requests, root } = await runWorkflow(function* (ctx: Context) {
      try {
        yield* ctx.step(markerChild, MARKER);
      } catch (error) {
        caught = error;
      }
      return yield* ctx.step(laterChild);
    }, markerCodec(failure));

    expect(caught).toBe(failure);
    expect(childRequests(requests, `${ROOT_ID}.0`)).toEqual([]);
    expect(childRequests(requests, `${ROOT_ID}.1`)).not.toEqual([]);
    expect(root.state).toBe("resolved");
  });

  it("surfaces a ctx.beginStep encoding failure without creating the child", async () => {
    const failure = new Error("marker cannot be encoded");
    let caught: unknown;
    const { requests, root } = await runWorkflow(function* (ctx: Context) {
      try {
        yield* ctx.beginStep(markerChild, MARKER);
      } catch (error) {
        caught = error;
      }
      return yield* ctx.step(laterChild);
    }, markerCodec(failure));

    expect(caught).toBe(failure);
    expect(childRequests(requests, `${ROOT_ID}.0`)).toEqual([]);
    expect(childRequests(requests, `${ROOT_ID}.1`)).not.toEqual([]);
    expect(root.state).toBe("resolved");
  });

  it("surfaces a ctx.rpc encoding failure without creating the child", async () => {
    const failure = new Error("marker cannot be encoded");
    let caught: unknown;
    const { requests, root } = await runWorkflow(function* (ctx: Context) {
      try {
        yield* ctx.rpc("remoteChild", MARKER);
      } catch (error) {
        caught = error;
      }
      return yield* ctx.step(laterChild);
    }, markerCodec(failure));

    expect(caught).toBe(failure);
    expect(childRequests(requests, `${ROOT_ID}.0`)).toEqual([]);
    expect(childRequests(requests, `${ROOT_ID}.1`)).not.toEqual([]);
    expect(root.state).toBe("resolved");
  });

  it("surfaces a ctx.detached encoding failure without creating the child", async () => {
    const failure = new Error("marker cannot be encoded");
    let caught: unknown;
    const { requests, root } = await runWorkflow(function* (ctx: Context) {
      try {
        yield* ctx.detached("remoteChild", MARKER);
      } catch (error) {
        caught = error;
      }
      return yield* ctx.step(laterChild);
    }, markerCodec(failure));

    expect(caught).toBe(failure);
    expect(childRequests(requests, `${ROOT_ID}.0`)).toEqual([]);
    expect(childRequests(requests, `${ROOT_ID}.1`)).not.toEqual([]);
    expect(root.state).toBe("resolved");
  });
});
