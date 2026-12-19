# Durable signal inbox

Status: engine capability `signal.inbox.v1`.

## Scope

A logical signal inbox keeps named, repeated messages for one workflow across
worker replacements and generation rollover. It is separate from promises:
promises model one settlement, while an inbox models an ordered stream of
messages per signal name.

The operations are NATS envelope kinds and run through the same origin CAS
pipeline as promise and task mutations. They are additive. Callers that do not
send these kinds see no behavior change. The same operations are exposed over
Connect-RPC as `durable_nats.v1.SignalService/Send`, `/Receive`, `/Bind`,
`/Receipt`, and `/Close`, with request and response messages in
`proto/durable_nats/v1/signal.proto`.

The engine advertises `signal.inbox.v1` in `engine.info` capabilities. A
capability describes the responding instance only.

## Identity and order

A message is identified by `(inbox, signal, messageId)` inside one origin. The
first accepted payload owns that identity for the logical inbox's retained
life, including after rollover and terminal compaction.

Sequences are assigned per signal in the state write that commits the send.
Two concurrent sends therefore receive distinct, consecutive sequences in
committed order, and a retried send never consumes a new sequence. There is no
ordering guarantee across different signal names.

The receive cursor is logical-inbox state, not generation state. A new
generation continues from the first unconsumed sequence, so an accepted but
unconsumed message crosses rollover exactly once.

## Receipts

Every send returns a receipt, including idempotent retries and conflicts. A
receipt has these fields:

| Field | Meaning |
| --- | --- |
| `inbox`, `signal`, `messageId` | Deduplication identity. |
| `sequence` | Per-signal committed-send sequence, starting at 1. |
| `state` | `accepted`, `delivered`, or `expired`. |
| `payloadHash` | SHA-256 of the canonical payload encoding, with header names sorted. |
| `timeoutAt` | Accepted deadline, when supplied. |
| `acceptedAt` | Engine time of the committing send. |
| `deliveredAt` | Engine time of the first consume, when delivered. |
| `deliveryCount` | One after the first consume. Replay reads do not increase it. |
| `generation` | Active generation when the send committed, or 0 before the first receive binds a generation. |

`accepted` means queued and not consumed. `delivered` means a receive has
consumed the message. `expired` means the deadline passed before consumption.
A receipt remains readable after terminal payload compaction.

## Operations

All requests and responses use the normal envelope:

```json
{
  "kind": "signal.send",
  "head": {
    "corrId": "c-1",
    "version": "2026-04-01",
    "workflow:origin": "orders"
  },
  "data": {
    "inbox": "order-42",
    "signal": "approval",
    "messageId": "approval-7",
    "payload": { "data": "eyJvayI6dHJ1ZX0=" },
    "timeoutAt": 1700000060000
  }
}
```

### `signal.send`

Request fields:

| Field | Required | Meaning |
| --- | --- | --- |
| `inbox` | yes | Logical inbox name. |
| `signal` | yes | Named signal within the inbox. |
| `messageId` | yes | Caller idempotency identity within the signal. |
| `payload` | no | A `Value` object with optional `data` and `headers`. Defaults to `{}`. |
| `timeoutAt` | no | Absolute epoch-millisecond deadline. `deadline` is accepted as an alias. |
| `generation` | no | Explicit generation address. Any value other than the active generation is refused. |
| `inboxCapacity` | no | Queue capacity set when the inbox is created. Default 1024. |
| `signalCapacity` | no | Per-signal queue capacity set when the inbox is created. Default 256. |

Success returns status 200 with `data.receipt`, `data.duplicate`, and
`data.activeGeneration`. `duplicate` is true when the same identity and payload
were already accepted. The response carries the original sequence and the
current delivery state.

Errors:

| Status | `data.code` | Meaning | Mutation |
| --- | --- | --- | --- |
| 409 | `conflict` | Same identity, different payload hash. `data.receipt` is the original receipt. | None. |
| 409 | `workflow_finished` | New message id for a terminal logical run. | None. |
| 409 | `generation_closed` | Explicit generation is not active. `data.activeGeneration` is returned. | None. |
| 410 | `expired` | New message id arrived after `timeoutAt`. | None. |
| 429 | `inbox_full` | Inbox or per-signal capacity is full. `data.retryable` is true. | None; no sequence consumed. |

Capacity counts accepted, unconsumed, unexpired messages. Consuming or
expiring a message frees capacity. Dedupe records and payloads retained for
replay do not count against capacity.

Over Connect-RPC the typed error maps to a Connect error code:
`inbox_full` becomes `resource_exhausted` (HTTP 429), `expired` becomes
`failed_precondition` (HTTP 400), and `conflict`, `workflow_finished`, and
`generation_closed` become `already_exists` (HTTP 409). The error also
carries a `durable_nats.v1.SignalErrorDetail` in its `details` array with
the same `code`, `message`, `receipt`, `retryable`, and `activeGeneration`
fields as the NATS data, plus `taskId` for a bind conflict. SDKs use the
typed detail first and fall back to the legacy formatted message when
talking to an older engine that does not attach it.

