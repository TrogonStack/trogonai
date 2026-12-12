# Durable signal inbox

A durable signal inbox keeps named, repeated messages for one logical
workflow across worker replacements and generation rollover. It is separate
from promises: a promise settles once, while an inbox accepts repeated
messages and consumes them through a logical cursor.

The engine advertises the `signal.inbox.v1` capability
(`SIGNAL_INBOX_CAPABILITY`). The operations use the same origin commit path
as promise and task mutations and are available over NATS envelopes and the
Connect `SignalService`.

The wire contract is [docs/signal-inbox.md](../../../../docs/signal-inbox.md).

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

Access the operations through `client.signals`. Payloads are encoded with the
client codec on send and decoded on receive.

```python
sent = await client.signals.send(
    inbox="order-42",
    signal="approval",
    message_id="approval-7",
    payload={"approved": True},
    timeout_at=1_700_000_060_000,  # optional absolute epoch milliseconds
)

# sent.receipt: sequence, state, payload_hash, timestamps, delivery_count
# sent.duplicate: False the first time, True for an idempotent retry
# sent.active_generation: active generation after the send
```

`SignalSendOptions` can be passed instead of keyword arguments:

```python
from durable_nats_sdk import SignalSendOptions

sent = await client.signals.send(
    SignalSendOptions(
        inbox="order-42",
        signal="approval",
        message_id="approval-7",
        payload={"approved": True},
        timeout_at=1_700_000_060_000,
        generation=2,
        inbox_capacity=1024,
        signal_capacity=256,
    )
)
```

Retrying the same identity and payload returns the original receipt with
`duplicate=True`. A different payload for the same identity fails with
`signal_error_code(error) == "conflict"` and leaves the first payload
authoritative.

### `client.signals.receive(...)`

Consumes the next message for a signal.

| Argument | Required | Description |
| --- | --- | --- |
| `inbox` | yes | Logical inbox name |
| `signal` | yes | Named signal to consume |
| `task_id` | when `wait=True` | Workflow task performing the receive |
| `version` | when `wait=True` | Task acquisition version |
| `generation` | no | Generation performing the receive; must be 1 or greater when supplied; defaults to active |
| `cursor` | no | Zero-based consume position; defaults to 0 |
| `wait` | no | Suspend the task until a send arrives |

```python
received = await client.signals.receive(
    inbox="order-42",
    signal="approval",
    generation=2,
    cursor=0,
)

if received.message is not None:
    print(received.message.payload["approved"])
```

The `(generation, signal, cursor)` assignment is replay-stable. Repeating the
same receive returns the same message with `replay=True` and does not increase
`delivery_count`. A new generation starts at cursor 0 and consumes the logical
cursor's next unconsumed message, including messages carried across rollover.

`received.message` is `None` when no message is available. `waiting` is true
when `wait` registered a waiter and the engine suspended the task.
`compacted` is true when a replay observes a terminal inbox whose payload has
been removed; `received.receipt` still carries the retained receipt.

### `client.signals.bind(...)`

Binds a generation to the workflow task that owns it. This is the
non-consuming handoff operation used during rollover.

```python
bound = await client.signals.bind(
    inbox="order-42",
    generation=2,
    task_id="order-42-task",
)
# bound.inbox, bound.active_generation, bound.task_id
```

`generation` must be a positive integer. The client raises `ValueError` for 0
before sending anything, and so do `ctx.signal_bind` and `ctx.signal_receive`.

A greater generation activates it and binds the task. A lower generation
returns `generation_closed`. At the active generation, an unbound inbox binds
the task, the same task is an idempotent success, and a different bound task
returns `conflict`. A terminal inbox returns `workflow_finished`.

### `client.signals.receipt(...)`

Reads the retained receipt for `(inbox, signal, messageId)`. It is safe to
repeat and does not create state. It returns 404 when no dedupe record exists.
Expiry projection runs before the read, so an accepted message whose deadline
has passed is reported as `expired`.

