import { afterEach, describe, expect, it } from "vitest";
import { Context, FunctionRegistry, replay } from "../src/index.ts";
import { ReadOnlyNetwork } from "../src/replay.ts";
import type { Network } from "../src/network.ts";
import type { RequestEnvelope, ResponseEnvelope } from "../src/wire.ts";
import { SpyNetwork, runToSettlement } from "./helpers/replayHarness.ts";

afterEach(() => {
  delete process.env["DURABLE_REPLAY_AMBIENT"];
});

function registryWith(fn: (ctx: Context) => Generator<never, unknown, unknown>): FunctionRegistry {
  const registry = new FunctionRegistry();
  registry.register("wf", fn as (...args: unknown[]) => unknown);
  return registry;
}

describe("replay provider calls", () => {
  it("rejects writes at the replay network boundary", async () => {
    const sent: string[] = [];
    const inner: Network = {
      send: <D, R>(env: RequestEnvelope<D>): Promise<ResponseEnvelope<R>> => {
        sent.push(env.kind);
        return Promise.resolve({ kind: env.kind, head: { corrId: "", status: 200, version: "" }, data: {} as R });
      },
      subscribe: () => Promise.resolve(() => undefined),
      publish: () => Promise.resolve(),
      close: () => Promise.resolve(),
    };
    const network = new ReadOnlyNetwork(inner);

    await network.send({ kind: "promise.get", head: { corrId: "", version: "" }, data: { id: "root" } });
    await expect(
      network.send({ kind: "promise.settle", head: { corrId: "", version: "" }, data: { id: "root" } }),
    ).rejects.toThrow("replay attempted a write: promise.settle");
    await expect(network.publish("subject", new Uint8Array())).rejects.toThrow("replay attempted a write");
    await expect(network.subscribe("subject", () => undefined)).rejects.toThrow("replay does not subscribe");

    expect(sent).toEqual(["promise.get"]);
  });

  it("counts every provider call during replay", async () => {
    const network = new SpyNetwork();
    const fn = function* (ctx: Context) {
      yield* ctx.step(async () => "charged");
      return "done";
    };
    await runToSettlement(network, registryWith(fn), "rep-provider", "wf");
    const before = network.kinds.length;

    const report = await replay({
      network,
      registry: registryWith(fn),
      rootId: "rep-provider",
    });

    const replayed = network.kinds.slice(before);
    expect(report.outcome.type).toBe("completed");
    expect(report.providerCalls).toBe(replayed.length);
    expect(report.providerCalls).toBeGreaterThan(0);
    expect(new Set(replayed)).toEqual(new Set(["promise.get"]));
  });

  it("leaves ambient process authority available to workflow code", async () => {
    process.env["DURABLE_REPLAY_AMBIENT"] = "first";
    const network = new SpyNetwork();
    const seen: string[] = [];
    const fn = function* (ctx: Context) {
      yield* ctx.step(async () => "charged");
      seen.push(process.env["DURABLE_REPLAY_AMBIENT"] ?? "");
      return "done";
    };
    await runToSettlement(network, registryWith(fn), "rep-ambient", "wf");

    process.env["DURABLE_REPLAY_AMBIENT"] = "second";
    const report = await replay({
      network,
      registry: registryWith(fn),
      rootId: "rep-ambient",
    });

    expect(report.outcome.type).toBe("completed");
    expect(seen).toEqual(["first", "second"]);
  });

  it("does not sandbox ambient provider calls", async () => {
    const network = new SpyNetwork();
    let ambientCalls = 0;
    const ambientProvider = () => {
      ambientCalls++;
      return "provider value";
    };
    const fn = function* (ctx: Context) {
      yield* ctx.step(async () => "charged");
      return ambientProvider();
    };
    await runToSettlement(network, registryWith(fn), "rep-ambient-provider", "wf");
    expect(ambientCalls).toBe(1);

    const report = await replay({
      network,
      registry: registryWith(fn),
      rootId: "rep-ambient-provider",
    });

    expect(report.outcome).toMatchObject({ type: "completed", value: "provider value" });
    expect(ambientCalls).toBe(2);
  });
});
