# Durable run compensation

Compensation is an engine-visible phase whose actions run as ordinary
recorded children. The engine persists the plan, action outcomes,
interventions, and original failure. It never calls application undo logic.

The engine advertises `run.compensation.v1`. Workers that use compensation
must require it before subscribing:

```elixir
{:ok, worker} =
  DurableNats.Worker.start_link(client, functions,
    group: "bookings",
    pid: "worker-1",
    required_capabilities: [DurableNats.Compensation.capability()]
  )
```

## Declare and run a plan

Capture the child ID before the step that may need compensation. The ID is
read without consuming a sequence position. `DurableNats.Context.compensate/3`
declares and runs the plan:

```elixir
reserve_child = DurableNats.Context.next_child_id(ctx)
{:ok, seat} = DurableNats.Context.run(ctx, "reserve", [seat])

charge_child = DurableNats.Context.next_child_id(ctx)

case DurableNats.Context.run(ctx, "charge", [seat]) do
  {:ok, receipt} ->
    %{"status" => "booked", "receipt" => receipt}

  {:error, failure} ->
    plan =
      DurableNats.Compensation.plan()
      |> DurableNats.Compensation.add(%{
        action_key: "release",
        target_child_id: reserve_child,
        run: "release",
        args: [seat],
        evidence: "inventory reservation released"
      })

    {:ok, compensation} =
      DurableNats.Context.compensate(ctx, plan,
        failure: failure,
        failure_child_id: charge_child
      )

    %{"status" => "cancelled", "compensation" => compensation.status}
end
```

`run` is the name of a function registered on the worker. `args` are the
arguments passed to it. The action ID is derived from the run ID, the
compensated child ID, and `action_key`; attempts, leases, and worker identity
are deliberately excluded. The engine returns a reserved compensation child
ID for each action and the SDK executes the action there.

A plan must contain at least one action. `DurableNats.Context.compensate/3`
raises `ArgumentError` for an empty plan before any request, and the low-level
`DurableNats.Compensation.begin/3` refuses an empty `actions` list before
writing. With nothing to undo, raise the original failure instead.

Actions run in reverse declaration order by default. `parallel/3` labels
independent actions as one batch:

```elixir
plan =
  DurableNats.Compensation.plan()
  |> DurableNats.Compensation.add(%{
    action_key: "refund",
    target_child_id: charge_child,
    run: "refund"
  })
  |> DurableNats.Compensation.parallel("cleanup", [
    %{action_key: "release", target_child_id: reserve_child, run: "release"},
    %{action_key: "notify", target_child_id: reserve_child, run: "notify"}
  ])
```

A completed action is read from the engine record on replay and is not
executed again. Each action can set `:order`, `:group`,
`:allowed_resolutions`, `:evidence`, `:retry`, and `:idempotent`. Evidence may
be a string or a one-arity function receiving an observation map.

## Result and intervention

`DurableNats.Compensation.RunResult.status` is `:completed`, `:failed`,
`:needs_intervention`, `:waiting`, `:interrupted`, or `:open`. The result
also carries the compensation record, root promise, current phase, an open
`needs_intervention`, and a recorded operator `resolution`.

An action can report an unknown external effect by raising
`DurableNats.CompensationActionUnknownError`:

```elixir
raise %DurableNats.CompensationActionUnknownError{
  message: "provider timed out",
  evidence: "provider outcome could not be read"
}
```

An unknown outcome never counts as completed. It opens an intervention and
leaves the root pending. A failed action makes the aggregate
`compensation_failed` while retaining successful action outcomes.

Resolution is an operator operation on the client. Use
`DurableNats.Client.get_compensation/3` to read the record and
`DurableNats.Client.resolve_compensation/3` to resolve it:

```elixir
{:ok, current} = DurableNats.Client.get_compensation(client, "booking-42")
intervention = current.record.intervention

if intervention && intervention.status == "open" do
  {:ok, resolved} =
    DurableNats.Client.resolve_compensation(client, "booking-42",
      action_id: intervention.action_id,
      resolution: "mark_completed",
      action_outcome: :completed,
      evidence: "provider confirms the seat is free"
    )

  resolved.record.phase
end
```

`action_outcome` is `:completed` or `:failed`; `:unknown` is refused before
sending. Resending an exact retained resolution returns the current record
and changes nothing, even after the record became terminal. A later
intervention for the same action needs a different resolution, usually
different evidence.

A terminal `compensation_failed` record still accepts acknowledgment of its
open intervention. Matching `mark_completed` and `mark_failed` labels are
accepted there even when the intervention did not list them. A non-replay
`retry` on a terminal record is refused.

