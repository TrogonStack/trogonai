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
retry policy, idempotency, evidence, and allowed resolutions.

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

Resending a resolution that the engine already recorded returns the current
record and changes nothing, even after the record became terminal. A later
intervention for the same action therefore needs a different resolution,
usually different evidence.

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

Compensation failure values and evidence are clear protocol fields outside
the protected Value envelope. A protected origin therefore refuses
compensation writes before anything is sent, with `UnsupportedEnvelope` and
reason `forbidden_clear_metadata`. No compensation record is created and no
application data is written in the clear.

## Local backend

`LocalNetwork` implements the same record, lease, intervention, and root
settlement rules for tests. `run.inspect` reports the compensation phase,
wait, intervention, and terminal reason. See
[samples/booking-compensation.py](samples/booking-compensation.py) for a
runnable booking example.
