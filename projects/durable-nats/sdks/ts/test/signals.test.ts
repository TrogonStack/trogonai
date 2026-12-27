import { afterEach, describe, expect, it, vi } from "vitest";
import type { NatsConnection } from "@nats-io/transport-node";
import {
  Context,
  FunctionRegistry,
  LocalNetwork,
  SignalNamespace,
  Worker,
  defaultCodec,
  runCoroutine,
  signalErrorCode,
  type Effect,
} from "../src/index.js";
import {
  ConnectNetwork,
  buildHttpBody,
  kindToEndpoint,
  reconstructResponse,
} from "../src/connectNetwork.js";
import { NatsNetwork, type Network } from "../src/network.js";
import { isUnrecognizedReply, signalErrorCodeFromMessage } from "../src/errors.js";
import { VERSION, type RequestEnvelope, type ResponseEnvelope } from "../src/wire.js";
import type { CoroutineOptions } from "../src/coroutine.js";

const te = new TextEncoder();

function response<D>(kind: string, data: D, status = 200): ResponseEnvelope<D> {
  return { kind, head: { corrId: "corr", status, version: VERSION }, data };
}

class FakeNetwork implements Network {
  readonly sent: RequestEnvelope<unknown>[] = [];

  constructor(
    private readonly reply: (
      env: RequestEnvelope<unknown>,
    ) => ResponseEnvelope<unknown> | Promise<ResponseEnvelope<unknown>>,
  ) {}

  async send<D, R>(
    env: RequestEnvelope<D>,
    _options?: unknown,
  ): Promise<ResponseEnvelope<R>> {
    this.sent.push(env as RequestEnvelope<unknown>);
    return (await this.reply(env as RequestEnvelope<unknown>)) as ResponseEnvelope<R>;
  }

  subscribe(): Promise<() => void> {
    return Promise.reject(new Error("not used"));
  }

  publish(): Promise<void> {
    return Promise.reject(new Error("not used"));
  }

  close(): Promise<void> {
    return Promise.resolve();
  }
}

function receipt(overrides: Record<string, unknown> = {}): Record<string, unknown> {
  return {
    inbox: "order-42",
    signal: "approval",
    messageId: "m-1",
    sequence: 1,
    state: "accepted",
    payloadHash: "hash",
    acceptedAt: 10,
    deliveryCount: 0,
    generation: 0,
    ...overrides,
  };
}

function natsNetwork(reply: {
  data?: Uint8Array;
  headers?: { code?: number; description?: string };
}): NatsNetwork {
  const subscription = {
    unsubscribe: () => undefined,
    async *[Symbol.asyncIterator]() {
      yield { data: reply.data ?? new Uint8Array(), headers: reply.headers };
    },
  };
  const nc = {
    subscribe: (() => subscription) as unknown as NatsConnection["subscribe"],
    publish: () => undefined,
  } as unknown as NatsConnection;
  const Ctor = NatsNetwork as unknown as new (
    nc: NatsConnection,
    origin: string,
  ) => NatsNetwork;
  return new Ctor(nc, "test-origin");
}

function natsEnvelope(kind: string, status: number, data: unknown): Uint8Array {
  return te.encode(
    JSON.stringify({ kind, head: { corrId: "corr", status, version: VERSION }, data }),
  );
}

function httpNetwork(): ConnectNetwork {
  return new ConnectNetwork(
    null as unknown as NatsNetwork,
    "http://engine.test",
    "test-origin",
    30_000,
  );
}

afterEach(() => {
  vi.unstubAllGlobals();
});

