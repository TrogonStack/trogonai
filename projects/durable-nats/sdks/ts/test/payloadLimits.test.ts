import { afterEach, describe, expect, it, vi } from "vitest";
import type { NatsConnection } from "@nats-io/transport-node";
import { Client } from "../src/client.js";
import {
  PAYLOAD_TOO_LARGE_CODE,
  PayloadTooLargeError,
  isInfrastructureError,
  parseHttpBodyLimit,
  parseStatePayloadLimit,
  payloadTooLargeFailureValue,
  payloadTooLargeFromValue,
} from "../src/errors.js";
import {
  ConnectNetwork,
  DEFAULT_HTTP_BODY_LIMIT_BYTES,
} from "../src/connectNetwork.js";
import { LocalNetwork, NatsNetwork } from "../src/network.js";
import { Constant, Never } from "../src/retry.js";
import { Worker } from "../src/worker.js";
import type { RequestEnvelope } from "../src/wire.js";
import { executeMessage, getPromise, setupTask } from "./helpers/replayHarness.js";

const te = new TextEncoder();
const BASE_URL = "http://127.0.0.1:9999";
const ORIGIN = "payload-origin";

const PROMISE_GET_REPLY = JSON.stringify({
  kind: "promise.get",
  head: { corrId: "", status: 200, version: "" },
  data: {
    promise: {
      id: "p1",
      state: "pending",
      param: {},
      value: {},
      tags: {},
      timeoutAt: 0,
      createdAt: 0,
    },
  },
});

function reply(kind: string, status: number, data: unknown): string {
  return JSON.stringify({
    kind,
    head: { corrId: "", status, version: "" },
    data,
  });
}

function env<D>(kind: string, data: D): RequestEnvelope<D> {
  return { kind, head: { corrId: "", version: "" }, data };
}

function fakeNats(options: {
  reply?: string;
  limit?: number | undefined;
  onPublish?: (data: Uint8Array, headerBytes: number) => void;
}): {
  network: NatsNetwork;
  publishes: () => number;
  subscribes: () => number;
} {
  let publishes = 0;
  let subscribes = 0;
  const response = options.reply ?? PROMISE_GET_REPLY;
  const nc = {
    info:
      options.limit === undefined
        ? undefined
        : ({ max_payload: options.limit } as NatsConnection["info"]),
    subscribe: (() => {
      subscribes++;
      return {
        unsubscribe: () => undefined,
        async *[Symbol.asyncIterator]() {
          yield { data: te.encode(response) };
        },
      };
    }) as unknown as NatsConnection["subscribe"],
    publish: ((_subject: string, data: Uint8Array, publishOptions?: {
      headers?: { toString(): string };
    }) => {
      publishes++;
      const headerBytes =
        publishOptions?.headers === undefined
          ? 0
          : te.encode(publishOptions.headers.toString()).length;
      options.onPublish?.(data, headerBytes);
    }) as unknown as NatsConnection["publish"],
  } as unknown as NatsConnection;
  const Ctor = NatsNetwork as unknown as new (
    connection: NatsConnection,
    origin: string,
  ) => NatsNetwork;
  return {
    network: new Ctor(nc, ORIGIN),
    publishes: () => publishes,
    subscribes: () => subscribes,
  };
}

async function measureNatsRequest(
  request: RequestEnvelope<unknown> = env("promise.get", { id: "p1" }),
): Promise<number> {
  let size = 0;
  const fake = fakeNats({
    reply: JSON.stringify({
      kind: request.kind,
      head: { corrId: "", status: 200, version: "" },
      data: {
        promise: {
          id: "p1",
          state: "pending",
          param: {},
          value: {},
          tags: {},
          timeoutAt: 0,
          createdAt: 0,
        },
      },
    }),
    onPublish: (data, headerBytes) => {
      size = data.length + headerBytes;
    },
  });
  await fake.network.send(request);
  return size;
}

