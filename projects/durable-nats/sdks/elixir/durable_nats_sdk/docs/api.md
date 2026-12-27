# API reference

This page covers the race and timed-wait surface. The client, worker, replay,
and error contracts are described in the [README](../README.md) and the
guides in this directory. The durable signal inbox client and workflow
helpers are in [signals](signals.md). See [durable objects](objects.md) for
`Client.object/4`, `Object.call/4`, `Object.call_exclusive/4` and `Object.view/3`.

## Durable actor invocations

See the [actor example](objects.md#submit-a-durable-actor-invocation) for
a checkpoint and retry. Invocation calls return `{:ok, %ActorInvocation{}}`
or `{:error, reason}`. The statuses are `:queued`, `:running`, `:suspended`,
`:succeeded`, `:failed` and `:cancelled`. Read `result` only after success.

| Function | Behavior |
| --- | --- |
| `Client.actor(client, name, key, opts)` | Bind a key. The optional transport is `:connect` or `:nats`. |
| `ActorClient.submit(actor, method, input, opts)` | Require `:invocation_id`. Set `:max_attempts` from 1 to 100, default 3. |
| `ActorClient.get(actor, id)` | Return the current record or `{:error, :invocation_not_found}`. |
| `ActorClient.cancel(actor, id)` | Cancel running, queued or suspended work. Retain terminal records. |
| `ActorClient.suspend(actor, id, wait_id)` | Suspend queued work. A running handler returns `{:suspend, wait_id}` to release its lease. Choose a distinct ID for each wait. |
| `ActorClient.resume(actor, id, value, wait_id: wait_id)` | Resume the wait named in the original approval request on the same attempt. The next worker receives `ctx.resume_value`. A stale or repeated ID returns a 409 conflict. Omit the value with `ActorClient.resume(actor, id, wait_id: wait_id)`. |
| `ActorClient.steer(actor, id, instruction)` | Replace the instruction for the next claim. Pass `instruction_id: id` to enqueue an ordered instruction instead. An invocation accepts up to 100 pending instructions. |
| `ActorClient.inspect(actor, limit: 50, after_sequence: 0)` | Return `{:ok, page}` containing metadata entries in submission order. The page limit is 1 to 100. Pass `page.next_sequence` as `:after_sequence` until it is `nil`. |
| `ActorClient.call_actor(actor, target_name, target_key, method, input, invocation_id: ...)` | Submit a child actor call with a required stable invocation ID. |
| `ActorClient.start_workflow(actor, workflow_id, function, opts)` | Start a workflow with a stable workflow ID through the existing client workflow API. |
| `ActorWorker.new(client, opts)` | Supply `:name`, `:initial_state` and `:handlers` keyed by method. Optional settings are `:transport`, `:lease_ms` (1,000 to 300,000, default 30,000) and `:poll_ms` (default 50). |
| `ActorWorker.run_once(worker)` | Return the updated record, `{:ok, :idle}` when no compatible head is ready, or an error. |
| `ActorWorker.start_link(worker)` and `ActorWorker.stop(pid)` | Start or stop continuous polling. |
| `ActorWorker.wait_for_child(ctx, child)` | Return the terminal child or suspend the parent until the child settles. [Re-enter the handler](objects.md#wait-for-a-child-without-holding-a-worker) with the same child ID. |
| `ActorWorker.steer(ctx, instruction, instruction_id: id)` | Enqueue a durable instruction under the current lease. Omit the ID for next-claim steering. |
| `ActorWorker.read_steering(ctx)` | Return `{:ok, instructions}` with new items since the last read on this lease. Checkpoint or complete to acknowledge them. |
| `ActorWorker.checkpoint(ctx, state, progress, messages: [...])` | Save state, progress and optional outgoing intents synchronously from the running handler. Return `:ok` on acknowledgement. A handler may return `{state, result, messages}` for atomic completion. |

## `DurableNats.Context.race/2`

```elixir
@spec race(DurableNats.Context.t(), [DurableNats.Race.branch()]) ::
        {:ok, DurableNats.Race.Result.t()} | {:error, term()}
```

Start every branch at a fixed journal position and return the branch the
engine settles first. The winner is chosen by settlement sequence, including
when the winning settlement is a rejection.

Branch forms:

| Branch | Meaning |
| --- | --- |
| `{:run, function, args}` | Child call with the default 24 hour timeout. |
| `{:run, function, args, opts}` | Child call with `:timeout_ms` or `:timeout_at`. |
| `{:sleep, milliseconds}` | Timer that resolves at `now + milliseconds`. |
| `{:timer_at, timeout_at}` | Timer that resolves at an absolute Unix millisecond deadline. |
| `{:external, id}` | External wait. A public race requires a finite `:timeout_at` option. |
| `{:external, id, opts}` | External wait with `:timeout_at`, as accepted by `Context.external/3`. |

A successful race returns:

```elixir
%DurableNats.Race.Result{
  index: 0,
  promise_id: "order-42/0",
  value: %{"approved" => true}
}
```

`index` is the zero-based branch position, `promise_id` is the winning
promise, and `value` is the decoded value. A timer winner has `value: nil`.
A rejected child returns
`{:error, %DurableNats.ChildRejectedError{child_id: id, state: state, reason: reason}}`.
A rejected external wait returns
`{:error, %DurableNats.ExternalWait.RejectedError{id: id, state: state, reason: reason}}`.

Every branch of a public race must have a finite timeout. An unbounded branch
returns `{:error, {:race_branch_without_finite_timeout, index}}` before any
child is created. An empty branch list returns
`{:error, :race_requires_a_branch}`.

The engine capability `promise.settlement_sequence.v1` is required. Without
it, the call returns
`{:error, %DurableNats.EngineIncompatibleError{missing_capabilities: missing}}`
before claiming a sequence or creating a promise.

The choice is stored at `<parent>/<seq>` with identity
`workflow:fn=durable-nats:race`. Its value contains the version, branch index,
winning promise ID, and external wait IDs.

## `DurableNats.Context.wait_for/3`

```elixir
@spec wait_for(
        DurableNats.Context.t(),
        String.t() | DurableNats.ExternalWait.t() | DurableNats.Race.branch(),
        keyword()
      ) ::
        {:ok, {:resolved, term()} | :timed_out} | {:error, term()}
```

Race an external wait or child branch against a workflow-owned timer.
Options require exactly one deadline:

| Option | Meaning |
| --- | --- |
| `:timeout_at` | Absolute Unix millisecond deadline, strictly before `DurableNats.Race.max_timeout_at/0`. |
| `:timeout_ms` | Relative milliseconds from the worker clock. |

The timer wins at exactly the deadline. The losing SDK timer is settled
after the choice. The external wait is never settled by the workflow.

## `DurableNats.Race`

```elixir
@spec DurableNats.Race.settlement_capability() :: String.t()
@spec DurableNats.Race.choice_name() :: String.t()
@spec DurableNats.Race.max_timeout_at() :: pos_integer()
```

`settlement_capability/0` returns `"promise.settlement_sequence.v1"`.
`choice_name/0` returns the reserved choice identity name
`"durable-nats:race"`. `max_timeout_at/0` returns the sentinel that means
"no practical deadline"; it is not accepted as a race branch timeout.

## `DurableNats.Race.Result`

```elixir
%DurableNats.Race.Result{
  index: non_neg_integer(),
  promise_id: String.t(),
  value: term()
}
```

The winning branch's index, promise ID, and decoded value.

## Related errors

| Error | Meaning |
| --- | --- |
| `DurableNats.ChildRejectedError` | A child branch settled as rejected, timed out, or canceled. |
| `DurableNats.ExternalWait.RejectedError` | An external wait settled without resolving. |
| `DurableNats.InterruptedError` | A non-idempotent child was left open by a previous attempt. |
| `DurableNats.EngineIncompatibleError` | The engine does not advertise the settlement sequence capability. |
| `DurableNats.NondeterminismError` | The stored choice or branch does not match the current race. |
