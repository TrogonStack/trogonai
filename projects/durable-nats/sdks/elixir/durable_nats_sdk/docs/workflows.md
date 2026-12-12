# Durable workflow patterns

A durable workflow is an ordinary function registered with
`DurableNats.Worker`. `DurableNats.Context` records each effect as a child
promise and replays the function from the top after a suspension or a worker
replacement. Put side effects in child functions, not in the workflow body.

## Sequential effects

`DurableNats.Context.run/3` creates a child call, `Context.sleep/2` creates a
timer, and `Context.external/3` waits on an application-supplied ID. A child
call and a timer claim the next journal position, `<parent>/<seq>`. An
external wait does not consume a position because the caller owns its ID.

## Racing branches and timed waits

`DurableNats.Context.race/2` starts child calls, external waits, and timers
together and returns the first branch the engine settles. "First" means the
first settlement committed in the origin, not the first branch a worker
happens to observe. The engine assigns each promise a settlement sequence in
the settling write, and a rejection counts as a settlement. The race records
the winning branch index and promise ID in a choice child, so replay returns
the same answer even when it reads branches in code order or receives execute
deliveries in another order.

A race claims one sequence position for the choice child, then one fixed
position for every child-producing branch before it waits. Replay reads the
choice first and still claims every branch position, so the unconsumed-journal
check does not fire. External wait IDs do not consume positions; they are
recorded in the choice. A recorded choice that names a branch the current
race does not have is rejected as nondeterminism.

Every public race branch must have a finite timeout. A child branch uses
`:timeout_ms` or `:timeout_at`; an external branch uses the same options as
`Context.external/3`. A race with an unbounded branch returns
`{:error, {:race_branch_without_finite_timeout, index}}` before it creates a
child.

Racing requires the engine capability `promise.settlement_sequence.v1`.
Without it, `Context.race/2` and `Context.wait_for/3` return
`{:error, %DurableNats.EngineIncompatibleError{}}` before claiming a sequence
or creating a promise. There is no fallback to worker observation order. The
capability is read from the local backend, from the worker's engine admission
information, or from `engine.info` when no admission information is
available.

An error can win. A rejected child returns
`{:error, %DurableNats.ChildRejectedError{}}`, and a rejected external wait
returns `{:error, %DurableNats.ExternalWait.RejectedError{}}`, with the stored
state and reason. Replay returns the same typed outcome.

When two timers are due in one engine dispatch, the engine settles them in
`(timeoutAt, id)` order before assigning settlement sequences. The race uses
that recorded order, including when the deadlines are equal.

A worker can observe a branch and stop before writing the choice. A
replacement worker derives the same winner from the settlement sequence and
writes the choice once.

### Timed waits

`DurableNats.Context.wait_for/3` is a race between the awaited branch and a
workflow-owned timer child. It returns `{:ok, {:resolved, value}}` when the
branch settles first and `{:ok, :timed_out}` when the timer settles first.
Approval must settle strictly before the deadline: at exactly the deadline
the timeout wins.

After the choice is recorded, the SDK settles its own losing timer so the
broker registration is purged. It never settles the external wait from the
workflow side. A timeout therefore leaves the external wait pending.

Losers keep running and are ignored. The SDK does not cancel a losing child,
settle a losing external wait, or wait for a loser before returning. A loser
that finishes after the parent leaves the root value and state unchanged and
does not wake the parent.

A root deadline is an ordinary settlement. If it fires while a race is in
progress, the root stays timed out and late child results do not change it.

### Example

```elixir
approval_id = "order-42/approval"

workflow = fn ctx, _args ->
  case DurableNats.Context.wait_for(ctx, approval_id, timeout_ms: 60_000) do
    {:ok, {:resolved, decision}} ->
      %{"status" => "decided", "approved" => decision["approved"]}

    {:ok, :timed_out} ->
      %{"status" => "expired"}

    {:error, %DurableNats.ExternalWait.RejectedError{} = error} ->
      %{"status" => "rejected", "reason" => error.reason}
  end
end
```

A race can also mix child calls and timers:

```elixir
workflow = fn ctx, [order_id] ->
  case DurableNats.Context.race(ctx, [
         {:run, "charge", [order_id]},
         {:sleep, 30_000}
       ]) do
    {:ok, %DurableNats.Race.Result{index: 0, value: receipt}} ->
      %{"charged" => receipt}

    {:ok, %DurableNats.Race.Result{index: 1}} ->
      %{"charged" => false, "reason" => "deadline"}

    {:error, error} ->
      %{"charged" => false, "reason" => Exception.message(error)}
  end
end
```

## Rules and tests

Every rule in this guide is pinned by the tests below. A change that breaks a
rule fails the named test.

| Rule | Test |
| --- | --- |
| The lowest settlement sequence wins even when replay reads another branch first | `the branch settled first wins even when replay reads another branch first`, `the first settlement wins when replay reads another branch first` |
| Branches that settle before the first suspend use settlement order, not branch order | `two branches settled before the first suspend are ordered by settlement sequence`, `branches already settled when the workflow starts keep settlement order` |
| A rejected branch wins with its stored typed reason | `a rejected external branch wins with its stored typed reason`, `a rejected child branch wins with its stored typed reason`, `a rejected branch wins with its stored typed reason` |
| Approval strictly before the deadline wins and the losing timer is settled | `approval one millisecond before the deadline wins and the losing timer is settled`, `approval one millisecond before the deadline wins and the timer is cleaned up` |
| Timeout wins at exactly the deadline | `the timeout wins when approval arrives exactly at the deadline` |
| Timeout wins after the deadline | `the timeout wins when approval arrives after the deadline` |
| A late loser leaves the root and choice unchanged | `a loser that settles after the parent leaves the root and choice unchanged`, `a loser that finishes after the parent leaves the root and choice unchanged` |
| Timer cleanup happens once and replay adds no writes | `timer cleanup happens once and replay adds no writes` |
| A replacement attempt records the same winner after a crash before the choice write | `a replacement attempt records the same winner after a crash before the choice write` |
| Two timers due in one dispatch use `(timeoutAt, id)` order | `two timers due in one dispatch follow timeout then id order` |
| A root deadline during a race leaves the root timed out and ignores late branches | `a root deadline during a race leaves the root timed out and ignores late branches`, `a root deadline during a race cannot be changed by a late branch` |
| A recorded choice that names a branch outside the race is rejected | `a recorded choice that names a branch outside the race is rejected` |
| A race branch without a finite timeout is rejected before anything is created | `a race branch without a finite timeout is rejected before anything is created` |
| A missing settlement capability refuses the race before writes | `a local backend without the settlement capability refuses the race before writes`, `an admission capability set without settlement sequencing refuses the race before writes`, `a missing settlement capability fails before the race creates anything` |
