import { readFileSync } from "node:fs";
import { describe, expect, it, vi } from "vitest";
import {
  Client,
  LocalNetwork,
  NetworkError,
  ObjectCommandConflictError,
  ObjectContentionError,
  ObjectHandle,
  PayloadTooLargeError,
  UnrecognizedReplyError,
  VERSION,
  defaultCodec,
  object,
  type ObjectGetResponseData,
  type RequestEnvelope,
  type ResponseEnvelope,
} from "../src/index.js";
import { assertSuccessReplyData } from "../src/reply.js";

function account(name = "account") {
  return object({
    name,
    initialState: { balance: 0, entries: [] as number[] },
    handlers: {
      deposit(ctx, amount: number) {
        ctx.state.entries.push(amount);
        return ctx.state.balance += amount;
      },
      reset(ctx) {
        ctx.state = { balance: 0, entries: [] };
      },
      fail(ctx) {
        ctx.state.balance++;
        throw new Error("rejected");
      },
    },
    views: {
      balance(ctx) { return ctx.state.balance; },
      entries(ctx) { return ctx.state.entries; },
      covers(ctx, amount: number) { return ctx.state.balance >= amount; },
    },
  });
}

class LoseCommitReply extends LocalNetwork {
  private lost = false;
  override async send<D, R>(env: RequestEnvelope<D>): Promise<ResponseEnvelope<R>> {
    const response = await super.send<D, R>(env);
    if (env.kind === "object.commit" && !this.lost) {
      this.lost = true;
      throw new NetworkError("reply lost");
    }
    return response;
  }
}

class AlwaysStale extends LocalNetwork {
  override async send<D, R>(env: RequestEnvelope<D>): Promise<ResponseEnvelope<R>> {
    if (env.kind !== "object.commit") return super.send<D, R>(env);
    return {
      kind: env.kind,
      head: { status: 200, corrId: "", version: VERSION },
      data: { committed: false, duplicate: false, version: 1 } as R,
    };
  }
}

