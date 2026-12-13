/**
 * agent-actor-generations.ts
 *
 * agent-actor.ts, made production shaped: bounded generations with
 * continue-as-new, a receive deadline, race-safe slot claiming, and injected
 * dependencies. Mirrors docs/actors.md sections "Generations replace the
 * infinite loop" and "Sending".
 *
 * Read agent-actor.ts first.
 *
 * Runs on LocalNetwork + Worker.createLocal: no NATS server, no Docker.
 * Run: node --experimental-transform-types docs/samples/agent-actor-generations.ts
 */
import assert from "node:assert/strict";
import {
  LocalNetwork,
  PromiseNamespace,
  WaitNamespace,
  Worker,
  defaultCodec,
} from "@durable-nats/sdk";
import type {
  Context,
  DurablePromise,
  PromiseCreateData,
  RequestEnvelope,
  TaskCreateData,
  TaskCreateResponse,
} from "@durable-nats/sdk";

const GROUP = "agents";
const ACTOR = "support-42";

/** Messages handled before the actor hands off to a fresh generation. */
const TURNS_PER_GENERATION = 2;
/** How long a generation waits for its next message before rolling over. */
const GENERATION_TTL_MS = 5 * 60_000;

type Role = "user" | "assistant";
interface Message {
  role: Role;
  content: string;
}

/** What a sender puts in a mailbox slot. */
interface Inbound {
  msgId: string;
  text?: string;
  stop?: boolean;
}

/** The whole actor state: passed in, rebuilt by replay, passed forward. */
interface AgentArgs {
  actorId: string;
  generation: number;
  /** Index of the first mailbox slot this generation owns. */
  cursor: number;
  /** Epoch ms after which unfilled slots time out. */
  deadlineAt: number;
  messages: Message[];
}

// ---------------------------------------------------------------------------
// The mailbox: one external durable promise per slot.
// ---------------------------------------------------------------------------

function slotId(actorId: string, n: number): string {
  return `${actorId}/inbox/${n}`;
}

function generationId(actorId: string, generation: number): string {
  return `${actorId}/gen/${generation}`;
}

/**
 * Claim the lowest free mailbox slot for `body`.
 *
 * `WaitNamespace` creates the external promise if needed and settles it
 * idempotently, so two concurrent senders can race for the same slot: whoever
 * settles first owns it, and the loser reads back a value that is not its own
 * and moves to the next slot.
 */
async function send(
  waits: WaitNamespace,
  actorId: string,
  body: Inbound,
): Promise<number> {
  for (let n = 0; n < 1_000; n++) {
    const id = slotId(actorId, n);
    const existing = await getPromise(waits, id);
    if (existing && existing.state !== "pending") continue;

    const settled = await waits.resolve(id, body, {
      timeoutAt: Date.now() + GENERATION_TTL_MS,
    });
    const claimed = defaultCodec.decode(settled.value) as Inbound;
    if (claimed.msgId === body.msgId) return n;
  }
  throw new Error(`mailbox for ${actorId} is full`);
}

async function getPromise(
  waits: WaitNamespace,
  id: string,
): Promise<DurablePromise | null> {
  try {
    return await waits.get(id);
  } catch {
    return null;
  }
}

// ---------------------------------------------------------------------------
// The actor.
// ---------------------------------------------------------------------------

interface Deps {
  /** Best-effort realtime fan-out to connected clients. Not durable. */
  broadcast: (actorId: string, event: Record<string, unknown>) => Promise<void>;
  /** Token-streaming model call. */
  generate: (messages: Message[]) => AsyncIterable<string>;
  /** Start a durable execution of `chatAgent` under a chosen promise id. */
  spawn: (id: string, args: AgentArgs) => Promise<void>;
}

/**
 * One turn: stream the model, broadcast every delta, checkpoint the full text.
 *
 * Only the return value is durable. The deltas are a side channel, and a retry of
 * this step streams them again under a higher `attempt`, which is why the
 * events carry (generation, slot, attempt, seq).
 */
const replyStep = (deps: Deps) =>
  async function reply(c: Context, raw: unknown): Promise<string> {
    const input = raw as {
      actorId: string;
      generation: number;
      slot: number;
      messages: Message[];
    };

    let text = "";
    let seq = 0;
    for await (const delta of deps.generate(input.messages)) {
      text += delta;
      await deps.broadcast(input.actorId, {
        type: "token",
        generation: input.generation,
        slot: input.slot,
        attempt: c.attempt,
        seq: seq++,
        delta,
      });
    }

    await deps.broadcast(input.actorId, {
      type: "turn-done",
      generation: input.generation,
      slot: input.slot,
      text,
    });
    return text;
  };

