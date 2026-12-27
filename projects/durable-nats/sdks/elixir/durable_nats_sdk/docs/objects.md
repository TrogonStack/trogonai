# Durable objects

An object keeps application state under a group, name and key. The Elixir
client uses the group as the engine origin. The state survives changes of
client or worker and has no dependency on a particular workflow run.

## Keep a balance and recover the original result

Run the following example in `iex -S mix`. The local backend discards its
state when you stop it.

```elixir
alias DurableNats.{Client, Local, Object}

{:ok, local} = Local.start_link()
client = Local.client(local, group: "accounts")

account =
  Object.new(
    name: "account",
    initial_state: %{"balance" => 0},
    handlers: %{
      "deposit" => fn %{state: state}, amount ->
        balance = state["balance"] + amount
        {%{"balance" => balance}, balance}
      end
    },
    views: %{"balance" => fn %{state: state} -> state["balance"] end}
  )

alice = Client.object(client, account, "alice")
{:ok, 10} = Object.call(alice, "deposit", 10, command_id: "payment-1")
{:ok, 15} = Object.call(alice, "deposit", 5, command_id: "payment-2")
{:ok, 10} = Object.call(alice, "deposit", 10, command_id: "payment-1")
{:ok, 15} = Object.view(alice, "balance")
{:ok, 0} = Object.view(Client.object(client, account, "bob"), "balance")

{:ok, 17} = Object.call_exclusive(alice, "deposit", 2, command_id: "payment-3")
{:ok, 17} = Object.call(alice, "deposit", 2, command_id: "payment-3")
{:ok, 17} = Object.view(alice, "balance")
Local.stop(local)
```

With a [connected client](../README.md), the same calls use Connect by
default. Bind with `Client.object(client, account, "alice", transport: :nats)`
to use NATS. Both transports share the engine's state and receipts. Upgrade
all writers to an engine supporting `object.state.v1` before writing objects.

## Wait for an exclusive turn

Use `Object.call_exclusive/4` for every writer that must wait before starting
a handler on this key. Upgrade all engine writers to support
`object.turn.fifo.v1` first. Connect and NATS share a FIFO queue for each
group, name and key. The engine orders callers by when it registers them.
A later caller cannot jump ahead by polling faster.

The SDK acquires the lease before reading state and running the handler.
The next exclusive writer reads the previous writer's committed state.
Other keys remain available. A view always reads the last committed snapshot.

```elixir
Object.call_exclusive(alice, "deposit", 2,
  command_id: "payment-3",
  wait_timeout_ms: 5_000,
  lease_ms: 30_000
)
```

- `wait_timeout_ms` bounds the wait behind a holder or earlier callers.
  It defaults to 60,000. Zero means one attempt. Each network request
  also has its own timeout. A busy key returns `{:error, :turn_busy}`.
- Each call gets a fresh queue ticket, even when retrying a command ID.
  The SDK polls every 50 ms and tries to withdraw the ticket if the caller
  exits, times out or loses its connection. Tickets expire after five
  seconds without a refresh. If the engine loses or expires a ticket,
  the call returns `{:error, :turn_lost}`. Retrying joins the queue again.
- `lease_ms` defaults to 30,000. Choose an integer from 1,000 to 300,000.
  The SDK renews at one third of the interval. The handler runs in a
  separate process and can block while the SDK renews.
- A successful commit saves state, retains any receipt and releases the
  lease atomically. The SDK checks receipts before running the handler.
  Both call modes share the same command IDs.
- If the caller exits or renewal fails, the SDK stops the handler and
  attempts to release the lease. When a process disappears without
  releasing, another writer can take over after expiry. The engine
  rejects stale writes with `{:error, :turn_lost}`. The SDK never repeats
  an exclusive handler on its own.

A lease cannot undo a request sent to another service. Use idempotency
keys or a durable workflow for external effects. Ordinary `Object.call/4`
can still evaluate an optimistic handler during a turn. The engine rejects
a new optimistic commit with `{:error, :turn_busy}` while a lease is active
or callers are queued. Avoid waiting for another exclusive call on the
same key inside its handler.

## Handler and view rules

A handler receives `%{key: key, state: state}` and optionally an input.
Return `{next_state, result}`. Views receive the same context and return a
value without committing or creating a key. Only unwritten keys use
`initial_state`. Return the result directly. Keep optimistic handlers free
of external effects. When another writer wins, `Object.call/4` reloads and recomputes up to eight total
attempts, then returns `{:error, :object_contention}`.

Use JSON values with string keys and numbers in the safe range. The SDK
encodes state and retained results as unpadded base64url JSON. For a
command without input, use `Object.call(handle, "reset", :no_input,
command_id: "reset-1")`. Passing `nil` supplies JSON null, which has a
different fingerprint. The object API refuses clients with payload protection.