describe("object and actor state protection", () => {
  const clear = { data: "MA" };
  const sealed = { data: "MQ", headers: { "durable-nats:key-alias": "old" } };
  const rotated = { data: "Mg", headers: { "durable-nats:key-alias": "new" } };
  const conflict = { status: 409, message: expect.stringMatching(/state_protection_conflict$/) };
  const actor = { name: "account", key: "a", invocationId: "job" };
  const submit = { ...actor, action: "submit", method: "run", input: sealed };
  const claim = { name: "account", action: "claim", method: "run", leaseMs: 30000 };
  const address = { name: "account", key: "a" };

  function requests(network: LocalNetwork) {
    return async (data: Record<string, unknown>, kind = "object.invoke") =>
      (await network.send<unknown, Record<string, unknown>>({
        kind, head: { corrId: "", version: "" }, data,
      })).data;
  }

  it("fences ordinary access from acceptance through protected state rotation", async ({ onTestFinished }) => {
    const network = new LocalNetwork();
    onTestFinished(() => network.close());
    const send = requests(network);
    const checkFence = async () => {
      await expect(send(address, "object.get")).rejects.toMatchObject(conflict);
      await expect(send({ ...address, action: "acquire", leaseMs: 1000 }, "object.turn"))
        .rejects.toMatchObject(conflict);
      await expect(send({ ...address, expectedVersion: 0, state: clear }, "object.commit"))
        .rejects.toMatchObject(conflict);
      await expect(send({ ...submit, input: clear, invocationId: "clear" })).rejects.toMatchObject(conflict);
    };
    await send(submit);
    await checkFence();
    const { turnToken } = await send(claim);
    const owner = { ...actor, turnToken, checkpointIndex: 0 };
    await expect(send({ ...owner, action: "checkpoint", state: clear, progress: sealed }))
      .rejects.toMatchObject(conflict);
    await send({ ...owner, action: "checkpoint", state: sealed, progress: sealed });
    const complete = { ...owner, action: "complete", checkpointIndex: 1, result: rotated };
    await expect(send({ ...complete, state: clear })).rejects.toMatchObject(conflict);
    await send({ ...complete, state: rotated });
    await checkFence();
    await expect(send({ ...submit, input: rotated, invocationId: "next" })).resolves.toMatchObject({ sequence: 2 });
    await expect(send(claim)).resolves.toMatchObject({ state: rotated });
  });

  it("reserves clear state for ordinary turns, waiters and commits while preserving retries", async ({ onTestFinished }) => {
    const network = new LocalNetwork();
    onTestFinished(() => network.close());
    const send = requests(network);
    await send(submit);
    await send({ ...actor, action: "cancel" });
    const attempt = { ...submit, invocationId: "new" };
    const { turnToken } = await send({ ...address, action: "acquire", leaseMs: 30000 }, "object.turn");
    await expect(send(attempt)).rejects.toMatchObject(conflict);
    await expect(send({ ...address, state: sealed, expectedVersion: 0, turnToken }, "object.turn.commit"))
      .rejects.toMatchObject(conflict);
    const waiter = { ...address, waiterId: "next", leaseMs: 30000 };
    await expect(send({ ...waiter, action: "enqueue" }, "object.turn")).resolves.toMatchObject({ position: 1 });
    await send({ ...address, action: "release", turnToken }, "object.turn");
    await expect(send(attempt)).rejects.toMatchObject(conflict);
    await send({ ...address, action: "withdraw", waiterId: "next" }, "object.turn");
    await expect(send({ ...address, expectedVersion: 0, state: sealed }, "object.commit"))
      .rejects.toMatchObject(conflict);
    await send({ ...address, expectedVersion: 0, state: clear }, "object.commit");
    await expect(send(attempt)).rejects.toMatchObject(conflict);
    await expect(send(submit)).resolves.toMatchObject({ status: "cancelled" });
    await expect(send({ ...attempt, input: clear })).resolves.toMatchObject({ sequence: 2 });
    await expect(send(claim)).resolves.toMatchObject({ state: clear });
  });

  it("validates all message recipients before changing the queue or checkpoint", async ({ onTestFinished }) => {
    const network = new LocalNetwork();
    onTestFinished(() => network.close());
    const send = requests(network);
    await send({ ...submit, input: clear });
    const { turnToken } = await send(claim);
    await send({ ...submit, key: "protected" });
    const message = { messageId: "one", targetName: "account", targetKey: "free", payload: clear };
    const blocked = { ...message, messageId: "two", targetKey: "protected" };
    await expect(send({ ...actor, action: "send", ...blocked })).rejects.toMatchObject(conflict);
    const checkpoint = { ...actor, turnToken, action: "checkpoint", checkpointIndex: 0, state: clear, progress: clear };
    for (const second of [blocked, { ...message, messageId: "two", payload: sealed }]) {
      await expect(send({ ...checkpoint, messages: [message, second] })).rejects.toMatchObject(conflict);
      await expect(send({ ...address, key: "free", action: "inspect" })).resolves.toMatchObject({ entries: [] });
      await expect(send(address, "object.get")).resolves.toEqual({ version: 0 });
    }
    await send({ ...checkpoint, messages: [message] });
    await send({ ...actor, action: "cancel", key: "protected" });
    await send({ ...actor, action: "cancel", key: "free", invocationId: "one" });
    await send({ ...submit, key: "free" });
    await send({ ...actor, action: "send", ...message });
    await expect(send({ ...actor, action: "send", ...message, messageId: "new" })).rejects.toMatchObject(conflict);
  });
});