Typed refusals include `DurableNats.CompensationOpenError`,
`DurableNats.CompensationActionNotFoundError`,
`DurableNats.UnsupportedCompensationVersionError`,
`DurableNats.InvalidResolutionError`,
`DurableNats.ResolutionConflictError`,
`DurableNats.CompensationLeaseHolderMismatchError`, and
`DurableNats.InvalidCompensationPlanError`.

## Inspection and local tests

`DurableNats.Client.inspect_run/3` returns the engine read model with the
compensation record when one exists. Its reason identifies waits, open
interventions, interruption, and terminal state. Pass `transport: :nats`
for a Connect deployment that does not expose inspection.

The in-process backend implements the same records, leases, resolution
rules, cancellation interruption, root settlement, and inspection view. Use
`DurableNats.Local.client/2` for workflow tests that need compensation
without an engine.

Protected origins use the configured payload codec for original failures,
action failures, and unknown-outcome values. The original failure passed to
`DurableNats.Context.compensate/3` is sealed as a structured failure; a raw
Value is refused with `DurableNats.UnsupportedEnvelope` and reason
`:forbidden_clear_metadata`. The low-level
`DurableNats.Compensation.begin/3` accepts `nil` or an already-sealed
original-failure Value in a protected origin. The Value must have the
protected envelope data form, a valid `durable-nats:key-alias` header, and
only allowlisted Value headers. Other shapes are refused with the envelope
reader's `DurableNats.UnsupportedEnvelope` reason. Clear origins keep their
existing behavior.

The original failure Value is sealed for the root run's promise id because
the root stores it at settlement. `child_id` remains operator metadata and is
never an authentication input. When the failed child's stored rejected Value
is the source, the worker authenticates and decodes it under the child id
first, then re-seals the same failure, with the same `workflow:error` kind,
for the root id. A child Value that fails authentication is not re-sealed. A
child that timed out or was canceled has no stored Value to decode, so the
worker seals the workflow's own failure for the root id with
`workflow:error` set to `application`.

A compensation action child may carry the clear tags
`workflow:compensation`, `workflow:compensation-action`,
`workflow:compensation-idempotent`, and `workflow:compensation-retry` only in
the contract's strict form. `workflow:compensation-action` contains 1 to
256 UTF-8 bytes and no Unicode control characters in U+0000 to U+001F or
U+007F to U+009F. The retry tag is a JSON object of at most 256 bytes with
exactly `maxAttempts`, `baseDelayMs`, `maxDelayMs`, `multiplier`, and
`jitter`.

A clear origin writes an unknown action outcome with the Value headers
`workflow:compensation-outcome: unknown` and optional
`workflow:compensation-evidence`. A protected origin forbids both headers.
It writes a rejected Value with `workflow:error` `application` whose
encrypted failure object has `name` `CompensationActionUnknownError`, the
message, and `detail.compensationOutcome` set to `unknown`. The optional
`detail.evidence` is at most 2048 UTF-8 bytes with no null byte, and a writer
refuses evidence outside that limit. A reader authenticates and decodes the
Value before deciding the action is unknown. Only rejected Values are read
for the marker. Resolved actions are completed from their promise state.
Timed-out, canceled, and empty Values are not decoded for classification, and
an interrupted settlement remains unknown without a marker read. A marker
with invalid evidence still means unknown without evidence; every other
authenticated rejected Value means a failed action.

A missing key alias, unknown key, failed authentication, or corrupt envelope
does not classify the action. It follows the same protection-failure path as
any other protected child read, leaving the run for reconciliation rather
than reporting a failed or unknown action. An evidence callback that needs
the decoded Value follows the same path. A resolved child without an
evidence callback needs no Value read and is reported completed.

Evidence reported to the engine and resolution evidence are clear operator
metadata in every origin. Applications must not put application data in
evidence.

## Limits

All string limits are UTF-8 byte lengths and reject null bytes.

| Field | Limit |
| --- | --- |
| actions per plan | 256 |
| `action_id` | 1 to 256 bytes |
| `target_child_id` | 1 to 512 bytes |
| `group` | 128 bytes |
| `external_wait_id` | 512 bytes |
| `wait_reason` | 1024 bytes |
| `evidence` and resolution evidence | 2048 bytes |
| `allowed_resolutions` | 16 entries, each 1 to 64 bytes |

The engine does not call providers or prove that an external effect happened.
Applications still need provider idempotency keys or a provider lookup
before choosing a compensating effect. A reserved child ID is a durable
identity, not an exactly-once effect guarantee.
