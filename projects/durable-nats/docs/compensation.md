# Durable run compensation

Status: engine capability `run.compensation.v1`.

## Scope

Compensation is an engine-visible phase whose actions SDK workers execute as
ordinary recorded children. The engine persists the declared plan, action
outcomes, intervention state, and terminal linkage. It never infers or invokes
business undo logic and never schedules an action.

The operations run through the same origin CAS pipeline as promise and task
mutations. They are additive: a run with no compensation record follows the
existing lifecycle. The NATS envelope kinds are `compensation.begin`,
`compensation.action_report`, `compensation.intervention_open`,
`compensation.resolve`, and `compensation.get`. Connect-RPC exposes
`durable_nats.v1.CompensationService/Begin`, `/ReportAction`,
`/OpenIntervention`, `/Resolve`, and `/Get`, with messages in
`proto/durable_nats/v1/compensation.proto`.

The engine advertises `run.compensation.v1` in `engine.info`. The capability
describes the responding instance only.

## Operations

All requests and responses use the normal envelope. `id` is the root run id.
`version` is the task lease version on leased writes.

| NATS kind | Connect method | Authority | Data |
| --- | --- | --- | --- |
| `compensation.begin` | `Begin` | current lease | `id`, `pid`, `version`, `recordVersion`, `originalFailure`, `actions` |
| `compensation.action_report` | `ReportAction` | current lease for a new outcome | `id`, `pid`, `version`, `actionId`, optional `outcome`, `failure`, `evidence`, wait fields, `allowedResolutions` |
| `compensation.intervention_open` | `OpenIntervention` | current lease | `id`, `pid`, `version`, `actionId`, `failure`, `evidence`, `allowedResolutions`, optional `externalWaitId` |
| `compensation.resolve` | `Resolve` | operator | `id`, `actionId`, `resolution`, optional `evidence`, optional `actionOutcome` |
| `compensation.get` | `Get` | read | `id` |

Successful responses carry `data.compensation` and the current
`data.promise`. Only `compensation.begin` emits `created`: true when it wrote
the record and false for an idempotent retry.

### Declaring a plan

`originalFailure` is `{childId, value}`. `childId` is optional and names the
failed child when one exists. `value` is the exact opaque failure value the
root must retain. The engine does not interpret it.

Each action in `actions` declares:

| Field | Meaning |
| --- | --- |
| `actionId` | Stable SDK-supplied action identity, unique within the run. |
| `targetChildId` | The original child whose effect this action compensates. |
| `order` | Optional application-defined order. |
| `group` | Optional parallel-group label. |

The SDK derives `actionId` from the run id, the compensated child id, and an
application action key. It must not include attempt, lease, or worker
identity. The engine validates uniqueness and stores the id exactly as
supplied. Duplicate ids within one plan are invalid input and return 400
`invalid_compensation_plan`. A different plan for a run that already has a
record returns 409 `compensation_plan_conflict`.

A plan must declare at least one action. The engine refuses a
`compensation.begin` with an empty `actions` list with 400
`invalid_compensation_plan` and writes no compensation record. SDKs refuse an
empty plan before any network write and tell the caller to raise the original
failure instead. An empty record could never reach a terminal outcome.

For each action the engine derives a reserved compensation child id from the
run id and action id:

```text
<run>/compensation/<sha256("compensation-child-v1", run id, action id)>
```

The segment `compensation` is not numeric, so the id is outside the numbered
journal sequence. The SDK uses the returned id to execute an ordinary
recorded child. The mapping is stable across attempts and lease versions and
cannot collide with a nested run's scope because the run id is part of the
derivation.

When `order` is absent, the engine stores reverse declaration order: the last
declared action gets order zero. An explicit order is retained as supplied.
A group only labels independent actions. The engine does not schedule,
serialize, or parallelize actions; the SDK owns execution.

### Reporting an action

