# Durable signal inbox

A signal inbox is an ordered stream of named messages for one logical
workflow. It is separate from promises: a promise settles once, while an
inbox accepts repeated messages across worker replacements and generation
rollover. The engine advertises the capability as `signal.inbox.v1`.

The operations are available over the Connect transport and the NATS request
transport. The local in-process backend does not implement them.

## Identity and order

A message is identified by `{inbox, signal, message_id}` inside one origin.
The first accepted payload owns that identity for the retained life of the
logical inbox. Sequences are assigned per signal in the committing state
write. There is no ordering guarantee across signal names.

A send with the same identity and payload returns the original receipt with
`duplicate: true`. A different payload returns a structured `conflict`
error. The receive cursor is logical-inbox state, not generation state, so an
accepted but unconsumed message crosses rollover exactly once.

## Client API

The API is `DurableNats.Signals`. It uses Connect by default; pass
`transport: :nats` to use the NATS request transport.

Payloads are wire values. Use `DurableNats.Codec.encode/1` for application
terms:

```elixir
payload = DurableNats.Codec.encode(%{approved: true})

{:ok, sent} =
  DurableNats.Signals.send(client,
    inbox: "order-42",
    signal: "approval",
    message_id: "approval-7",
    payload: payload,
    timeout_at: System.system_time(:millisecond) + 60_000
  )

sent.receipt.sequence
sent.receipt.state
sent.duplicate
sent.activeGeneration
```

### `send/2`

Required options are `:inbox`, `:signal`, and `:message_id`.

| Option | Meaning |
| --- | --- |
| `:payload` | Encoded value stored with the message. Defaults to `%{}`. |
| `:timeout_at` | Absolute Unix millisecond deadline. |
| `:generation` | Explicit generation address. Any non-active generation is refused. |
| `:inbox_capacity` | Inbox capacity applied at creation. Default 1024. |
| `:signal_capacity` | Per-signal capacity applied at creation. Default 256. |

A retry with the same identity and payload returns `duplicate: true`. A
different payload returns `conflict` and leaves the first payload
authoritative.

### `receive/2`

Required options are `:inbox` and `:signal`.

| Option | Meaning |
| --- | --- |
| `:task_id` | Workflow task performing the receive. Required when `:wait` is true. |
| `:version` | Task acquisition version. Required when `:wait` is true. |
| `:generation` | Generation performing the receive. Must be positive when supplied. Defaults to the active generation. |
| `:cursor` | Zero-based consume position for this generation and signal. |
| `:wait` | Suspend the task until a send arrives when no message is available. |

```elixir
{:ok, received} =
  DurableNats.Signals.receive(client,
    inbox: "order-42",
    signal: "approval",
    generation: 2,
    cursor: 0
  )

case received.message do
  nil -> :empty
  %{receipt: receipt, payload: payload} -> {receipt.sequence, payload}
end
```

The `{generation, signal, cursor}` assignment is replay-stable. Repeating the
same receive returns the same message with `replay: true` and does not
increase `deliveryCount`. A new generation starts at cursor 0 and continues
the logical cursor. When a compacted replay has no payload,
`received.compacted` is true and `received.receipt` retains the dedupe record.

### `bind/2`

Required options are `:inbox`, `:generation`, and `:task_id`.

```elixir
{:ok, bound} =
  DurableNats.Signals.bind(client,
    inbox: "order-42",
    generation: 2,
    task_id: "order-42-task"
  )
```

A greater generation activates it and binds the task. A lower generation
returns `generation_closed`. At the active generation, the same task is
idempotent and a different bound task returns `conflict`. A terminal inbox
returns `workflow_finished`. `:generation` must be a positive integer; 0
returns `{:error, {:invalid_signal_option, :generation}}` before anything is
sent.

### `receipt/2`

Required options are `:inbox`, `:signal`, and `:message_id`. The read is safe
to repeat and does not create state. It returns 404 when no dedupe record
exists.

```elixir
{:ok, %{receipt: receipt, activeGeneration: generation}} =
  DurableNats.Signals.receipt(client,
    inbox: "order-42",
    signal: "approval",
    message_id: "approval-7"
  )
```

### `close/2`

```elixir
{:ok, %{state: "terminal"}} = DurableNats.Signals.close(client, "order-42")
```

Close is idempotent. Compact dedupe receipts remain readable through
`receipt/2` and through idempotent retries of accepted message IDs.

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
| `generation` | Active generation when the send committed, or 0 before the first receive binds |

## Errors

Signal refusals preserve the engine status and `data.code` on both
transports:

| `data.code` | Status | Meaning |
| --- | --- | --- |
| `conflict` | 409 | Same identity, different payload. `data.receipt` is the original receipt on both transports. |
| `workflow_finished` | 409 | New message or bind on a terminal logical run. |
| `generation_closed` | 409 | Explicit generation is not active. `data.activeGeneration` is returned. |
| `expired` | 410 | New message arrived after `timeoutAt`. |
| `inbox_full` | 429 | Inbox or per-signal capacity is full. `data.retryable` is returned. |

NATS replies carry `data.code` directly. Connect engines attach a typed
`durable_nats.v1.SignalErrorDetail` with the same structured fields. The SDK
prefers that detail and falls back to the legacy
`"<operation> failed: <code>: <detail>"` message for older Connect engines.
For example, `expired` is HTTP 400 `failed_precondition` on the Connect wire
and status 410 in the SDK error. A Connect error whose code and HTTP status
do not match the protocol mapping is an `{:unrecognized_reply, details}`.

A missing receipt read returns status 404 without a `data.code`.

```elixir
case DurableNats.Signals.send(client, opts) do
  {:ok, sent} ->
    sent

  {:error, {status, "signal.send", %{"code" => code} = data}} ->
    {status, code, data}

  {:error, reason} ->
    reason
end
```

## Workflow context

A running task can bind and receive through its context. The task ID and
acquisition version come from the current lease.

```elixir
workflow = fn ctx, [order_id] ->
  inbox = "order-#{order_id}"

  {:ok, _bound} = DurableNats.Context.signal_bind(ctx, inbox, 1)

  {:ok, received} =
    DurableNats.Context.signal_receive(ctx, inbox, "approval",
      generation: 1,
      cursor: 0,
      wait: true
    )

  DurableNats.Codec.decode(received.message.payload)
end
```

When `wait: true` and the queue is empty, the engine registers the waiter and
suspends the task as part of `signal.receive`. The worker recognizes that the
task is already suspended and does not send `task.suspend` again. The next
accepted send for the signal makes the task pending; the replayed receive
consumes the message. A non-waiting receive returns `message: nil` when the
queue is empty.

Signal calls are live effects. A read-only replay stops before sending them
and reports `{:new_effect, call}`.

## Local backend

`DurableNats.Local` does not implement the signal inbox. Every signal
operation returns `{:error, %DurableNats.Local.UnsupportedOperationError{}}`
with `capability: :signal_inbox`. `Local.capability?("signal.send")` and
`Local.capability?("signal.inbox.v1")` are false. Use
`DurableNats.Client.connect/3` with the real engine for signal workflows.

## Live coverage

`test/e2e/signal_inbox_e2e_test.exs` runs against the real engine binary and
the shared signal wire vectors. It covers the Connect round trip, duplicate
and conflicting sends, receipts, bind, receive, replay, close, capacity and
expiry refusals, the workflow waiter wake-up, and every NATS signal vector.
