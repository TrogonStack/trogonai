/**
 * agent-actor.ts
 *
 * The smallest actor: wait for a message, answer it while streaming tokens,
 * remember the conversation. Mirrors docs/actors.md.
 *
 * Runs on LocalNetwork + Worker.createLocal: no NATS server, no Docker.
 * Run: node --experimental-transform-types docs/samples/agent-actor.ts
 */
import assert from "node:assert/strict";
import { LocalNetwork, PromiseNamespace, WaitNamespace, Worker, defaultCodec } from "@durable-nats/sdk";
import type {
  Context,
  PromiseCreateData,
  RequestEnvelope,
  TaskCreateData,
  TaskCreateResponse,
} from "@durable-nats/sdk";

const GROUP = "agents";
const ACTOR = "support-42";
const NEVER = 2_000_000_000_000; // far-future deadline, in epoch ms

interface Message {
  role: "user" | "assistant";
  content: string;
}

interface Inbound {
  text?: string;
  stop?: boolean;
}

// 1. The queue ---------------------------------------------------------------
// ctx.external waits on a promise the server never dispatches work for. It
// exists only to be settled from outside. No sequence number is claimed: the
// external promise ID is the whole identity.

// 2. The actor ---------------------------------------------------------------

function* chatAgent(ctx: Context, raw: unknown) {
  const { actorId } = raw as { actorId: string };

  // Ordinary local state. Nothing persists it: on resume the engine replays
  // this generator from the top and reads every settled child back from the
  // promise store, so the array rebuilds itself without a second model call.
  const messages: Message[] = [];

  for (let slot = 0; slot < 100; slot++) {
    const msg = yield* ctx.external<Inbound>(`${actorId}/inbox/${slot}`);
    if (msg.stop === true) return messages;

    messages.push({ role: "user", content: msg.text ?? "" });
    const answer = yield* ctx.step<string>(streamTurn, messages, slot);
    messages.push({ role: "assistant", content: answer });
  }
  return messages;
}

/**
 * One turn. Only the return value is durable: tokens are a plain publish, so a
 * retry of this step streams the answer again (which is what `attempt` on the
 * event is for) and a client that connects late sees nothing.
 */
async function streamTurn(c: Context, rawMessages: unknown, rawSlot: unknown): Promise<string> {
  const messages = rawMessages as Message[];
  const slot = rawSlot as number;
  const last = messages[messages.length - 1];

  let text = "";
  // Stand-in for `streamText({ model: openai("gpt-5"), messages }).textStream`.
  for (const word of `heard "${last?.content ?? ""}" loud and clear`.split(" ")) {
    text = text === "" ? word : `${text} ${word}`;
    publish({ type: "token", slot, attempt: c.attempt, delta: word });
  }
  publish({ type: "turn-done", slot, text });
  return text;
}

// 3. Sending -----------------------------------------------------------------
// Settle the slot. WaitNamespace creates it first when the actor has not
// reached it yet, so sending before the actor starts is durable too.

async function send(actorId: string, slot: number, body: Inbound): Promise<void> {
  const id = `${actorId}/inbox/${slot}`;
  await waits.resolve(id, body);
}

// 4. Wiring ------------------------------------------------------------------

const network = new LocalNetwork();
const promises = new PromiseNamespace(network, defaultCodec);
const waits = new WaitNamespace(promises);
const encoder = new TextEncoder();

function publish(event: Record<string, unknown>): void {
  void network.publish(`agent.${ACTOR}.events`, encoder.encode(JSON.stringify(event)));
}

const worker = Worker.createLocal(network, GROUP, "worker-1", { ttl: 30_000 });
worker.register("chatAgent", chatAgent);
await worker.start();

// A connected client. It knows the event subject and nothing else.
const turnsDone: number[] = [];
const attempts = new Set<number>();
await network.subscribe(`agent.${ACTOR}.events`, (raw) => {
  const event = JSON.parse(new TextDecoder().decode(raw)) as Record<string, unknown>;
  if (event["type"] === "token") attempts.add(event["attempt"] as number);
  if (event["type"] === "turn-done") turnsDone.push(event["slot"] as number);
});

// 5. Drive it ----------------------------------------------------------------

// This message lands before the actor exists. The mailbox is only promises, so
// slot 0 is already settled when the actor reaches it and no suspend happens.
await send(ACTOR, 0, { text: "my order never arrived" });
await start(ACTOR);
await waitFor(() => turnsDone.includes(0));

// Now the actor is suspended on slot 1: no process, no lease, no polling.
// Settling the promise is what wakes it, on any worker in the group.
await send(ACTOR, 1, { text: "order 991" });
await waitFor(() => turnsDone.includes(1));

await send(ACTOR, 2, { stop: true });
const transcript = defaultCodec.decode(await waitForSettled(ACTOR)) as Message[];

assert.deepEqual(
  transcript.map((m) => m.role),
  ["user", "assistant", "user", "assistant"],
);
// Each wake-up replayed the generator from the top, but the earlier turns were
// already checkpointed: no repeated model call, no re-broadcast.
assert.deepEqual(turnsDone, [0, 1]);
assert.deepEqual([...attempts], [0]);

process.stdout.write("transcript:\n");
for (const m of transcript) process.stdout.write(`  ${m.role}: ${m.content}\n`);
process.stdout.write("\nagent-actor sample passed\n");
await worker.stop();

// LocalNetwork plumbing ------------------------------------------------------
// On a real server, starting an actor is one call:
//   await client.workflows.start(actorId, "chatAgent", [{ actorId }]);
// LocalNetwork has no dispatcher, so the promise and task are built by hand.

async function start(actorId: string): Promise<void> {
  const create: PromiseCreateData = {
    id: actorId,
    timeoutAt: NEVER,
    param: defaultCodec.encode([{ actorId }]),
    tags: { "workflow:fn": "chatAgent", "workflow:target": `workers.${GROUP}` },
  };
  const env: RequestEnvelope<TaskCreateData> = {
    kind: "task.create",
    head: { corrId: "", version: "" },
    data: {
      pid: "starter",
      ttl: 30_000,
      action: { kind: "promise.create", head: { corrId: "", version: "" }, data: create },
    },
  };
  const created = await network.send<TaskCreateData, TaskCreateResponse>(env);
  await network.send({
    kind: "task.release",
    head: { corrId: "", version: "" },
    data: { id: actorId, version: created.data.task.version },
  });
}

function sleep(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

async function waitFor(done: () => boolean): Promise<void> {
  for (let i = 0; i < 200; i++) {
    if (done()) return;
    await sleep(25);
  }
  throw new Error("timed out");
}

async function waitForSettled(id: string) {
  for (let i = 0; i < 200; i++) {
    const p = await promises.get(id).catch(() => null);
    if (p && p.state !== "pending") return p.value;
    await sleep(25);
  }
  throw new Error(`timed out waiting for ${id}`);
}
