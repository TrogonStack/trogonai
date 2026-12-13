# Undoing completed steps

When a later step fails, undo the work that already completed by running a
compensating step. A rejected child comes back from `DurableNats.Context.run/3`
as `{:error, %DurableNats.ChildRejectedError{}}`, so a `case` on the charge
step can continue with the release:

```elixir
defp booking_workflow(ctx, [%{"run_id" => run_id, "seat" => seat, "card" => card}]) do
  reserve_key = "#{run_id}/reserve"
  charge_key = "#{run_id}/charge"
  release_key = "#{run_id}/release"

  {:ok, seat} = Context.run(ctx, "reserve", [reserve_key, seat])

  case Context.run(ctx, "charge", [charge_key, seat, card]) do
    {:ok, receipt} ->
      %{"status" => "booked", "seat" => seat, "receipt" => receipt}

    {:error, %InterruptedError{}} ->
      case Context.run(ctx, "reconcile", [charge_key]) do
        {:ok, true} ->
          %{"status" => "booked", "seat" => seat, "reconciled" => true}

        {:ok, false} ->
          {:ok, _} = Context.run(ctx, "release", [release_key, seat])
          %{"status" => "cancelled", "seat" => seat, "seatReleased" => true}
      end

    {:error, _reason} ->
      {:ok, _} = Context.run(ctx, "release", [release_key, seat])
      %{"status" => "cancelled", "seat" => seat, "seatReleased" => true}
  end
end
```

Required cleanup is a recorded step in the `{:error, _}` branch. The workflow
returns an application value, so a cancelled booking still completes with the
seat and release status the application chose.

Detached children do not exist in this SDK, so they cannot be a cleanup
mechanism.

Each external effect takes a caller-supplied idempotency key derived from the
run and step identity, such as `<run_id>/charge`. The workflow receives the run
ID as an argument because the context does not expose it. A replacement worker
may reach the provider again after a crash, and the provider uses that key to
deduplicate the effect. The fake provider in the test records every raw call
before applying the key, so a repeated step is visible even when the provider
hides the duplicate effect.

Register the charge with `idempotent: false`. A pending in-flight marker from a
previous attempt then produces
`{:error, %DurableNats.InterruptedError{child_id: child_id}}` instead of
running the charge again. An interrupted effect may have happened, so reconcile
with the provider by idempotency key. Keep the booking only when the provider
reports that it charged, and release only when it did not. Treating an
interrupted charge as a plain decline can release a seat that was paid for.

`try ... after` and `rescue` are not durable cleanup surfaces. Suspension is
implemented by raising `DurableNats.SuspendError`. An `after` block runs while
that exception unwinds, so it runs on every suspension and again on replay,
including a successful completion. A `rescue` that matches the exception runs
on suspension and must re-raise it. Neither construct records a journaled
child by itself. A recorded step placed in `after` still runs during suspension
and replay, so it is not tied to the failure being undone. Put required cleanup
in the `{:error, _}` branch instead.

For engine-visible compensation, use `DurableNats.Context.compensate/3`. It
declares the plan before any action runs, executes each action as a recorded
child, retains the original failure, and exposes operator resolution through
`DurableNats.Client.resolve_compensation/3`. See
[durable run compensation](compensation.md).

The direct `Context.run/3` pattern in this guide remains useful when the
application wants to own the recovery decision without an engine-visible
record. It is also the lower-level mechanism used by the compensation API.

The executable workflow and fake provider are in
[`test/durable_nats/booking_compensation_test.exs`](../test/durable_nats/booking_compensation_test.exs).
