# Durable signal inbox

The signal inbox is an ordered stream of named messages for one logical
workflow. It is separate from promises: a promise settles once, while an
inbox accepts repeated messages across worker replacements and generation
rollover. The engine advertises it as `signal.inbox.v1`
(`SIGNAL_INBOX_CAPABILITY`).

The wire contract is [docs/signal-inbox.md](../../../../docs/signal-inbox.md).

## Caller API

`client.signals()` returns a cheap `SignalClient` that shares the client
transport. It is available on the Connect/HTTP path and on NATS through
`Client::with_network`. The in-process `Client::local()` backend does not
implement signals.

```rust
use durable_nats_sdk::client::{Client, ClientConfig};
use durable_nats_sdk::signals::{
    SignalBindOptions, SignalReceiveOptions, SignalSendOptions,
};
use durable_nats_sdk::wire::Value;

let client = Client::connect(ClientConfig::new(
    "nats://127.0.0.1:4222",
    "http://127.0.0.1:8080",
))
.await?;
let signals = client.signals();

let sent = signals
    .send(
        SignalSendOptions::new("order-42", "approval", "approval-7")
            .payload(Value {
                headers: None,
                data: Some("eyJvayI6dHJ1ZX0".to_owned()),
            })
            .timeout_at(1_700_000_060_000),
    )
    .await?;
assert_eq!(sent.receipt.sequence, 1);

let receipt = signals.receipt("order-42", "approval", "approval-7").await?;
assert_eq!(receipt.receipt.state, "accepted");

signals
    .bind(SignalBindOptions::new("order-42", 1, "task-a"))
    .await?;

let received = signals
    .receive(
        SignalReceiveOptions::new("order-42", "approval")
            .generation(1)
            .cursor(0),
    )
    .await?;
if let Some(message) = received.message {
    assert_eq!(message.receipt.delivery_count, 1);
}

signals.close("order-42").await?;
# Ok::<(), durable_nats_sdk::error::ClientError>(())
```

### Identity and order

A message is identified by `(inbox, signal, messageId)` inside the client's
origin. The first accepted payload owns that identity for the retained life
of the logical inbox. Sequences are assigned per signal in the committing
state write. There is no ordering guarantee across signal names.

A send with the same identity and payload returns the original receipt with
`duplicate = true`. A different payload returns a `conflict` error. The
receive cursor is logical-inbox state, not generation state, so an accepted
but unconsumed message crosses rollover exactly once.

### Receipts

`SignalReceipt` reports `state` as `accepted`, `delivered`, or `expired`,
plus `sequence`, `payload_hash`, `accepted_at`, optional `timeout_at` and
`delivered_at`, `delivery_count`, and the send `generation`. Receipts remain
readable after terminal payload compaction.

### Errors

Signal refusals are `ClientError::ServerReply` when the engine returns a
structured `data` object. `data_code()` returns the engine code, and
`server_reply_data()` returns the full payload:

| Code | Status | Meaning |
| --- | --- | --- |
| `conflict` | 409 | Same identity, different payload. `data.receipt` is the original receipt. |
| `workflow_finished` | 409 | New message or bind on a terminal logical run. |
| `generation_closed` | 409 | Explicit generation is not active. `data.activeGeneration` is present. |
| `expired` | 410 | New message arrived after `timeoutAt`. |
| `inbox_full` | 429 | Inbox or per-signal capacity is full. `data.retryable` is true. |

NATS replies carry the structured data directly. Connect engines attach a
typed `durable_nats.v1.SignalErrorDetail` with the same `code`, `message`,
`receipt`, `retryable`, `activeGeneration`, and `taskId` fields. The SDK
prefers that detail, so `data_code()` and the status match on both
transports; `expired` is HTTP 400 on the wire and 410 in the SDK error. When
talking to an older Connect engine without details, the SDK falls back to
the legacy `"<operation> failed: <code>: <detail>"` message format.

`signal_receipt_missing` and `signal_close` on an unknown inbox are
status-only 404 errors, surfaced as `ClientError::ServerError`.

## Workflow API

A running task can bind and receive through its `Context`:

```rust
use durable_nats_sdk::signals::SignalReceiveOptions;

client.register("approval-workflow", |ctx, _args| async move {
    ctx.signal_bind("order-42", 1).await?;
    let received = ctx
        .signal_receive(
            SignalReceiveOptions::new("order-42", "approval")
                .generation(1)
                .cursor(0)
                .wait(true),
        )
        .await?;
    let message = received.message.expect("message after wake");
    Ok(message.payload)
});
```

`Context::signal_bind(inbox, generation)` binds the current lease's task ID.
`Context::signal_receive(options)` fills the task ID and acquisition version
from the current lease. When `wait` is true and the queue is empty, the
engine suspends the task and the call returns a suspension error. The next
accepted send for that signal makes the task pending again; the replayed
receive consumes the message. A non-waiting receive returns
`message = None` when the queue is empty. Generations start at 1:
`SignalClient::bind`, `SignalClient::receive`, and the `Context` helpers reject
generation 0 with `ClientError::InvalidRequest` before sending anything.

Signal calls are live effects. A read-only replay stops at them, and a
workflow that uses them must keep its generation and cursor choices stable
across replay.

## Rollover

The predecessor binds its successor before settling its own root:

```rust
ctx.signal_bind("order-42", successor_generation).await?;
```

Binding a newer generation activates it and wakes the previous generation's
waiters. Their next receive observes `generation_closed`. Receiving with a
generation greater than the active one also activates it and requires the
task ID, which the `Context` API supplies.

## Retention

Open inboxes retain payloads until terminal state. Close, or settling the
active generation's bound task root, compacts payloads and message indexes
while keeping one compact dedupe receipt per accepted message. Capacity
counts accepted, unconsumed, unexpired messages; consuming or expiring a
message frees capacity.
