# API reference

This page covers the race and timed-wait surface. The client, worker, replay,
and error contracts are described in the [README](../README.md) and the
guides in this directory. The durable signal inbox client and workflow
helpers are in [signals](signals.md).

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