function connect(httpBodyLimitBytes?: number): ConnectNetwork {
  return new ConnectNetwork(
    null as unknown as NatsNetwork,
    BASE_URL,
    ORIGIN,
    30_000,
    httpBodyLimitBytes,
  );
}

function okResponse(body: unknown): Response {
  return {
    ok: true,
    status: 200,
    json: () => Promise.resolve(body),
  } as Response;
}

function errorResponse(status: number, body: unknown): Response {
  return {
    ok: false,
    status,
    json: () => Promise.resolve(body),
  } as Response;
}

const PROMISE_BODY = {
  promise: {
    id: "p1",
    state: "pending",
    param: {},
    value: {},
    tags: {},
    timeoutAt: 0,
    createdAt: 0,
  },
};

afterEach(() => {
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

describe("PayloadTooLargeError", () => {
  it("carries the stable code, operation, size, limit, and limit kind", () => {
    const error = new PayloadTooLargeError({
      operation: "promise.create",
      size: 123,
      limit: 100,
      kind: "transport",
    });

    expect(error).toMatchObject({
      name: "PayloadTooLargeError",
      code: PAYLOAD_TOO_LARGE_CODE,
      retryable: false,
      operation: "promise.create",
      size: 123,
      limit: 100,
      kind: "transport",
    });
    expect(error.message).not.toContain("payload bytes");
    expect(isInfrastructureError(error)).toBe(false);
  });

  it("does not include the payload in its message", () => {
    const error = new PayloadTooLargeError({
      operation: "promise.create",
      size: 10,
      limit: 5,
      kind: "state",
    });

    expect(error.message).not.toContain("DO_NOT_ECHO");
    expect(error.message).toContain("reference, size and digest");
  });

  it("round-trips the compact worker settlement without retaining the value", () => {
    for (const kind of ["transport", "state"] as const) {
      const error = new PayloadTooLargeError({
        operation: "task.fulfill",
        size: 900,
        limit: 500,
        kind,
      });
      const value = payloadTooLargeFailureValue(error);

      expect(payloadTooLargeFromValue(value)).toMatchObject({
        code: PAYLOAD_TOO_LARGE_CODE,
        operation: "task.fulfill",
        size: 900,
        limit: 500,
        kind,
      });
      expect(JSON.stringify(value)).not.toContain("DO_NOT_ECHO");
    }
  });

  it("rejects a malformed compact worker settlement", () => {
    const valid = {
      "workflow:error": "payload_too_large",
      "workflow:payload_operation": "task.fulfill",
      "workflow:payload_limit": "500",
      "workflow:payload_kind": "state",
    };

    expect(payloadTooLargeFromValue({ headers: { ...valid, "workflow:payload_kind": "other" } })).toBeUndefined();
    expect(payloadTooLargeFromValue({ headers: { ...valid, "workflow:payload_limit": "" } })).toBeUndefined();
    expect(
      payloadTooLargeFromValue({
        headers: { ...valid, "workflow:payload_size": "not-a-number" },
      }),
    ).toBeUndefined();
  });

  it("parses only the documented refusal text", () => {
    expect(
      parseStatePayloadLimit(
        "resulting state of 123 bytes exceeds the 100 byte payload limit",
      ),
    ).toEqual({ size: 123, limit: 100 });
    expect(parseStatePayloadLimit("resulting state of 123 bytes exceeds the 100 byte payload limit ")).toBeUndefined();
    expect(parseStatePayloadLimit("resulting state of -1 bytes exceeds the 100 byte payload limit")).toBeUndefined();
    expect(parseStatePayloadLimit("resulting state of 123 bytes exceeds the 1.5 byte payload limit")).toBeUndefined();
    expect(parseStatePayloadLimit(42)).toBeUndefined();

    expect(parseHttpBodyLimit("request body size exceeds limit 4194304")).toBe(4_194_304);
    expect(parseHttpBodyLimit("request body size exceeds limit 4194304 ")).toBeUndefined();
    expect(parseHttpBodyLimit("request body size exceeds limit -1")).toBeUndefined();
    expect(parseHttpBodyLimit(undefined)).toBeUndefined();
  });
});

describe("NATS payload limits", () => {
  it("allows a request exactly at the advertised max_payload", async () => {
    const size = await measureNatsRequest();
    const fake = fakeNats({ limit: size });

    await expect(fake.network.send(env("promise.get", { id: "p1" }))).resolves.toMatchObject({
      head: { status: 200 },
    });
    expect(fake.publishes()).toBe(1);
  });

  it("refuses one byte over the advertised max_payload without publishing or subscribing", async () => {
    const marker = "DO_NOT_ECHO";
    const request = env("promise.create", { id: "p1", param: { data: marker } });
    const size = await measureNatsRequest(request);
    const fake = fakeNats({ limit: size - 1 });

    const error = await fake.network
      .send(request)
      .catch((caught: unknown) => caught);

    expect(error).toBeInstanceOf(PayloadTooLargeError);
    expect(error).toMatchObject({
      code: PAYLOAD_TOO_LARGE_CODE,
      operation: "promise.create",
      size,
      limit: size - 1,
      kind: "transport",
    });
    expect((error as Error).message).not.toContain(marker);
    expect(JSON.stringify(error)).not.toContain(marker);
    expect(fake.publishes()).toBe(0);
    expect(fake.subscribes()).toBe(0);
  });

  it("reads the limit from the live connection", async () => {
    const size = await measureNatsRequest();
    const fake = fakeNats({ limit: size + 100 });
    await fake.network.send(env("promise.get", { id: "p1" }));

    const small = fakeNats({ limit: size - 1 });
    await expect(small.network.send(env("promise.get", { id: "p1" }))).rejects.toMatchObject({
      code: PAYLOAD_TOO_LARGE_CODE,
      limit: size - 1,
    });
  });

  it("maps the engine state refusal", async () => {
    const message = "resulting state of 123 bytes exceeds the 100 byte payload limit";
    const fake = fakeNats({ reply: reply("promise.create", 400, message), limit: 1_000_000 });

    const error = await fake.network
      .send(env("promise.create", { id: "p1", param: { data: "DO_NOT_ECHO" } }))
      .catch((caught: unknown) => caught);

    expect(error).toBeInstanceOf(PayloadTooLargeError);
    expect(error).toMatchObject({
      code: PAYLOAD_TOO_LARGE_CODE,
      operation: "promise.create",
      size: 123,
      limit: 100,
      kind: "state",
      status: 400,
    });
    expect((error as Error).message).not.toContain("DO_NOT_ECHO");
  });

  it("keeps other 400 replies on their current mapping", async () => {
    const fake = fakeNats({
      reply: reply("promise.create", 400, "bad request"),
      limit: 1_000_000,
    });

    const error = await fake.network
      .send(env("promise.create", { id: "p1" }))
      .catch((caught: unknown) => caught);

    expect(error).not.toBeInstanceOf(PayloadTooLargeError);
    expect(error).toMatchObject({ response: { head: { status: 400 }, data: "bad request" } });
  });

  it("requires the 400 status for the NATS state-limit mapping", async () => {
    const fake = fakeNats({
      reply: reply(
        "promise.create",
        503,
        "resulting state of 123 bytes exceeds the 100 byte payload limit",
      ),
      limit: 1_000_000,
    });

    const error = await fake.network
      .send(env("promise.create", { id: "p1" }))
      .catch((caught: unknown) => caught);

    expect(error).not.toBeInstanceOf(PayloadTooLargeError);
    expect(error).toMatchObject({ response: { head: { status: 503 } } });
  });
});

describe("Connect payload limits", () => {
  it("defaults to the engine's 4 MiB body limit", () => {
    expect(DEFAULT_HTTP_BODY_LIMIT_BYTES).toBe(4_194_304);
  });

  it("rejects an invalid body limit", () => {
    expect(() => connect(Number.NaN)).toThrow(RangeError);
    expect(() => connect(-1)).toThrow(RangeError);
  });

  it("allows a body exactly at the configured limit", async () => {
    let bodyBytes = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (_url: string, init: RequestInit) => {
        bodyBytes = te.encode(String(init.body)).length;
        return okResponse(PROMISE_BODY);
      }),
    );
    await connect().send(env("promise.get", { id: "p1" }));

    const atLimit = connect(bodyBytes);
    await expect(atLimit.send(env("promise.get", { id: "p1" }))).resolves.toMatchObject({
      head: { status: 200 },
    });
  });

  it("refuses one byte over the configured limit without calling fetch", async () => {
    let bodyBytes = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (_url: string, init: RequestInit) => {
        bodyBytes = te.encode(String(init.body)).length;
        return okResponse(PROMISE_BODY);
      }),
    );
    await connect().send(env("promise.get", { id: "p1" }));

    const overFetch = vi.fn();
    vi.stubGlobal("fetch", overFetch);
    const error = await connect(bodyBytes - 1)
      .send(env("promise.get", { id: "p1" }))
      .catch((caught: unknown) => caught);

    expect(error).toBeInstanceOf(PayloadTooLargeError);
    expect(error).toMatchObject({
      code: PAYLOAD_TOO_LARGE_CODE,
      operation: "promise.get",
      size: bodyBytes,
      limit: bodyBytes - 1,
      kind: "transport",
    });
    expect(overFetch).not.toHaveBeenCalled();
  });

  it("maps a 429 resource_exhausted body-limit reply", async () => {
    const fetchMock = vi.fn().mockResolvedValue(
      errorResponse(429, {
        code: "resource_exhausted",
        message: "request body size exceeds limit 123",
      }),
    );
    vi.stubGlobal("fetch", fetchMock);

    const error = await connect(10_000_000)
      .send(env("promise.create", { id: "p1", param: { data: "DO_NOT_ECHO" } }))
      .catch((caught: unknown) => caught);

    expect(error).toBeInstanceOf(PayloadTooLargeError);
    expect(error).toMatchObject({
      code: PAYLOAD_TOO_LARGE_CODE,
      operation: "promise.create",
      limit: 123,
      kind: "transport",
    });
    expect((error as PayloadTooLargeError).size).toBeGreaterThan(0);
    expect((error as Error).message).not.toContain("DO_NOT_ECHO");
    expect(fetchMock).toHaveBeenCalledOnce();
  });

  it("leaves other resource_exhausted replies on their current mapping", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn().mockResolvedValue(
        errorResponse(429, { code: "resource_exhausted", message: "try later" }),
      ),
    );

    const error = await connect()
      .send(env("promise.get", { id: "p1" }))
      .catch((caught: unknown) => caught);

    expect(error).not.toBeInstanceOf(PayloadTooLargeError);
    expect(error).toMatchObject({ reason: "code", code: "resource_exhausted", status: 429 });
  });

  it("requires the 429 status for the body-limit mapping", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn().mockResolvedValue(
        errorResponse(400, {
          code: "resource_exhausted",
          message: "request body size exceeds limit 123",
        }),
      ),
    );

    const error = await connect()
      .send(env("promise.get", { id: "p1" }))
      .catch((caught: unknown) => caught);

    expect(error).not.toBeInstanceOf(PayloadTooLargeError);
    expect(error).toMatchObject({ reason: "code", code: "resource_exhausted", status: 400 });
  });

  it("requires the resource_exhausted code for the body-limit mapping", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn().mockResolvedValue(
        errorResponse(429, {
          code: "invalid_argument",
          message: "request body size exceeds limit 123",
        }),
      ),
    );

    const error = await connect()
      .send(env("promise.get", { id: "p1" }))
      .catch((caught: unknown) => caught);

    expect(error).not.toBeInstanceOf(PayloadTooLargeError);
    expect(error).toMatchObject({ reason: "status", code: "invalid_argument", status: 429 });
  });

  it("maps the Connect state refusal", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn().mockResolvedValue(
        errorResponse(400, {
          code: "invalid_argument",
          message: "resulting state of 123 bytes exceeds the 100 byte payload limit",
        }),
      ),
    );

    const error = await connect()
      .send(env("promise.create", { id: "p1", param: { data: "DO_NOT_ECHO" } }))
      .catch((caught: unknown) => caught);

    expect(error).toBeInstanceOf(PayloadTooLargeError);
    expect(error).toMatchObject({
      code: PAYLOAD_TOO_LARGE_CODE,
      operation: "promise.create",
      size: 123,
      limit: 100,
      kind: "state",
      status: 400,
    });
    expect((error as Error).message).not.toContain("DO_NOT_ECHO");
  });

  it("keeps other invalid_argument replies on their current mapping", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn().mockResolvedValue(
        errorResponse(400, { code: "invalid_argument", message: "bad request" }),
      ),
    );

    const error = await connect()
      .send(env("promise.create", { id: "p1" }))
      .catch((caught: unknown) => caught);

    expect(error).not.toBeInstanceOf(PayloadTooLargeError);
    expect(error).toMatchObject({ response: { head: { status: 400 }, data: "bad request" } });
  });

  it("requires the 400 status for the state-limit mapping", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn().mockResolvedValue(
        errorResponse(503, {
          code: "invalid_argument",
          message: "resulting state of 123 bytes exceeds the 100 byte payload limit",
        }),
      ),
    );

    const error = await connect()
      .send(env("promise.create", { id: "p1" }))
      .catch((caught: unknown) => caught);

    expect(error).not.toBeInstanceOf(PayloadTooLargeError);
    expect(error).toMatchObject({ reason: "status", code: "invalid_argument", status: 503 });
  });

  it("requires the invalid_argument code for the state-limit mapping", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn().mockResolvedValue(
        errorResponse(400, {
          code: "failed_precondition",
          message: "resulting state of 123 bytes exceeds the 100 byte payload limit",
        }),
      ),
    );

    const error = await connect()
      .send(env("promise.create", { id: "p1" }))
      .catch((caught: unknown) => caught);

    expect(error).not.toBeInstanceOf(PayloadTooLargeError);
    expect(error).toMatchObject({ reason: "status", code: "failed_precondition", status: 400 });
  });
});