describe("signal transport mapping", () => {
  it("maps every signal kind to SignalService", () => {
    expect(kindToEndpoint("signal.send")).toBe("SignalService/Send");
    expect(kindToEndpoint("signal.receive")).toBe("SignalService/Receive");
    expect(kindToEndpoint("signal.bind")).toBe("SignalService/Bind");
    expect(kindToEndpoint("signal.receipt")).toBe("SignalService/Receipt");
    expect(kindToEndpoint("signal.close")).toBe("SignalService/Close");
  });

  it("builds Connect request bodies", () => {
    expect(
      buildHttpBody("origin", "signal.send", {
        inbox: "i",
        signal: "s",
        messageId: "m",
        payload: { data: "e30" },
        timeoutAt: 10,
        generation: 2,
        inboxCapacity: 4,
        signalCapacity: 3,
      }),
    ).toEqual({
      origin: "origin",
      inbox: "i",
      signal: "s",
      messageId: "m",
      payload: { data: "e30" },
      timeoutAt: 10,
      generation: 2,
      inboxCapacity: 4,
      signalCapacity: 3,
    });
    expect(
      buildHttpBody("origin", "signal.receive", {
        inbox: "i",
        signal: "s",
        taskId: "t",
        version: 3,
        generation: 2,
        cursor: 1,
        wait: true,
      }),
    ).toEqual({
      origin: "origin",
      inbox: "i",
      signal: "s",
      taskId: "t",
      version: 3,
      generation: 2,
      cursor: 1,
      wait: true,
    });
  });

  it("normalizes Connect send and receive responses", () => {
    const send = reconstructResponse("signal.send", "c", 200, {
      receipt: receipt(),
      duplicate: false,
      activeGeneration: 0,
    });
    expect(send.data).toEqual({
      receipt: receipt(),
      duplicate: false,
      activeGeneration: 0,
    });

    const receive = reconstructResponse("signal.receive", "c", 200, {
      message: {
        receipt: receipt({ state: "delivered", deliveryCount: "1" }),
        payload: { data: "eyJvayI6dHJ1ZX0" },
      },
      waiting: false,
      replay: false,
      activeGeneration: "2",
    });
    expect(receive.data).toEqual({
      message: {
        receipt: receipt({ state: "delivered", deliveryCount: 1 }),
        payload: { data: "eyJvayI6dHJ1ZX0" },
      },
      waiting: false,
      replay: false,
      activeGeneration: 2,
      compacted: false,
    });
  });

  it("turns proto int64 strings in Connect receipts into numbers", () => {
    const wireReceipt = receipt({
      sequence: "7",
      acceptedAt: "10",
      deliveryCount: "0",
      generation: "3",
    });
    const numericReceipt = receipt({ sequence: 7, generation: 3 });

    const send = reconstructResponse("signal.send", "c", 200, {
      receipt: wireReceipt,
      duplicate: false,
      activeGeneration: "3",
    });
    expect(send.data).toEqual({
      receipt: numericReceipt,
      duplicate: false,
      activeGeneration: 3,
    });

    const lookup = reconstructResponse("signal.receipt", "c", 200, {
      receipt: wireReceipt,
      activeGeneration: "3",
    });
    expect(lookup.data).toEqual({ receipt: numericReceipt, activeGeneration: 3 });
  });

  it("maps a Connect signal refusal back to the engine status", () => {
    const expired = reconstructResponse("signal.send", "c", 400, {
      code: "failed_precondition",
      message: "signal.send failed: expired: signal deadline has passed",
    });
    expect(expired.head.status).toBe(410);

    const closed = reconstructResponse("signal.bind", "c", 409, {
      code: "already_exists",
      message: "signal.bind failed: generation_closed: generation is not active",
    });
    expect(closed.head.status).toBe(409);
  });
});