/**
 * Continue-as-new: hand the state to a fresh generation so replay history stays
 * bounded. `Date.now()` lives here, inside a step, never in the generator body.
 */
const continueStep = (deps: Deps) =>
  async function continueAsNew(_c: Context, raw: unknown): Promise<string> {
    const carried = raw as Omit<AgentArgs, "deadlineAt">;
    const next: AgentArgs = { ...carried, deadlineAt: Date.now() + GENERATION_TTL_MS };
    const id = generationId(next.actorId, next.generation);
    await deps.spawn(id, next);
    return id;
  };

function chatAgent(deps: Deps) {
  const reply = replyStep(deps);
  const continueAsNew = continueStep(deps);

  return function* agent(ctx: Context, raw: unknown) {
    const args = raw as AgentArgs;
    // The actor's "in-memory state". After a crash the engine replays this
    // generator and every settled child is read back from the promise store,
    // so this array rebuilds itself without re-running a single model call.
    const messages: Message[] = [...args.messages];

    for (let turn = 0; turn < TURNS_PER_GENERATION; turn++) {
      const slot = args.cursor + turn;

      let inbound: Inbound;
      try {
        inbound = yield* ctx.external<Inbound>(slotId(args.actorId, slot), {
          timeoutAt: args.deadlineAt,
        });
      } catch {
        // Nobody wrote to the slot before the deadline: the promise timed out.
        // Roll over instead of holding a task open forever.
        const nextId: string = yield* ctx.step<string>(continueAsNew, {
          actorId: args.actorId,
          generation: args.generation + 1,
          cursor: slot + 1,
          messages,
        });
        return { status: "idle", generation: args.generation, next: nextId };
      }

      if (inbound.stop === true) {
        return { status: "stopped", generation: args.generation, messages };
      }

      messages.push({ role: "user", content: inbound.text ?? "" });
      const text: string = yield* ctx.step<string>(reply, {
        actorId: args.actorId,
        generation: args.generation,
        slot,
        messages,
      });
      messages.push({ role: "assistant", content: text });
    }

    const nextId: string = yield* ctx.step<string>(continueAsNew, {
      actorId: args.actorId,
      generation: args.generation + 1,
      cursor: args.cursor + TURNS_PER_GENERATION,
      messages,
    });
    return { status: "continued", generation: args.generation, next: nextId };
  };
}

// ---------------------------------------------------------------------------
// Wiring.
// ---------------------------------------------------------------------------

const te = new TextEncoder();
const td = new TextDecoder();

/** Stand-in for `streamText({ model: openai("gpt-5"), messages })`. */
async function* fakeModel(messages: Message[]): AsyncIterable<string> {
  const last = messages[messages.length - 1];
  for (const word of `heard "${last?.content ?? ""}" loud and clear`.split(" ")) {
    yield `${word} `;
  }
}

const network = new LocalNetwork();
const promises = new PromiseNamespace(network, defaultCodec);
const waits = new WaitNamespace(promises);
const worker = Worker.createLocal(network, GROUP, "agent-worker-1", { ttl: 30_000 });

/**
 * LocalNetwork has no dispatcher, so a generation is started by hand here. On a
 * real server this whole function is `client.workflows.start(id, "chatAgent",
 * [args])`, a single `promise.create` carrying workflow:target + workflow:fn.
 */
async function spawnLocal(id: string, args: AgentArgs): Promise<void> {
  const create: PromiseCreateData = {
    id,
    timeoutAt: Date.now() + 24 * 60 * 60 * 1_000,
    param: defaultCodec.encode([args]),
    tags: {
      "workflow:fn": "chatAgent",
      "workflow:target": `workers.${GROUP}`,
      "workflow:branch": id,
    },
  };
  const env: RequestEnvelope<TaskCreateData> = {
    kind: "task.create",
    head: { corrId: "", version: "" },
    data: {
      pid: "spawner",
      ttl: 30_000,
      action: { kind: "promise.create", head: { corrId: "", version: "" }, data: create },
    },
  };
  const created = await network.send<TaskCreateData, TaskCreateResponse>(env);
  // task.create acquires on creation; releasing hands it to the worker.
  await network.send({
    kind: "task.release",
    head: { corrId: "", version: "" },
    data: { id, version: created.data.task.version },
  });
}

