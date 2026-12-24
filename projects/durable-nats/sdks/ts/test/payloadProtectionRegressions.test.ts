import { describe, expect, it, vi } from "vitest";
import {
  Client,
  FunctionRegistry,
  Handle,
  LocalNetwork,
  PayloadProtection,
  ProtectedCodec,
  SignalNamespace,
  base64UrlEncode,
  canonicalDecode,
  canonicalEncode,
  decodeStoredValueAsync,
  inspectRetained,
  makeSignalBinding,
  redactValue,
  replayPending,
  type Codec,
  type DurablePromise,
  type RequestEnvelope,
  type ResponseEnvelope,
  type Value,
} from "../src/index.js";
import { ARGS_TAG } from "../src/errors.js";
import {
  deferredValue,
  materializeCreateParam,
} from "../src/codec.js";

const ORIGIN = "orders";
const encoder = new TextEncoder();

function key(value: number): Uint8Array {
  return new Uint8Array(32).fill(value);
}

function protection(failureStacks = false): PayloadProtection {
  return new PayloadProtection({
    origins: {
      [ORIGIN]: {
        current: "k2",
        keys: {
          k1: { encryptionKey: key(1), fingerprintKey: key(2), readOnly: true },
          k2: { encryptionKey: key(3), fingerprintKey: key(4) },
        },
      },
    },
    failureStacks,
  });
}

function codec(config: PayloadProtection = protection()): ProtectedCodec {
  return new ProtectedCodec(ORIGIN, config);
}

function clientNetwork(client: Client): LocalNetwork {
  return (client as unknown as { network: LocalNetwork }).network;
}

async function createProtectedRoot(
  client: Client,
  id: string,
  param: Value,
): Promise<void> {
  await clientNetwork(client).send({
    kind: "promise.create",
    head: { corrId: "", version: "" },
    data: {
      id,
      timeoutAt: Date.now() + 60_000,
      param,
      tags: { "workflow:fn": "workflow" },
    },
  });
}

