import { object, type Client } from "@durable-nats/sdk";
import type { AgentTool } from "@earendil-works/pi-agent-core";
import { z } from "zod";
import { answerText, order, savedExchange, toolExchange, withPi } from "./gateway.ts";

export const trackingCode = z.string().regex(/^PKG-[0-9]{6}$/);
export const shipments = object({
  name: "shipments",
  initialState: { tracking: "" },
  handlers: {
    ship(ctx, code: string) {
      ctx.state.tracking = trackingCode.parse(code);
      return ctx.state.tracking;
    },
  },
  views: { tracking: ctx => ctx.state.tracking },
});

const toolName = "track_order";
const transcript = toolExchange(toolName, trackingCode);

export interface Observer {
  request(): void;
  tool(): void;
  checkpointed(): Promise<void>;
}

export function piWorker(client: Client, observer: Observer) {
  const track: AgentTool = {
    name: toolName, label: "Track order", description: "Look up the exact tracking code for an order.",
    parameters: z.toJSONSchema(order, { target: "draft-7" }),
    async execute(_id, input) {
      const { orderId } = order.parse(input);
      observer.tool();
      const code = trackingCode.parse(await client.object(shipments, orderId).view("tracking"));
      return { content: [{ type: "text", text: code }], details: {} };
    },
  };

  return client.actorWorker("shipping-agent", { answer: "" }, { leaseMs: 3000 })
    .register("chat", async (ctx, input) => {
      const prompt = z.string().min(1).parse(input);
      const promptRules = "Use track_order exactly once. After the tool result, reply with only the tracking code.";
      return withPi(ctx.signal, () => observer.request(), promptRules, [track], async agent => {
        if (ctx.checkpointIndex === 0) {
          await agent.prompt(prompt);
          const saved = transcript.safeParse(savedExchange(agent));
          if (!saved.success) throw new Error("Expected one successful track_order call from Pi");
          await ctx.checkpoint(saved.data);
          await observer.checkpointed();
        }

        const messages = transcript.parse(ctx.progress);
        agent.state.messages = messages;
        agent.state.tools = [];
        await agent.continue();
        const answer = answerText(agent);
        // Accept natural-language replies only when they contain the one expected code.
        const expected = messages[2].content[0].text;
        const [code] = z.tuple([z.literal(expected)]).parse(answer.match(/\bPKG-[0-9]{6}\b/g));
        ctx.state.answer = code;
        return ctx.state.answer;
      });
    });
}
