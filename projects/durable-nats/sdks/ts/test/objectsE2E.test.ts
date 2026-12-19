import { randomUUID } from "node:crypto";
import { describe, expect, it, vi } from "vitest";
import {
  Client, NatsNetwork, OBJECT_STATE_CAPABILITY, ObjectCommandConflictError,
  OBJECT_TURN_CAPABILITY, OBJECT_TURN_FIFO_CAPABILITY, ObjectHandle, ObjectTurnBusyError, ObjectTurnTimeoutError, Worker, object,
} from "../src/index.js";
import { withLiveEngine } from "./helpers/liveHarness.ts";

const account = object({
  name: "account",
  initialState: { balance: 0 },
  handlers: {
    deposit(ctx, amount: number) {
      ctx.state.balance += amount;
      return ctx.state.balance;
    },
  },
  views: {
    balance(ctx) { return ctx.state.balance; },
  },
});

describe.skipIf(process.env["DURABLE_NATS_E2E"] !== "1")("durable objects", () => {
  it("shares one committed state across Connect and NATS even when writers race", async (context) => {
    await withLiveEngine(context, async ({ natsUrl, httpUrl }) => {
      const origin = randomUUID();
      const client = await Client.connect({ natsUrl, httpUrl, origin, group: "accounts" });
      const network = await NatsNetwork.connect({ url: natsUrl }, origin);
      try {
        const info = await client.engineInfo({ retry: false });
        expect(info.capabilities).toContain(OBJECT_STATE_CAPABILITY);
        const http = client.object(account, "alice");
        const nats = new ObjectHandle(network, account, "alice");
        expect(await http.view("balance")).toBe(0);
        const command = { commandId: "payment-1" };
        const duplicate = await Promise.all([
          http.call("deposit", 10, command),
          nats.call("deposit", 10, command),
        ]);
        expect(duplicate).toEqual([10, 10]);
        const concurrent = await Promise.all([
          http.call("deposit", 5),
          nats.call("deposit", 5),
        ]);
        expect(concurrent.sort((a, b) => a - b)).toEqual([15, 20]);
        expect(await nats.call("deposit", 10, command)).toBe(10);
        await expect(http.call("deposit", 11, command)).rejects.toThrow(ObjectCommandConflictError);
        expect(await http.view("balance")).toBe(20);
        expect(await nats.view("balance")).toBe(20);
        expect(await client.object(account, "bob").view("balance")).toBe(0);
      } finally {
        await network.close();
        await client.close();
      }
    });
  }, 120_000);

  it("excludes competing callers across transports through renewal and publishes only on commit", async (context) => {
    await withLiveEngine(context, async ({ natsUrl, httpUrl }) => {
      const origin = randomUUID();
      const client = await Client.connect({ natsUrl, httpUrl, group: origin });
      const network = await NatsNetwork.connect({ url: natsUrl }, origin);
      let enter!: () => void;
      let release!: () => void;
      const entered = new Promise<void>(resolve => { enter = resolve; });
      const hold = new Promise<void>(resolve => { release = resolve; });
      const definition = object({
        ...account,
        exclusiveHandlers: {
          async held(ctx) {
            ctx.state.balance = 10;
            enter();
            await hold;
            return ctx.state.balance;
          },
        },
      });
      try {
        const { capabilities } = await client.engineInfo({ retry: false });
        expect(capabilities).toContain(OBJECT_TURN_CAPABILITY);
        expect(capabilities).toContain(OBJECT_TURN_FIFO_CAPABILITY);
        const owner = client.object(definition, "alice");
        const waiter = new ObjectHandle(network, account, "alice");
        const callback = vi.spyOn(account.handlers, "deposit");
        const first = owner.callExclusive("held", undefined, { leaseMs: 1000 });
        await Promise.race([entered, first]);
        const second = waiter.callExclusive("deposit", 5);
        // Confirm the NATS caller has registered before starting a Connect caller.
        const probe = async (action: "enqueue" | "withdraw") => network.send<unknown, { position?: number }>({
          kind: "object.turn", head: { corrId: "", version: "" },
          data: { name: "account", key: "alice", action, waiterId: "probe",
            ...(action === "enqueue" && { leaseMs: 1000 }) },
        });
        await vi.waitFor(async () => {
          try {
            expect((await probe("enqueue")).data.position).toBe(2);
          } finally {
            await probe("withdraw");
          }
        });
        const third = owner.callExclusive("deposit", 2);
        await new Promise(resolve => setTimeout(resolve, 1250));
        expect(callback).not.toHaveBeenCalled();
        expect(await waiter.view("balance")).toBe(0);
        await expect(waiter.callExclusive("deposit", 4, { waitTimeoutMs: 0 })).rejects.toBeInstanceOf(ObjectTurnTimeoutError);
        await expect(owner.call("deposit", 4)).rejects.toBeInstanceOf(ObjectTurnBusyError);
        await expect(waiter.call("deposit", 4)).rejects.toBeInstanceOf(ObjectTurnBusyError);
        expect(await client.object(account, "bob").callExclusive("deposit", 3)).toBe(3);
        callback.mockClear();
        release();
        expect(await Promise.all([first, second, third])).toEqual([10, 15, 17]);
        expect(callback.mock.calls.map(([, amount]) => amount)).toEqual([5, 2]);
        expect(await owner.view("balance")).toBe(17);
      } finally {
        release();
        vi.restoreAllMocks();
        await network.close();
        await client.close();
      }
    });
  }, 120_000);

  it("retains the account across independent workflow runs and replacement workers", async (context) => {
    await withLiveEngine(context, async ({ natsUrl, httpUrl }) => {
      const origin = randomUUID();
      const group = "deposits";
      async function deposit(runId: string, commandId: string) {
        const client = await Client.connect({ natsUrl, httpUrl, group, origin });
        const worker = await Worker.connect({ url: natsUrl, group, origin, pid: runId });
        try {
          worker.register("deposit", async () =>
            client.object(account, "alice").call("deposit", 10, { commandId }));
          await worker.start();
          const handle = await client.workflows.start(runId, "deposit", []);
          return await handle.result({ timeoutMs: 30_000 });
        } finally {
          await worker.stop();
          await client.close();
        }
      }
      expect(await deposit("run-1", "payment-1")).toBe(10);
      expect(await deposit("run-2", "payment-2")).toBe(20);
      expect(await deposit("run-3", "payment-1")).toBe(10);
      const reader = await Client.connect({ natsUrl, httpUrl, group, origin });
      try {
        expect(await reader.object(account, "alice").view("balance")).toBe(20);
      } finally {
        await reader.close();
      }
    });
  }, 120_000);

  it("recovers state and receipts after the JetStream broker restarts", async (context) => {
    await withLiveEngine(context, async (engine) => {
      if (engine.profile !== "disposable") {
        context.skip("existing broker profile cannot restart a broker it does not own");
      }
      const options = {
        natsUrl: engine.natsUrl,
        httpUrl: engine.httpUrl,
        origin: randomUUID(),
        group: "accounts",
      };
      const first = await Client.connect(options);
      const payment = { commandId: "payment-1" };
      try {
        const alice = first.object(account, "alice");
        expect(await alice.call("deposit", 10, payment)).toBe(10);
        expect(await alice.call("deposit", 5)).toBe(15);
      } finally {
        await first.close();
      }
      await engine.restartBroker();
      const second = await Client.connect(options);
      try {
        const alice = second.object(account, "alice");
        await vi.waitFor(async () => {
          expect(await alice.view("balance")).toBe(15);
        }, { timeout: 20_000 });
        expect(await alice.call("deposit", 10, payment)).toBe(10);
        expect(await alice.call("deposit", 5)).toBe(20);
      } finally {
        await second.close();
      }
    });
  }, 120_000);
});