```python
result = await client.signals.receipt(
    inbox="order-42", signal="approval", message_id="approval-7"
)
```

### `client.signals.close(...)`

Marks the logical inbox terminal and compacts payloads immediately. Repeating
close returns `state == "terminal"`. Compact dedupe records remain readable
through `receipt()` and idempotent retries of accepted message IDs.

```python
await client.signals.close(inbox="order-42")
```

## Workflow context

A running generator workflow can bind and receive from its own inbox. The
engine supplies the task ID from the current lease to `signal_bind`, and the
task ID and acquisition version to `signal_receive`.

```python
def approve_order(ctx):
    yield ctx.signal_bind("order-42", 2)
    delivery = yield ctx.signal_receive(
        "order-42",
        "approval",
        generation=2,
        cursor=0,
        wait=True,
    )
    return delivery.message.payload["approved"] is True
```

When `wait=True` and the queue is empty, the engine registers a waiter and
suspends the task. The worker recognizes that suspension and does not send a
second `task.suspend`. The next accepted send for that signal makes the task
pending again; the replayed receive consumes the message. Use the same
generation and cursor when the workflow runs again so it observes the same
assignment.

Signal calls are live effects. A read-only replay stops at them with a
`NewEffect` outcome rather than sending the operation.

## Receipts

Every send returns a receipt, including idempotent retries and conflicts.

| Field | Meaning |
| --- | --- |
| `inbox`, `signal`, `message_id` | Deduplication identity |
| `sequence` | Per-signal committed-send sequence, starting at 1 |
| `state` | `accepted`, `delivered`, or `expired` |
| `payload_hash` | SHA-256 of the canonical payload encoding |
| `timeout_at` | Accepted deadline, when supplied |
| `accepted_at` | Engine time of the committing send |
| `delivered_at` | Engine time of the first consume, when delivered |
| `delivery_count` | One after the first consume; replay reads do not increase it |
| `generation` | Active generation when the send committed, or 0 before the first receive binds a generation |

## Errors

Signal refusals preserve the engine status on both transports. Use
`signal_error_code(error)` to read the engine `data.code`:

| `data.code` | Status | Meaning |
| --- | --- | --- |
| `conflict` | 409 | Same identity, different payload; `data.receipt` is the original receipt on NATS |
| `workflow_finished` | 409 | New message id for a terminal logical run |
| `generation_closed` | 409 | Explicit generation is not active; `data.activeGeneration` is returned on NATS |
| `expired` | 410 | New message id arrived after `timeoutAt` |
| `inbox_full` | 429 | Inbox or per-signal capacity is full; `data.retryable` is true on NATS |

NATS replies carry `data.code` directly. Connect error messages carry the
engine code, and the SDK validates the Connect code and HTTP status before
mapping the refusal back to the same engine status. `expired` is HTTP 400
`failed_precondition` on the Connect wire but 410 in the SDK on both
transports. A Connect code that does not match its HTTP status, an unknown
Connect code, or an unknown engine code is an ambiguous reply rather than a
signal refusal.

A missing receipt read returns 404. Connect signal errors do not carry the
original receipt, retryable flag, or active generation; use `receipt()` to
recover the original receipt after a conflict over HTTP.

The shared error decision test drives every signal row on both transports.
`expired` and `generation_closed` are `correct_request` decisions on both
transports.

## Local backend

`Client.local()` does not implement the signal inbox. Each signal operation
raises `UnsupportedLocalOperationError` with the matching `LocalCapability`
and never returns a success response. Use `Client.connect()` with the real
engine, or inject a fake `Network` when testing application code.

## Live coverage

`tests/test_signal_live.py` runs against the real engine binary. It covers
send, receipt, bind, receive with replay, duplicate send, close, a waiting
receive woken by a send, and the expired and conflict refusals on both
transports. The test is skipped unless `DURABLE_NATS_E2E=1`; set
`DURABLE_NATS_E2E_BINARY` to use a binary outside the checkout.
