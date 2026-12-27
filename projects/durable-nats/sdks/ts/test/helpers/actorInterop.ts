import { z } from "zod";
import type { ActorContext } from "../../src/actors.ts";

const id = z.string().min(1);
const address = { key: id, id };
export const actorSteps = z.array(z.discriminatedUnion("op", [
  z.strictObject({ op: z.literal("submit"), ...address, method: z.enum(["add", "delegate"]).default("add"), input: z.int() }),
  z.strictObject({ op: z.literal("get"), ...address }),
  z.strictObject({ op: z.literal("steer"), ...address, instructionId: id, value: z.string() }),
  z.strictObject({ op: z.literal("inspect"), key: id }),
  z.strictObject({ op: z.literal("work"), ledger: id, hold: z.boolean().optional() }),
  z.strictObject({ op: z.literal("delegate") }),
]));

const metadata = {
  status: z.enum(["queued", "running", "suspended", "succeeded", "failed", "cancelled"]),
  attempt: z.uint32(), checkpointIndex: z.uint32(),
};
const instructions = z.array(z.tuple([z.uint32(), id, z.string()]));
const delegated = z.strictObject({ child: z.int(), instructions });
export const actorResults = z.array(z.union([
  z.strictObject({ worked: z.boolean() }),
  z.strictObject({ ...metadata, sequence: z.uint32(), result: z.union([z.int(), delegated]).optional() }),
  z.strictObject({
    ...metadata, pendingInstructions: z.uint32(), leaseExpirations: z.uint32(),
    child: z.tuple([id, id, id]).nullable(), nextSequence: z.uint32().nullable(),
  }),
]));

export async function delegate(ctx: ActorContext<number>, input: unknown) {
  const saved = instructions.parse(ctx.progress ?? []);
  for (const item of await ctx.readSteering()) {
    saved.push([item.sequence, item.instructionId, z.string().parse(item.instruction)]);
  }
  if (!ctx.checkpointIndex) await ctx.checkpoint(saved);
  const child = await ctx.callActor({
    targetName: "counter", targetKey: "child", method: "add",
    childInvocationId: ctx.invocationId, input: z.int().parse(input),
  });
  const settled = await ctx.waitForChild(child);
  return delegated.parse({ child: settled.result, instructions: saved });
}
