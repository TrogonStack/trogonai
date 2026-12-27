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

export const order = z.strictObject({ orderId: z.literal("A17") });
const text = z.object({ type: z.literal("text"), text: z.string() });
const counts = z.object({ input: z.number(), output: z.number(), cacheRead: z.number(), cacheWrite: z.number() });
const timestamp = z.number();
const user = z.object({ role: z.literal("user"), content: z.union([z.string(), z.array(text)]), timestamp });
const assistant = z.object({
  role: z.literal("assistant"), api: z.literal(model.api), provider: z.literal(model.provider),
  model: z.literal(model.id), timestamp,
  usage: counts.extend({ totalTokens: z.number(), cost: counts.extend({ total: z.number() }) }),
});
export const chatTurn = z.tuple([
  user, assistant.extend({ stopReason: z.literal("stop"), content: z.array(text).min(1) }),
]);

// Only keep the fields Pi needs to continue the saved tool exchange.
export function toolExchange(name: string, result: z.ZodType<string>) {
  const toolName = z.literal(name);
  return z.tuple([
    user,
    assistant.extend({
      stopReason: z.literal("toolUse"),
      content: z.tuple([z.object({
        type: z.literal("toolCall"), name: toolName, id: z.string().min(1), arguments: order,
      })]),
    }),
    z.object({
      role: z.literal("toolResult"), toolName, toolCallId: z.string(), isError: z.literal(false),
      content: z.tuple([text.extend({ text: result })]), timestamp,
    }),
  ]).refine(([, call, result]) => call.content[0].id === result.toolCallId);
}

export function savedExchange(agent: Agent) {
  return agent.state.messages
    .filter(message => message.role !== "system")
    .map(message => message.role === "assistant"
      ? { ...message, content: message.content.filter(block => block.type === "toolCall") }
      : message);
}

export function answerText(agent: Agent) {
  const reply = agent.state.messages.at(-1);
  if (reply?.role !== "assistant" || reply.stopReason !== "stop") throw new Error("Pi did not finish");
  return reply.content.filter(block => block.type === "text").map(block => block.text).join("").trim();
}

export async function withPi<T>(
  signal: AbortSignal, request: () => void, systemPrompt: string, tools: AgentTool[],
  turn: (agent: Agent) => Promise<T>,
): Promise<T> {
  signal.throwIfAborted();
  const agent = new Agent({
    initialState: {
      model, tools,
      systemPrompt,
    },
    streamFn: (_, context, options) => stream(model, context, {
      // Pi requires a nonempty label. This gateway accepts requests without a client key.
      apiKey: "unused", temperature: 0, maxRetries: 0, timeoutMs: 60_000,
      signal: options?.signal ?? signal,
      fetch: (url, init) => {
        request();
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
  signal.addEventListener("abort", abort, { once: true });
  try {
    return await turn(agent);
  } finally {
    signal.removeEventListener("abort", abort);
  }
}