describe("SignalNamespace", () => {
  it("sends a payload and returns the receipt", async () => {
    const network = new FakeNetwork((env) =>
      response(env.kind, {
        receipt: receipt(),
        duplicate: false,
        activeGeneration: 0,
      }),
    );
    const signals = new SignalNamespace(network, defaultCodec);

    const result = await signals.send({
      inbox: "order-42",
      signal: "approval",
      messageId: "m-1",
      payload: { ok: true },
      timeoutAt: 100,
    });

    expect(result.duplicate).toBe(false);
    expect(result.activeGeneration).toBe(0);
    expect(result.receipt.sequence).toBe(1);
    expect(network.sent[0]).toMatchObject({
      kind: "signal.send",
      data: {
        inbox: "order-42",
        signal: "approval",
        messageId: "m-1",
        payload: { data: "eyJvayI6dHJ1ZX0" },
        timeoutAt: 100,
      },
    });
  });

  it("returns duplicate sends with the original receipt", async () => {
    const network = new FakeNetwork((env) =>
      response(env.kind, {
        receipt: receipt({ state: "delivered", deliveryCount: 1, deliveredAt: 20 }),
        duplicate: true,
        activeGeneration: 1,
      }),
    );
    const signals = new SignalNamespace(network, defaultCodec);

    const result = await signals.send({
      inbox: "order-42",
      signal: "approval",
      messageId: "m-1",
      payload: { ok: true },
    });

    expect(result.duplicate).toBe(true);
    expect(result.receipt.state).toBe("delivered");
    expect(result.receipt.deliveryCount).toBe(1);
  });

  it("receives, replays, and decodes a delivery", async () => {
    const replies = [
      response("signal.receive", {
        message: {
          ...receipt({ state: "delivered", deliveryCount: 1, deliveredAt: 20 }),
          payload: { data: "eyJvayI6dHJ1ZX0" },
        },
        waiting: false,
        replay: false,
        activeGeneration: 1,
      }),
      response("signal.receive", {
        message: {
          ...receipt({ state: "delivered", deliveryCount: 1, deliveredAt: 20 }),
          payload: { data: "eyJvayI6dHJ1ZX0" },
        },
        waiting: false,
        replay: true,
        activeGeneration: 1,
      }),
    ];
    const network = new FakeNetwork(() => replies.shift()!);
    const signals = new SignalNamespace(network, defaultCodec);

    const first = await signals.receive<{ ok: boolean }>({
      inbox: "order-42",
      signal: "approval",
      generation: 1,
      cursor: 0,
    });
    const replay = await signals.receive<{ ok: boolean }>({
      inbox: "order-42",
      signal: "approval",
      generation: 1,
      cursor: 0,
    });

    expect(first.message?.payload).toEqual({ ok: true });
    expect(first.replay).toBe(false);
    expect(replay.replay).toBe(true);
    expect(replay.message?.receipt.deliveryCount).toBe(1);
  });

  it("returns waiting and compacted receive states", async () => {
    const replies = [
      response("signal.receive", {
        message: null,
        waiting: true,
        replay: false,
        activeGeneration: 1,
      }),
      response("signal.receive", {
        message: null,
        receipt: receipt({ state: "accepted" }),
        compacted: true,
        replay: true,
        activeGeneration: 1,
      }),
    ];
    const network = new FakeNetwork(() => replies.shift()!);
    const signals = new SignalNamespace(network, defaultCodec);

    const waiting = await signals.receive({ inbox: "i", signal: "s", wait: true });
    const compacted = await signals.receive({ inbox: "i", signal: "s", cursor: 0 });

    expect(waiting.waiting).toBe(true);
    expect(waiting.message).toBeNull();
    expect(compacted.compacted).toBe(true);
    expect(compacted.receipt?.messageId).toBe("m-1");
    expect(compacted.message).toBeNull();
  });

  it("binds, reads receipts, and closes", async () => {
    const network = new FakeNetwork((env) => {
      switch (env.kind) {
        case "signal.bind":
          return response(env.kind, {
            inbox: "order-42",
            activeGeneration: 2,
            taskId: "task-b",
          });
        case "signal.receipt":
          return response(env.kind, { receipt: receipt(), activeGeneration: 2 });
        default:
          return response(env.kind, { inbox: "order-42", state: "terminal" });
      }
    });
    const signals = new SignalNamespace(network, defaultCodec);

    await expect(
      signals.bind({ inbox: "order-42", generation: 2, taskId: "task-b" }),
    ).resolves.toEqual({ inbox: "order-42", activeGeneration: 2, taskId: "task-b" });
    await expect(
      signals.receipt({ inbox: "order-42", signal: "approval", messageId: "m-1" }),
    ).resolves.toMatchObject({ activeGeneration: 2, receipt: { sequence: 1 } });
    await expect(signals.close({ inbox: "order-42" })).resolves.toEqual({
      inbox: "order-42",
      state: "terminal",
    });
    expect(network.sent.map((env) => env.kind)).toEqual([
      "signal.bind",
      "signal.receipt",
      "signal.close",
    ]);
  });

  it("rejects generation 0 for bind and receive without sending", async () => {
    const network = new FakeNetwork((env) => response(env.kind, {}));
    const signals = new SignalNamespace(network, defaultCodec);

    await expect(
      signals.bind({ inbox: "order-42", generation: 0, taskId: "task-b" }),
    ).rejects.toThrow(RangeError);
    await expect(
      signals.receive({ inbox: "order-42", signal: "approval", generation: 0 }),
    ).rejects.toThrow("signal generation must be a positive integer");
    expect(network.sent).toEqual([]);
  });

  it("rejects a receive success that omits the message field", async () => {
    const network = new FakeNetwork(() =>
      response("signal.receive", { waiting: false, activeGeneration: 1 }),
    );
    const signals = new SignalNamespace(network, defaultCodec);

    await expect(
      signals.receive({ inbox: "order-42", signal: "approval", generation: 1 }),
    ).rejects.toThrow("signal.receive returned a malformed message");
  });

  it("rejects a receive success whose delivered message is malformed", async () => {
    const network = new FakeNetwork(() =>
      response("signal.receive", {
        message: { inbox: "order-42", signal: "approval", messageId: "m-1" },
        waiting: false,
        activeGeneration: 1,
      }),
    );
    const signals = new SignalNamespace(network, defaultCodec);

    await expect(
      signals.receive({ inbox: "order-42", signal: "approval", generation: 1 }),
    ).rejects.toThrow("signal.receive returned a malformed message");
  });
});

