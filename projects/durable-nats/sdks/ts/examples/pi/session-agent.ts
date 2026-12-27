import { object, type ActorContext, type Client } from "@durable-nats/sdk";
import type { AgentTool } from "@earendil-works/pi-agent-core";
import { z } from "zod";
import { answerText, chatTurn, order, savedExchange, toolExchange, withPi } from "./gateway.ts";

export const decision = z.enum(["skip", "retry"]);
export const waitId = "interrupted-label";
export const printLabel = "Prepare and print a shipping label for order A17.";
const label = "Label for A17 ready to print.";
const prepared = toolExchange("prepare_label", z.literal(label));
const outcome = z.enum(["UNKNOWN", "PRINTED"]);
const statusReply = z.string().regex(/^(?:(?:the )?(?:command )?status(?: is|:)? )?(?:UNKNOWN|PRINTED)\.?$/i);
const progress = z.object({
  exchange: prepared,
  phase: z.enum(["started", "review", "retrying", ...outcome.options]),
});

interface Session {
  history: string[];
  turns: z.infer<typeof chatTurn>[];
}

const initialState: Session = { history: [], turns: [] };
export const session = object({
  name: "pi-session",
  initialState,
  handlers: {},
  views: { transcript: ctx => ({ history: ctx.state.history }) },
});

interface Activity {
  request(): void;
  prepare(): void;
  print(signal: AbortSignal): Promise<"PRINTED">;
  streaming(signal: AbortSignal): Promise<void>;
}

async function print(ctx: ActorContext<Session>, activity: Activity, prompt: string) {
  let result: z.infer<typeof outcome>;
  if (ctx.checkpointIndex === 0) {
    const tool: AgentTool = {
      name: "prepare_label", label: "Prepare label", description: "Prepare a shipping label before printing.",
      parameters: z.toJSONSchema(order, { target: "draft-7" }),
      async execute(_id, input) {
        order.parse(input);
        activity.prepare();
        return { content: [{ type: "text", text: label }], details: {} };
      },
    };
    const exchange = await withPi(ctx.signal, activity.request, "Call prepare_label exactly once.", [tool], async agent => {
      agent.state.messages = ctx.state.turns.flat();
      await agent.prompt(prompt);
      return prepared.parse(savedExchange(agent).slice(-3));
    });
    await ctx.checkpoint({ exchange, phase: "started" });
    ctx.signal.throwIfAborted();
    result = await activity.print(ctx.signal);
  } else {
    const { phase, exchange } = progress.parse(ctx.progress);
    if (phase === "PRINTED" || phase === "UNKNOWN") return phase;
    if (phase === "started") {
      await ctx.checkpoint({ exchange, phase: "review" });
      return ctx.suspend(waitId);
    }
    if (phase === "review" && ctx.resumeValue === undefined) return ctx.suspend(waitId);
    // Consume permission before dispatch. A second lost receipt cannot trigger a third launch.
    if (phase === "review" && decision.parse(ctx.resumeValue) === "retry") {
      await ctx.checkpoint({ exchange, phase: "retrying" });
      ctx.signal.throwIfAborted();
      result = await activity.print(ctx.signal);
    } else result = "UNKNOWN";
  }
  await ctx.checkpoint({ ...progress.parse(ctx.progress), phase: result });
  return result;
}

export function sessionWorker(client: Client, activity: Activity) {
  return client.actorWorker(session.name, session.initialState, { leaseMs: 3000 })
    .register("chat", async (ctx, input) => {
      const prompt = z.string().min(1).parse(input);
      const prior = z.array(chatTurn).parse(ctx.state.turns).flat();
      const result = prompt === printLabel ? await print(ctx, activity, prompt) : undefined;
      const instructions = result
        ? "Report the exact command status only. UNKNOWN means the command may already have run."
        : "Copy the fictional code from the conversation. Output only PKG- followed by its original six digits.";
      return withPi(ctx.signal, activity.request, instructions, [], async agent => {
        agent.state.messages = prior;
        let started = false;
        agent.subscribe(async event => {
          if (event.type !== "message_update" || started) return;
          const update = event.assistantMessageEvent;
          if (update.type !== "text_delta" || !update.delta) return;
          started = true;
          await activity.streaming(ctx.signal);
        });
        if (result) {
          const { exchange } = progress.parse(ctx.progress);
          agent.state.messages = [...prior, ...exchange];
          await agent.prompt(`Command status: ${result}. Reply with exactly one word: ${result}`);
        } else {
          await agent.prompt(prompt);
        }
        ctx.signal.throwIfAborted();
        const reply = answerText(agent);
        if (result && !statusReply.parse(reply).toUpperCase().includes(result)) {
          throw new Error("Pi reported a different command outcome");
        }
        const last = agent.state.messages.at(-1);
        if (last?.role !== "assistant") throw new Error("Missing Pi reply");
        // Store only committed conversation text. The tool exchange lives in the invocation checkpoint.
        const user = result ? progress.parse(ctx.progress).exchange[0] : agent.state.messages.at(-2);
        ctx.state.turns.push(chatTurn.parse([user, { ...last, content: [{ type: "text", text: reply }] }]));
        ctx.state.history.push(prompt, reply);
        return reply;
      });
    });
}