const deps: Deps = {
  broadcast: async (actorId, event) => {
    await network.publish(`agent.${actorId}.events`, te.encode(JSON.stringify(event)));
  },
  generate: fakeModel,
  spawn: spawnLocal,
};

worker.register("chatAgent", chatAgent(deps));
await worker.start();

// A connected client: reads the realtime stream, knows nothing about promises.
const tokens: Array<{ slot: number; attempt: number; delta: string }> = [];
const turnsDone: number[] = [];
await network.subscribe(`agent.${ACTOR}.events`, (raw) => {
  const ev = JSON.parse(td.decode(raw)) as Record<string, unknown>;
  if (ev["type"] === "token") {
    tokens.push({
      slot: ev["slot"] as number,
      attempt: ev["attempt"] as number,
      delta: ev["delta"] as string,
    });
  } else if (ev["type"] === "turn-done") {
    turnsDone.push(ev["slot"] as number);
  }
});

const sleep = (ms: number) => new Promise<void>((r) => setTimeout(r, ms));
const waitFor = async (cond: () => boolean, label: string): Promise<void> => {
  for (let i = 0; i < 200; i++) {
    if (cond()) return;
    await sleep(25);
  }
  throw new Error(`timed out waiting for ${label}`);
};

async function waitForPromise(id: string, label: string): Promise<DurablePromise> {
  for (let i = 0; i < 200; i++) {
    const p = await getPromise(waits, id);
    if (p && p.state !== "pending") return p;
    await sleep(25);
  }
  throw new Error(`timed out waiting for ${label}`);
}

// ---------------------------------------------------------------------------
// Drive it.
// ---------------------------------------------------------------------------

// First message lands before the actor exists. The mailbox is just promises,
// so it is there waiting when generation 0 starts.
await send(waits, ACTOR, { msgId: "m1", text: "my order never arrived" });
await spawnLocal(generationId(ACTOR, 0), {
  actorId: ACTOR,
  generation: 0,
  cursor: 0,
  deadlineAt: Date.now() + GENERATION_TTL_MS,
  messages: [],
});

// Generation 0 answers slot 0, then suspends on slot 1: no task is running, no
// process is holding the conversation, nothing is polling.
await waitFor(() => turnsDone.includes(0), "turn 0");
await sleep(50);

// Settling slot 1 wakes it. Generation 0 is now full, so it hands off to
// generation 1 carrying the transcript.
await send(waits, ACTOR, { msgId: "m2", text: "order 991" });
await waitFor(() => turnsDone.includes(1), "turn 1");
await waitForPromise(generationId(ACTOR, 0), "generation 0 to settle");
await sleep(50);

// Generation 1 is a different durable execution with the same mailbox.
await send(waits, ACTOR, { msgId: "m3", stop: true });
const gen1 = await waitForPromise(generationId(ACTOR, 1), "generation 1 to settle");

// ---------------------------------------------------------------------------
// What the durable log says.
// ---------------------------------------------------------------------------

const gen0 = await getPromise(waits, generationId(ACTOR, 0));
assert.ok(gen0 && gen0.state === "resolved", "generation 0 resolved");
assert.equal(
  (defaultCodec.decode(gen0.value) as { status: string }).status,
  "continued",
);

assert.equal(gen1.state, "resolved", "generation 1 resolved");
const final = defaultCodec.decode(gen1.value) as { status: string; messages: Message[] };
assert.equal(final.status, "stopped");
// Two exchanges, carried across the generation boundary.
assert.deepEqual(final.messages.map((m) => m.role), [
  "user",
  "assistant",
  "user",
  "assistant",
]);

// The wake-up replayed generation 0 from the top, but slot 0's turn was already
// checkpointed: the model was not called again and no token was re-broadcast.
const slot0Attempts = new Set(tokens.filter((t) => t.slot === 0).map((t) => t.attempt));
assert.deepEqual([...slot0Attempts], [0], "slot 0 streamed exactly once");
assert.deepEqual(turnsDone, [0, 1], "each turn streamed exactly once");

process.stdout.write("transcript:\n");
for (const m of final.messages) process.stdout.write(`  ${m.role}: ${m.content}\n`);
process.stdout.write(
  `\nagent-actor-generations sample passed: ${tokens.length} tokens over 2 generations\n`,
);

await worker.stop();
