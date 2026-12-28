import { describe, it, expect, vi, beforeEach, afterEach } from "vitest";
import { ConnectNetwork, reconstructResponse } from "../src/connectNetwork.js";
import { VERSION } from "../src/wire.js";
import type { RequestEnvelope } from "../src/wire.js";

const BASE_URL = "http://127.0.0.1:9999";
const ORIGIN = "test-origin";

function makeNetwork(): ConnectNetwork {
  return new ConnectNetwork(null as unknown as import("../src/network.js").NatsNetwork, BASE_URL, ORIGIN);
}

function mockFetchOk(body: unknown): void {
  vi.stubGlobal(
    "fetch",
    vi.fn().mockResolvedValue({
      ok: true,
      json: () => Promise.resolve(body),
    }),
  );
}

function mockFetchError(status: number, body: unknown): void {
  vi.stubGlobal(
    "fetch",
    vi.fn().mockResolvedValue({
      ok: false,
      status,
      json: () => Promise.resolve(body),
    }),
  );
}

function env<D>(kind: string, data: D): RequestEnvelope<D> {
  return { kind, head: { corrId: "", version: "" }, data };
}

describe("ConnectNetwork", () => {
  afterEach(() => {
    vi.unstubAllGlobals();
  });

  describe("endpoint mapping", () => {
    it("restores empty actor pages and steering batches from protobuf JSON", async () => {
      const network = makeNetwork();
      const actor = { name: "assistant", key: "alice" };
      mockFetchOk({ ...actor, status: "inspected" });
      expect((await network.send(env("object.invoke", { ...actor, action: "inspect" }))).data)
        .toEqual({ ...actor, status: "inspected", entries: [] });
      const address = { ...actor, invocationId: "first" };
      mockFetchOk({
        ...address, method: "chat", input: { data: "bnVsbA" }, status: "running",
        sequence: 1, attempt: 1, maxAttempts: 3, checkpointIndex: 0,
      });
      expect((await network.send(env("object.invoke", {
        ...address, action: "readsteering", turnToken: "lease",
      }))).data).toMatchObject({ instructions: [] });
    });

    it("submits an actor invocation through InvokeObject", async () => {
      const invocation = {
        name: "counter", key: "a", method: "add",
        invocationId: "first", input: { data: "Mw" },
      };
      const data = { ...invocation, action: "submit" };
      mockFetchOk({
        ...invocation, status: "queued", sequence: 1,
        attempt: 0, maxAttempts: 3, checkpointIndex: 0,
      });
      await makeNetwork().send(env("object.invoke", data));
      const [url, init] = vi.mocked(fetch).mock.calls[0]!;
      expect(url).toBe(`${BASE_URL}/durable_nats.v1.ObjectService/InvokeObject`);
      expect(JSON.parse(init!.body as string)).toEqual({ origin: ORIGIN, ...data });
    });

    it("sends the lease token to CommitObjectTurn for a fenced write", async () => {
      const data = {
        name: "account", key: "bob", expectedVersion: 1,
        state: { data: "NDI" }, turnToken: "7",
      };
      mockFetchOk({ version: "2", committed: true, duplicate: false });
      await makeNetwork().send(env("object.turn.commit", data));
      const [url, init] = vi.mocked(fetch).mock.calls[0]!;
      expect(url).toBe(`${BASE_URL}/durable_nats.v1.ObjectService/CommitObjectTurn`);
      expect(JSON.parse(init!.body as string)).toEqual({ origin: ORIGIN, ...data });
    });

    it("keeps an explicit zero version when creating an object over Connect", async () => {
      const fingerprint = "a".repeat(64);
      const data = {
        name: "account", key: "alice", expectedVersion: 0, state: { data: "NDI" },
        commandId: "deposit-1", fingerprint, result: { data: "NDI" },
      };
      mockFetchOk({
        version: "1", committed: true, duplicate: false,
        receipt: { version: "1", fingerprint, result: data.result },
      });
      const response = await makeNetwork().send(env("object.commit", data));
      const [url, init] = vi.mocked(fetch).mock.calls[0]!;
      expect(url).toBe(`${BASE_URL}/durable_nats.v1.ObjectService/CommitObject`);
      expect(JSON.parse(init!.body as string)).toEqual({ origin: ORIGIN, ...data });
      expect(response.data).toEqual({
        committed: true, duplicate: false, version: 1,
        receipt: { version: 1, fingerprint, result: data.result },
      });
    });

    it("preserves object turn registration and the numeric queue position", async () => {
      const data = { name: "account", key: "bob", action: "enqueue", leaseMs: 1000, waiterId: "abc" };
      mockFetchOk({ granted: false, position: 2 });
      const response = await makeNetwork().send(env("object.turn", data));
      const [url, init] = vi.mocked(fetch).mock.calls[0]!;
      expect(url).toBe(`${BASE_URL}/durable_nats.v1.ObjectService/TurnObject`);
      expect(JSON.parse(init!.body as string)).toEqual({ origin: ORIGIN, ...data });
      expect(response.data).toEqual({ granted: false, position: 2 });
    });

    it.each([
      { granted: false, position: 0 },
      { granted: false, position: 1.5 },
      { granted: false, position: "1" },
      { granted: false, position: 2 ** 32 },
      { granted: true, turnToken: "1", position: 1 },
    ])("rejects invalid turn position replies %j", async reply => {
      mockFetchOk(reply);
      const data = { name: "account", key: "bob", action: "poll", leaseMs: 1000, waiterId: "abc" };
      await expect(makeNetwork().send(env("object.turn", data)))
        .rejects.toMatchObject({ name: "UnrecognizedReplyError" });
    });

    it("reads an uninitialized key without inventing a state value", async () => {
      mockFetchOk({ version: "0" });
      const data = { name: "account", key: "bob", commandId: "deposit-1" };
      const response = await makeNetwork().send(env("object.get", data));
      const [url, init] = vi.mocked(fetch).mock.calls[0]!;
      expect(url).toBe(`${BASE_URL}/durable_nats.v1.ObjectService/GetObject`);
      expect(JSON.parse(init!.body as string)).toEqual({ origin: ORIGIN, ...data });
      expect(response.data).toEqual({ version: 0 });
    });

    it.each([undefined, "", "-1", "1.5", "9007199254740992"])(
      "rejects an invalid object version %s before initializing any state",
      async (version) => {
        mockFetchOk({ version });
        await expect(makeNetwork().send(env("object.get", { name: "account", key: "bob" })))
          .rejects.toMatchObject({ name: "UnrecognizedReplyError" });
      },
    );

    it("maps promise.get to PromiseService/Get with origin in body", async () => {
      mockFetchOk({ promise: { id: "p1", state: "pending", param: {}, value: {}, tags: {}, timeoutAt: 0, createdAt: 0 } });
      const net = makeNetwork();
      await net.send(env("promise.get", { id: "p1" }));
      const mockFn = vi.mocked(fetch);
      expect(mockFn).toHaveBeenCalledOnce();
      const [url, init] = mockFn.mock.calls[0]!;
      expect(url).toBe(`${BASE_URL}/durable_nats.v1.PromiseService/Get`);
      const body = JSON.parse((init as RequestInit).body as string) as { origin: string; id: string };
      expect(body.origin).toBe(ORIGIN);
      expect(body.id).toBe("p1");
    });

    it("rejects a malformed journal instead of silently dropping entries", async () => {
      const promise = { id: "p1", state: "pending" };
      const second = { id: "p2", state: "resolved" };
      for (const journalTail of [null, {}, [null], [second, null], [{ ...second, value: "invalid" }]]) {
        mockFetchOk({ promise, journalTail, journalComplete: true });
        await expect(makeNetwork().send(env("promise.get", { id: "p1", journalLimit: 32 })))
          .rejects.toMatchObject({ name: "UnrecognizedReplyError", transport: "http", reason: "malformed_body" });
      }
    });

    it("preserves journal paging fields over Connect", async () => {
      mockFetchOk({
        promise: { id: "p1", state: "pending", param: {}, value: {}, tags: {}, timeoutAt: 0, createdAt: 0 },
        journalTail: [{ id: "p2", state: "resolved", param: {}, value: {}, tags: {}, timeoutAt: 0, createdAt: 0 }],
        journalComplete: true,
      });
      const net = makeNetwork();
      const response = await net.send<{ id: string; journalLimit: number }, { promise: unknown; journalTail: unknown[]; journalComplete: boolean }>(
        env("promise.get", { id: "p1", journalLimit: 32 }),
      );
      const [, init] = vi.mocked(fetch).mock.calls[0]!;
      expect(JSON.parse((init as RequestInit).body as string)).toMatchObject({ id: "p1", journalLimit: 32 });
      expect(response.data.journalComplete).toBe(true);
      expect(response.data.journalTail).toHaveLength(1);
      expect((response.data.journalTail[0] as { id: string }).id).toBe("p2");
    });

    it("preserves the journal limit and decodes every Connect child", async () => {
      const promise = { id: "root.0", state: "pending", timeoutAt: "10" };
      mockFetchOk({ promise, journalTail: [{ ...promise, id: "root.1", settlementSeq: "12" }] });
      const data = { id: "root.0", journalLimit: 32 };
      const reply = await makeNetwork().send(env("promise.get", data));
      expect(JSON.parse(vi.mocked(fetch).mock.calls[0]![1]!.body as string)).toEqual({ ...data, origin: ORIGIN });
      expect(reply.data).toMatchObject({
        promise: { id: "root.0", timeoutAt: 10 },
        journalTail: [{ id: "root.1", timeoutAt: 10, settlementSeq: 12 }],
      });
    });

    it("maps task.create to TaskService/Create and remaps action fields", async () => {
      mockFetchOk({
        task: { id: "t1", state: "acquired", version: 1, resumes: [] },
        promise: { id: "t1", state: "pending", param: {}, value: {}, tags: {}, timeoutAt: 0, createdAt: 0 },
        preload: [],
      });
      const net = makeNetwork();
      await net.send(
        env("task.create", {
          pid: "pid1",
          ttl: 30000,
          action: {
            kind: "promise.create",
            head: { corrId: "", version: "" },
            data: { id: "t1", timeoutAt: 9999, param: { data: "hello" }, tags: { a: "b" } },
          },
        }),
      );
      const mockFn = vi.mocked(fetch);
      const [url, init] = mockFn.mock.calls[0]!;
      expect(url).toBe(`${BASE_URL}/durable_nats.v1.TaskService/Create`);
      const body = JSON.parse((init as RequestInit).body as string) as {
        origin: string;
        pid: string;
        ttl: number;
        action: { promiseId: string; promiseTimeoutAt: number };
      };
      expect(body.origin).toBe(ORIGIN);
      expect(body.pid).toBe("pid1");
      expect(body.action.promiseId).toBe("t1");
      expect(body.action.promiseTimeoutAt).toBe(9999);
    });

    it("maps worker.announce to WorkerService/Announce with its declaration", async () => {
      mockFetchOk({ status: 200, reoffered: 0, truncated: false });
      const net = makeNetwork();
      await net.send(
        env("worker.announce", {
          group: "main",
          declaration: [{ function: "work", version: "v2" }],
        }),
      );
      const [url, init] = vi.mocked(fetch).mock.calls[0]!;
      expect(url).toBe(`${BASE_URL}/durable_nats.v1.WorkerService/Announce`);
      const body = JSON.parse((init as RequestInit).body as string) as Record<string, unknown>;
      expect(body).toEqual({
        origin: ORIGIN,
        group: "main",
        declaration: [{ function: "work", version: "v2" }],
      });
    });

    it("maps schedule.delete to ScheduleService/Delete", async () => {
      mockFetchOk({});
      const net = makeNetwork();
      await net.send(env("schedule.delete", { id: "sched1" }));
      const [url] = vi.mocked(fetch).mock.calls[0]!;
      expect(url).toBe(`${BASE_URL}/durable_nats.v1.ScheduleService/Delete`);
    });

    it("maps task.fence with promise.create action kind to TASK_FENCE_KIND_PROMISE_CREATE", async () => {
      mockFetchOk({ actionStatus: 200, actionPromise: null, preload: [] });
      const net = makeNetwork();
      await net.send(
        env("task.fence", {
          id: "t1",
          version: 2,
          action: {
            kind: "promise.create",
            data: { id: "p2", timeoutAt: 1000, param: undefined, tags: undefined },
          },
        }),
      );
      const [, init] = vi.mocked(fetch).mock.calls[0]!;
      const body = JSON.parse((init as RequestInit).body as string) as {
        action: { kind: string };
      };
      expect(body.action.kind).toBe("TASK_FENCE_KIND_PROMISE_CREATE");
    });

    it("maps task.fence with promise.settle action kind to TASK_FENCE_KIND_PROMISE_SETTLE", async () => {
      mockFetchOk({ actionStatus: 0, actionPromise: null, preload: [] });
      const net = makeNetwork();
      await net.send(
        env("task.fence", {
          id: "t1",
          version: 2,
          action: {
            kind: "promise.settle",
            data: { id: "p2", state: "resolved", value: {} },
          },
        }),
      );
      const [, init] = vi.mocked(fetch).mock.calls[0]!;
      const body = JSON.parse((init as RequestInit).body as string) as {
        action: { kind: string };
      };
      expect(body.action.kind).toBe("TASK_FENCE_KIND_PROMISE_SETTLE");
    });

    it("maps task.suspend to TaskService/Suspend and reshapes actions to callbacks", async () => {
      mockFetchOk({ preload: [] });
      const net = makeNetwork();
      await net.send(
        env("task.suspend", {
          id: "t1",
          version: 3,
          actions: [
            { kind: "promise.register_callback", head: { corrId: "", version: "" }, data: { awaiter: "a1", awaited: "b1" } },
          ],
        }),
      );
      const [url, init] = vi.mocked(fetch).mock.calls[0]!;
      expect(url).toBe(`${BASE_URL}/durable_nats.v1.TaskService/Suspend`);
      const body = JSON.parse((init as RequestInit).body as string) as {
        callbacks: Array<{ awaiter: string; awaited: string }>;
      };
      expect(body.callbacks).toEqual([{ awaiter: "a1", awaited: "b1" }]);
    });
  });

  describe("response reconstruction", () => {
    it("reconstructs promise response for promise.get", async () => {
      mockFetchOk({
        promise: { id: "p1", state: "resolved", param: {}, value: { data: "ok" }, tags: {}, timeoutAt: 100, createdAt: 50, settledAt: 75 },
      });
      const net = makeNetwork();
      const resp = await net.send<{ id: string }, { promise: unknown }>(env("promise.get", { id: "p1" }));
      expect(resp.kind).toBe("promise.get");
      expect(resp.head.status).toBe(200);
      expect(resp.head.version).toBe(VERSION);
      const p = resp.data.promise as { id: string; state: string; value: { data: string } };
      expect(p.id).toBe("p1");
      expect(p.state).toBe("resolved");
      expect(p.value.data).toBe("ok");
    });

    it("reconstructs task+promise+preload response for task.acquire", async () => {
      mockFetchOk({
        task: { id: "t1", state: "acquired", version: 2, resumes: ["r1"] },
        promise: { id: "t1", state: "pending", param: {}, value: {}, tags: {}, timeoutAt: 0, createdAt: 0 },
        preload: [{ id: "pre1", state: "resolved", param: {}, value: {}, tags: {}, timeoutAt: 0, createdAt: 0 }],
      });
      const net = makeNetwork();
      const resp = await net.send<unknown, { task: unknown; promise: unknown; preload: unknown[] }>(
        env("task.acquire", { id: "t1", version: 1, pid: "pid1", ttl: 30000 }),
      );
      expect(resp.head.status).toBe(200);
      const d = resp.data;
      expect((d.task as { id: string }).id).toBe("t1");
      expect((d.promise as { id: string }).id).toBe("t1");
      expect(Array.isArray(d.preload)).toBe(true);
      expect((d.preload as unknown[]).length).toBe(1);
    });

    it("reconstructs suspend 300 response with empty preload", async () => {
      mockFetchOk({ status: 300, preload: [] });
      const net = makeNetwork();
      const resp = await net.send<unknown, { preload: unknown[] }>(
        env("task.suspend", {
          id: "t1",
          version: 2,
          actions: [],
        }),
      );
      expect(resp.head.status).toBe(300);
      expect(Array.isArray(resp.data.preload)).toBe(true);
    });

    it("reconstructs fence response with action envelope", async () => {
      mockFetchOk({
        actionStatus: 409,
        actionPromise: { id: "p2", state: "resolved", param: {}, value: {}, tags: {}, timeoutAt: 0, createdAt: 0 },
        preload: [],
      });
      const net = makeNetwork();
      const resp = await net.send<unknown, { action: { kind: string; head: { status: number } }; preload: unknown[] }>(
        env("task.fence", {
          id: "t1",
          version: 1,
          action: { kind: "promise.create", data: { id: "p2", timeoutAt: 0 } },
        }),
      );
      expect(resp.data.action.kind).toBe("promise.create");
      expect(resp.data.action.head.status).toBe(409);
      expect(Array.isArray(resp.data.preload)).toBe(true);
    });

    it("returns empty object for task.release", async () => {
      mockFetchOk({});
      const net = makeNetwork();
      const resp = await net.send(env("task.release", { id: "t1", version: 1 }));
      expect(resp.data).toEqual({});
    });

    it("returns schedule for schedule.create", async () => {
      const schedule = { id: "s1", cron: "* * * * *", promiseId: "p1", promiseTimeout: 0, promiseParam: {}, promiseTags: {}, createdAt: 0, nextRunAt: 0 };
      mockFetchOk({ schedule });
      const net = makeNetwork();
      const resp = await net.send<unknown, { schedule: typeof schedule }>(
        env("schedule.create", { id: "s1", cron: "* * * * *", promiseId: "p1", promiseTimeout: 0 }),
      );
      expect(resp.data.schedule).toEqual(schedule);
    });
  });

  describe("default-filling", () => {
    it("fills missing task.version to 0", async () => {
      mockFetchOk({
        task: { id: "t1", state: "pending", resumes: [] },
        promise: { id: "t1", state: "pending", param: {}, value: {}, tags: {} },
        preload: [],
      });
      const net = makeNetwork();
      const resp = await net.send<unknown, { task: { version: number } }>(
        env("task.create", {
          pid: "p",
          ttl: 1000,
          action: { kind: "promise.create", head: { corrId: "", version: "" }, data: { id: "t1", timeoutAt: 0 } },
        }),
      );
      expect(resp.data.task.version).toBe(0);
    });

    it("fills missing task.resumes to []", async () => {
      mockFetchOk({
        task: { id: "t1", state: "pending" },
        promise: { id: "t1", state: "pending", param: {}, value: {}, tags: {} },
        preload: [],
      });
      const net = makeNetwork();
      const resp = await net.send<unknown, { task: { resumes: string[] } }>(
        env("task.acquire", { id: "t1", version: 0, pid: "p", ttl: 1000 }),
      );
      expect(resp.data.task.resumes).toEqual([]);
    });

    it("fills missing preload to []", async () => {
      mockFetchOk({
        task: { id: "t1", state: "acquired", version: 1 },
        promise: { id: "t1", state: "pending", param: {}, value: {}, tags: {} },
      });
      const net = makeNetwork();
      const resp = await net.send<unknown, { preload: unknown[] }>(
        env("task.create", {
          pid: "p",
          ttl: 1000,
          action: { kind: "promise.create", head: { corrId: "", version: "" }, data: { id: "t1", timeoutAt: 0 } },
        }),
      );
      expect(resp.data.preload).toEqual([]);
    });

    it("fills missing promise.timeoutAt to 0", async () => {
      mockFetchOk({
        promise: { id: "p1", state: "pending", param: {}, value: {}, tags: {} },
      });
      const net = makeNetwork();
      const resp = await net.send<unknown, { promise: { timeoutAt: number; createdAt: number } }>(
        env("promise.get", { id: "p1" }),
      );
      expect(resp.data.promise.timeoutAt).toBe(0);
      expect(resp.data.promise.createdAt).toBe(0);
    });
  });

  describe("value normalization", () => {
    it("treats data: '' as undefined", async () => {
      mockFetchOk({
        promise: { id: "p1", state: "pending", param: { data: "" }, value: {}, tags: {} },
      });
      const net = makeNetwork();
      const resp = await net.send<unknown, { promise: { param: { data?: string } } }>(
        env("promise.get", { id: "p1" }),
      );
      expect(resp.data.promise.param.data).toBeUndefined();
    });

    it("treats empty headers as undefined", async () => {
      mockFetchOk({
        promise: { id: "p1", state: "pending", param: { headers: {}, data: "hello" }, value: {}, tags: {} },
      });
      const net = makeNetwork();
      const resp = await net.send<unknown, { promise: { param: { headers?: unknown; data?: string } } }>(
        env("promise.get", { id: "p1" }),
      );
      expect(resp.data.promise.param.headers).toBeUndefined();
      expect(resp.data.promise.param.data).toBe("hello");
    });

    it("returns {} when both data and headers are empty", async () => {
      mockFetchOk({
        promise: { id: "p1", state: "pending", param: { headers: {}, data: "" }, value: {}, tags: {} },
      });
      const net = makeNetwork();
      const resp = await net.send<unknown, { promise: { param: unknown } }>(
        env("promise.get", { id: "p1" }),
      );
      expect(resp.data.promise.param).toEqual({});
    });
  });

  describe("error mapping", () => {
    it("restores 410 from the typed Gone detail on Connect HTTP 400", async () => {
      const body = {
        code: "failed_precondition",
        message: "opaque",
        details: [{ type: "durable_nats.v1.GoneErrorDetail", value: "" }],
      };
      expect(reconstructResponse("promise.get", "corr", 400, body)).toMatchObject({
        head: { status: 410 }, data: "opaque",
      });
      mockFetchError(400, body);
      await expect(makeNetwork().send(env("promise.get", { id: "p1" }))).rejects.toMatchObject({
        response: { head: { status: 410 }, data: "opaque" },
      });
    });

    it("ignores a malformed Gone detail even when the error says gone", async () => {
      const body = {
        code: "failed_precondition",
        message: "gone",
        details: [{ type: "durable_nats.v1.GoneErrorDetail", value: "bad" }],
      };
      expect(reconstructResponse("promise.get", "corr", 400, body).head.status).toBe(422);
      mockFetchError(400, body);
      await expect(makeNetwork().send(env("promise.get", { id: "p1" }))).rejects.toMatchObject({
        name: "UnrecognizedReplyError", reason: "status",
      });
    });

    const cases: Array<[string, number]> = [
      ["invalid_argument", 400],
      ["not_found", 404],
      ["already_exists", 409],
      ["failed_precondition", 422],
      ["permission_denied", 403],
      ["unimplemented", 501],
      ["unavailable", 503],
    ];

    for (const [code, expectedStatus] of cases) {
      it(`maps Connect code "${code}" to HTTP status ${expectedStatus}`, async () => {
        mockFetchError(expectedStatus, { code, message: "test error" });
        const net = makeNetwork();
        let caught: unknown;
        try {
          await net.send(env("promise.get", { id: "p1" }));
        } catch (e) {
          caught = e;
        }
        expect(caught).toBeInstanceOf(Error);
        const err = caught as Error & { response?: { head: { status: number } } };
        expect(err.response?.head.status).toBe(expectedStatus);
      });
    }

    it("maps unknown Connect code to 500", async () => {
      mockFetchError(500, { code: "internal", message: "boom" });
      const net = makeNetwork();
      let caught: unknown;
      try {
        await net.send(env("promise.get", { id: "p1" }));
      } catch (e) {
        caught = e;
      }
      const err = caught as Error & { response?: { head: { status: number } } };
      expect(err.response?.head.status).toBe(500);
    });

    it("uses 'http error' as fallback message when server body has no message", async () => {
      mockFetchError(500, { code: "internal" });
      const net = makeNetwork();
      let caught: unknown;
      try {
        await net.send(env("promise.get", { id: "p1" }));
      } catch (e) {
        caught = e;
      }
      const err = caught as Error & { response?: { data: string } };
      expect(err.response?.data).toBe("http error");
    });
  });

  it("aborts a stalled HTTP request at the configured deadline", async () => {
    let requestSignal: RequestInit["signal"];
    vi.stubGlobal(
      "fetch",
      vi.fn((_url: string, init: RequestInit) => {
        requestSignal = init.signal;
        return new Promise<Response>((_resolve, reject) => {
          init.signal?.addEventListener("abort", () => {
            reject(new DOMException("request aborted", "AbortError"));
          });
        });
      }),
    );
    const net = new ConnectNetwork(
      null as unknown as import("../src/network.js").NatsNetwork,
      BASE_URL,
      ORIGIN,
      10,
    );

    await expect(net.send(env("promise.get", { id: "p1" }))).rejects.toMatchObject({
      name: "NetworkError",
    });
    expect(requestSignal?.aborted).toBe(true);
  });

  it("aborts a response body read at the configured deadline", async () => {
    let requestSignal: RequestInit["signal"];
    vi.stubGlobal(
      "fetch",
      vi.fn((_url: string, init: RequestInit) => {
        requestSignal = init.signal;
        return Promise.resolve({
          ok: true,
          json: () => new Promise<unknown>((_resolve, reject) => {
            init.signal?.addEventListener("abort", () => {
              reject(new DOMException("body read aborted", "AbortError"));
            });
          }),
        });
      }),
    );
    const net = new ConnectNetwork(
      null as unknown as import("../src/network.js").NatsNetwork,
      BASE_URL,
      ORIGIN,
      10,
    );

    await expect(net.send(env("promise.get", { id: "p1" }))).rejects.toMatchObject({
      name: "NetworkError",
    });
    expect(requestSignal?.aborted).toBe(true);
  });

  describe("unknown / debug kinds", () => {
    it("does not call fetch for debug. prefixed kinds", async () => {
      const mockSend = vi.fn().mockResolvedValue({
        kind: "debug.foo",
        head: { corrId: "c1", status: 200, version: VERSION },
        data: {},
      });
      const fakeNats = { send: mockSend } as unknown as import("../src/network.js").NatsNetwork;
      const net = new ConnectNetwork(fakeNats, BASE_URL, ORIGIN);
      vi.stubGlobal("fetch", vi.fn());
      await net.send(env("debug.foo", {}));
      expect(fetch).not.toHaveBeenCalled();
      expect(mockSend).toHaveBeenCalledOnce();
    });

    it("does not call fetch for unknown kinds", async () => {
      const mockSend = vi.fn().mockResolvedValue({
        kind: "custom.rpc",
        head: { corrId: "c1", status: 200, version: VERSION },
        data: {},
      });
      const fakeNats = { send: mockSend } as unknown as import("../src/network.js").NatsNetwork;
      const net = new ConnectNetwork(fakeNats, BASE_URL, ORIGIN);
      vi.stubGlobal("fetch", vi.fn());
      await net.send(env("custom.rpc", {}));
      expect(fetch).not.toHaveBeenCalled();
    });
  });
});