describe("signal errors", () => {
  const natsCases: Array<{
    name: string;
    kind: string;
    status: number;
    data: unknown;
    code: string | undefined;
  }> = [
    {
      name: "send conflict",
      kind: "signal.send",
      status: 409,
      data: { code: "conflict", message: "different payload", receipt: receipt() },
      code: "conflict",
    },
    {
      name: "send expired",
      kind: "signal.send",
      status: 410,
      data: { code: "expired", message: "deadline passed" },
      code: "expired",
    },
    {
      name: "send workflow finished",
      kind: "signal.send",
      status: 409,
      data: { code: "workflow_finished", message: "terminal" },
      code: "workflow_finished",
    },
    {
      name: "send generation closed",
      kind: "signal.send",
      status: 409,
      data: { code: "generation_closed", message: "closed", activeGeneration: 2 },
      code: "generation_closed",
    },
    {
      name: "inbox full",
      kind: "signal.send",
      status: 429,
      data: { code: "inbox_full", message: "full", retryable: true },
      code: "inbox_full",
    },
    {
      name: "receipt missing",
      kind: "signal.receipt",
      status: 404,
      data: "not found",
      code: undefined,
    },
    {
      name: "bind conflict",
      kind: "signal.bind",
      status: 409,
      data: { code: "conflict", message: "bound elsewhere" },
      code: "conflict",
    },
    {
      name: "bind generation closed",
      kind: "signal.bind",
      status: 409,
      data: { code: "generation_closed", message: "closed" },
      code: "generation_closed",
    },
    {
      name: "bind workflow finished",
      kind: "signal.bind",
      status: 409,
      data: { code: "workflow_finished", message: "terminal" },
      code: "workflow_finished",
    },
  ];

  for (const testCase of natsCases) {
    it(`exposes ${testCase.name} on NATS`, async () => {
      const network = natsNetwork({
        data: natsEnvelope(testCase.kind, testCase.status, testCase.data),
      });
      const signals = new SignalNamespace(network, defaultCodec);
      const promise = testCase.kind === "signal.bind"
        ? signals.bind({ inbox: "i", generation: 1, taskId: "t" })
        : testCase.kind === "signal.receipt"
          ? signals.receipt({ inbox: "i", signal: "s", messageId: "m" })
          : signals.send({ inbox: "i", signal: "s", messageId: "m" });

      const error = await promise.then(
        () => undefined,
        (caught: unknown) => caught,
      );
      expect(error).toBeInstanceOf(Error);
      expect((error as { response?: { head: { status: number } } }).response?.head.status)
        .toBe(testCase.status);
      expect(signalErrorCode(error)).toBe(testCase.code);
    });
  }

  it("exposes engine status and signal code over Connect", async () => {
    const cases = [
      {
        kind: "signal.send",
        status: 400,
        body: {
          code: "failed_precondition",
          message: "signal.send failed: expired: signal deadline has passed",
        },
        expectedStatus: 410,
        expectedCode: "expired",
      },
      {
        kind: "signal.send",
        status: 409,
        body: {
          code: "already_exists",
          message: "signal.send failed: generation_closed: generation is not active",
        },
        expectedStatus: 409,
        expectedCode: "generation_closed",
      },
      {
        kind: "signal.send",
        status: 429,
        body: {
          code: "resource_exhausted",
          message: "signal.send failed: inbox_full: signal inbox is full",
        },
        expectedStatus: 429,
        expectedCode: "inbox_full",
      },
      {
        kind: "signal.bind",
        status: 409,
        body: {
          code: "already_exists",
          message: "signal.bind failed: workflow_finished: logical workflow is terminal",
        },
        expectedStatus: 409,
        expectedCode: "workflow_finished",
      },
    ];

    for (const testCase of cases) {
      vi.stubGlobal(
        "fetch",
        vi.fn(async () =>
          new Response(JSON.stringify(testCase.body), {
            status: testCase.status,
            headers: { "content-type": "application/json" },
          }),
        ),
      );
      const signals = new SignalNamespace(httpNetwork(), defaultCodec);
      const promise = testCase.kind === "signal.bind"
        ? signals.bind({ inbox: "i", generation: 1, taskId: "t" })
        : signals.send({ inbox: "i", signal: "s", messageId: "m" });
      const error = await promise.then(
        () => undefined,
        (caught: unknown) => caught,
      );

      expect(error).toBeInstanceOf(Error);
      expect((error as { response?: { head: { status: number } } }).response?.head.status)
        .toBe(testCase.expectedStatus);
      expect(signalErrorCode(error)).toBe(testCase.expectedCode);
    }
  });

  it("uses typed Connect signal details instead of the formatted message", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () =>
        new Response(
          JSON.stringify({
            code: "already_exists",
            message: "formatted text that must not be needed",
            details: [
              {
                type: "durable_nats.v1.SignalErrorDetail",
                value:
                  "Cghjb25mbGljdBIRZGlmZmVyZW50IHBheWxvYWQaMQoFaW5ib3gSCGFwcHJvdmFsGgNtLTEgByoIYWNjZXB0ZWQyBGhhc2g4pA1Ae1AAWAIgASgDMgZ0YXNrLWE",
              },
            ],
          }),
          { status: 409, headers: { "content-type": "application/json" } },
        ),
      ),
    );
    const signals = new SignalNamespace(httpNetwork(), defaultCodec);
    const error = await signals
      .send({ inbox: "i", signal: "s", messageId: "m" })
      .then(() => undefined, (caught: unknown) => caught);

    const response = (error as {
      response?: { head: { status: number }; data: Record<string, unknown> };
    }).response;
    expect(response?.head.status).toBe(409);
    expect(response?.data).toMatchObject({
      code: "conflict",
      message: "different payload",
      receipt: {
        messageId: "m-1",
        sequence: 7,
        timeoutAt: 1700,
        acceptedAt: 123,
        deliveryCount: 0,
        generation: 2,
      },
      retryable: true,
      activeGeneration: 3,
      taskId: "task-a",
    });
    expect(signalErrorCode(error)).toBe("conflict");
  });

  it("prefers structured signal debug data over the formatted message", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () =>
        new Response(
          JSON.stringify({
            code: "resource_exhausted",
            message: "formatted text that must not be needed",
            details: [
              {
                type: "type.googleapis.com/durable_nats.v1.SignalErrorDetail",
                debug: {
                  code: "inbox_full",
                  message: "full",
                  retryable: true,
                  activeGeneration: 2,
                },
              },
            ],
          }),
          { status: 429, headers: { "content-type": "application/json" } },
        ),
      ),
    );
    const signals = new SignalNamespace(httpNetwork(), defaultCodec);
    const error = await signals
      .send({ inbox: "i", signal: "s", messageId: "m" })
      .then(() => undefined, (caught: unknown) => caught);

    const response = (error as {
      response?: { head: { status: number }; data: Record<string, unknown> };
    }).response;
    expect(response?.head.status).toBe(429);
    expect(response?.data).toEqual({
      code: "inbox_full",
      message: "full",
      retryable: true,
      activeGeneration: 2,
    });
    expect(signalErrorCode(error)).toBe("inbox_full");
  });

  it("does not apply signal details to unrelated operations", () => {
    const response = reconstructResponse("promise.get", "corr", 409, {
      code: "already_exists",
      message: "plain error",
      details: [
        {
          type: "durable_nats.v1.SignalErrorDetail",
          debug: { code: "conflict", message: "wrong operation" },
        },
      ],
    });

    expect(response.head.status).toBe(409);
    expect(response.data).toBe("plain error");
  });

  it("rejects signal details whose code disagrees with the HTTP status", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () =>
        new Response(
          JSON.stringify({
            code: "internal",
            message: "internal failure",
            details: [
              {
                type: "durable_nats.v1.SignalErrorDetail",
                debug: { code: "conflict", message: "wrong status" },
              },
            ],
          }),
          { status: 500, headers: { "content-type": "application/json" } },
        ),
      ),
    );
    const signals = new SignalNamespace(httpNetwork(), defaultCodec);
    const error = await signals
      .send({ inbox: "i", signal: "s", messageId: "m" })
      .then(() => undefined, (caught: unknown) => caught);

    expect(isUnrecognizedReply(error)).toBe(true);
    expect((error as { reason?: string }).reason).toBe("status");
  });

  it("rejects a Connect signal error whose code disagrees with its HTTP status", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () =>
        new Response(
          JSON.stringify({
            code: "already_exists",
            message: "signal.send failed: conflict: payload differs",
          }),
          { status: 400, headers: { "content-type": "application/json" } },
        ),
      ),
    );
    const signals = new SignalNamespace(httpNetwork(), defaultCodec);
    const error = await signals
      .send({ inbox: "i", signal: "s", messageId: "m" })
      .then(() => undefined, (caught: unknown) => caught);

    expect(isUnrecognizedReply(error)).toBe(true);
    expect((error as { reason?: string }).reason).toBe("status");
  });

  for (const kind of ["signal.send", "signal.receipt"] as const) {
    it(`rejects a NATS ${kind} success reply without a receipt`, async () => {
      const network = natsNetwork({
        data: natsEnvelope(kind, 200, { duplicate: false, activeGeneration: 0 }),
      });
      const signals = new SignalNamespace(network, defaultCodec);
      const promise = kind === "signal.send"
        ? signals.send({ inbox: "i", signal: "s", messageId: "m" })
        : signals.receipt({ inbox: "i", signal: "s", messageId: "m" });
      const error = await promise.then(() => undefined, (caught: unknown) => caught);

      expect(isUnrecognizedReply(error)).toBe(true);
      expect((error as { reason?: string }).reason).toBe("malformed_body");
    });
  }

  it("reads a signal code only from a signal operation message", () => {
    expect(signalErrorCodeFromMessage("signal.send failed: conflict: payload differs"))
      .toBe("conflict");
    expect(signalErrorCodeFromMessage("task.acquire failed: conflict: stale version"))
      .toBeUndefined();
    expect(signalErrorCodeFromMessage("lookup: expired: cache entry")).toBeUndefined();
  });

  it("exposes receive and close refusals", async () => {
    const cases = [
      {
        kind: "signal.receive",
        status: 409,
        data: { code: "workflow_finished", message: "terminal", activeGeneration: 1 },
        code: "workflow_finished",
      },
      {
        kind: "signal.receive",
        status: 409,
        data: { code: "generation_closed", message: "closed", activeGeneration: 2 },
        code: "generation_closed",
      },
      {
        kind: "signal.bind",
        status: 400,
        data: "bad request",
        code: undefined,
      },
      {
        kind: "signal.close",
        status: 404,
        data: "not found",
        code: undefined,
      },
    ];

    for (const testCase of cases) {
      const network = natsNetwork({
        data: natsEnvelope(testCase.kind, testCase.status, testCase.data),
      });
      const signals = new SignalNamespace(network, defaultCodec);
      const promise = testCase.kind === "signal.receive"
        ? signals.receive({ inbox: "i", signal: "s", generation: 2, cursor: 0 })
        : testCase.kind === "signal.bind"
          ? signals.bind({ inbox: "i", generation: 1, taskId: "t" })
          : signals.close({ inbox: "i" });
      const error = await promise.then(
        () => undefined,
        (caught: unknown) => caught,
      );

      expect(error).toBeInstanceOf(Error);
      expect((error as { response?: { head: { status: number } } }).response?.head.status)
        .toBe(testCase.status);
      expect(signalErrorCode(error)).toBe(testCase.code);
    }
  });
});

