import { ActorTerminalError, object, type Client } from "@durable-nats/sdk";
import { z } from "zod";

export interface SupportTools {
  lookupRefund(operationId: string): Promise<string | undefined>;
  issueRefund(operationId: string, orderId: string): Promise<string>;
}

const text = z.string().min(1);
const message = z.discriminatedUnion("action", [
  z.object({ action: z.literal("refund"), text, orderId: text }),
  z.object({ action: z.literal("status"), text, orderId: text }),
  z.object({ action: z.literal("history"), text }),
]);

interface SupportSession {
  history: string[];
  pending?: string;
}

const initialState: SupportSession = { history: [] };
export const support = object({
  name: "support",
  initialState,
  handlers: {},
  views: { transcript: ctx => ctx.state },
});

export function supportWorker(client: Client, tools: SupportTools) {
  const worker = client.actorWorker(support.name, support.initialState, { leaseMs: 3000 });

  return worker.register("chat", async (ctx, input) => {
    const chat = message.safeParse(input);
    if (!chat.success) throw new ActorTerminalError("Invalid support message");
    const { action } = chat.data;
    const { history } = ctx.state;
    let reply: string;
    if (action === "refund") {
      const { orderId } = chat.data;
      const operationId = `${encodeURIComponent(ctx.key)}/${encodeURIComponent(ctx.invocationId)}`;
      let receipt: string | undefined;
      if (ctx.checkpointIndex === 0) {
        if (ctx.state.pending) throw new ActorTerminalError("An earlier refund needs reconciliation");
        ctx.state.pending = chat.data.text;
        await ctx.checkpoint({ operationId, orderId });
        receipt = await tools.issueRefund(operationId, orderId);
      } else {
        // The provider may have committed the refund before the worker disappeared.
        const intent = z.object({ operationId: z.literal(operationId), orderId: z.literal(orderId) });
        const saved = intent.safeParse(ctx.progress);
        if (!saved.success) throw new ActorTerminalError("Refund checkpoint mismatch");
        receipt = await tools.lookupRefund(saved.data.operationId);
      }
      if (!receipt) throw new ActorTerminalError("Refund outcome unknown. Reconcile before retrying.");
      delete ctx.state.pending;
      reply = `Refunded order ${orderId}. Receipt ${receipt}.`;
    } else if (action === "history") {
      const previous = history.at(-1);
      reply = previous ? `My previous reply was “${previous}”` : "No previous reply yet.";
    } else {
      reply = `Order ${chat.data.orderId} has shipped.`;
    }

    history.push(chat.data.text, reply);
    return text.parse(reply);
  });
}