`outcome` is `completed`, `failed`, or `unknown`. Omit it to report that the
action started or suspended without a terminal outcome. A suspension may
carry `externalWaitId` and `waitReason`; the wait is stored on that action.
Another action's progress or completion does not clear it. A later
no-outcome report without `externalWaitId` clears that action's wait and
returns it to progress.

Each terminal report appends an immutable report entry and updates the
current action outcome. `failure` is `{childId, value}` and `evidence` is a
bounded opaque string. A failed or unknown action opens a structured
intervention.

An action child that cannot classify its effect settles rejected with the
Value header `workflow:compensation-outcome` set to `unknown` and an optional
`workflow:compensation-evidence` header within the evidence limit. The
worker that reads the child reports that action as `unknown`; any other
rejection reports `failed`. A protected origin forbids both headers and
carries the marker inside the encrypted failure instead, as
[payload protection](payload-protection.md#value-headers) defines.

A settled action outcome is idempotent by action id and outcome:

| Retry | Result |
| --- | --- |
| Same action id and same outcome | 200 with the retained record, including on terminal and interrupted records. The first report is not appended twice. |
| Same action id and different outcome on a live record | 409 `compensation_action_outcome_conflict` with the retained record. |
| Same action id and different outcome on a terminal or interrupted record | 409 `compensation_closed` with the retained record. |
| New outcome from a stale pid or lease version | 409 `lease_holder_mismatch`. |
| New outcome after the record became terminal or interrupted | 409 `compensation_closed`. |
| Authorized `unknown` action, then a definite worker outcome | 200. The worker outcome settles the action once. |
| Authorized `unknown` action, then another `unknown` report | 200. The action stays `unknown` and a fresh intervention opens. |

An idempotent replay does not require a live lease because it performs no
mutation. A new outcome does. Leased writes always check the current task
lease, not the lease that declared the plan, so the record survives later
attempts and lease versions.

### Interventions and resolution

`intervention` is the current or most recent structured intervention.
`interventions` retains every intervention in order, including resolved
ones. An intervention contains the action id, failure, evidence, allowed
resolutions, optional external wait id, status, and resolution fields. An
action report can supply `allowedResolutions`. When it does not, the engine
uses `mark_completed`, `mark_failed`, and `retry`.

`compensation.intervention_open` opens the same structure explicitly. Its
identity is the action id plus failure, evidence, allowed resolutions, and
external wait id. A retry with the same intent returns the retained record;
a different intent returns 409 `intervention_conflict`.

`compensation.resolve` is an operator operation, not a leased write. Its
identity is the action id, resolution, evidence, and optional action outcome.
The engine checks that identity against every retained intervention before
any phase refusal. A replay of any earlier resolution returns the current
record unchanged in every phase, including `completed`, `interrupted`, and
`compensation_failed`. Resolving a later intervention for the same action
needs a different resolution, usually different evidence. A non-replay
resolution for an already-resolved intervention returns 409
`resolution_conflict` with the retained record. A non-replay resolution on a
`completed` or `interrupted` record returns 409 `compensation_closed`.

`actionOutcome: "unknown"` is never a valid resolution. It returns 400
`invalid_resolution` in every phase, before any record-state refusal. Any
other resolution must appear in `allowedResolutions`, or the operation
returns 400 `invalid_resolution`, except for the terminal acknowledgment
labels described below.

For an unknown action, the operator may supply `actionOutcome` as
`completed` or `failed`. The engine appends that outcome, keeps the earlier
reports, and recomputes the aggregate. Without an action outcome, the action
stays `unknown` and the resolution authorizes the worker to settle it. One
later worker report with a definite `completed` or `failed` outcome is
accepted for that action while the record remains open. Another `unknown`
report opens a fresh intervention. A settled `completed` or `failed` action
outcome is not rewritten: a different `actionOutcome` returns 409
`resolution_conflict` and the intervention stays open. The engine never
interprets a resolution as permission to execute provider work. In
particular, `retry` is a label for the caller and does not schedule or
re-execute an action.

A non-replay `compensation.resolve` refuses `completed` and `interrupted`
records with 409 `compensation_closed`. A `compensation_failed` record is
different: its open intervention is an operator acknowledgment step. The
operator acknowledges the terminal failure without reopening the record,
changing a settled action outcome, or changing the root settlement. Every
open intervention on such a record has at least one accepted
acknowledgment: a failed action accepts `mark_failed`, a completed action
accepts `mark_completed`, and an `unknown` or `in_progress` action accepts
`mark_failed` or `mark_completed` with the matching `actionOutcome`, even
when `allowedResolutions` does not list the mark label.

On a `compensation_failed` record:

- A non-replay `retry` always returns 409 `compensation_closed`, even when it
  is allowed.
- When the intervention action is settled (`failed` or `completed`), the
  matching `mark_failed` or `mark_completed` acknowledges it even when
  `allowedResolutions` does not list that label. Any other resolution must be
  allowed, including caller-defined labels. `actionOutcome` is optional and
  must match the settled outcome. `mark_completed` on a failed action,
  `mark_failed` on a completed action, or a different `actionOutcome` returns
  409 `resolution_conflict`.
- When the intervention action is unsettled (`unknown` or `in_progress`),
  `mark_failed` or `mark_completed` requires the matching `actionOutcome` of
  `failed` or `completed`, and is accepted even when `allowedResolutions` does
  not list the label. Any other resolution must be allowed and requires a
  definite `actionOutcome`. A missing outcome returns 409
  `compensation_closed`; `actionOutcome: "unknown"` returns 400
  `invalid_resolution`. A mark label with a mismatched `actionOutcome`
  returns 409 `resolution_conflict`. The supplied outcome is recorded on the
  action as evidence and does not change the record outcome.
- An exact replay of any retained resolution returns 200 with the current
  record before the closed and allowed-list checks. A non-replay resolution
  against a resolved intervention returns 409 `resolution_conflict`, and a
  non-replay resolution outside `allowedResolutions` returns 400
  `invalid_resolution`, except for the terminal mark labels above.

Acknowledging a terminal failure records the resolution, evidence,
`resolvedAt`, and resolution digest on the intervention and its history. It
does not open a fresh intervention, change the record outcome, or re-settle
the root. Inspection reports `needs_intervention` only while that intervention
is open; after acknowledgment it reports the terminal reason.

## Record schema

One record exists per root run id in origin state, version 1. An unsupported
record version is refused with 400 `unsupported_compensation_version` and is
never silently dropped.

| Field | Meaning |
| --- | --- |
| `version` | Record schema version. This engine writes 1. |
| `id` | Root run id. |
| `phase` | `declared`, `running`, `waiting`, `needs_intervention`, `completed`, `compensation_failed`, or `interrupted`. |
| `outcome` | `completed`, `compensation_failed`, or `interrupted` once terminal; absent while open. |
| `originalFailure` | `{childId, value}` retained exactly for the root settlement. |
| `actions` | Declared plan and per-action outcomes. |
| `intervention` | Current structured intervention, when one exists. |
| `interventions` | Ordered history of all interventions, including resolved ones. |
| `blockingActionId` | Action currently blocking progress, when known. On `compensation_failed` with an open intervention it names the intervention's action; otherwise it names the failed action. |
| `externalWaitId` | Optional external wait blocking the action. |
| `waitReason` | Optional bounded reason for the wait. |
| `intentDigest` | SHA-256 of the canonical begin intent. |
| `createdAt`, `updatedAt` | Engine times for declaration and last mutation. |
| `terminalAt` | Engine time the aggregate became terminal. |
| `rootState`, `settledAt` | Root promise projection after the last mutation. |

Each action retains `actionId`, `targetChildId`, `compensationChildId`,
`declarationIndex`, `order`, optional `group`, `state`, optional `outcome`,
optional `failure`, optional `evidence`, `started`, `reports`, `reportedAt`,
optional `externalWaitId`, optional `waitReason`, and
`allowedResolutions`.

### Action states

| State | Meaning |
| --- | --- |
| `not_started` | Declared, with no start report or outcome. |
| `in_progress` | Started or suspended without a terminal outcome. |
| `completed` | The action reported success. |
| `failed` | The action reported permanent failure. The failure is retained. |
| `unknown` | The action started without a known effect. It never counts as completed. |

### Phases and transitions

| From | To | Trigger |
| --- | --- | --- |
| none | `declared` | Leased `begin` commits the plan and original failure. |
| `declared` | `running` | An action reports started or an outcome while other actions remain open. |
| `running` | `waiting` | The in-progress actions are all waiting on external waits. |
| `waiting` | `running` | A waiting action reports progress without a wait, or another action is in progress without a wait. |
| any open phase | `needs_intervention` | An action reports `unknown`, or a caller opens an intervention, and the aggregate is not terminal. |
| any open phase | `compensation_failed` | Any action reports `failed`. |
| any open phase | `completed` | Every action is `completed`. |
| any open phase | `interrupted` | Cancellation or the absolute root deadline wins the terminal race. |
| `needs_intervention` | `completed` or `compensation_failed` | Operator resolution supplies an action outcome and the aggregate becomes terminal. |
| `needs_intervention` | `running` | Operator resolution without an action outcome authorizes the worker, leaving the action `unknown` while it settles. |

The open phases are `declared`, `running`, `waiting`, and
`needs_intervention`. `completed`, `compensation_failed`, and `interrupted`
are terminal outcomes. A `compensation_failed` record can still carry an
open intervention for operator acknowledgment; the root settlement has
already happened and resolution cannot reopen the record or rewrite an action
outcome.

### Aggregate outcome

The aggregate is `completed` only when every action is `completed`. Any
`failed` action makes the aggregate `compensation_failed`. An `unknown`
action does not count as completed. While its intervention is open, the
record is in `needs_intervention`; after a resolution without an action
outcome, the record can be `running` while the action remains `unknown` and
the authorized worker settles it. Successful actions remain visible when
another action fails.

## Terminal visibility and root settlement

Compensation does not add a promise state. While the record is open, the
engine refuses every external root settlement path with 409
`compensation_open` and the current record: leased `task.fulfill`, direct
`promise.settle`, and a `task.fence` nested `promise.settle`. The nested
fence refusal is carried in the inner action status and data. The root stays
pending and callers continue to observe a non-terminal run.

When the aggregate becomes `completed` or `compensation_failed`, the engine
settles the root once through the normal settlement path as `rejected`,
using the exact `originalFailure.value`. The compensation outcome is
authoritative in the compensation record, not in a new promise state.
`promise.get`, `compensation.get`, and `run.inspect` expose the relevant
views.

An external `promise.settle` cannot settle a root while its compensation is
open. Cancellation and the absolute root deadline are the terminal races
that can interrupt compensation.

### Cancellation interplay

Cancellation keeps its existing terminal race and fencing:

- If cancellation commits while compensation is open, the compensation
  record becomes `interrupted`. Completed and failed action outcomes are
  retained. Started but unfinished actions become `unknown`; actions never
  started remain `not_started`. Later leased compensation writes and
  non-replay resolutions are refused with 409 `compensation_closed`; an
  exact replay of a retained resolution returns 200. Inspection reports
  `reason.kind=interrupted` with unknown authority and never describes a
  clean rollback.
- If the root's absolute deadline elapses while compensation is open, the
  root settles as `rejected_timedout` and the compensation record becomes
  `interrupted` in the same way. Later compensation writes and non-replay
  resolutions are refused with 409 `compensation_closed`; an exact replay of
  a retained resolution returns 200. Inspection reports
  `reason.kind=interrupted` with unknown authority and a timeout-specific
  detail.
- If compensation committed its terminal outcome first, the root is already
  `rejected`. A later cancellation records
  `winner=completed_before_cancel` and leaves the compensation outcome
  unchanged.
- Cancellation propagation applies the same interruption rule to pending
  normal child runs that have their own compensation records.

### Retry and lease versions

The record persists across later attempts and lease versions of the run.
Once compensation begins, the SDK must not offer the original effect to the
ordinary root retry policy again. Each compensation action has its own
application policy and executes as an ordinary recorded child. Settled
actions replay rather than re-execute. The engine does not enforce an
action retry policy and does not schedule work.

## Inspection

`run.inspect` includes the compensation record. Its `reason` also reflects
the compensation phase:

| Phase | Inspection reason |
| --- | --- |
| `waiting` | `kind=approval`, `action=settle_approval`, with `waitId`. |
| `needs_intervention` | `kind=needs_intervention`, `action=resolve_intervention`. |
| `compensation_failed` with open intervention | `kind=needs_intervention`, `action=resolve_intervention`. The intervention is an operator acknowledgment step; resolving it does not reopen the record. After acknowledgment, inspection reports the terminal reason. |
| `interrupted` | `kind=interrupted`, `action=reconcile_effect`, `authority=unknown`. |
| open `declared` or `running` | `kind=unknown`, `action=inspect_run`, `authority=observed`, with the blocking action in the record. |

The reason's `state` is the compensation phase. When a blocking action is
known, `childId` names its target child and `function` carries the reserved
compensation child id. On `compensation_failed` with an open intervention,
`blockingActionId` names the intervention's action and `childId` names that
action's target child. Once no intervention is open, they name the failed
action. The compensation record remains the authoritative source for action
outcomes.

## Retention and authority

Compensation records live in origin state for the root record lifetime,
exactly like cancellation records and promises. There is no receipt expiry
or separate cleanup pass. Origin removal and deployment KV retention are the
outer boundary. Unsupported versions are rejected rather than discarded.

The engine has no authenticated principal. `compensation.resolve` is an
operator operation by contract, but the transport cannot yet distinguish an
operator from another caller that can publish on the request subject. The
broker permission boundary is unchanged; see
[broker permissions](broker-permissions.md).

## Limits

All string limits are UTF-8 byte lengths and reject null bytes.

| Field | Limit |
| --- | --- |
| actions per plan | 256 |
| `actionId` | 1 to 256 bytes |
| `targetChildId` | 1 to 512 bytes |
| `group` | 128 bytes |
| `externalWaitId` | 512 bytes |
| `waitReason` | 1024 bytes |
| `evidence` and resolution evidence | 2048 bytes |
| `allowedResolutions` | 16 entries, each 1 to 64 bytes |

The begin intent is also bounded by the ordinary origin-state payload limit.
The original failure value uses the existing opaque `Value` contract and is
not an evidence field.

## Provider idempotency and effect claims

The engine does not call providers, reserve inventory, issue refunds, or
inspect external systems. It cannot prove that an action's effect happened,
did not happen, or was undone. Those claims belong to the application and
its provider integration.

Applications must supply provider idempotency keys or a provider lookup
before choosing a compensating effect. A reserved child id is a durable
identity, not an exactly-once effect guarantee. Two workers can still call a
provider unless the provider honors one idempotency key or an atomic claim.
An action outcome of `unknown` is the honest state when an effect started
without a retained outcome. It must never be read as success or as proof
that no effect occurred.

## HTTP status mapping

NATS returns `head.status`. Connect maps the same engine status to an HTTP
status and Connect error code, with the message form
`<kind> failed: <code>: <detail>`.

| Engine status | Connect code | Compensation refusals |
| --- | --- | --- |
| 400 | `invalid_argument` | `unsupported_compensation_version`, `invalid_compensation_plan`, `invalid_resolution`, malformed input, bound violations |
| 404 | `not_found` | `not_found`, `compensation_action_not_found` |
| 409 | `already_exists` | `compensation_plan_conflict`, `compensation_action_outcome_conflict`, `compensation_open`, `compensation_closed`, `intervention_conflict`, `resolution_conflict`, `run_not_pending`, `lease_holder_mismatch`, `not_acquired` |