describe("signal workflow context", () => {
  function options(network: Network): CoroutineOptions {
    return {
      network,
      codec: defaultCodec,
      pid: "pid",
      ttl: 1_000,
      group: "group",
      registry: new FunctionRegistry(),
      taskId: "task-1",
      taskVersion: 3,
    };
  }

  it("binds and receives through the context", async () => {
    const network = new FakeNetwork((env) => {
      if (env.kind === "promise.get") throw { status: 404 };
      if (env.kind === "signal.bind") {
        return response(env.kind, {
          inbox: "order-42",
          activeGeneration: 2,
          taskId: "task-1",
        });
      }
      return response(env.kind, {
        message: {
          ...receipt({ state: "delivered", deliveryCount: 1 }),
          payload: { data: "eyJvayI6dHJ1ZX0" },
        },
        waiting: false,
        replay: false,
        activeGeneration: 2,
      });
    });
    const ctx = new Context({
      corrId: "task-1",
      network,
      codec: defaultCodec,
      pid: "pid",
      ttl: 1_000,
      group: "group",
      registry: new FunctionRegistry(),
    });

    function* workflow(context: Context): Generator<Effect, unknown, unknown> {
      const bound = yield* context.signalBind("order-42", 2);
      const delivery = yield* context.signalReceive<{ ok: boolean }>(
        "order-42",
        "approval",
        { generation: 2, cursor: 0 },
      );
      return { bound, delivery };
    }

    const result = await runCoroutine("task-1", workflow(ctx), options(network));
    expect(result.type).toBe("done");
    if (result.type !== "done") return;
    expect(result.value).toMatchObject({
      bound: { inbox: "order-42", activeGeneration: 2, taskId: "task-1" },
      delivery: {
        message: { payload: { ok: true } },
        replay: false,
        activeGeneration: 2,
      },
    });
    const signalRequests = network.sent.filter((env) => env.kind.startsWith("signal."));
    expect(signalRequests.map((env) => env.kind)).toEqual([
      "signal.bind",
      "signal.receive",
    ]);
    expect(signalRequests[1]?.data).toMatchObject({
      inbox: "order-42",
      signal: "approval",
      taskId: "task-1",
      generation: 2,
      cursor: 0,
      wait: false,
    });
  });

  it("refuses generation 0 in context helpers without sending", () => {
    const network = new FakeNetwork((env) => response(env.kind, {}));
    const ctx = new Context({
      corrId: "task-1",
      network,
      codec: defaultCodec,
      pid: "pid",
      ttl: 1_000,
      group: "group",
      registry: new FunctionRegistry(),
    });

    expect(() => ctx.signalBind("order-42", 0).next()).toThrow(RangeError);
    expect(() =>
      ctx.signalReceive("order-42", "approval", { generation: 0 }).next(),
    ).toThrow("signal generation must be a positive integer");
    expect(network.sent).toEqual([]);
  });

  it("suspends without a task.suspend when a wait is registered", async () => {
    const network = new FakeNetwork((env) => {
      if (env.kind === "promise.get") throw { status: 404 };
      return response(env.kind, {
        message: null,
        waiting: true,
        replay: false,
        activeGeneration: 1,
      });
    });
    const ctx = new Context({
      corrId: "task-1",
      network,
      codec: defaultCodec,
      pid: "pid",
      ttl: 1_000,
      group: "group",
      registry: new FunctionRegistry(),
    });

    function* workflow(context: Context): Generator<Effect, unknown, unknown> {
      return yield* context.signalReceive("order-42", "approval", {
        generation: 1,
        cursor: 0,
        wait: true,
      });
    }

    const result = await runCoroutine("task-1", workflow(ctx), options(network));
    expect(result).toEqual({ type: "suspended", awaiting: [], alreadySuspended: true });
    const receive = network.sent.find((env) => env.kind === "signal.receive");
    expect(receive?.data).toMatchObject({
      taskId: "task-1",
      version: 3,
      wait: true,
    });
  });
});