The SDK returns transport failures immediately. If a reply is lost, retry
with the same command ID, method and input. A different command under that
ID returns `{:error, :command_conflict}`. Without an ID, a retry can apply
the command again. Receipts share the origin payload budget and have no
expiry. See the [engine contract](../../../../docs/durable-objects.md) for
retention and deployment limits.

## Submit a durable actor invocation

Use `ActorClient.submit/4` when the caller may disconnect before a handler
runs. Upgrade every engine writer to support `object.invoke.v1` first.
An accepted invocation keeps its position until it succeeds, fails or is
cancelled. A worker for the requested method must be running to make progress.

Try this in `iex -S mix`. The first attempt saves the deposit and asks to
retry. A second worker resumes from the saved state and returns the balance.
The deposit applies once.

```elixir
alias DurableNats.{ActorClient, ActorWorker, Client, Local}

{:ok, local} = Local.start_link()
caller = Local.client(local, group: "accounts")
alice = Client.actor(caller, "account", "alice")
{:ok, %{status: :queued}} =
  ActorClient.submit(alice, "deposit", 10, invocation_id: "payment-4")

deposit = fn
  %{checkpoint_index: 0} = ctx, amount ->
    state = %{"balance" => ctx.state["balance"] + amount}
    :ok = ActorWorker.checkpoint(ctx, state, "credited")
    {:error, :retry}

  %{progress: "credited", state: state}, _amount ->
    {state, state["balance"]}
end

client = Local.client(local, group: "accounts")
worker =
  ActorWorker.new(client,
    name: "account",
    initial_state: %{"balance" => 0},
    handlers: %{"deposit" => deposit}
  )

{:ok, %{status: :queued, checkpoint_index: 1}} = ActorWorker.run_once(worker)
{:ok, %{status: :succeeded, attempt: 2}} = ActorWorker.run_once(worker)
{:ok, %{result: 10}} = ActorClient.get(alice, "payment-4")
{:ok, :idle} = ActorWorker.run_once(worker)
Local.stop(local)
```

For a connected client, choose `transport: :connect` (default) or
`transport: :nats` independently on the actor and worker. For continuous
processing, call `{:ok, pid} = ActorWorker.start_link(worker)`. Each process
runs one handler at a time. Start multiple processes to work on different
keys concurrently. `ActorWorker.stop(pid)` interrupts the handler. After
lease expiry, another worker can claim the invocation if attempts remain.

- The group, name, key and invocation ID identify a record. Retry a lost
  submission with the same ID, method, input and attempt limit.
  Different intent returns `{:error, :invocation_conflict}`. Actor IDs and
  object command IDs use separate namespaces. Records count toward the
  origin payload limit and have no expiry.
- Clear inputs use UTF-8 JSON with recursively sorted string keys and unpadded
  base64url encoding. Preserve the exact JSON bytes on a cross-language
  retry. For example, `2` and `2.0` encode differently.
- On a protected origin, actor inputs, state, checkpoints, messages, steering
  and results use the configured keyring. Retain previous keys as read-only
  for recovery. On conflict the SDK compares authenticated logical inputs for
  submissions and messages.
- On clear origins, actors and exclusive calls share state and FIFO ordering
  per key. Use a separate origin for protected actors. An ordinary object
  handle cannot view or acquire a turn on a protected actor's key.
  An unhandled method at the head blocks later writers on that key.
  `ActorClient.cancel/2` releases a queued or running invocation, prevents
  further writes by its worker and preserves earlier checkpoints. Cancelling
  a terminal invocation returns its existing record.
- A handler receives the key, invocation ID, attempt, state, progress and
  checkpoint index in its context. Each synchronous checkpoint commits
  state and progress together and keeps the lease. On clear origins, views
  can read that state immediately. Use `checkpoint_index` to distinguish
  absent progress from JSON null. The context is immutable, so keep updated
  state in the handler and return `{next_state, result}` to commit both
  atomically.
- A raised exception, `{:error, :retry}` or expired lease consumes one
  attempt. The default limit is three. Return `{:error, :terminal}` to fail
  immediately. A retry starts the handler from the beginning. Resume from
  progress and use stable idempotency keys for external effects.
- When a checkpoint or completion reply is lost, inspect the record with
  `ActorClient.get/2`. A stale worker cannot commit after lease loss.
  Cancellation cannot undo an external request already sent by a handler.

For a [payment](../../../../docs/external-effect-recovery.md), checkpoint the
provider key, amount and currency before dispatch. A replacement worker can
look up the charge by that key and match the saved request. An inconclusive
lookup leaves the payment unresolved. The [live actor tests](../test/e2e/actor_e2e_test.exs)
simulate a lost receipt using a separate ledger and verify one charge and
one lookup across two worker attempts.

## Compose actor calls, suspension and steering

