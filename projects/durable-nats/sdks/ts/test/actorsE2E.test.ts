import { randomUUID } from "node:crypto";
import { mkdtemp, readFile, readdir, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import { describe, expect, it, vi } from "vitest";
import {
  ActorClient, ActorConflictError, ActorWorker, Client, NatsNetwork, OBJECT_COORDINATION_CAPABILITY, OBJECT_INVOKE_CAPABILITY,
  ObjectTurnLostError, type ActorContext,
} from "../src/index.js";
import { withLiveEngine } from "./helpers/liveHarness.ts";

describe.skipIf(process.env["DURABLE_NATS_E2E"] !== "1")("durable actor recovery", () => {
  it("wakes parents on either transport and reports only retained metadata", async context => {
    await withLiveEngine(context, async ({ natsUrl, httpUrl }) => {
      const group = randomUUID();
      const network = await NatsNetwork.connect({ url: natsUrl }, group);
      const client = await Client.connect({ natsUrl, httpUrl, group });
      try {
        expect((await client.engineInfo({ retry: false })).capabilities).toContain(OBJECT_COORDINATION_CAPABILITY);
        for (const key of ["connect", "nats"]) {
          const actor = client.actor("assistant", key);
          const native = new ActorClient(network, "assistant", key);
          expect((await actor.inspect()).entries).toEqual([]);
          await native.submit("chat", "sensitive", { invocationId: "first", maxAttempts: 1 });
          await actor.submit("chat", null, { invocationId: "second" });
          const child = { name: "payment", key, invocationId: "refund" };
          const parent = (key === "connect"
            ? client.actorWorker("assistant", 0)
            : new ActorWorker(network, "assistant", 0)).register("chat", async ctx => {
            if (ctx.invocationId === "second") return "next";
            const call = await ctx.callActor({
              targetName: child.name, targetKey: key, childInvocationId: child.invocationId, method: "pay", input: 7,
            });
            if (!ctx.checkpointIndex) {
              await ctx.checkpoint("private progress");
              await ctx.steer("receipt requested");
            }
            const settled = await ctx.waitForChild(call);
            return [settled.status, settled.result, ctx.steering];
          });
          expect(await parent.runOnce()).toMatchObject({ status: "suspended", child });
          expect(await parent.runOnce()).toBeUndefined();
          const inspected = await actor.inspect({ limit: 1 });
          expect(inspected).toEqual(await native.inspect({ limit: 1 }));
          expect(inspected).toEqual({
            name: "assistant", key, nextSequence: 1,
            entries: [{
              invocationId: "first", sequence: 1, method: "chat", status: "suspended", child,
              attempt: 1, maxAttempts: 1, checkpointIndex: 1, pendingInstructions: 0, leaseExpirations: 0,
            }],
          });
          expect((await actor.inspect({ afterSequence: 1 })).entries).toMatchObject([{ sequence: 2, status: "queued" }]);
          const payment = (key === "connect"
            ? new ActorWorker(network, "payment", 0)
            : client.actorWorker("payment", 0)).register("pay", (_ctx, amount) => amount);
          expect(await payment.runOnce()).toMatchObject({ status: "succeeded" });
          expect(await parent.runOnce()).toMatchObject({ attempt: 1, result: ["succeeded", 7, "receipt requested"] });
          expect(await parent.runOnce()).toMatchObject({ result: "next" });
          expect(await payment.runOnce()).toBeUndefined();
        }
      } finally {
        await client.close();
        await network.close();
      }
    });
  }, 120_000);

  it("redelivers live steering across a lost NATS lease and confirms only committed reads over Connect", async context => {
    await withLiveEngine(context, async ({ natsUrl, httpUrl }) => {
      const group = randomUUID();
      const network = await NatsNetwork.connect({ url: natsUrl }, group);
      const client = await Client.connect({ natsUrl, httpUrl, group });
      const stop = new AbortController();
      try {
        const actor = client.actor("assistant", "alice");
        const native = new ActorClient(network, "assistant", "alice");
        await actor.submit("chat", null, { invocationId: "first", maxAttempts: 2 });
        await native.submit("chat", null, { invocationId: "second" });
        const reads: unknown[] = [];
        const first = new ActorWorker(network, "assistant", 0, { leaseMs: 1000 }).register("chat", async ctx => {
          await actor.steer("first", "short", { instructionId: "one" });
          await ctx.steer("private", { instructionId: "two" });
          reads.push(await ctx.readSteering());
          stop.abort();
          return "discard";
        });
        await expect(first.runOnce(stop.signal)).rejects.toMatchObject({ name: "AbortError" });
        await vi.waitFor(async () => expect((await actor.inspect()).entries).toMatchObject([
          { status: "queued", attempt: 1, leaseExpirations: 1, pendingInstructions: 2 },
          { status: "queued", attempt: 0, pendingInstructions: 0 },
        ]), { timeout: 5000 });
        const recovery = client.actorWorker("assistant", 0).register("chat", async ctx => {
          if (ctx.invocationId === "second") return "next";
          if (!ctx.checkpointIndex) {
            await native.steer("first", "short", { instructionId: "one" });
            reads.push(await ctx.readSteering());
            await ctx.steer("urgent", { instructionId: "three" });
            await ctx.checkpoint("saved");
            reads.push(await ctx.readSteering());
            await native.steer("first", "correct", { instructionId: "four" });
            return "discard";
          }
          reads.push(await ctx.readSteering());
          await ctx.checkpoint("committed");
          reads.push(await ctx.readSteering());
          return ctx.progress;
        });
        expect(await recovery.runOnce()).toMatchObject({ status: "queued", attempt: 2, checkpointIndex: 1 });
        expect((await native.inspect()).entries[0]).toMatchObject({ pendingInstructions: 2 });
        expect(await recovery.runOnce()).toMatchObject({ result: "committed", attempt: 2 });
        const firstPair = [
          { sequence: 1, instructionId: "one", instruction: "short" },
          { sequence: 2, instructionId: "two", instruction: "private" },
        ];
        const third = { sequence: 3, instructionId: "three", instruction: "urgent" };
        expect(reads).toEqual([firstPair, firstPair, [third], [third, {
          sequence: 4, instructionId: "four", instruction: "correct",
        }], []]);
        expect((await actor.inspect()).entries[0]).toMatchObject({ pendingInstructions: 0 });
        expect(await recovery.runOnce()).toMatchObject({ result: "next" });
      } finally {
        stop.abort();
        await client.close();
        await network.close();
      }
    });
  }, 120_000);

  it("resumes only the current wait on the same attempt over Connect and NATS", async context => {
    await withLiveEngine(context, async ({ natsUrl, httpUrl }) => {
      const group = randomUUID();
      const network = await NatsNetwork.connect({ url: natsUrl }, group);
      const client = await Client.connect({ natsUrl, httpUrl, group });
      try {
        const native = new ActorClient(network, "orders", "a");
        const actor = client.actor("orders", "a");
        await actor.submit("review", null, { invocationId: "one", maxAttempts: 1 });
        const worker = client.actorWorker("orders", 0).register("review", async ctx => {
          if (ctx.progress === undefined) {
            await ctx.checkpoint("submitted");
            await ctx.suspend("approval");
          }
          if (ctx.progress === "submitted") {
            await ctx.checkpoint(ctx.resumeValue);
            await ctx.suspend("release");
          }
          return [ctx.progress, ctx.resumeValue];
        });
        expect(await worker.runOnce()).toMatchObject({ status: "suspended", waitId: "approval" });
        const nativeConflict = { response: { head: { status: 409 }, data: { code: "not_suspended" } } };
        await expect(native.resume("one", { waitId: "release" })).rejects.toMatchObject(nativeConflict);
        await actor.resume("one", { waitId: "approval", value: "approved" });
        expect(await worker.runOnce()).toMatchObject({ status: "suspended", waitId: "release" });
        await expect(actor.resume("one", { waitId: "approval" })).rejects.toMatchObject({
          response: { head: { status: 409 }, data: expect.stringContaining("not_suspended") },
        });
        await native.resume("one", { waitId: "release", value: false });
        await expect(native.resume("one", { waitId: "release" })).rejects.toMatchObject(nativeConflict);
        expect(await worker.runOnce()).toMatchObject({
          status: "succeeded", result: ["approved", false], attempt: 1,
        });
      } finally {
        await client.close();
        await network.close();
      }
    });
  }, 120_000);

  it("reconciles an external write made after checkpoint three across worker loss", async context => {
    await withLiveEngine(context, async ({ natsUrl, httpUrl }) => {
      const group = randomUUID();
      const caller = await Client.connect({ natsUrl, httpUrl, group });
      try {
        expect((await caller.engineInfo({ retry: false })).capabilities).toContain(OBJECT_INVOKE_CAPABILITY);
        const actor = caller.actor("orders", "a");
        await actor.submit("charge", { amount: 3 }, { invocationId: "first" });
        await actor.submit("charge", { amount: 4 }, { invocationId: "second" });
      } finally {
        await caller.close();
      }
      const ledger = await mkdtemp(join(tmpdir(), "actor-effects-"));
      const network = await NatsNetwork.connect({ url: natsUrl }, group);
      const replacement = await Client.connect({ natsUrl, httpUrl, group });
      const stop = new AbortController();
      try {
        const actor = new ActorClient(network, "orders", "a");
        await expect(actor.submit("charge", { amount: 9 }, { invocationId: "first" })).rejects.toThrow(ActorConflictError);
        await expect(replacement.actor("orders", "a").submit("charge", { amount: 9 }, { invocationId: "first" }))
          .rejects.toThrow(ActorConflictError);
        const attempts: number[][] = [];
        // Each file is an independently stored provider receipt, indexed by logical operation.
        async function charge(ctx: ActorContext<number>, { amount }: { amount: number }) {
          const from = Number(ctx.progress ?? 0) + 1;
          attempts.push([ctx.attempt, from]);
          for (let step = from; step <= 4; step++) {
            const id = join(ledger, ctx.invocationId + "-" + step);
            const prior = await readFile(id, "utf8").catch(error => {
              if (error.code !== "ENOENT") throw error;
              return undefined;
            });
            if (prior === undefined) await writeFile(id, String(ctx.attempt), { flag: "wx" });
            if (step === 4 && ctx.attempt === 1 && ctx.invocationId === "first") {
              await delay(30_000, undefined, { signal: ctx.signal });
            }
            if (step === 1) ctx.state += amount;
            await ctx.checkpoint(step);
          }
          return ctx.state;
        }
        const first = new ActorWorker(network, "orders", 0, { leaseMs: 1000 }).register("charge", charge);
        const worker = replacement.actorWorker("orders", 0).register("charge", charge);
        const stopped = first.runOnce(stop.signal).catch(error => error);
        await vi.waitFor(async () => expect(await readdir(ledger)).toHaveLength(4), { timeout: 10_000 });
        await delay(1250);
        expect(await worker.runOnce()).toBeUndefined();
        expect(await actor.get("first")).toMatchObject({ checkpointIndex: 3, progress: 3, status: "running" });
        stop.abort();
        expect(await stopped).toMatchObject({ name: "AbortError" });
        await vi.waitFor(async () => expect((await actor.get("first")).status).toBe("queued"), { timeout: 5000 });
        expect(await worker.runOnce()).toMatchObject({ result: 3, attempt: 2, checkpointIndex: 4 });
        expect(await first.runOnce()).toMatchObject({ result: 7, invocationId: "second" });
        expect(attempts).toEqual([[1, 1], [2, 4], [1, 1]]);
        expect(await readFile(join(ledger, "first-4"), "utf8")).toBe("1");
        expect(await readdir(ledger)).toHaveLength(8);
        expect(await actor.submit("charge", { amount: 3 }, { invocationId: "first" })).toMatchObject({ result: 3 });
        await actor.submit("cancel", null, { invocationId: "cancelled" });
        worker.register("cancel", async ctx => {
          await actor.cancel(ctx.invocationId);
          return null;
        });
        await expect(worker.runOnce()).rejects.toThrow(ObjectTurnLostError);
      } finally {
        stop.abort();
        await replacement.close();
        await network.close();
        await rm(ledger, { recursive: true, force: true });
      }
    });
  }, 120_000);

  it("delivers a checkpoint message once across NATS and Connect", async context => {
    await withLiveEngine(context, async ({ natsUrl, httpUrl }) => {
      const group = randomUUID();
      const network = await NatsNetwork.connect({ url: natsUrl }, group);
      const source = new ActorClient(network, "sender", "one");
      const replacement = await Client.connect({ natsUrl, httpUrl, group });
      try {
        await source.submit("produce", null, { invocationId: "source-1" });
        const producer = new ActorWorker(network, "sender", 0).register("produce", async ctx => {
          await ctx.checkpoint("sent", {
            messages: [{
              messageId: "message-1", targetName: "receiver", targetKey: "alice",
              payload: { amount: 7 },
            }],
          });
          return null;
        });
        await expect(producer.runOnce()).resolves.toMatchObject({ status: "succeeded" });

        const worker = replacement.actorWorker("receiver", 0).register("message", async (ctx, payload: any) => {
          expect(payload).toEqual({ amount: 7 });
          ctx.state += payload.amount;
          return ctx.state;
        });
        await expect(worker.runOnce()).resolves.toMatchObject({
          invocationId: "message-1", result: 7,
        });
        await expect(worker.runOnce()).resolves.toBeUndefined();

        const duplicate = await source.send("source-1", {
          messageId: "message-1", targetName: "receiver", targetKey: "alice",
          payload: { amount: 7 },
        });
        expect(duplicate.invocationId).toBe("source-1");
        await expect(worker.runOnce()).resolves.toBeUndefined();
      } finally {
        await replacement.close();
        await network.close();
      }
    });
  }, 120_000);
});