### `signal.receive`

Request fields:

| Field | Required | Meaning |
| --- | --- | --- |
| `inbox` | yes | Logical inbox name. |
| `signal` | yes | Named signal to consume. |
| `taskId` | when `wait` is true | Workflow task performing the receive. `id` is accepted as an alias. |
| `version` | when `wait` is true | The task acquisition version. |
| `generation` | no | Generation performing the receive. Defaults to the active generation, or 1 for a new inbox. |
| `cursor` | no | Zero-based consume position for this generation and signal. Defaults to 0. |
| `wait` | no | When true and no message is available, suspend the task until a send arrives. Default false. |

Success returns status 200 with `data.message`, `data.waiting`,
`data.replay`, and `data.activeGeneration`. `data.message` is a receipt plus
the `payload`, or null when no message is available.

The `(generation, signal, cursor)` assignment is replay-stable. Repeating the
same receive returns the same message with `replay: true` and does not increase
`deliveryCount`. A new generation starts at cursor 0 and consumes the logical
cursor's next unconsumed message, including messages carried across rollover.
An old-generation receive without an existing assignment returns
`generation_closed`.

When `wait` is true and the queue is empty, the task must be acquired at the
supplied version. The engine registers a waiter and suspends the task. The
next accepted send for that signal returns the task to pending and records an
execute intent. The woken workflow repeats the same receive and consumes the
message.

A receive that advances an active generation to a newer one requires `taskId`
and returns 400 without it. Rollover wakes the previous generation's waiters
so their next receive observes `generation_closed`.

### `signal.bind`

Request fields:

| Field | Required | Meaning |
| --- | --- | --- |
| `inbox` | yes | Logical inbox name. |
| `generation` | yes | Generation to activate or confirm. Must be 1 or greater. |
| `taskId` | yes | Workflow task that owns the generation. |

Bind is the non-consuming handoff operation. A generation greater than the
active generation activates it and binds the task, creating the inbox when
needed. A generation lower than the active generation returns
`generation_closed` with `activeGeneration`. At the active generation, an
unbound inbox binds the task, the same task is an idempotent 200, and a
different bound task returns `conflict`. A terminal inbox returns
`workflow_finished`.

Success returns 200 with `data.inbox`, `data.activeGeneration`, and
`data.taskId`. Bind never consumes a message, advances a cursor, or assigns a
sequence. Activating a newer generation wakes the previous generation's
waiters so their next receive observes `generation_closed`.

### `signal.receipt`

Reads the retained receipt for `(inbox, signal, messageId)`. It returns 404
when no such dedupe record exists. The read is safe to repeat and does not
create state. Expiry projection runs before the read, so an accepted message
whose deadline has passed is reported as `expired`.

### `signal.close`

Marks the logical inbox terminal and compacts payloads immediately. It is the
explicit form of the terminal transition that the engine also applies when the
active generation's bound task root settles. Repeating close returns 200 with
`state: "terminal"`. Close wakes waiting tasks so their next receive observes
`workflow_finished`.

## Retention and compaction

While the logical run is open, accepted messages retain their payload until
terminal state so every generation can replay its own receives. Terminal
state removes payloads and message indexes but keeps one compact dedupe record
per accepted message. That record carries the sequence, payload hash, state,
deadline, timestamps, and delivery count. It is retained for the rest of the
origin state's retained life.

After compaction, a retry of an accepted id returns the original receipt and
does not recreate payload or change the active generation. Historical replay
of a compacted receive is not possible.

## Expiry

A send whose `timeoutAt` is at or before the engine's current time returns
`expired` and appends nothing. An accepted message that reaches its deadline
while queued is never delivered: the receive cursor skips it, capacity is
released, and receipt reads report `expired` with `deliveryCount` 0.

## Rollover

The predecessor calls `signal.bind` for its successor before settling its own
root. Bind activates the successor generation and binds the successor task
while the predecessor is still live, so terminal projection tracks the
successor instead of compacting the inbox when the predecessor root settles.
The successor then receives carried messages with its own generation and
cursor. Skipping the bind leaves the predecessor as the bound task, so settling
it makes the logical inbox terminal and the successor receives
`workflow_finished`.

Receiving with a generation greater than the active generation activates the
new generation and binds it to the supplied task. The logical receive cursor
is unchanged, so unconsumed messages carry forward. Sends without an explicit
generation always address the active logical inbox. Sends that name an older
or future generation return `generation_closed` with `activeGeneration`.

The logical run becomes terminal when the active generation's bound task root
settles. Settling an older generation after rollover does not terminate the
inbox.

## Evidence

The executable coverage is [signal inbox tests](../tests/signal_inbox_test.rs)
and [signal wire vectors](../tests/signal_wire_vectors_test.rs). The wire
vectors live in `conformance/wire_vectors.json` under `signalVectors`; error
decisions live in `conformance/errors/decisions.json`.
