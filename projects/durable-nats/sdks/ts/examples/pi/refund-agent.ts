import { ActorTerminalError, object, type Client } from "@durable-nats/sdk";
import type { AgentTool } from "@earendil-works/pi-agent-core";
import { z } from "zod";
import { support } from "../../docs/samples/support-agent.ts";
import { answerText, order, savedExchange, toolExchange, withPi } from "./gateway.ts";

export const decision = z.enum(["approve", "deny"]);
export const waitId = "review-A17";
export const refund = "Please refund order A17.";
export const policy = "How long is your return window?";
export const followUp = "What was the outcome?";
const chat = z.enum([refund, policy, followUp]);
const quote = "Order A17 is eligible for a $25 refund pending approval.";
const exchange = toolExchange("prepare_refund", z.literal(quote));
export const directions = ["Include the order ID.", "Include the amount in dollars."] as const;
const direction = z.enum(directions);
const progress = z.object({
  phase: z.enum(["review", "approved"]),
  messages: exchange,
});

export const assistant = object({
  name: "assistant",
  initialState: { history: [] as string[], directions: [] as string[] },
  handlers: {},
  views: { transcript: ctx => ctx.state },
});

export interface Activity {
  request(key: string): void;
  quoted(): Promise<void>;
}

export function assistantWorker(client: Client, activity: Activity) {
  const prepare: AgentTool = {
    name: "prepare_refund", label: "Check eligibility",
    description: "Check an order's refund amount and approval requirement. No money moves.",
    parameters: z.toJSONSchema(order, { target: "draft-7" }),
    async execute(_id, args) {
      order.parse(args);
      await activity.quoted();
      return { content: [{ type: "text", text: quote }], details: {} };
    },
  };

  return client.actorWorker(assistant.name, assistant.initialState)
    .register("chat", async (ctx, input) => {
      const prompt = chat.parse(input);
      const request = () => activity.request(ctx.key);
      const { history } = ctx.state;
      if (prompt === policy) {
        const reply = await withPi(ctx.signal, request, "The return window is 30 days. Reply with the duration only.", [], async agent => {
          await agent.prompt(prompt);
          return z.string().regex(/\b30 days\b/i).parse(answerText(agent));
        });
        history.push(prompt, reply);
        return reply;
      }
      if (prompt === followUp) {
        const reply = z.string().min(1).parse(history.at(-1));
        history.push(prompt, reply);
        return reply;
      }

      const applySteering = async () => {
        for (const item of await ctx.readSteering()) {
          ctx.state.directions.push(direction.parse(item.instruction));
        }
      };
      if (ctx.checkpointIndex === 0) {
        const messages = await withPi(ctx.signal, request, "Call prepare_refund exactly once for the requested order.", [prepare], async agent => {
          await agent.prompt(prompt);
          return exchange.parse(savedExchange(agent));
        });
        await applySteering();
        history.push(prompt, messages[2].content[0].text);
        await ctx.checkpoint({ phase: "review", messages });
      }

      const saved = progress.parse(ctx.progress);
      if (saved.phase === "review") {
        if (ctx.resumeValue === undefined) return ctx.suspend(waitId);
        await applySteering();
        if (decision.parse(ctx.resumeValue) === "deny") {
          history.push("Refund denied.");
          return "Refund denied.";
        }
        // Persist authorization before dispatch. A child wait releases this lease.
        await ctx.checkpoint({ ...saved, phase: "approved" });
      }

      const { orderId } = saved.messages[1].content[0].arguments;
      const child = await ctx.callActor({
        targetName: support.name, targetKey: ctx.key, method: "chat",
        childInvocationId: ctx.invocationId,
        input: { action: "refund", orderId, text: prompt },
      });
      const outcome = await ctx.waitForChild(child);
      if (outcome.status !== "succeeded") throw new ActorTerminalError("Reconcile the payment before continuing");
      const paid = z.string().regex(/^Refunded order A17\. Receipt R-\d+\.$/).parse(outcome.result);
      await applySteering();
      const instructions = ctx.state.directions.join(" ");
      const answer = await withPi(ctx.signal, request, "Report the approved refund with its exact receipt.", [], async agent => {
        agent.state.messages = saved.messages;
        await agent.prompt(`Approved and paid. ${paid} ${instructions} Reply in one sentence.`);
        const text = answerText(agent);
        const [receipt] = z.tuple([z.string()]).parse(text.match(/\bR-\d+\b/g));
        if (!paid.endsWith(`Receipt ${receipt}.`)) throw new Error("Wrong payment receipt");
        return z.string().includes(orderId).regex(/(?:\$25\b|\b25 (?:USD|dollars)\b)/i).parse(text);
      });
      history.push(answer);
      return answer;
    });
}
