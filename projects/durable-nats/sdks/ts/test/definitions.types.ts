import type { Client, Context } from "../src/index.js";
import { defineWorkflow, type WorkflowOutputOf } from "../src/index.js";

const child = defineWorkflow({
  name: "types.child",
  handler: async (_ctx, input: { orderId: string }) => ({
    receipt: `receipt:${input.orderId}`,
  }),
});

const parent = defineWorkflow({
  name: "types.parent",
  handler: function* (ctx, input: { orderId: string }) {
    const childResult = yield* ctx.rpc(child, { orderId: input.orderId });
    return { receipt: childResult.receipt };
  },
});

type ParentOutput = WorkflowOutputOf<typeof parent>;
const parentOutput: ParentOutput = { receipt: "receipt:order-1" };
// @ts-expect-error the inferred parent output must keep the child result shape
const invalidParentOutput: ParentOutput = { receipt: 123 };

export async function typedStartChecks(client: Client): Promise<void> {
  const handle = await client.workflows.start("typed-start", child, { orderId: "order-1" });
  const result: { receipt: string } = await handle.result();

  // @ts-expect-error start input must match the definition input
  await client.workflows.start("typed-start", child, { orderId: 123 });

  // @ts-expect-error the start result must use the definition output
  const invalidResult: number = await handle.result();

  void result;
  void invalidResult;
}

export function* typedChildChecks(ctx: Context): Generator<unknown, void, unknown> {
  const childResult = yield* ctx.rpc(child, { orderId: "order-1" });
  const result: { receipt: string } = childResult;

  // @ts-expect-error child input must match the definition input
  yield* ctx.rpc(child, { orderId: 123 });

  // @ts-expect-error child result must use the definition output
  const invalidResult: number = yield* ctx.rpc(child, { orderId: "order-1" });

  const future = yield* ctx.with({ group: "child" }).beginRpc(child, { orderId: "order-1" });
  const joined: { receipt: string } = yield* ctx.awaitFuture(future);
  // @ts-expect-error a remote future preserves the declared input
  yield* ctx.beginRpc(child, { orderId: 123 });
  // @ts-expect-error a join preserves the declared output
  const invalidJoin: number = yield* ctx.awaitFuture(future);
  void joined;
  void invalidJoin;

  const stepResult: { receipt: string } = yield* ctx.step(child, { orderId: "order-1" });

  // @ts-expect-error local child input must match the definition input
  yield* ctx.step(child, { orderId: 123 });

  void result;
  void invalidResult;
  void stepResult;
}

export function* typedRaceChecks(ctx: Context): Generator<unknown, void, unknown> {
  const race = yield* ctx.race([ctx.rpc<string>("child"), ctx.sleep(1_000)]);
  const value: string | void = race.value;

  // @ts-expect-error race value keeps the union of branch result types
  const invalidRaceValue: number = race.value;

  const waited = yield* ctx.waitFor<string>("approval", { timeoutMs: 1_000 });
  if (waited.kind === "resolved") {
    const approved: string = waited.value;
    void approved;
  }

  void value;
  void invalidRaceValue;
}

void parentOutput;
void invalidParentOutput;
