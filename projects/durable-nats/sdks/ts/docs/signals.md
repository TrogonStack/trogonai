# Signal inbox

A durable signal inbox keeps named, repeated messages for one workflow across
worker replacements and generation rollover. It is separate from promises:
a promise models one settlement, while an inbox models an ordered stream of
messages per signal name.

The engine advertises the `signal.inbox.v1` capability. The operations use the
same origin CAS pipeline as promise and task mutations, and they are available
over both NATS envelopes and the Connect `SignalService`.

## Identity and order

A message is identified by `(inbox, signal, messageId)` inside one origin.
The first accepted payload owns that identity for the retained life of the
logical inbox, including after rollover and terminal compaction.

Sequences are assigned per signal in the state write that commits the send.
Two concurrent sends therefore receive distinct, consecutive sequences in
committed order, and a retried send never consumes a new sequence. There is no
ordering guarantee across different signal names.

The receive cursor is logical-inbox state, not generation state. A new
generation continues from the first unconsumed sequence, so an accepted but
unconsumed message crosses rollover exactly once.

## Client API

Accessed through `client.signals`. Payloads are encoded with the client codec
on send and decoded on receive.

```ts
const sent = await client.signals.send({
  inbox: "order-42",
  signal: "approval",
  messageId: "approval-7",
  payload: { approved: true },
  timeoutAt: Date.now() + 60_000, // optional deadline
});

// sent.receipt: sequence, state, payloadHash, timestamps, deliveryCount
// sent.duplicate: false the first time, true for an idempotent retry
// sent.activeGeneration: active generation after the send
```

### `client.signals.send(opts)`

`SignalSendOptions`:

| Field | Type | Required | Description |
|---|---|---|---|
| `inbox` | `string` | yes | Logical inbox name |
| `signal` | `string` | yes | Named signal within the inbox |
| `messageId` | `string` | yes | Caller idempotency identity within the signal |
| `payload` | `unknown` | no | Application payload; defaults to `{}` |
| `timeoutAt` | `number` | no | Absolute epoch-millisecond deadline |
| `generation` | `number` | no | Explicit generation address; non-active generations are refused |
| `inboxCapacity` | `number` | no | Queue capacity set when the inbox is created; default 1024 |
| `signalCapacity` | `number` | no | Per-signal queue capacity set when the inbox is created; default 256 |

Returns `SignalSendResult`:

```ts
interface SignalSendResult {
  receipt: SignalReceipt;
  duplicate: boolean;
  activeGeneration: number;
}
```

Retrying the same identity and payload returns the original receipt with
`duplicate: true`. A different payload for the same identity fails with
`signalErrorCode(error) === "conflict"` and leaves the first payload
authoritative.

### `client.signals.receive(opts)`

Consumes the next message for a signal.

| Field | Type | Required | Description |
|---|---|---|---|
| `inbox` | `string` | yes | Logical inbox name |
| `signal` | `string` | yes | Named signal to consume |
| `taskId` | `string` | when `wait` is true | Workflow task performing the receive |
| `version` | `number` | when `wait` is true | Task acquisition version |
| `generation` | `number` | no | Generation performing the receive; must be 1 or greater when supplied; defaults to active |
| `cursor` | `number` | no | Zero-based consume position; defaults to 0 |
| `wait` | `boolean` | no | Suspend the task until a send arrives |

```ts
const received = await client.signals.receive<{ approved: boolean }>({
  inbox: "order-42",
  signal: "approval",
  generation: 2,
  cursor: 0,
});

if (received.message !== null) {
  process.stdout.write(`${received.message.payload.approved}\n`);
}
```

The `(generation, signal, cursor)` assignment is replay-stable. Repeating the
same receive returns the same message with `replay: true` and does not
increase `deliveryCount`. A new generation starts at cursor 0 and consumes the
logical cursor's next unconsumed message, including messages carried across
rollover.

`received.message` is `null` when no message is available. `waiting` is true
when `wait` registered a waiter and the engine suspended the task.
`compacted` is true when a replay observes a terminal inbox whose payload has
been removed; `received.receipt` still carries the retained receipt. A success
reply whose `message` is neither null nor a valid delivery throws a malformed
reply error instead of reading as an empty queue.

### `client.signals.bind(opts)`

Binds a generation to the workflow task that owns it. This is the
non-consuming handoff operation used during rollover.

```ts
const bound = await client.signals.bind({
  inbox: "order-42",
  generation: 2,
  taskId: "order-42-task",
});
// bound.inbox, bound.activeGeneration, bound.taskId
```

