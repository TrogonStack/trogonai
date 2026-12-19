import { object, type Client } from "../src/index.js";

const account = object({
  name: "account",
  initialState: { balance: 0, history: [] as number[] },
  handlers: {
    deposit(ctx, amount: number) {
      ctx.state.history.push(amount);
      return ctx.state.balance += amount;
    },
    reset(ctx) {
      ctx.state.balance = 0;
    },
  },
  views: {
    balance(ctx) {
      // @ts-expect-error view contexts expose read-only state
      ctx.state.balance++;
      // @ts-expect-error read-only state includes nested arrays
      ctx.state.history.push(1);
      return ctx.state.balance;
    },
    covers(ctx, amount: number) {
      return ctx.state.balance >= amount;
    },
  },
});

export async function objectChecks(client: Client): Promise<void> {
  const alice = client.object(account, "alice");
  const balance: number = await alice.call("deposit", 20, { commandId: "payment" });
  const covers: boolean = await alice.view("covers", 100);
  const amount: number = await alice.view("balance");
  await alice.call("reset");
  await alice.call("reset", undefined, { commandId: "clear" });
  // @ts-expect-error handlers require their declared input
  await alice.call("deposit");
  // @ts-expect-error input type must match the handler
  await alice.call("deposit", "20");
  // @ts-expect-error a view cannot commit
  await alice.call("balance");
  // @ts-expect-error a handler cannot be invoked as a view
  await alice.view("deposit", 30);
  // @ts-expect-error result type must match the handler
  const wrongResult: string = await alice.call("deposit", 1);
  // @ts-expect-error result type must match the view
  const wrongView: string = await alice.view("balance");
  const commands = object({ name: "commands", initialState: 0, handlers: { reset(ctx) { ctx.state = 0; } } });
  // @ts-expect-error an object without views has no callable view name
  await client.object(commands, "a").view("anything");
  void [balance, covers, amount, wrongResult, wrongView];
}

object({
  name: "invalid",
  initialState: 0,
  handlers: {
    // @ts-expect-error async handlers cannot run during an optimistic update
    async increment() { return 1; },
  },
});

const serialized = object({
  name: "serial",
  initialState: 0,
  handlers: { increment(ctx, n: number) { return ctx.state += n; } },
  exclusiveHandlers: {
    async add(ctx, n: number) {
      ctx.signal.throwIfAborted();
      return ctx.state += n;
    },
  },
});

export async function exclusiveChecks(client: Client): Promise<void> {
  const handle = client.object(serialized, "one");
  const total: number = await handle.callExclusive("add", 5, { commandId: "first", leaseMs: 1000 });
  await handle.callExclusive("increment", total);
  // @ts-expect-error exclusive-only handlers cannot run optimistically
  await handle.call("add", 5);
  // @ts-expect-error input retains its declared type
  await handle.callExclusive("add", "5");
  // @ts-expect-error only declared handlers are supported
  await handle.callExclusive("unknown", 1);
}
