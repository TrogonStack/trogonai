# Durable run compensation

Compensation is an engine-visible phase whose actions run as ordinary
recorded children. The engine persists the plan, action outcomes,
interventions, and the original failure. It never calls application undo
logic.

The engine advertises `run.compensation.v1`. Workers that use compensation
must require it before subscribing:

```ts
import { RUN_COMPENSATION_CAPABILITY, Worker } from "@durable-nats/sdk";

const worker = await Worker.connect({
  url: "nats://127.0.0.1:4222",
  group: "bookings",
  pid: "worker-1",
  requiredCapabilities: [RUN_COMPENSATION_CAPABILITY],
});
```

A workflow captures the child it may need to compensate, catches the failing
child, and declares the plan:

```ts
import {
  CompensationPlan,
  type CompensationRunResult,
  type Context,
} from "@durable-nats/sdk";

function* booking(ctx: Context, input: { seat: string; card: string }) {
  const reserveChildId = ctx.nextChildId();
  const seat = yield* ctx.step(reserveSeat, { key: `${ctx.corrId}/reserve`, ...input });
  const chargeChildId = ctx.nextChildId();
  try {
    const receipt = yield* ctx.step(chargeCard, { key: `${ctx.corrId}/charge`, ...input });
    return { status: "booked", seat, receipt };
  } catch (failure) {
    const plan = CompensationPlan.empty().add({
      actionKey: "release",
      targetChildId: reserveChildId,
      run: releaseSeat,
      args: [{ key: `${ctx.corrId}/release` }],
      evidence: "inventory reservation released",
    });
    const result: CompensationRunResult = yield* ctx.compensate(plan, {
      failure,
      failureChildId: chargeChildId,
    });
    return { status: "cancelled", compensation: result.status };
  }
}
```

`ctx.nextChildId()` reads the next ordinary child id without consuming it.
Capture it before the step that may need compensation. The plan derives a
stable action id from the run id, that child id, and the application
`actionKey`. It never includes attempt, lease, or worker identity. The engine
returns a reserved child id for each action, and the SDK executes the action
there.

A plan must declare at least one action. `ctx.compensate()` and
`client.beginCompensation()` refuse an empty plan with `TypeError` before any
network write. With nothing to undo, raise the original failure instead.

Actions run in reverse declaration order by default. `parallel(group, actions)`
labels independent actions as one batch. A completed action is read from the
engine record on replay and is not executed again. Each action can set its own
retry policy, idempotency, evidence, and allowed resolutions.

The result has a `status` of `completed`, `failed`, `needs_intervention`,
`waiting`, `interrupted`, or `open`. `needsIntervention` contains the
structured action failure, evidence, and allowed resolutions. `resolution`
contains an operator decision when one is present. An `unknown` action never
counts as completed.

Resolution is an operator operation on the client:

```ts
const current = await client.getCompensation("booking-42");
const intervention = current.record.intervention;
if (intervention?.status === "open") {
  const resolved = await client.resolveCompensation("booking-42", {
    actionId: intervention.actionId,
    resolution: "mark_completed",
    actionOutcome: "completed",
    evidence: "provider confirms the seat is free",
  });
  process.stdout.write(`${resolved.record.phase}\n`);
}
```

`actionOutcome` is `completed` or `failed`. A resolution settles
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
  `actionOutcome` that contradicts it is refused with
  `ResolutionConflictError`.
- An `unknown` or `in_progress` action needs a `completed` or `failed`
  `actionOutcome`, which the engine records. Without one, the resolution is
  refused with `CompensationClosedError`.

`retry` on a terminal record, and every new resolution on a `completed` or
interrupted record, is refused with `CompensationClosedError`. A resolution
without `actionOutcome` on an open record authorizes one later definite
worker report for an `unknown` action. Resolution labels never schedule
provider work.

Typed refusals include `CompensationOpenError`,
`CompensationActionNotFoundError`, `UnsupportedCompensationVersionError`,
`InvalidResolutionError`, `ResolutionConflictError`,
`CompensationLeaseHolderMismatchError`, and
`InvalidCompensationPlanError`.

## Protected origins

Compensation runs in a protected origin. Action children carry only the
allowlisted compensation tags, and the original failure is sealed as a
failure object. A caller-supplied raw Value is never written through. Action
ids, evidence reported to the engine, and resolution evidence remain clear
operator metadata in every origin.

The original failure Value is sealed for the root run's promise id because the
root stores it at settlement. `childId` remains operator metadata and is never
an authentication input. When the failed child's stored rejected Value is the
source, the worker authenticates and decodes it under the child id first, then
re-seals the same failure, with the same `workflow:error` kind, for the root
id. A child Value that fails authentication is not re-sealed. A child that
timed out or was canceled has no stored Value to decode, so the worker seals
the workflow's own failure instead.

An action that cannot classify its effect is written as a rejected Value with
`workflow:error` set to `application`. Its authenticated failure object has
`detail.compensationOutcome` equal to `unknown` and optional
`detail.evidence`. The `workflow:compensation-outcome` and
`workflow:compensation-evidence` Value headers are not used in a protected
origin. A reader decides `unknown` only after authenticating and decoding the
failure; a marker with invalid evidence is still unknown without evidence.
Every other rejected Value is a failed action.

The local backend implements the same record and lease rules for tests. See
[samples/booking-compensation.ts](samples/booking-compensation.ts) for a
runnable booking example.