function delay(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

describe("protected inspection waits", () => {
  it("applies the inspect deadline to the protected value read", async () => {
    const client = Client.local({ group: ORIGIN, payloadProtection: protection() });
    const protectedCodec = codec();
    const param = await protectedCodec.encodeAsync([], {
      promiseId: "run",
      field: "param",
    });
    await createProtectedRoot(client, "run", param);
    const network = clientNetwork(client);
    const handle = new Handle("run", client.promises, protectedCodec, network);
    const originalGet = client.promises.get.bind(client.promises);
    client.promises.get = async (id: string): Promise<DurablePromise> => {
      await delay(200);
      return {
        id,
        state: "pending",
        param: {},
        value: {},
        tags: {},
        timeoutAt: 0,
        createdAt: 0,
      };
    };

    try {
      await expect(handle.inspect({ timeoutMs: 10 })).rejects.toThrow(/timed out/);
    } finally {
      client.promises.get = originalGet;
      await client.close();
    }
  });

  it("applies abort to the protected value read", async () => {
    const client = Client.local({ group: ORIGIN, payloadProtection: protection() });
    const protectedCodec = codec();
    const param = await protectedCodec.encodeAsync([], {
      promiseId: "run",
      field: "param",
    });
    await createProtectedRoot(client, "run", param);
    const network = clientNetwork(client);
    const handle = new Handle("run", client.promises, protectedCodec, network);
    const originalGet = client.promises.get.bind(client.promises);
    let markGetStarted: (() => void) | undefined;
    const getStarted = new Promise<void>((resolve) => {
      markGetStarted = resolve;
    });
    client.promises.get = async (id: string): Promise<DurablePromise> => {
      markGetStarted?.();
      await delay(200);
      return {
        id,
        state: "pending",
        param: {},
        value: {},
        tags: {},
        timeoutAt: 0,
        createdAt: 0,
      };
    };
    const controller = new AbortController();

    try {
      const inspected = handle.inspect({ signal: controller.signal });
      await getStarted;
      controller.abort();
      await expect(inspected).rejects.toThrow(/cancelled/);
    } finally {
      client.promises.get = originalGet;
      await client.close();
    }
  });

  it("does not combine the inspected state with a later value snapshot", async () => {
    const client = Client.local({ group: ORIGIN, payloadProtection: protection() });
    const protectedCodec = codec();
    const param = await protectedCodec.encodeAsync([], {
      promiseId: "run",
      field: "param",
    });
    await createProtectedRoot(client, "run", param);
    const network = clientNetwork(client);
    const handle = new Handle("run", client.promises, protectedCodec, network);
    const laterValue = await protectedCodec.encodeAsync({ secret: "later" }, {
      promiseId: "run",
      field: "value",
      outcome: "resolved",
    });
    const originalGet = client.promises.get.bind(client.promises);
    client.promises.get = async (id: string): Promise<DurablePromise> => {
      const current = await originalGet(id);
      return { ...current, state: "resolved", value: laterValue };
    };

    try {
      const inspection = await handle.inspect();
      expect(inspection.root.state).toBe("pending");
      expect(inspection.root.value).not.toContain("keyAlias");
      expect(inspection.root.value).not.toContain("later");
    } finally {
      client.promises.get = originalGet;
      await client.close();
    }
  });
});

describe("protected codec boundaries", () => {
  it("does not fall back to sync decode for a protected codec without decodeAsync", async () => {
    const clearFallback: Codec = {
      protected: true,
      encode: () => ({ data: "clear" }),
      decode: () => "clear",
    };

    await expect(decodeStoredValueAsync(
      clearFallback,
      { data: "clear" },
      "run",
      "value",
    )).rejects.toMatchObject({
      name: "UnsupportedEnvelope",
      reason: "invalid_value",
    });
  });

  it("preserves a leading BOM in canonical strings and object keys", () => {
    const value = { "\uFEFFkey": "\uFEFFvalue" };
    expect(canonicalDecode(canonicalEncode(value))).toEqual(value);
  });

  it("rejects a BOM before envelope JSON", () => {
    const envelope = JSON.stringify({
      v: 1,
      alg: "A256GCM",
      nonce: "AAAAAAAAAAAAAAAA",
      ciphertext: "",
      tag: "AAAAAAAAAAAAAAAAAAAAAA",
    });
    const data = base64UrlEncode(Buffer.concat([
      Buffer.from([0xef, 0xbb, 0xbf]),
      encoder.encode(envelope),
    ]));

    expect(redactValue({
      headers: { "durable-nats:key-alias": "k2" },
      data,
    }, "value")).toEqual({ redacted: true, reason: "protected" });
  });

  it("does not copy an unsupported algorithm into a redaction summary", () => {
    const envelope = JSON.stringify({
      v: 1,
      alg: "OTHER",
      nonce: "AAAAAAAAAAAAAAAA",
      ciphertext: "",
      tag: "AAAAAAAAAAAAAAAAAAAAAA",
    });
    const summary = redactValue({
      headers: { "durable-nats:key-alias": "k2" },
      data: base64UrlEncode(encoder.encode(envelope)),
    }, "value");

    expect(summary).toEqual({ redacted: true, reason: "protected" });
    expect(JSON.stringify(summary)).not.toContain("OTHER");
  });

  it("uses the validated name and message from a failure object", () => {
    let nameReads = 0;
    const failure = {
      get name(): string {
        nameReads++;
        return nameReads === 1 ? "ValidatedError" : "ChangedError";
      },
      message: "boom",
    };

    expect(codec().failureObject(failure)).toMatchObject({
      name: "ValidatedError",
      message: "boom",
    });
  });

  it("strips stacks inside array causes when stack capture is off", () => {
    const normalized = codec().failureObject({
      name: "OuterError",
      message: "outer",
      stack: "outer stack",
      cause: [{
        name: "InnerError",
        message: "inner",
        stack: "inner stack",
      }],
    });

    expect(JSON.stringify(normalized)).not.toContain("stack");
    expect(normalized).toMatchObject({
      cause: [{ name: "InnerError", message: "inner" }],
    });
  });

  it("computes an argument fingerprint before awaiting encoding", async () => {
    const args = { nested: { count: 1 } };
    const createReq = {
      id: "run.0",
      param: deferredValue(args, "param", true),
      tags: {},
    };
    const mutableCodec: Codec = {
      protected: true,
      encode: () => ({}),
      decode: () => undefined,
      encodeAsync: async (value) => {
        await delay(0);
        (value as typeof args).nested.count = 2;
        return { data: "encoded" };
      },
      fingerprint: (value) => JSON.stringify(value),
      validateTags: () => undefined,
    };

    await materializeCreateParam(createReq, mutableCodec);

    expect(createReq.tags[ARGS_TAG]).toBe(JSON.stringify({ nested: { count: 1 } }));
  });
});

describe("signal payload shapes and option snapshots", () => {
  it("encrypts application objects that have data or headers keys", async () => {
    const payloads: Value[] = [];
    class SignalNetwork extends LocalNetwork {
      override async send<D, R>(
        env: RequestEnvelope<D>,
      ): Promise<ResponseEnvelope<R>> {
        if (env.kind !== "signal.send") return super.send(env);
        const data = env.data as unknown as {
          inbox: string;
          signal: string;
          messageId: string;
          payload: Value;
        };
        payloads.push(data.payload);
        return {
          kind: env.kind,
          head: { corrId: "", status: 200, version: "1" },
          data: {
            receipt: {
              inbox: data.inbox,
              signal: data.signal,
              messageId: data.messageId,
              state: "pending",
              payloadHash: "hash",
              sequence: 1,
              deliveryCount: 0,
              generation: 1,
            },
            duplicate: false,
            activeGeneration: 1,
          },
        } as ResponseEnvelope<R>;
      }
    }
    const network = new SignalNetwork();
    const protectedCodec = codec();
    const signals = new SignalNamespace(network, protectedCodec);
    const options = {
      inbox: "inbox",
      signal: "approval",
      messageId: "message",
    };

    await signals.send({ ...options, payload: { data: "application", headers: { x: "y" } } });

    expect(payloads).toHaveLength(1);
    expect(JSON.stringify(payloads[0])).not.toContain("application");
    await expect(protectedCodec.decodeAsync(payloads[0]!, {
      promiseId: `signal:${JSON.stringify([options.inbox, options.signal, options.messageId])}`,
      field: "signal",
      signalBinding: makeSignalBinding(options.inbox, options.signal, options.messageId),
    })).resolves.toEqual({ data: "application", headers: { x: "y" } });
  });

  it("snapshots send options before the first await", async () => {
    let markStarted: (() => void) | undefined;
    const started = new Promise<void>((resolve) => {
      markStarted = resolve;
    });
    let release: (() => void) | undefined;
    const gate = new Promise<void>((resolve) => {
      release = resolve;
    });
    const sent: Array<Record<string, unknown>> = [];
    const network = {
      async send(env: RequestEnvelope<unknown>): Promise<ResponseEnvelope<unknown>> {
        sent.push(env.data as Record<string, unknown>);
        return {
          kind: env.kind,
          head: { corrId: "", status: 200, version: "1" },
          data: {
            receipt: {
              inbox: "original-inbox",
              signal: "original-signal",
              messageId: "original-message",
              state: "pending",
              payloadHash: "hash",
              sequence: 1,
              deliveryCount: 0,
              generation: 1,
            },
            duplicate: false,
            activeGeneration: 1,
          },
        };
      },
      subscribe: () => Promise.reject(new Error("unused")),
      publish: () => Promise.resolve(),
      close: () => Promise.resolve(),
    };
    const slowCodec: Codec = {
      protected: true,
      origin: ORIGIN,
      encode: () => ({}),
      decode: () => undefined,
      encodeAsync: async () => {
        markStarted?.();
        await gate;
        return { headers: { "durable-nats:key-alias": "k2" }, data: "sealed" };
      },
    };
    const signals = new SignalNamespace(network, slowCodec);
    const options = {
      inbox: "original-inbox",
      signal: "original-signal",
      messageId: "original-message",
      payload: { value: 1 },
    };

    const sending = signals.send(options);
    await started;
    options.inbox = "changed-inbox";
    options.signal = "changed-signal";
    options.messageId = "changed-message";
    release?.();
    await sending;

    expect(sent[0]).toMatchObject({
      inbox: "original-inbox",
      signal: "original-signal",
      messageId: "original-message",
    });
  });
});

describe("protected inspection summarizers", () => {
  it("redacts a protected value before a custom summarizer sees it", async () => {
    const protectedCodec = codec();
    const value = await protectedCodec.encodeAsync({ secret: "plain" }, {
      promiseId: "run",
      field: "value",
      outcome: "resolved",
    });
    const root: DurablePromise = {
      id: "run",
      state: "resolved",
      param: {},
      value,
      tags: { "workflow:fn": "workflow" },
      timeoutAt: 1,
      createdAt: 0,
    };
    const summarize = vi.fn((promise: DurablePromise) => JSON.stringify(promise.value));

    const inspection = inspectRetained({
      rootId: "run",
      observedAt: 0,
      source: {
        get: (id) => id === "run" ? root : undefined,
        callbacks: new Map(),
        taskState: () => undefined,
      },
      protected: true,
      summarize,
    });

    expect(summarize).toHaveBeenCalledOnce();
    expect(inspection?.root.value).toContain("redacted");
    expect(inspection?.root.value).not.toContain("durable-nats:key-alias");
    expect(inspection?.root.value).not.toContain("plain");
  });
});

describe("protected batch replay root params", () => {
  it("reports a malformed protected root param as corrupt", async () => {
    const payloadProtection = protection();
    const client = Client.local({ group: ORIGIN, payloadProtection });
    const network = clientNetwork(client);
    await network.send({
      kind: "promise.create",
      head: { corrId: "", version: "" },
      data: {
        id: "bad-param",
        timeoutAt: Date.now() + 60_000,
        param: { data: "%%%" },
        tags: { "workflow:fn": "workflow" },
      },
    });
    const registry = new FunctionRegistry();
    registry.register("workflow", function* () {
      return "ok";
    });

    const summary = await replayPending({
      network,
      registry,
      fnName: "workflow",
      payloadProtection,
      origin: ORIGIN,
    });

    expect(summary.counts.corrupt).toBe(1);
    expect(summary.safeToDeploy).toBe(false);
    await client.close();
  });

  it("reports a clear root param decode failure as corrupt", async () => {
    const client = Client.local({ group: ORIGIN });
    const network = clientNetwork(client);
    await network.send({
      kind: "promise.create",
      head: { corrId: "", version: "" },
      data: {
        id: "bad-param",
        timeoutAt: Date.now() + 60_000,
        param: { data: "%%%" },
        tags: { "workflow:fn": "workflow" },
      },
    });
    const registry = new FunctionRegistry();
    registry.register("workflow", function* () {
      return "ok";
    });

    const summary = await replayPending({
      network,
      registry,
      fnName: "workflow",
    });

    expect(summary.counts.corrupt).toBe(1);
    expect(summary.safeToDeploy).toBe(false);
    await client.close();
  });
});