describe("local payload limits", () => {
  it("raises the same typed state error", async () => {
    const network = new LocalNetwork({ payloadLimitBytes: 600 });

    const error = await network
      .send(
        env("promise.create", {
          id: "large",
          timeoutAt: Date.now() + 60_000,
          param: { data: "x".repeat(2_000) },
          tags: {},
        }),
      )
      .catch((caught: unknown) => caught);

    expect(error).toBeInstanceOf(PayloadTooLargeError);
    expect(error).toMatchObject({
      code: PAYLOAD_TOO_LARGE_CODE,
      operation: "promise.create",
      limit: 600,
      kind: "state",
      status: 400,
    });
    expect((error as PayloadTooLargeError).size).toBeGreaterThan(600);
    const read = await network
      .send(env("promise.get", { id: "large" }))
      .catch((caught: unknown) => caught);
    expect(read).toMatchObject({ status: 404 });
  });

  it("ends a local run rejected when its result is too large", async () => {
    const client = Client.local({ group: "local-payload", payloadLimitBytes: 3_000 });
    client.register("huge", async () => "x".repeat(10_000));

    const handle = await client.workflows.start("local-payload-run", "huge", []);
    const error = await handle.result({ timeoutMs: 2_000 }).catch((caught: unknown) => caught);

    expect(error).toBeInstanceOf(PayloadTooLargeError);
    expect(error).toMatchObject({
      code: PAYLOAD_TOO_LARGE_CODE,
      operation: "promise.settle",
      kind: "state",
      limit: 3_000,
    });
    await client.close();
  });
});

