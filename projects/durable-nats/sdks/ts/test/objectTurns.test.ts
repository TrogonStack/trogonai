import { setTimeout as delay } from "node:timers/promises";
import { describe, expect, it, vi } from "vitest";
import {
  Client, LocalClock, LocalNetwork, NetworkError, ObjectCommandConflictError, ObjectHandle,
  ObjectTurnBusyError, ObjectTurnLostError, ObjectTurnTimeoutError, object,
  type ObjectTurnResponseData, type RequestEnvelope, type ResponseEnvelope,
} from "../src/index.js";

function gate() {
  let open!: () => void;
  const ready = new Promise<void>((resolve) => { open = resolve; });
  return { ready, open };
}

function account(block = async (_signal: AbortSignal) => {}) {
  return object({
    name: "account",
    initialState: { balance: 0 },
    handlers: { deposit(ctx, n: number) { return ctx.state.balance += n; } },
    exclusiveHandlers: {
      async delayed(ctx, n: number) {
        ctx.state.balance += n;
        await block(ctx.signal);
        return ctx.state.balance;
      },
    },
    views: { balance(ctx) { return ctx.state.balance; } },
  });
}

function rawTurn(network: LocalNetwork, data: Record<string, unknown>) {
  return network.send<unknown, ObjectTurnResponseData>({
    kind: "object.turn", head: { corrId: "", version: "" },
    data: { name: "account", key: "alice", ...data },
  }).then(reply => reply.data);
}