describe("durable objects", () => {
  it("commits the shared cross-SDK command fingerprints", async () => {
    const vectors: Array<{
      name: string; key: string; method: string; input?: unknown; fingerprint: string;
    }> = JSON.parse(readFileSync(
      new URL("../../../conformance/object_fingerprints.json", import.meta.url), "utf8",
    ));
    expect(vectors.length).toBeGreaterThan(0);
    const network = new LocalNetwork();
    for (const [i, { name, key, method, input, fingerprint }] of vectors.entries()) {
      const definition = object({
        name,
        initialState: 0,
        handlers: { [method]: (ctx, _input: unknown) => ++ctx.state },
      });
      const commandId = `vector-${i}`;
      await new ObjectHandle(network, definition, key).call(method, input, { commandId });
      const { data } = await network.send<unknown, ObjectGetResponseData>({
        kind: "object.get",
        head: { corrId: "", version: VERSION },
        data: { name, key, commandId },
      });
      expect(data.receipt?.fingerprint).toBe(fingerprint);
    }
    await network.close();
  });

  it("isolates names and keys, reconstructing state on each read", async () => {
    const client = Client.local();
    const definition = account("a/b");
    const alice = client.object(definition, "c");
    const bob = client.object(definition, "d");
    expect(await alice.view("balance")).toBe(0);
    expect(await alice.call("deposit", 12)).toBe(12);
    expect(await alice.view("covers", 10)).toBe(true);
    expect(await client.object(account("a/b"), "c").view("entries")).toEqual([12]);
    expect(await bob.view("entries")).toEqual([]);
    expect(await client.object(account("a"), "b/c").view("balance")).toBe(0);
    expect(definition.initialState.entries).toEqual([]);
    await client.close();
  });

  it("never writes a view, initializes only on the first commit and isolates handler exceptions", async () => {
    const network = new LocalNetwork();
    const alice = new ObjectHandle(network, account(), "alice");
    const read = async () => (await network.send<unknown, ObjectGetResponseData>({
      kind: "object.get",
      head: { corrId: "", version: VERSION },
      data: { name: "account", key: "alice" },
    })).data;
    expect(await alice.view("balance")).toBe(0);
    expect(await read()).toEqual({ version: 0 });
    await alice.call("deposit", 8);
    await expect(alice.call("fail")).rejects.toThrow("rejected");
    const entries = await alice.view("entries");
    (entries as number[]).push(4);
    expect(await alice.view("entries")).toEqual([8]);
    expect(await read()).toEqual({ version: 1, state: defaultCodec.encode({ balance: 8, entries: [8] }) });
  });

  it("recomputes racing updates against fresh state without losing an increment", async () => {
    const network = new LocalNetwork();
    const first = new ObjectHandle(network, account(), "alice");
    const second = new ObjectHandle(network, account(), "alice");
    const results = await Promise.all([first.call("deposit", 1), second.call("deposit", 1)]);
    expect(results.sort()).toEqual([1, 2]);
    expect(await first.view("balance")).toBe(2);
  });

  it("recovers the original result after a lost reply and a later update without replaying the handler", async () => {
    const network = new LoseCommitReply();
    const definition = account();
    const run = vi.spyOn(definition.handlers, "deposit");
    const alice = new ObjectHandle(network, definition, "alice");
    const command = { commandId: "payer-1" };
    await expect(alice.call("deposit", 7, command)).rejects.toThrow("reply lost");
    expect(run).toHaveBeenCalledTimes(1);
    expect(await alice.call("deposit", 3)).toBe(10);
    expect(await alice.call("deposit", 7, command)).toBe(7);
    await expect(alice.call("deposit", 8, command)).rejects.toBeInstanceOf(ObjectCommandConflictError);
    await expect(alice.call("reset", undefined, command)).rejects.toBeInstanceOf(ObjectCommandConflictError);
    expect(run).toHaveBeenCalledTimes(2);
    expect(await alice.view("balance")).toBe(10);
  });

  it("returns a retained result for concurrent duplicates and handles void commands", async () => {
    const alice = Client.local().object(account(), "__proto__");
    const deposit = () => alice.call("deposit", 5, { commandId: "__proto__" });
    expect(await Promise.all([deposit(), deposit()])).toEqual([5, 5]);
    expect(await alice.view("entries")).toEqual([5]);
    const reset = () => alice.call("reset", undefined, { commandId: "constructor" });
    await reset();
    await alice.call("deposit", 3);
    expect(await reset()).toBeUndefined();
    expect(await alice.view("balance")).toBe(3);
  });

  it("uses a stable fingerprint for nested data regardless of insertion order", async () => {
    const counter = object({
      name: "counter",
      initialState: 0,
      handlers: {
        add(ctx, pair: { a: number; b: number }) {
          return ctx.state += pair.a + pair.b;
        },
      },
    });
    const handle = Client.local().object(counter, "one");
    const options = { commandId: "one" };
    expect(await handle.call("add", { a: 3, b: 5 }, options)).toBe(8);
    expect(await handle.call("add", { b: 5, a: 3 }, options)).toBe(8);
  });

  it("rejects noncanonical arguments before executing and never confuses concurrent commands", async () => {
    const definition = account();
    const run = vi.spyOn(definition.handlers, "deposit");
    const handle = Client.local().object(definition, "alice");
    const command = { commandId: "payment" };
    await expect(handle.call("deposit", Infinity, command)).rejects.toThrow("non-finite");
    expect(run).not.toHaveBeenCalled();
    const attempts = await Promise.allSettled([
      handle.call("deposit", 1, command),
      handle.call("deposit", 2, command),
    ]);
    expect(attempts.filter(r => r.status === "fulfilled")).toHaveLength(1);
    expect(attempts.find(r => r.status === "rejected")?.reason).toBeInstanceOf(ObjectCommandConflictError);
    expect(await handle.view("balance")).toBe(attempts.find(r => r.status === "fulfilled")?.value);
  });

  it("bounds conflicts and never retries an ambiguous transport failure", async () => {
    const network = new AlwaysStale();
    const definition = account();
    const run = vi.spyOn(definition.handlers, "deposit");
    const alice = new ObjectHandle(network, definition, "alice");
    await expect(alice.call("deposit", 1)).rejects.toBeInstanceOf(ObjectContentionError);
    expect(run).toHaveBeenCalledTimes(8);
    const lost = new ObjectHandle(new LoseCommitReply(), definition, "alice");
    await expect(lost.call("deposit", 2)).rejects.toBeInstanceOf(NetworkError);
    expect(run).toHaveBeenCalledTimes(9);
    expect(await lost.view("balance")).toBe(2);
  });

  it("refuses unsupported codecs, invalid names, unknown methods and asynchronous handlers", async () => {
    const network = new LocalNetwork();
    const definition = account();
    expect(() => new ObjectHandle(network, definition, "", defaultCodec)).toThrow("key");
    expect(() => account("a\0b")).toThrow("name");
    expect(() => new ObjectHandle(network, definition, "a", {
      protected: true,
      encode: vi.fn(),
      decode: vi.fn(),
    })).toThrow("protected");
    const alice = new ObjectHandle(network, definition, "a");
    await expect(alice.call("deposit", 1, { commandId: "" })).rejects.toThrow("commandId");
    await expect(alice.call("toString" as "reset")).rejects.toThrow("Unknown object method");
    const asyncMethod = async () => { throw new Error("must not execute"); };
    Object.assign(definition.handlers, { reset: asyncMethod });
    await expect(alice.call("reset")).rejects.toThrow("synchronous");
    Object.assign(definition.handlers, { reset: () => Promise.resolve(1) });
    await expect(alice.call("reset")).rejects.toThrow("synchronous");
    expect(await alice.view("balance")).toBe(0);
  });

  it("leaves the state and receipt unchanged after an oversized commit", async () => {
    const alice = Client.local({ payloadLimitBytes: 512 }).object(account(), "alice");
    await alice.call("deposit", 3);
    await expect(alice.call("deposit", 4, { commandId: "x".repeat(600) }))
      .rejects.toBeInstanceOf(PayloadTooLargeError);
    expect(await alice.view("balance")).toBe(3);
    expect(await alice.call("deposit", 1)).toBe(4);
  });

  it("rejects lossy JSON state and retained results before committing", async () => {
    const values = object({
      name: "values",
      initialState: { value: null as unknown },
      handlers: {
        replace(ctx, value: unknown) { ctx.state.value = value; },
        invalidResult(ctx) {
          ctx.state.value = "must not commit";
          return Number.NaN;
        },
      },
      views: { current(ctx) { return ctx.state.value; } },
    });
    const item = Client.local().object(values, "k");
    for (const value of [new Map(), Infinity, Number.NaN, { missing: undefined }]) {
      await expect(item.call("replace", value)).rejects.toThrow("round-trip");
    }
    await expect(item.call("replace", Number.MAX_SAFE_INTEGER + 1)).rejects.toThrow("unsafe integer");
    const command = { commandId: "retained" };
    await expect(item.call("invalidResult", undefined, command)).rejects.toThrow("round-trip");
    expect(await item.view("current")).toBeNull();
    await item.call("replace", "valid", command);
    expect(await item.view("current")).toBe("valid");
  });

  it("refuses invalid stored JSON before evaluating an update", async () => {
    const network = new LocalNetwork();
    const definition = account();
    const run = vi.spyOn(definition.handlers, "deposit");
    for (const [key, state] of [
      ["missing", {}],
      ["unsafe", defaultCodec.encode({ balance: Number.MAX_SAFE_INTEGER + 1, entries: [] })],
    ] as const) {
      await network.send({
        kind: "object.commit",
        head: { corrId: "", version: VERSION },
        data: { name: definition.name, key, expectedVersion: 0, state },
      });
      const accountHandle = new ObjectHandle(network, definition, key);
      await expect(accountHandle.call("deposit", 1)).rejects.toThrow();
    }
    expect(run).not.toHaveBeenCalled();
    await network.close();
  });

  it("uses the configured codec to reconstruct both the initial and committed state", async () => {
    const maps = object({
      name: "maps",
      initialState: new Map([["total", 2]]),
      handlers: {
        add(ctx, amount: number) { ctx.state.set("total", ctx.state.get("total")! + amount); },
      },
      views: { total(ctx) { return ctx.state.get("total"); } },
    });
    expect(() => Client.local().object(maps, "a")).toThrow("round-trip");
    const client = Client.local({
      codec: {
        encode(value) {
          if (!(value instanceof Map)) throw new TypeError("expected a map");
          return defaultCodec.encode([...value]);
        },
        decode(value) {
          return new Map(defaultCodec.decode(value) as [string, number][]);
        },
      },
    });
    const first = client.object(maps, "a");
    await first.call("add", 3);
    expect(await first.view("total")).toBe(5);
    expect(await client.object(maps, "b").view("total")).toBe(2);
  });

  it.each([
    ["object.get", { version: 0, state: {} }],
    ["object.get", { version: 1 }],
    ["object.get", { version: Number.MAX_SAFE_INTEGER + 1, state: {} }],
    ["object.get", { version: 1, state: { data: 42 } }],
    ["object.get", { version: 1, state: {}, receipt: { version: 2, fingerprint: "1".repeat(64) } }],
    ["object.commit", { version: 0, committed: true, duplicate: false }],
    ["object.commit", { version: 1, duplicate: false }],
    ["object.commit", { version: 1, committed: false, duplicate: true }],
    ["object.commit", { version: 1, committed: true, duplicate: true }],
  ] as const)("rejects an inconsistent %s reply", (kind, data) => {
    expect(() => assertSuccessReplyData(kind, 200, data, "nats")).toThrow(UnrecognizedReplyError);
  });
});