describe("worker payload limits", () => {
  it("does not retry a payload-too-large handler failure", async () => {
    const network = new LocalNetwork();
    const group = "payload-no-retry";
    const taskId = "payload-no-retry-task";
    let calls = 0;
    const worker = Worker.createLocal(network, group, "pid", { ttl: 60_000 });
    worker.register(
      "fail",
      async () => {
        calls++;
        throw new PayloadTooLargeError({
          operation: "child.call",
          size: 900,
          limit: 500,
          kind: "state",
        });
      },
      { retry: new Constant({ maxAttempts: 3, delayMs: 1 }) },
    );
    await worker.start();
    await setupTask(network, taskId, "fail", "pid", group);

    await network.publish(`workers.${group}`, executeMessage(taskId, 1));

    const root = await vi.waitFor(
      async () => {
        const promise = await getPromise(network, taskId);
        if (promise?.state !== "rejected") throw new Error("task is not settled");
        return promise;
      },
      { timeout: 3_000, interval: 10 },
    );
    expect(payloadTooLargeFromValue(root.value)).toMatchObject({
      code: PAYLOAD_TOO_LARGE_CODE,
      operation: "child.call",
      size: 900,
      limit: 500,
      kind: "state",
    });
    expect(calls).toBe(1);
    await worker.stop();
  });

  it("settles an oversized result once as a compact rejection", async () => {
    const network = new LocalNetwork({ payloadLimitBytes: 5_000 });
    const group = "payload-worker";
    const taskId = "payload-task";
    let calls = 0;
    const worker = Worker.createLocal(network, group, "pid", { ttl: 60_000 });
    worker.register("huge", async () => {
      calls++;
      return "x".repeat(20_000);
    });
    await worker.start();
    await setupTask(network, taskId, "huge", "pid", group);

    await network.publish(`workers.${group}`, executeMessage(taskId, 1));

    const root = await vi.waitFor(
      async () => {
        const promise = await getPromise(network, taskId);
        if (promise?.state !== "rejected") throw new Error("task is not settled");
        return promise;
      },
      { timeout: 3_000, interval: 10 },
    );
    const error = payloadTooLargeFromValue(root.value);
    expect(error).toBeInstanceOf(PayloadTooLargeError);
    expect(error).toMatchObject({
      code: PAYLOAD_TOO_LARGE_CODE,
      operation: "task.fulfill",
      kind: "state",
      limit: 5_000,
    });
    expect(error?.size).toBeGreaterThan(5_000);
    expect(JSON.stringify(root.value)).not.toContain("x".repeat(100));

    await new Promise((resolve) => setTimeout(resolve, 50));
    expect(calls).toBe(1);
    await worker.stop();
  });

  it("settles an oversized failure once as a compact rejection", async () => {
    const network = new LocalNetwork({ payloadLimitBytes: 5_000 });
    const group = "payload-failure-worker";
    const taskId = "payload-failure-task";
    let calls = 0;
    const worker = Worker.createLocal(network, group, "pid", { ttl: 60_000 });
    worker.register(
      "fail",
      async () => {
        calls++;
        throw new Error("x".repeat(20_000));
      },
      { retry: new Never() },
    );
    await worker.start();
    await setupTask(network, taskId, "fail", "pid", group);

    await network.publish(`workers.${group}`, executeMessage(taskId, 1));

    const root = await vi.waitFor(
      async () => {
        const promise = await getPromise(network, taskId);
        if (promise?.state !== "rejected") throw new Error("task is not settled");
        return promise;
      },
      { timeout: 3_000, interval: 10 },
    );
    expect(payloadTooLargeFromValue(root.value)).toMatchObject({
      code: PAYLOAD_TOO_LARGE_CODE,
      operation: "task.fulfill",
      kind: "state",
      limit: 5_000,
    });
    expect(JSON.stringify(root.value)).not.toContain("x".repeat(100));
    expect(calls).toBe(1);
    await worker.stop();
  });
});
