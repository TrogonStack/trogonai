# Actors

To send instructions to a running actor and wait for a child while keeping
later chats queued, try the [Pi refund walkthrough](../examples/pi/refund.md).
For checkpoint and redelivery rules see [ordered steering](../../../docs/durable-actors.md#apply-instructions-during-a-turn).

To see an agent recover a tool call after its worker dies, try
[the support agent](support-recovery.md). It saves an explicit checkpoint
and reads the last committed conversation while another turn runs.

This example rebuilds a conversation by replaying a workflow. To persist
state under a key independently of a workflow, use [durable objects](../../../docs/durable-objects.md).
For handlers that wait for the previous turn on the same key, see the
[exclusive turn example](samples/exclusive-turn.ts). To accept a call before
a worker starts and recover using explicit checkpoints, see
[durable actor submissions](api.md#durable-actor-submissions-and-workers).

The actor style people write today looks like this:

```ts
const agent = actor({
  state: { messages: [] as Message[] },
  run: async (c) => {
    for await (const msg of c.queue.iter()) {
      c.state.messages.push({ role: "user", content: msg.body.text });
      const response = streamText({ model: openai("gpt-5"), messages: c.state.messages });
      for await (const delta of response.textStream) {
        c.broadcast("token", delta);
      }
      c.state.messages.push({ role: "assistant", content: await response.text });
    }
  },
});
```

Here it is the same loop, with the queue, the state, and the broadcast each
built from something the engine already has:

```
for each message n:
  wait for promise "<actor>/inbox/<n>" to be settled by someone   <- the queue
  push it onto a local array                                      <- the state
  call the model in one ctx.step, publishing tokens as it goes     <- the broadcast
  push the answer onto the array
```

That is the whole idea. The rest of this page is why each line works.

Runnable source: [docs/samples/agent-actor.ts](samples/agent-actor.ts)
(`node docs/samples/agent-actor.ts`, no NATS server needed).

## The mailbox is a promise

A promise tagged `workflow:external=true` is one the server will never dispatch
work for. It exists only to be settled from outside, and the state machine
accepts `promise.register_callback` against it. `ctx.external()` names that
operation, so suspending on it is exactly "wait for the next message":

```ts
const msg = yield* ctx.external<Inbound>(`${actorId}/inbox/${slot}`);
```

The helper creates the promise on first use and claims no sequence number. The
external ID is the entire identity, so a replay finds the same promise and
returns its recorded value instead of suspending again. The difference from
`ctx.sleep()` is that the timer tag is absent and the settled value is handed
back to the generator instead of discarded.

Sending is the other half, and it is one client call:

```ts
await client.waits.resolve(id, body);
```

`client.waits.resolve()` creates the external promise first when the sender
wins the race, then settles it. The local sample wraps its shared network in
`WaitNamespace` directly because it has no `Client` instance. Order of arrival
does not matter: a message that landed before the actor started is already
settled when `ctx.external()` runs, so the generator continues without
suspending.

### Settlement outcomes

- **Approval before the waiter starts.** `client.waits.resolve()` creates and
  settles the promise. The later `ctx.external()` reads that value and
  continues without suspending.
- **Approval after suspension.** Settling wakes the registered callback. The
  run resumes on the same worker, or on a replacement if the original worker
  stopped. Settling while no worker is running is durable; the replacement
  reads the settled value during replay.
- **Repeated identical settlement.** The stored outcome is returned unchanged.
- **Conflicting settlement.** The first settlement wins. A later resolve,
  reject, or different value returns the already-recorded promise and does not
  change it. Compare the returned `state` and `value` when the caller needs to
  detect that it lost a race.
- **Previously recorded waits.** The helper uses the same external tag and
  ID-addressed promise as the hand-built `SleepEffect`, and does not consume a
  sequence number. Existing waits resume through `ctx.external(id)`.

## Receiving is suspending, not waiting

```ts
const msg = yield* ctx.external<Inbound>(`${actorId}/inbox/${slot}`);
```

At this line the worker sends `task.suspend`, the server registers a callback
on the slot promise, and the process is free. No task is leased, no memory is
held, nothing polls. When somebody settles that slot, the server publishes an
execute message and any worker in the group picks the conversation back up.

"The actor is alive" is never true here, and nothing depends on it being true.

## State is the replay, not a variable

```ts
const messages: Message[] = [];
```

There is no persisted state object. On every resume the engine re-runs the
generator from the top, and each already-settled child (the mailbox slots, the
model calls) is read back from the promise store instead of re-executed. The
array rebuilds itself in the right order, with zero extra model calls. The
promise log is the state.

The practical consequence: what you push into that array must come from a
`yield*`, never from an ambient read. A `Date.now()` or a database fetch in the
generator body would produce a different array on replay.

## Streaming is a side channel

```ts
for await (const delta of response.textStream) {
  text += delta;
  publish({ type: "token", slot, attempt: c.attempt, delta });
}
return text;
```

Only `return text` is durable. Deltas are a NATS publish
(`agent.<id>.events`), at most once, with no replay. This is a decision, not a
limitation: making every token durable would put one promise per token in the
store.

What it costs you:

- **A retry re-streams.** If the step throws halfway, the next attempt streams
  the whole answer again. Events carry `(slot, attempt, seq)` so a client can
  reset its buffer when `attempt` changes.
- **A crash mid-stream loses the tail.** The step never settled, so on resume
  the model is called again from the start of that turn. Earlier turns are not
  re-streamed, because their steps are already checkpointed.
- **A client that connects late sees nothing.** Backfill has to come from the
  durable side: read the settled step promises for the turns it missed.

Swapping the sample's fake generator for a real model call changes nothing else
about the shape:

```ts
const streamTurn = async (c: Context, raw: unknown) => {
  const messages = raw as Message[];
  const response = streamText({ model: openai("gpt-5"), messages });
  for await (const delta of response.textStream) publish({ type: "token", delta });
  return await response.text;
};
```

## Production shape

The sample above is deliberately the smallest thing that works: one execution,
a hard loop bound, one sender. Three changes turn it into something shippable,
all of them in
[docs/samples/agent-actor-generations.ts](samples/agent-actor-generations.ts).

### Generations replace the infinite loop

Replay cost grows with the number of children in one execution, so an actor
that runs forever inside one promise gets slower with every message. Bound the
loop instead, and make the last act of a generation the start of its successor:

```ts
const nextId: string = yield* ctx.step<string>(continueAsNew, {
  actorId: args.actorId,
  generation: args.generation + 1,
  cursor: args.cursor + TURNS_PER_GENERATION,
  messages,
});
```

`support-42/gen/0` handles slots 0 and 1, then `support-42/gen/1` picks up at
slot 2 with the transcript in its argument. Senders never learn about
generations; they address `support-42/inbox/<n>` and nothing else. On a real
server `continueAsNew` is one call:

```ts
await client.workflows.start(generationId(actorId, generation), "chatAgent", [next]);
```

Pick the generation size by what a resume costs: every extra turn in a
generation is two more promise reads on every subsequent wake-up. Tens, not
thousands. This is also where compaction belongs, since the transcript travels
in the argument of the next generation.

### A deadline instead of `NEVER`

Give the slot a real `timeoutAt` and the receive throws when it passes. That
is the idle path: catch it and roll over to the next generation rather than
parking a suspended execution forever. The deadline has to be computed in a
step (a leaf function, where non-determinism is legal) and passed into the
generation as an argument:

```ts
const inbound = yield* ctx.external<Inbound>(id, {
  timeoutAt: args.deadlineAt,
});
```

Slot deadlines are also mailbox retention. A slot promise that times out is a
message that can never be delivered, so the generation deadline and the window
a sender may write into are the same number.

### Slot claiming with concurrent senders

With one sender, `slot = n + 1` is enough. With several, first-write-wins settle
gives you FIFO with no lock, and the settled slots double as the dedup record
for `msgId`:

```ts
const settled = await client.waits.resolve(id, body);
const claimed = defaultCodec.decode(settled.value) as Inbound;
if (claimed.msgId !== body.msgId) continue;                       // someone else's slot
if (!samePayload(claimed, body)) throw new MessageIdConflictError(body.msgId);
return n;                                                          // ours, new or earlier
```

Two senders racing for slot `n` both create it (same promise) and both try to
settle it; the second settle returns the existing value, the loser sees a
`msgId` that is not its own and moves to `n + 1`.

The scan reads settled slots instead of skipping them, which gives the sender
its idempotency:

- **Retry of the same `msgId` and payload** (for example after a lost reply)
  finds its own earlier slot and returns that slot number. Nothing is delivered
  twice.
- **Same `msgId`, different payload** throws `MessageIdConflictError`. The first
  payload stays in the slot; the caller has to choose a new id.

The full `send` is in
[docs/samples/agent-actor-mailbox.ts](samples/agent-actor-mailbox.ts). It
rescans from slot 0 on every send, which is fine for a demo and quadratic in
production. Cache the cursor per sender for new ids and treat a mismatch as
"advance", but keep the full scan (or a receipt promise per `msgId`) for the
retry path, because a retry has to find its earlier slot.

## A message that lands mid-turn

When the workflow tries to suspend against an already-settled promise, the
server can return `300` with the settled children. The [TypeScript worker](../src/worker.ts)
decodes that preload and continues immediately on the same lease.

For a workflow mailbox that needs multiple messages, use the
[signal inbox](../../../docs/signal-inbox.md). For example, a client can
send an approval before the workflow starts.

```ts
await client.signals.send({
  inbox, signal: "approval", messageId: "review-1", payload: { decision: "approved" },
});
worker.register("review", function* (ctx) {
  yield* ctx.signalBind(inbox, 1);
  const delivery = yield* ctx.signalReceive<{ decision: string }>(
    inbox, "approval", { generation: 1, cursor: 0 },
  );
  return delivery.message?.payload;
});
```

The [live workflow test](../test/signalInboxE2E.test.ts) starts a worker
and checks delivery of the buffered message. Signal order is per inbox and
signal name. Actor steering is scoped to one invocation, and the handler
chooses when to read and checkpoint its instructions.

## Naming the rest of the actor surface

The mailbox wait and its settlement now have public names:
`ctx.external(id, { timeoutAt })` and `client.waits.resolve()` /
`client.waits.reject()`. Other actor operations still need names:

- `ctx.continueAsNew(args)`, which today is a step that closes over a client and
  picks its own promise id.
- A published subject convention for the non-durable event channel, so clients
  do not each invent `agent.<id>.events`.

None of these change the state machine. They are SDK surface over behavior the
server already has.