describe("exclusive object turns", () => {
  it("admits the live head even when later callers poll first", async () => {
    const clock = new LocalClock(100);
    const network = new LocalNetwork({ clock });
    const queue = (waiterId: string, action = "enqueue") =>
      rawTurn(network, { action, waiterId, leaseMs: 1000 });
    const owner = await queue("owner");
    expect(await queue("owner", "poll")).toEqual(owner);
    expect(await queue("a")).toEqual({ granted: false, position: 1 });
    expect(await queue("b")).toEqual({ granted: false, position: 2 });
    expect(await queue("a")).toEqual({ granted: false, position: 1 });
    await clock.advanceBy(2500);
    expect(await queue("b", "poll")).toEqual({ granted: false, position: 2 });
    expect(await rawTurn(network, { action: "acquire", leaseMs: 1000 })).toEqual({ granted: false });
    const handle = new ObjectHandle(network, account(), "alice");
    await expect(handle.call("deposit", 1)).rejects.toBeInstanceOf(ObjectTurnBusyError);
    await clock.advanceBy(2500);
    expect(await queue("a", "poll")).toEqual({ granted: false });
    const next = await queue("b", "poll");
    expect(next).toEqual({ granted: true, turnToken: "2" });
    expect(await rawTurn(network, { action: "withdraw", waiterId: "b" })).toEqual({ granted: false });
    expect(await queue("b")).toEqual(next);
    for (const waiterId of ["", "a\0b", "a".repeat(129)]) {
      await expect(queue(waiterId)).rejects.toMatchObject({ status: 400 });
    }
    await network.close();
  });

  it("withdraws cancelled and timed out callers without disturbing FIFO", async () => {
    const network = new LocalNetwork();
    const owner = await rawTurn(network, { action: "acquire", leaseMs: 30000 });
    const handle = new ObjectHandle(network, account(), "alice");
    const abort = new AbortController();
    const cancelled = handle.callExclusive("deposit", 99, { signal: abort.signal });
    const first = handle.callExclusive("deposit", 1);
    const second = handle.callExclusive("deposit", 2);
    const third = handle.callExclusive("deposit", 3);
    await expect(handle.callExclusive("deposit", 99, { waitTimeoutMs: 0 }))
      .rejects.toBeInstanceOf(ObjectTurnTimeoutError);
    abort.abort();
    await expect(cancelled).rejects.toMatchObject({ name: "AbortError" });
    expect(await rawTurn(network, { action: "enqueue", waiterId: "probe", leaseMs: 1000 }))
      .toEqual({ granted: false, position: 4 });
    await rawTurn(network, { action: "withdraw", waiterId: "probe" });
    await rawTurn(network, { action: "release", turnToken: owner.turnToken });
    expect(await Promise.all([first, second, third])).toEqual([1, 3, 6]);
    await network.close();
  });

  it("does not requeue or invoke a callback after losing its registration", async () => {
    const clock = new LocalClock(0);
    const network = new LocalNetwork({ clock });
    await rawTurn(network, { action: "acquire", leaseMs: 1000 });
    const handler = vi.fn(async () => {});
    const handle = new ObjectHandle(network, account(handler), "alice");
    const queued = handle.callExclusive("delayed", 1);
    await expect(handle.callExclusive("deposit", 1, { waitTimeoutMs: 0 }))
      .rejects.toBeInstanceOf(ObjectTurnTimeoutError);
    await clock.advanceBy(5000);
    await expect(queued).rejects.toBeInstanceOf(ObjectTurnLostError);
    expect(handler).not.toHaveBeenCalled();
    expect(await handle.callExclusive("deposit", 5, { waitTimeoutMs: 0 })).toBe(5);
    await network.close();
  });

  it("waits before entering the same key, with independent keys and committed views", async () => {
    const network = new LocalNetwork();
    const entered = gate();
    const finish = gate();
    const first = new ObjectHandle(network, account(async () => {
      entered.open();
      await finish.ready;
    }), "alice");
    const second = account();
    const handler = vi.spyOn(second.exclusiveHandlers!, "delayed");
    const waiter = new ObjectHandle(network, second, "alice");
    const running = first.callExclusive("delayed", 10);
    await entered.ready;
    const queued = waiter.callExclusive("delayed", 5);
    await expect(waiter.callExclusive("deposit", 7, { waitTimeoutMs: 0 })).rejects.toBeInstanceOf(ObjectTurnTimeoutError);
    await expect(waiter.call("deposit", 7)).rejects.toBeInstanceOf(ObjectTurnBusyError);
    expect(await waiter.view("balance")).toBe(0);
    expect(await new ObjectHandle(network, second, "bob").callExclusive("deposit", 1)).toBe(1);
    expect(handler).not.toHaveBeenCalled();
    finish.open();
    expect(await Promise.all([running, queued])).toEqual([10, 15]);
    expect(handler).toHaveBeenCalledTimes(1);
    await network.close();
  });

  it("releases on a rejected or cancelled handler and never commits its draft", async () => {
    const client = Client.local();
    const failed = client.object(account(async () => { throw new Error("rejected"); }), "alice");
    await expect(failed.callExclusive("delayed", 5)).rejects.toThrow("rejected");
    const abort = new AbortController();
    const entered = gate();
    const handle = client.object(account(async signal => {
      entered.open();
      await delay(10_000, undefined, { signal });
    }), "alice");
    const task = handle.callExclusive("delayed", 1, { signal: abort.signal });
    await entered.ready;
    abort.abort();
    await expect(task).rejects.toMatchObject({ name: "AbortError" });
    expect(await failed.callExclusive("deposit", 2, { waitTimeoutMs: 0 })).toBe(2);
    await client.close();
  });

  it("fences an expired owner without replaying its callback or releasing the successor", async () => {
    const clock = new LocalClock(100);
    const network = new LocalNetwork({ clock });
    const entered = gate();
    const finish = gate();
    const run = vi.fn(async () => { entered.open(); await finish.ready; });
    const first = new ObjectHandle(network, account(run), "alice");
    const stale = first.callExclusive("delayed", 1, { leaseMs: 1000 });
    await entered.ready;
    await clock.advanceBy(1000);
    const next = gate();
    const unblock = gate();
    const replacement = new ObjectHandle(network, account(async () => {
      next.open();
      await unblock.ready;
    }), "alice");
    const live = replacement.callExclusive("delayed", 5, { waitTimeoutMs: 0 });
    await next.ready;
    finish.open();
    await expect(stale).rejects.toBeInstanceOf(ObjectTurnLostError);
    expect(run).toHaveBeenCalledTimes(1);
    await expect(first.call("deposit", 9)).rejects.toBeInstanceOf(ObjectTurnBusyError);
    unblock.open();
    expect(await live).toBe(5);
    await network.close();
  });

  it("renews long turns and shares command receipts with optimistic calls", async () => {
    const client = Client.local();
    const entered = gate();
    const finish = gate();
    const handle = client.object(account(async () => {
      entered.open();
      await finish.ready;
    }), "alice");
    const pending = handle.callExclusive("delayed", 4, { leaseMs: 1000 });
    await entered.ready;
    await delay(1250);
    await expect(handle.callExclusive("deposit", 1, { waitTimeoutMs: 0 })).rejects.toBeInstanceOf(ObjectTurnTimeoutError);
    finish.open();
    expect(await pending).toBe(4);
    const command = { commandId: "one" };
    expect(await handle.callExclusive("deposit", 2, command)).toBe(6);
    expect(await handle.call("deposit", 3, { commandId: "two" })).toBe(9);
    expect(await handle.call("deposit", 2, command)).toBe(6);
    expect(await handle.callExclusive("deposit", 3, { commandId: "two" })).toBe(9);
    await expect(handle.callExclusive("deposit", 3, command)).rejects.toBeInstanceOf(ObjectCommandConflictError);
    expect(await handle.callExclusive("deposit", 1, { waitTimeoutMs: 0 })).toBe(10);
    await client.close();
  });

  it("signals a denied renewal and discards the uncommitted state", async () => {
    class NoRenewal extends LocalNetwork {
      override async send<D, R>(env: RequestEnvelope<D>): Promise<ResponseEnvelope<R>> {
        if (env.kind === "object.turn" && (env.data as { action: string }).action === "renew") {
          return { kind: env.kind, head: { ...env.head, status: 200 }, data: { granted: false } as R };
        }
        return super.send<D, R>(env);
      }
    }
    const network = new NoRenewal();
    const handle = new ObjectHandle(network, account(async (signal) => {
      await new Promise<void>(resolve => signal.addEventListener("abort", () => resolve(), { once: true }));
    }), "alice");
    await expect(handle.callExclusive("delayed", 7, { leaseMs: 1000 })).rejects.toBeInstanceOf(ObjectTurnLostError);
    expect(await handle.callExclusive("deposit", 5, { waitTimeoutMs: 0 })).toBe(5);
    await network.close();
  });

  it("recovers a lost commit response by command ID", async () => {
    class DropResponse extends LocalNetwork {
      override async send<D, R>(env: RequestEnvelope<D>): Promise<ResponseEnvelope<R>> {
        const reply = await super.send<D, R>(env);
        if (env.kind === "object.turn.commit") throw new NetworkError("lost");
        return reply;
      }
    }
    const network = new DropResponse();
    const run = vi.fn(async () => {});
    const handle = new ObjectHandle(network, account(run), "alice");
    const opts = { commandId: "deposit-1" };
    await expect(handle.callExclusive("delayed", 10, opts)).rejects.toBeInstanceOf(NetworkError);
    expect(await handle.callExclusive("delayed", 10, opts)).toBe(10);
    expect(run).toHaveBeenCalledTimes(1);
    await network.close();
  });
});
