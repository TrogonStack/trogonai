# Durable run compensation

Compensation is an engine-visible phase whose actions run as ordinary
recorded children. The engine persists the plan, action outcomes,
interventions, and the original failure. It never calls application undo
logic.

The engine advertises `run.compensation.v1`. Workers that use compensation
must require it before subscribing:

```python
from durable_nats_sdk import RUN_COMPENSATION_CAPABILITY

worker = client.worker(
    required_capabilities=[RUN_COMPENSATION_CAPABILITY],
)
```

A workflow captures the child it may need to compensate, catches the failing
child, and declares the plan:

```python
from durable_nats_sdk import CompensationPlan, Context


def booking(ctx: Context, seat: str, card: str):
    reserve_child = ctx.next_child_id()
    reserved_seat = yield ctx.step(reserve_seat, seat)
    charge_child = ctx.next_child_id()
    try:
        receipt = yield ctx.step(charge_card, card)
        return {"status": "booked", "seat": reserved_seat, "receipt": receipt}
    except ValueError as failure:
        plan = CompensationPlan.empty().add(
            "release",
            reserve_child,
            release_seat,
            args=(reserved_seat,),
            evidence="inventory reservation released",
        )
        result = yield ctx.compensate(
            plan,
            failure=failure,
            failure_child_id=charge_child,
        )
        return {"status": "cancelled", "compensation": result.status}
```

`ctx.next_child_id()` reads the next ordinary child id without consuming it.
Capture it before the step that may need compensation. The plan derives a
stable action id from the run id, that child id, and the application
`action_key`. It never includes attempt, lease, or worker identity. The engine
returns a reserved child id for each action, and the SDK executes the action
there.

Actions run in reverse declaration order by default. `parallel(group, actions)`
labels independent actions as one batch. A completed action is read from the
engine record on replay and is not executed again. Each action can set its own
retry policy, idempotency, evidence, and allowed resolutions. `order` is a
non-negative integer up to 4294967295, the engine's `u32` wire bound.
Plan builders snapshot each definition's top-level keyword bindings when the
definition is accepted, so later changes to the caller's mapping do not change
the declared arguments.

The `allowed_resolutions` argument to `ctx.compensate` is the fallback for
every action that does not set its own list. Explicit action-level lists are
preserved. The workflow list is validated before the plan is declared, so an
invalid entry fails before any compensation record is written.

The result has a `status` of `completed`, `failed`, `needs_intervention`,
`waiting`, `interrupted`, or `open`. `needs_intervention` contains the
structured action failure, evidence, and allowed resolutions. `resolution`
contains an operator decision when one is present. An `unknown` action never
counts as completed.

## Operator resolution

Resolution is an operator operation on the client:

```python
current = await client.get_compensation("booking-42")
intervention = current.record.intervention
if intervention is not None and intervention.status == "open":
    resolved = await client.resolve_compensation(
        "booking-42",
        action_id=intervention.action_id,
        resolution="mark_completed",
        action_outcome="completed",
        evidence="provider confirms the seat is free",
    )
    print(resolved.record.phase)
```

`action_outcome` is `completed` or `failed`. A resolution settles
uncertainty, so the client refuses `unknown` before sending it.

The `resolution` view reports the action's recorded outcome, not an outcome
inferred from the resolution label. `mark_completed` without `action_outcome`
therefore leaves `action_outcome` unset while it authorizes a later worker
report. A caller-defined label with an explicit outcome reports that outcome.

Resending a resolution that the engine already recorded returns the current
record and changes nothing, even after the record became terminal. A later
intervention for the same action therefore needs a different resolution,
usually different evidence.

Opening an intervention without an explicit list sends the default
`mark_completed`, `mark_failed`, and `retry` resolutions. An explicitly
supplied list is sent unchanged.

A terminal `compensation_failed` record still accepts an acknowledgment of
its open intervention. `mark_completed` and `mark_failed` are accepted there
even when the intervention did not list them. Any allowed label is accepted
when it agrees with the action:

- A `completed` or `failed` action keeps its outcome. A `mark_*` label or an
  `action_outcome` that contradicts it is refused with
  `ResolutionConflictError`.
- An `unknown` or `in_progress` action needs a `completed` or `failed`
  `action_outcome`, which the engine records. Without one, the resolution is
  refused with `CompensationClosedError`.

`retry` on a terminal record, and every new resolution on a `completed` or
interrupted record, is refused with `CompensationClosedError`. A resolution
without `action_outcome` on an open record authorizes one later definite
worker report for an `unknown` action. Resolution labels never schedule
provider work.

Typed refusals include `CompensationOpenError`,
`CompensationActionNotFoundError`, `UnsupportedCompensationVersionError`,
`InvalidResolutionError`, `ResolutionConflictError`,
`CompensationLeaseHolderMismatchError`, and `InvalidCompensationPlanError`.

## Protected origins

Compensation begin, action outcome reports, interventions, and operator
resolutions run in a protected origin. Failure Values, including an original
failure built from the workflow's own error, are sealed with `workflow:error`
set to `application`. The
`workflow:compensation`, `workflow:compensation-action`,
`workflow:compensation-idempotent`, and `workflow:compensation-retry` tags
remain clear only in their contract-defined shapes.

The original failure Value is sealed for the root run's promise id because the
root stores it at settlement. `childId` remains operator metadata and is never
an authentication input. When the failed child's stored rejected Value is the
source, the worker authenticates and decodes it under the child id first, then
re-seals the same failure, with the same `workflow:error` kind, for the root
id. A child Value that fails authentication is not re-sealed. A child that
timed out or was canceled has no stored Value to decode, so the worker seals
the workflow's own failure instead.

Evidence reported to the engine and evidence recorded with a resolution are
clear operator metadata in every origin. Applications must not put
application data in those fields.

An action that ends unknown writes a rejected Value whose authenticated
failure object carries `detail.compensationOutcome` set to `unknown` and an
optional `detail.evidence`. The clear `workflow:compensation-outcome` and
`workflow:compensation-evidence` headers are never written in a protected
origin and are refused when read. The reader authenticates the Value before
classifying it: an authenticated marker means unknown, any other
authenticated rejection means failed, and an unreadable Value parks the run
instead of reclassifying the effect.

## Local backend

`LocalNetwork` implements the same record, lease, intervention, and root
settlement rules for tests. `run.inspect` reports the compensation phase,
wait, intervention, and terminal reason. See
[samples/booking-compensation.py](samples/booking-compensation.py) for a
runnable booking example. When the root deadline expires, open or waiting
compensation becomes `interrupted`, completed and failed action outcomes are
preserved, and started actions without a known outcome become `unknown`.
