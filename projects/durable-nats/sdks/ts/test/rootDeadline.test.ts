import { afterEach, describe, expect, it, vi } from "vitest";
import { z } from "zod";
import {
  Context,
  Worker,
  defaultCodec,
  type DurablePromise,
  type Network,
  type RequestEnvelope,
  type ResponseEnvelope,
} from "../src/index.ts";

const NOW = Date.parse("2032-01-02T03:04:05Z");
const ROOT_DEADLINE = NOW + 5_000;
const ROOT_ID = "root-deadline";
const valueSchema = z.object({
  data: z.string().optional(),
  headers: z.record(z.string(), z.string()).optional(),
});
const createSchema = z.object({
  id: z.string(), timeoutAt: z.number(), param: valueSchema.optional(),
  tags: z.record(z.string(), z.string()).optional(),
});
const settleSchema = z.object({
  id: z.string(), state: z.enum(["resolved", "rejected", "rejected_canceled"]), value: valueSchema.optional(),
});
const promiseSchema = z.object({
  id: z.string(), state: z.string(), param: valueSchema, value: valueSchema,
  tags: z.record(z.string(), z.string()), timeoutAt: z.number(), createdAt: z.number(),
});

class DeadlineNetwork implements Network {
  readonly created: Array<z.infer<typeof createSchema>> = [];
  readonly completed: Promise<void>;
  private finish!: () => void;
  private receive: ((raw: Uint8Array) => void) | undefined;
  private readonly promises = new Map<string, DurablePromise>();

  constructor() {
    this.completed = new Promise((resolve) => { this.finish = resolve; });
  }

  async send<D, R>(env: RequestEnvelope<D>): Promise<ResponseEnvelope<R>> {
    let data: unknown;
    switch (env.kind) {
      case "task.acquire": {
        const request = z.object({ id: z.string(), version: z.number(), pid: z.string(), ttl: z.number() }).parse(env.data);
        expect(request.id).toBe(ROOT_ID);
        data = {
          task: { id: ROOT_ID, state: "acquired", version: request.version + 1, resumes: [] },
          promise: promiseSchema.parse({
            id: ROOT_ID, state: "pending", param: defaultCodec.encode([]), value: {},
            tags: { "workflow:fn": "workflow" }, timeoutAt: ROOT_DEADLINE, createdAt: NOW,
          }),
          preload: [],
        };
        break;
      }
      case "promise.get": {
        const { id } = z.object({ id: z.string() }).parse(env.data);
        const promise = this.promises.get(id);
        if (!promise) {
          throw Object.assign(new Error("not found"), { response: { head: { status: 404 } } });
        }
        data = { promise };
        break;
      }
      case "promise.create": {
        const request = createSchema.parse(env.data);
        this.created.push(request);
        const promise = promiseSchema.parse({
          ...request, state: "pending", value: {}, param: request.param ?? {}, tags: request.tags ?? {}, createdAt: NOW,
        });
        this.promises.set(promise.id, promise);
        data = { promise };
        break;
      }
      case "promise.settle": {
        const request = settleSchema.parse(env.data);
        const stored = this.promises.get(request.id);
        if (!stored) throw new Error(`Unknown child ${request.id}`);
        const promise = promiseSchema.parse({ ...stored, state: request.state, value: request.value ?? {} });
        this.promises.set(promise.id, promise);
        data = { promise };
        break;
      }
      case "task.create":
        z.object({ action: z.object({ kind: z.literal("promise.create"), data: createSchema }) }).parse(env.data);
        data = {};
        break;
      case "task.suspend":
      case "task.fulfill":
        expect(z.object({ id: z.string() }).parse(env.data).id).toBe(ROOT_ID);
        data = {};
        this.finish();
        break;
      default:
        throw new Error(`Unexpected request ${env.kind}`);
    }
    return { kind: env.kind, head: { corrId: "test", status: 200, version: "2026-04-01" }, data: data as R };
  }

  async subscribe(_subject: string, receive: (raw: Uint8Array) => void): Promise<() => void> {
    this.receive = receive;
    return () => { this.receive = undefined; };
  }

  async publish(_subject: string, raw: Uint8Array): Promise<void> {
    if (!this.receive) throw new Error("Worker has not subscribed");
    this.receive(raw);
  }

  async close(): Promise<void> {}

  async deliver(): Promise<void> {
    await this.publish("workers.deadlines", new TextEncoder().encode(JSON.stringify({
      kind: "execute", head: { serverUrl: "" }, data: { task: { id: ROOT_ID, version: 0 } },
    })));
    await this.completed;
    await new Promise<void>((resolve) => setImmediate(resolve));
  }
}

afterEach(() => {
  vi.clearAllTimers();
  vi.useRealTimers();
});

describe("acquired workflow deadline", () => {
  it.each(["step", "rpc", "sleep"] as const)("passes the root deadline to an inherited %s child", async (kind) => {
    vi.useFakeTimers({ toFake: ["Date", "setInterval", "clearInterval"] });
    vi.setSystemTime(NOW);
    const network = new DeadlineNetwork();
    const worker = Worker.createLocal(network, "deadlines", "deadline-worker");
    async function child(): Promise<string> { return "done"; }
    worker.register("workflow", function* (ctx: Context) {
      if (kind === "step") yield* ctx.step(child);
      else if (kind === "rpc") yield* ctx.rpc("remote-child");
      else yield* ctx.sleep(60_000);
      return "done";
    });

    await worker.start();
    try {
      await network.deliver();
      expect(network.created).toHaveLength(1);
      expect(network.created[0]?.id).toBe(`${ROOT_ID}.0`);
      expect(network.created[0]?.timeoutAt).toBe(ROOT_DEADLINE);
    } finally {
      await worker.stop();
    }
  }, 5_000);
});
