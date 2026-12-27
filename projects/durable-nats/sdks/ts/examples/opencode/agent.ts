import { ActorTerminalError, type Client } from "@durable-nats/sdk";
import { z } from "zod";
import { runTurn, type Session } from "./opencode.ts";

export const name = "opencode-orders";
export const lookup = "Use orders_lookup exactly once with orderId A17. Reply with only the tracking code.";
export const followUp = "Repeat the tracking code from your last answer. Reply with only the code.";
export const issue = "Use orders_ship exactly once to issue a shipping label for orderId A17.";
export const operationId = (key: string, invocation: string) => [name, key, invocation].map(encodeURIComponent).join("/");
const tracking = z.string().regex(/^PKG-[0-9]{6}$/);
const label = z.string().regex(/^LABEL-[0-9]{6}$/);
const message = z.object({ role: z.enum(["user", "assistant", "tool"]), content: z.string() });
const initial = {
  messages: [] as z.infer<typeof message>[],
  session: null as Session | null,
  pending: null as string | null,
};

export function orders(client: Client, endpoint: string, hooks: {
  saved?(): Promise<never>;
  receipt?(operationId: string): string | undefined;
}) {
  return client.actorWorker(name, initial, { leaseMs: 3000 })
    .register("track", async (ctx, input) => {
      z.literal(lookup).parse(input);
      if (!ctx.checkpointIndex) {
        const { saved, answer } = await runTurn(endpoint, ctx.signal, lookup, { name: "lookup" });
        ctx.state.session = saved;
        ctx.state.messages = [
          { role: "user", content: lookup },
          { role: "tool", content: `orders_lookup: ${answer}` },
          { role: "assistant", content: answer },
        ];
        await ctx.checkpoint({ answer });
        await hooks.saved?.();
      }
      const { answer } = z.object({ answer: tracking }).parse(ctx.progress);
      if (!ctx.state.session) throw new ActorTerminalError("Missing OpenCode transcript");
      const resumed = await runTurn(endpoint, ctx.signal, followUp, undefined, ctx.state.session);
      if (resumed.answer !== answer) throw new ActorTerminalError("Tracking code changed");
      ctx.state.session = resumed.saved;
      ctx.state.messages.push({ role: "user", content: followUp }, { role: "assistant", content: resumed.answer });
      return resumed.answer;
    })
    .register("ship", async (ctx, input) => {
      z.literal(issue).parse(input);
      if (!ctx.state.session || ctx.state.pending) throw new ActorTerminalError("Reconcile before dispatch");
      const id = operationId(ctx.key, ctx.invocationId);
      ctx.state.pending = id;
      ctx.state.messages.push({ role: "user", content: issue });
      await ctx.checkpoint({ operationId: id });
      await runTurn(endpoint, ctx.signal, issue, { name: "ship", operationId: id }, ctx.state.session);
      throw new ActorTerminalError("The simulated shipping service must hold its reply");
    })
    .register("reconcile", ctx => {
      const operation = ctx.state.pending;
      if (!operation) throw new ActorTerminalError("No outstanding operation");
      const receipt = hooks.receipt?.(operation);
      if (receipt === undefined) return "unknown";
      const confirmed = label.parse(receipt);
      ctx.state.pending = null;
      ctx.state.messages.push({ role: "tool", content: `Reconciled ${operation}: ${confirmed}` });
      return confirmed;
    });
}
