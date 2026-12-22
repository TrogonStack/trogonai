import { object, type Client } from "@durable-nats/sdk";
import { Agent, type AgentTool } from "@earendil-works/pi-agent-core";
import type { Model } from "@earendil-works/pi-ai";
import { stream } from "@earendil-works/pi-ai/api/openai-completions";
import { z } from "zod";

const { PI_BASE_URL, PI_MODEL } = z.object({
  PI_BASE_URL: z.url({ protocol: /^https$/ }).refine(value => {
    const url = new URL(value);
    return !url.username && !url.password && !url.search && !url.hash;
  }),
  PI_MODEL: z.string().min(1),
}).parse(process.env);

const model: Model<"openai-completions"> = {
  id: PI_MODEL, name: PI_MODEL, api: "openai-completions", provider: "gateway",
  baseUrl: PI_BASE_URL, reasoning: false, input: ["text"],
  cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 },
  contextWindow: 8192, maxTokens: 2048,
};

const order = z.strictObject({ orderId: z.literal("A17") });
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

const text = z.object({ type: z.literal("text"), text: z.string() });
const counts = z.object({ input: z.number(), output: z.number(), cacheRead: z.number(), cacheWrite: z.number() });
const toolName = z.literal("track_order");
const timestamp = z.number();

// Only the three messages needed to continue this particular tool exchange.
const transcript = z.tuple([
  z.object({ role: z.literal("user"), content: z.union([z.string(), z.array(text)]), timestamp }),
  z.object({
    role: z.literal("assistant"), api: z.literal(model.api), provider: z.literal(model.provider),
    model: z.literal(model.id), stopReason: z.literal("toolUse"), timestamp,
    usage: counts.extend({ totalTokens: z.number(), cost: counts.extend({ total: z.number() }) }),
    content: z.tuple([z.object({
      type: z.literal("toolCall"), name: toolName, id: z.string().min(1), arguments: order,
    })]),
  }),
  z.object({
    role: z.literal("toolResult"), toolName, toolCallId: z.string(), isError: z.literal(false),
    content: z.tuple([text.extend({ text: trackingCode })]), timestamp,
  }),
]).refine(([, call, result]) => call.content[0].id === result.toolCallId);

export interface Observer {
  request(): void;
  tool(): void;
  checkpointed(): Promise<void>;
}

export function piWorker(client: Client, observer: Observer) {
  const track: AgentTool = {
    name: toolName.value, label: "Track order", description: "Look up the exact tracking code for an order.",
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
      const agent = new Agent({
        initialState: {
          model, tools: [track],
          systemPrompt: "Use track_order exactly once. After the tool result, reply with only the tracking code.",
        },
        streamFn: (_, context, options) => stream(model, context, {
          // Pi requires a nonempty label. This gateway accepts requests without a client key.
          apiKey: "unused", temperature: 0, maxRetries: 0, timeoutMs: 60_000,
          signal: options?.signal ?? ctx.signal,
          fetch: (url, init) => {
            observer.request();
            return fetch(url, {
              ...init, redirect: "error",
              headers: { "Content-Type": "application/json", Accept: "text/event-stream" },
            });
          },
        }),
        // Return control to the actor before Pi starts another model request.
        finishTurn: async () => ({ action: "end" }),
      });
      const abort = () => agent.abort();
      ctx.signal.addEventListener("abort", abort, { once: true });
      try {
        if (ctx.checkpointIndex === 0) {
          await agent.prompt(prompt);
          const messages = agent.state.messages
            .filter(message => message.role !== "system")
            .map(message => message.role === "assistant"
              ? { ...message, content: message.content.filter(block => block.type === "toolCall") }
              : message);
          const saved = transcript.safeParse(messages);
          if (!saved.success) throw new Error("Expected one successful track_order call from Pi");
          await ctx.checkpoint(saved.data);
          await observer.checkpointed();
        }

        const messages = transcript.parse(ctx.progress);
        agent.state.messages = messages;
        agent.state.tools = [];
        await agent.continue();
        const reply = agent.state.messages.at(-1);
        if (reply?.role !== "assistant" || reply.stopReason !== "stop") throw new Error("Pi did not finish");
        const answer = reply.content.filter(block => block.type === "text").map(block => block.text).join("").trim();
        // Accept natural-language replies only when they contain the one expected code.
        const expected = messages[2].content[0].text;
        const [code] = z.tuple([z.literal(expected)]).parse(answer.match(/\bPKG-[0-9]{6}\b/g));
        ctx.state.answer = code;
        return ctx.state.answer;
      } finally {
        ctx.signal.removeEventListener("abort", abort);
      }
    });
}