Use a separate wait ID for each decision on an invocation. A handler can record
a wait and release its lease with `{:suspend, wait_id}`. A caller or signal
consumer resumes the record with the original wait ID. The next worker
re-enters the handler with the saved checkpoint and the supplied value.
If its lease expires before a checkpoint, the replacement receives that value again.

```elixir
alias DurableNats.{ActorClient, ActorWorker, Client, Local}

{:ok, local} = Local.start_link()
client = Local.client(local, group: "orders")

checkout = fn
  %{checkpoint_index: 0} = ctx, order ->
    :ok = ActorWorker.checkpoint(ctx, ctx.state, %{"order" => order, "phase" => "approval"})
    {:suspend, "approval/" <> order}

  %{progress: %{"phase" => "approval"}, state: state, resume_value: approval}, _order ->
    {Map.put(state, "approved", approval), "ok"}
end

worker = ActorWorker.new(client,
  name: "checkout", initial_state: %{}, handlers: %{"review" => checkout})
alice = Client.actor(client, "checkout", "alice")
{:ok, _} = ActorClient.submit(alice, "review", "order-7", invocation_id: "payment-4")
{:ok, %{status: :suspended}} = ActorWorker.run_once(worker)
{:ok, %{status: :queued}} = ActorClient.resume(alice, "payment-4", true,
  wait_id: "approval/order-7")
{:ok, %{status: :succeeded, result: "ok"}} = ActorWorker.run_once(worker)
Local.stop(local)
```

### Wait for a child without holding a worker

Use an engine advertising `object.coordination.v1` for child waits, ordered
steering and queue inspection. A parent can pass a child record directly
to `ActorWorker.wait_for_child/2` in a handler.

```elixir
review = fn ctx, order ->
  {:ok, child} =
    ActorWorker.call_actor(ctx, "risk", order, "check", order,
      invocation_id: "risk/" <> ctx.invocation_id)

  {:ok, settled} = ActorWorker.wait_for_child(ctx, child)

  case settled.status do
    :succeeded -> {ctx.state, settled.result}
    _ -> {:error, :terminal}
  end
end
```

If the child is still running or queued, the parent releases its lease and
keeps its place in the queue. When the child succeeds, fails or is cancelled,
a worker re-enters the parent on the same attempt. Use the same child ID and
input on each entry. The worker reads the retained result once the child
settles. Keep the child on an independent key in the same group.

### Read ordered instructions and inspect the queue

Send `ActorClient.steer(alice, "payment-4", "review", instruction_id: "check-1")`
while the invocation is unfinished. On a clear origin, retry a lost reply
with the same ID and payload.

On a protected origin, each `ActorClient.steer/4` call creates a fresh
envelope. If the engine accepted an instruction but the reply was lost,
repeating the call can return `instruction_conflict`. The Elixir SDK has no
recovery path for that lost reply. It does not expose the original encoded
request, and `ActorClient.inspect/2` counts pending instructions without
identifying which ones were accepted. A new ID can enqueue a duplicate.

Inside the handler, `{:ok, items} = ActorWorker.read_steering(ctx)` returns
new instructions in sequence order. Each item has `sequence`, `instruction_id`
and `instruction`. A checkpoint or successful completion acknowledges the items
read so far. If the lease expires first, the next worker receives them again.
An instruction arriving between the last read and completion requeues the
same attempt from its last checkpoint. Omitting `:instruction_id` replaces the
single instruction delivered in `ctx.steering` at the next claim.

`{:ok, page} = ActorClient.inspect(alice, limit: 20)` returns queue metadata
without payloads or lease tokens. Check `entry.child`, `entry.wait_id` and
`entry.pending_instructions` for each entry in `page.entries`. When
`page.next_sequence` is present, pass it as `:after_sequence` for the next page.
See the [live coordination tests](../test/e2e/actor_coordination_e2e_test.exs)
for examples using NATS and Connect.

### Poll a child or start other work

`ActorWorker.start_workflow/4` starts a workflow with a stable workflow ID by
delegating to `Client.start_workflow/4`. Use `ActorWorker.await_actor/4` to
poll while retaining the lease. Pass `target_name` to `ActorWorker.await_actor/5`
when the child uses a different actor name. `ActorWorker.send_intent/5`
records an outgoing message intent with a stable message ID. A handler can also
return `{next_state, result, messages}` or pass `messages: [...]` to
`ActorWorker.checkpoint/4` to commit outgoing intents atomically with state.
Each message uses `message_id`, `target_name`, `target_key` and `payload` keys.
The engine currently retains and deduplicates these intents. Recipient
delivery, redelivery and recipient-side deduplication still require the actor
dispatcher.

Suspension releases compute and stops lease renewal. Cancellation wins over a
later resume when it reaches the engine first. A handler should checkpoint
before suspension and should make provider effects idempotent.