A greater generation activates it and binds the task. A lower generation
returns `generation_closed`. At the active generation, an unbound inbox binds
the task, the same task is an idempotent 200, and a different bound task
returns `conflict`. A terminal inbox returns `workflow_finished`. `generation`
must be a positive integer, and the client rejects 0 before sending.

### `client.signals.receipt(opts)`

Reads the retained receipt for `(inbox, signal, messageId)`. It is safe to
repeat and does not create state. It returns 404 when no dedupe record exists.
Expiry projection runs before the read, so an accepted message whose deadline
has passed is reported as `expired`.

```ts
const { receipt, activeGeneration } = await client.signals.receipt({
  inbox: "order-42",
  signal: "approval",
  messageId: "approval-7",
});
```

### `client.signals.close(opts)`

Marks the logical inbox terminal and compacts payloads immediately. Repeating
close returns `state: "terminal"`. The compact dedupe records remain readable
through `receipt()` and idempotent retries of accepted message IDs.

```ts
await client.signals.close({ inbox: "order-42" });
```

## Workflow context

A running workflow can bind and receive from its own inbox with generator
methods. Both are replay-safe: a receive uses the replay-stable
`(generation, signal, cursor)` assignment, so keep the cursor explicit.

```ts
function* approveOrder(ctx: Context) {
  yield* ctx.signalBind("order-42", 2);
  const delivery = yield* ctx.signalReceive<{ approved: boolean }>(
    "order-42",
    "approval",
    { generation: 2, cursor: 0 },
  );
  return delivery.message?.payload.approved === true ? "ship" : "cancel";
}
```

`ctx.signalReceive` also accepts `wait: true`. The engine registers a waiter,
suspends the task, and returns it to pending when a send arrives. The worker
recognizes that the engine already suspended the task and does not send
`task.suspend`. Use the same generation and cursor when the workflow runs
again so it consumes the same assignment. A read-only replay stops at either
signal call with a `new-effect` outcome and never sends it.

## Receipts

Every send returns a receipt, including idempotent retries and conflicts.

| Field | Meaning |
| --- | --- |
| `inbox`, `signal`, `messageId` | Deduplication identity |
| `sequence` | Per-signal committed-send sequence, starting at 1 |
| `state` | `accepted`, `delivered`, or `expired` |
| `payloadHash` | SHA-256 of the canonical payload encoding |
| `timeoutAt` | Accepted deadline, when supplied |
| `acceptedAt` | Engine time of the committing send |
| `deliveredAt` | Engine time of the first consume, when delivered |
| `deliveryCount` | One after the first consume; replay reads do not increase it |
| `generation` | Active generation when the send committed, or 0 before the first receive binds a generation |

## Errors

Signal refusals preserve the engine status on both transports. Use
`signalErrorCode(error)` to read the engine `data.code`:

| `data.code` | Status | Meaning |
| --- | --- | --- |
| `conflict` | 409 | Same identity, different payload; `data.receipt` is the original receipt on both transports |
| `workflow_finished` | 409 | New message id for a terminal logical run |
| `generation_closed` | 409 | Explicit generation is not active; `data.activeGeneration` is returned |
| `expired` | 410 | New message id arrived after `timeoutAt` |
| `inbox_full` | 429 | Inbox or per-signal capacity is full; `data.retryable` is true |

NATS replies carry `data.code` directly. Connect engines attach a typed
`durable_nats.v1.SignalErrorDetail` containing the same code, message,
receipt, retryable flag, and active generation. The SDK prefers that detail
and falls back to the legacy formatted message for older Connect engines, so
a `correct_request` decision for `expired` or `generation_closed` is
identical on both transports. A missing receipt read returns 404.

The `errorDecisions` conformance test drives every signal row on both
transports. `signalErrorCode` is exported for application error handling.

## Local backend

`Client.local()` does not implement the signal inbox and rejects these
operations with `LocalUnsupportedOperationError`. Use `Client.connect()` with
the real engine for signal workflows, or inject a fake `Network` when testing
application code.

## Live coverage

`test/signalInboxE2E.test.ts` runs against the real engine binary. It covers
send, receipt, bind, receive, replay, duplicate send, close, an inbox-full
refusal, the workflow-context bind/receive path, and the waiter wake-up when
a send arrives after a workflow suspended in `signalReceive({ wait: true })`.
The test is skipped unless
`DURABLE_NATS_E2E=1`; set `DURABLE_NATS_E2E_BINARY` to the absolute
`target/debug/durable-nats` path.