describe("signal worker", () => {
  class WaitingInboxNetwork extends LocalNetwork {
    readonly kinds: string[] = [];

    override async send<D, R>(env: RequestEnvelope<D>): Promise<ResponseEnvelope<R>> {
      this.kinds.push(env.kind);
      if (env.kind === "signal.receive") {
        return response(env.kind, {
          message: null,
          waiting: true,
          replay: false,
          activeGeneration: 1,
        }) as ResponseEnvelope<R>;
      }
      return super.send<D, R>(env);
    }
  }

  it("leaves a task the engine suspended on a signal wait alone", async () => {
    const network = new WaitingInboxNetwork();
    const group = "signals";
    const rootId = "order-42";
    const worker = Worker.createLocal(network, group, "worker-1", { ttl: 2_000 });
    worker.register("approvalWorkflow", function* (ctx: Context) {
      return yield* ctx.signalReceive("order-42", "approval", {
        generation: 1,
        cursor: 0,
        wait: true,
      });
    });
    await worker.start();

    const created = await network.send<unknown, { task: { version: number } }>({
      kind: "task.create",
      head: { corrId: "", version: "" },
      data: {
        pid: "starter",
        ttl: 30_000,
        action: {
          kind: "promise.create",
          head: { corrId: "", version: "" },
          data: {
            id: rootId,
            timeoutAt: Date.now() + 60_000,
            param: defaultCodec.encode([]),
            tags: { "workflow:fn": "approvalWorkflow", "workflow:target": `workers.${group}` },
          },
        },
      },
    });
    await network.send({
      kind: "task.release",
      head: { corrId: "", version: "" },
      data: { id: rootId, version: created.data.task.version },
    });
    network.publish(
      `workers.${group}`,
      te.encode(JSON.stringify({
        kind: "execute",
        head: { serverUrl: "" },
        data: { task: { id: rootId, version: created.data.task.version + 1 } },
      })),
    );

    await vi.waitFor(() => expect(network.kinds).toContain("signal.receive"));
    await worker.stop();
    expect(network.kinds).not.toContain("task.suspend");
    expect(network.kinds).not.toContain("task.fulfill");
  });
});
