# Mutation outcomes

This document is the public contract for telling a committed mutation from a
conflicting retry after a lost reply. It covers every mutating request in the
engine protocol. The executable evidence is
[the mutation outcome tests](../tests/mutation_outcomes_test.rs).

## The reconciliation model

A mutation is identified by its durable target, not by the transport
correlation ID. `corrId` only correlates one request with one response. A
retry after a disconnect may use a new `corrId` and still be the same mutation.

For promise, task and schedule operations, the committed evidence is the durable
origin record that the mutation read or wrote: a promise, task, schedule, or
the task state produced by a callback. The response to the first request and a
later read usually return that same record. The record is not a history:
later transitions can overwrite fields such as task owner, version, state, and
a schedule's next run time.

Evidence lives for as long as the origin state retains the record. There is no
application-level receipt expiry. Promise expiry does not remove a promise; it
settles the promise in a terminal state. Task lease expiry does not remove a
task; it returns the task to pending at the same version. `schedule.delete` is
the only public mutation that removes its record, and it leaves no tombstone.
Deployment KV retention and backup policy determine the outer retention
boundary.

The two transports expose the same outcomes:

- NATS returns `head.status` in the response envelope.
- Connect/HTTP returns a successful response for protocol success and maps
  status 400, 404, 409, 422, 403, 501 to its corresponding RPC error.
  `task.suspend` status 300 is a successful response with preload data, not an
  error.
- A broker acknowledgement, a NATS reply publish, and an HTTP response are
  separate events. A missing reply does not imply that the origin state was
  not committed. Retries are evaluated against the committed state.

For create, settle, and schedule create, a repeat with the same identity and
different intent returns status 200 with the retained record, not a typed
conflict. The caller must compare the returned record with its intent. This is
the conflict signal. A caller that checks only the status cannot distinguish
these retries from an idempotent success.

## Object mutations

An [object commit](durable-objects.md#recover-a-lost-reply) changes one
versioned key. If the caller supplies a command ID and fingerprint, the
same commit records a receipt. Read it with `object.get` using the original
command ID. A matching retry returns the original result and version.
A conflicting fingerprint returns 409. An unmatched expected version returns
200 with `committed: false` and leaves the key unchanged. Without a command
ID, a lost reply may require application-level reconciliation.

An [exclusive turn](durable-objects.md#exclusive-actor-turns) can lose its
registration or grant reply. A raw caller can poll the same `waiterId` to
recover its position or live token. A denial without a position means that
registration has ended or never arrived. Withdrawal only removes a pending
entry. An unconfirmed grant may hold the key until lease expiry. A fresh
SDK invocation gets a new place in the queue.
If renewal fails, stop the handler and discard its tentative state. Recover
a lost `object.turn.commit` reply by reusing the original command ID and
input. An earlier attempt may have committed before the failure.

## Actor invocations

For [`object.invoke`](durable-actors.md#wire-contract), recover by origin,
name, key and invocation ID. A command receipt or live waiter ID cannot
identify this call. The engine retains the record for the life of the origin.

| Lost reply | Safe next step |
| --- | --- |
| `submit` | Repeat with the same method, encoded input and attempt limit. A mismatch returns 409 `invocation_conflict`. |
| `claim` or `renew` | Stop work without a confirmed lease. The abandoned attempt counts toward the limit. The engine can reassign the head after expiry. |
| `checkpoint` | Stop the attempt and use `get` to inspect the latest index and progress. A repeated write at an old index is fenced. |
| `complete` or `fail` | Query status. A succeeded call retains its original result even after later writes. A new invocation ID would create new work. |
| `cancel` | Read or repeat cancellation. Any terminal status wins over a later cancellation. Reconcile in-flight external effects separately. |

## Promise mutations

Origin state lifetime ends for a run's children when an operator
[archives the run](run-retention.md). The archive keeps the same evidence until it
is deleted. After that, a retry for a child is refused.

| Mutation | Request identity and intent comparison | Evidence a caller reads | Retention | Same identity, different intent |
| --- | --- | --- | --- | --- |
| `promise.create` | Origin and `id`. Intent is `param`, `tags`, `timeoutAt`. The first create wins; a repeat returns the existing record unchanged. | `data.promise` on the response, or `promise.get`. Compare `param`, `tags`, `timeoutAt`, and `createdAt`. | Promise lifetime in origin state. Expiry settles the record but keeps these fields. | 200 with the original record. The returned fields differ from the conflicting intent; there is no 409. |
| `promise.settle` | Origin and `id`. Intent is settlement `state` and `value`. A repeat on a settled promise returns the retained record. | `data.promise`, or `promise.get`. Compare `state`, `value`, and `settledAt`. | Promise lifetime in origin state. | 200 with the first settlement. The retained `state` and `value` differ from the conflicting intent; there is no 409. |
| `promise.register_callback` | Origin, `awaiter`, and `awaited`. The pair is the whole intent; a repeat is deduplicated. | 200 response with the awaited promise. The registration set is not readable directly; the effect appears as the awaiter task's resume or later execution. A settled awaited promise triggers the resume immediately. | The callback entry is removed when the awaited promise settles. The resume is retained on the awaiter task. | A different `awaiter` or `awaited` is a new identity, not a conflict. Missing awaited is 404; missing or targetless awaiter, or a non-external awaited promise, is 422. |
| `promise.register_listener` | Origin, `awaited`, and `address`. The pair is the whole intent; a repeat is deduplicated. | 200 response with the awaited promise, then an unblock delivery when the awaited promise settles. The listener set is not readable directly. | The listener entry is removed when the awaited promise settles. | A different address registers another listener. Missing awaited is 404; a non-external awaited promise is 422. |

## Task mutations

| Mutation | Request identity and intent comparison | Evidence a caller reads | Retention | Same identity, different intent |
| --- | --- | --- | --- | --- |
| `task.create` | Origin and task ID, which is the action's promise ID. Create intent is the embedded `promise.create`; acquisition intent is `pid` and `ttl`. | `data.task`, `data.promise`, and `data.preload`, or `task.get` and `promise.get`. Compare promise fields for create intent and task `version`, `pid`, `state` for acquisition. | Task and promise lifetime in origin state. Later acquisitions overwrite owner and version. | A pending offer is re-acquired with a new version and the supplied `pid`/`ttl`; this is a new successful acquisition, not a no-op. An acquired, suspended, or halted task returns 409 without mutation. A fulfilled task returns the retained task and promise. A targetless promise returns 422. |
| `task.acquire` | Origin, `id`, and `version`; intent also includes `pid` and `ttl`. The supplied version is the fencing identity. | `data.task` on 200, otherwise `task.get`. Compare `state`, `version`, and `pid`. | Current task record. The lease deadline itself is not exposed by the API. | After a committed acquire the task is at `version + 1`, so the same request returns 409. A different `pid` or `ttl` at the old version also returns 409 and leaves the owner unchanged. |
| `task.heartbeat` | Origin, `pid`, and the batch of `(id, version)` items. A matching item renews from the request time. The response is always 200 and gives no per-item renewal confirmation. A canceled run adds an optional `cancellations` notice. | `task.get` for each item: `state`, `pid`, and `version` show whether the caller still owns the lease. The deadline is not exposed; survival past the old deadline is the observable effect of renewal. The cancellation record shows whether the lease holder observed cancellation. | Current task lease only; cancellation notices come from the retained cancellation record. | An item with the wrong `pid`, wrong version, missing task, or non-live root is skipped silently while other items renew. The renewal response is identical, so read the task. A cancellation notice does not renew a lease. |
| `task.release` | Origin, `id`, and `version`. There is no payload intent. | `task.get`: `pending`, no `pid`, and the same version after a committed release. | Current task record. A later acquisition overwrites it. | There are no other intent fields. A stale version returns 409. A missing task is 404; a task that is not acquired or has a non-live root is 409. |
| `task.suspend` | Origin, `id`, `version`, and the set of callback pairs. | `task.get`: `suspended` after a 200. A 300 means at least one awaited promise was already settled; the task stays `acquired` and the response carries preload. | Suspended task and callback entries until the awaited promises settle. | While acquired, different callbacks can produce a different 200 or 300 and different registrations. After a 200 the task is suspended and a repeat returns 409. A 300 is repeatable while the task remains acquired. |
| `task.fulfill` | Origin, `id`, `version`, and the embedded settlement `state` and `value`. | `data.promise` on 200, or `promise.get`; `task.get` reports `fulfilled`. | Settled promise and fulfilled task for the origin state lifetime. | After a committed fulfill the same request returns 409. A different settlement at the old version also returns 409 and cannot change the retained outcome. |
| `task.fence` | Origin, `id`, `version`, and the inner action kind, child ID, and payload. The task must remain acquired at that version. | `data.action.head.status` and `data.action.data.promise`, or `promise.get` for the child. The task itself is unchanged. | Child promise or settlement for the origin state lifetime. | The outer status stays 200 while the fence is valid. Inner create returns the retained child for the same ID; inner settle returns the retained settlement. A missing child settle has inner status 404 with outer status 200. A stale task version is 409. |
| `task.halt` | Origin and `id`. There is no payload intent. | `task.get`: `halted`. | Current task record. | Repeating halt returns 200 and is idempotent. A fulfilled task or a non-live root returns 409. A missing task is 404. |
| `task.continue` | Origin and `id`. There is no payload intent. | `task.get`: `pending` at the same version. | Current task record. | After a committed continue the task is pending and a repeat returns 409. A task that is not halted or has a non-live root returns 409. A missing task is 404. |

`task.create`, `task.acquire`, `task.release`, `task.fulfill`, and
`task.suspend` return 404 when the task is absent. They return 409 when the
root is not live, except `task.create`, which can create the root. A task lease
timeout is delivered as an internal `task.timeout` and moves an acquired task
to pending without incrementing its version. The old acquisition's version is
then stale.

## Schedule mutations

| Mutation | Request identity and intent comparison | Evidence a caller reads | Retention | Same identity, different intent |
| --- | --- | --- | --- | --- |
| `schedule.create` | Origin and `id`. Intent is `cron`, `promiseId`, `promiseTimeout`, `promiseParam`, and `promiseTags`. The first create wins. | `data.schedule`, or `schedule.get`. Compare the intent fields plus `createdAt`. `nextRunAt` and `lastRunAt` are execution state and can advance between retries. | Until `schedule.delete` or origin removal. | 200 with the original schedule. The returned intent fields differ from the conflicting request; there is no 409. |
| `schedule.delete` | Origin and `id`. The intent is absence; there is no payload. | The 200 response if it was observed, then `schedule.get` returning 404. A repeat delete returns 404. | No tombstone. Absence is the only retained evidence, and it cannot prove that this caller's delete removed an existing schedule. | There is no different intent. A 404 means the schedule is absent, whether it was deleted by this caller, deleted earlier, or never created. |

## Signal inbox mutations

The signal inbox uses a typed receipt rather than the record-comparison model
used by create and settle. Its identity and conflict contract is in
[signal inbox](signal-inbox.md).

| Mutation | Request identity and intent comparison | Evidence a caller reads | Retention | Same identity, different intent |
| --- | --- | --- | --- | --- |
| `signal.send` | Origin, `inbox`, `signal`, and `messageId`. Intent is the payload hash, `timeoutAt`, and optional generation. The first accepted payload wins. | `data.receipt`, or `signal.receipt`. Compare `sequence`, `payloadHash`, and `state`. | Dedupe record for the logical inbox's retained life, including terminal state. Payload is compacted at terminal state. | Same payload returns 200 with the original receipt and `duplicate: true`. Different payload returns 409 `conflict` with the original receipt and no second delivery. A new id to a terminal run is 409 `workflow_finished`; an explicit non-active generation is 409 `generation_closed`; a full queue is 429 `inbox_full`; a passed deadline is 410 `expired`. |
| `signal.receive` | Origin, `inbox`, `signal`, `generation`, and `cursor`, plus `taskId` and `version` for a waiting receive. | `data.message` and its receipt. `replay: true` marks a repeated assignment. | Assignment and payload until terminal compaction; dedupe receipt afterward. | The same generation and cursor returns the same message without increasing `deliveryCount`. A new cursor consumes the next logical message. An old generation without an assignment is 409 `generation_closed`. |
| `signal.bind` | Origin, `inbox`, `generation`, and `taskId`. | `data.inbox`, `data.activeGeneration`, and `data.taskId`. | The active generation's bound task until the next bind or terminal state. | A newer generation activates and binds without consuming a message. The same generation and task is idempotent. A different task at the active generation is 409 `conflict`; an older generation is 409 `generation_closed`; a terminal inbox is 409 `workflow_finished`. Bind before the predecessor settles so the successor owns the terminal projection. |
| `signal.receipt` | Origin, `inbox`, `signal`, and `messageId`. | `data.receipt`. | Dedupe record lifetime. | Read only. 404 means no dedupe record exists. |
| `signal.close` | Origin and `inbox`. | `data.state`. | Terminal state and compacted dedupe records. | A repeat close returns 200 with `state: "terminal"`. |

## Cancellation mutations

Cancellation uses a caller-supplied `cancelId` and a retained intent digest.
The complete record schema, stages, propagation, and effect evidence are in
[cancellation](cancellation.md).

| Mutation | Request identity and intent comparison | Evidence a caller reads | Retention | Same identity, different intent |
| --- | --- | --- | --- | --- |
| `cancel.request` | Origin, run `id`, and `cancelId`. Intent is reason version, code, detail, and requester. | `data.cancellation`, `data.promise`, or `cancel.get`. Compare `intentDigest`, `winner`, `stage`, `reason`, and `rootState`. | Root record lifetime in origin state. | Same `cancelId` returns 409 `cancel_id_conflict` with the first record. A different `cancelId` returns 200 with the first record unchanged. |
| `cancel.get` | Origin and run `id`. | `data.cancellation` and `data.promise`. | Root record lifetime. | Read only. 404 means no cancellation record exists. |
| `cancel.ack` | Run `id` plus the recorded lease `pid` and `version`. Intent is effect certainty, evidence, and cleanup outcome. | `data.cancellation.worker`, `stage`, and `ackDigest`. | Root record lifetime. | The same body is idempotent. A different body returns 409 `ack_conflict`. A wrong holder returns 409 `lease_holder_mismatch`; a never-acquired run returns 409 `not_acquired`. |
| `cancel.reconcile` | Run `id`. Intent is outcome and evidence. | `data.cancellation.reconciliation`, `effect`, and `reconcileDigest`. | Root record lifetime. | The same body is idempotent. A different body returns 409 `reconcile_conflict`. |

Cancellation records are also written for pending normal children, with
`rootId` and `rootCancelId` pointing at the root cancel. A child create that
names a canceled parent returns 409 `parent_canceled` and writes no child,
task, outbox, or execute intent.

On NATS, only `cancel.request` emits `created`. The ack and reconcile digests
are optional public record fields and appear after their operation commits.

## Compensation mutations

Compensation uses one record per run and the action identity declared at
begin. The complete contract, states, and limits are in
[compensation](compensation.md).

| Mutation | Request identity and intent comparison | Evidence a caller reads | Retention | Same identity, different intent |
| --- | --- | --- | --- | --- |
| `compensation.begin` | Origin and run `id`. Intent is record version, original failure, action ids, target children, order, and group. | `data.compensation`, `data.promise`, or `compensation.get`. Compare `intentDigest`, `originalFailure`, and the action mapping. | Root record lifetime in origin state. | Same intent returns 200 with the first record and `created: false`. Different intent returns 409 `compensation_plan_conflict` with the first record. |
| `compensation.action_report` | Run `id` and `actionId`. New outcomes also require the current lease `pid` and `version`. | `data.compensation.actions`, `reports`, `phase`, and `intervention`. | Root record lifetime. | Same action id and outcome returns 200 without a second report, including on terminal and interrupted records. A different outcome returns 409 `compensation_action_outcome_conflict` on a live record and 409 `compensation_closed` on a terminal or interrupted record. Stale lease is 409 `lease_holder_mismatch`. |
| `compensation.intervention_open` | Run `id`, `actionId`, failure, evidence, allowed resolutions, and external wait id. New opens require the current lease. | `data.compensation.intervention`. | Root record lifetime. | Same intent returns 200. Different intent returns 409 `intervention_conflict`. |
| `compensation.resolve` | Run `id`, `actionId`, resolution, evidence, and optional action outcome. Operator operation, not leased. | `data.compensation.intervention.resolution`, `resolutionDigest`, action reports, and aggregate outcome. | Root record lifetime. | An exact replay returns 200 in every phase because the retained history is checked first. A different intent against a resolved intervention returns 409 `resolution_conflict`; a non-replay on a `completed` or `interrupted` record returns 409 `compensation_closed`. `actionOutcome: "unknown"` is 400 `invalid_resolution`. A resolution outside the allowed list is 400 `invalid_resolution`; terminal mark acknowledgments bypass only the allowed-list check. |
| `compensation.get` | Origin and run `id`. | `data.compensation` and `data.promise`. | Root record lifetime. | Read only. 404 means no compensation record exists. |

When the aggregate reaches `completed` or `compensation_failed`, the engine
settles the root once as `rejected` with the exact `originalFailure.value`.
The compensation record is the authoritative outcome. While the record is
open, leased `task.fulfill`, direct `promise.settle`, and a `task.fence`
nested `promise.settle` return 409 `compensation_open` and write no
settlement.

## Broker-internal mutations

Timeout messages are not client requests and have no reply. Their identity
fields make redelivery harmless:

| Kind | Identity and repeat behavior | Committed evidence |
| --- | --- | --- |
| `promise.timeout` | `(id, timeoutAt)`. A stale deadline is ignored. Every dispatch first projects due promise expiry, so a due timeout may commit during any request, not only the timeout delivery. A repeat sees the terminal record. | Promise `state`, `value`, and `settledAt`. |
| `task.timeout` | `(id, version, type, timeoutAt)` plus the armed task state. A stale version, type, deadline, or state is ignored. A due lease timeout moves the task to pending; a retry timeout re-arms and republishes execute intent. A repeat after the transition is a no-op. | Task `state`, `version`, `pid`, and the execute outbox. |
| `schedule.timeout` | `(id, token)`. A stale token is ignored. A due delivery fires each due occurrence and advances `nextRunAt`; a repeat after the advance finds nothing due. Recreating a deleted schedule issues a new token. | Schedule `nextRunAt`, `lastRunAt`, and the schedule-fired `promise.create` outbox entry. |

`debug.start`, `debug.stop`, `debug.reset`, `debug.tick`, and `debug.snap` are
operator mutations, not application mutations. They are available only when
the server runs with `--debug`; the normal request path returns 501. They do
not participate in the application reconciliation contract above.

## What to do after a lost reply

### Promises

- `promise.create`: send the create again with the same ID. Compare the
  returned `param`, `tags`, and `timeoutAt` with the intended values. Equal
  fields mean the retry is equivalent to the committed create. Different
  fields mean an earlier create won; do not treat the retry as an overwrite.
  If a `promise.get` returns 404, no create has committed.
- `promise.settle`: read the promise, or repeat the settle. Compare the
  retained `state` and `value` with the intended settlement. A 200 can carry a
  previous settlement, including `rejected_timedout`. A 404 means the promise
  does not exist.
- `promise.register_callback`: repeat the same `(awaiter, awaited)` pair. The
  registration is deduplicated. If the awaited promise is already settled,
  check the awaiter task's state and resumes rather than expecting a callback
  entry.
- `promise.register_listener`: repeat the same `(awaited, address)` pair. The
  registration is deduplicated. Settlement produces an unblock delivery; a
  retry after settlement does not recreate the listener.

### Tasks

- `task.create`: read the task and promise. A pending offer may have been
  acquired again, so use the returned version and PID rather than assuming
  the first version. A 409 means the task is acquired, suspended, or halted;
  a 422 means the existing promise has no target.
- `task.acquire`: read the task. `acquired` at `version + 1` with your PID
  means the first acquire committed. `pending` at the version you sent means
  it did not; retry with that version. Another owner or version means a
  different acquisition won.
- `task.heartbeat`: never infer success from the 200 response. Read each task
  and compare state, version, and PID with the batch. Resend the same batch
  after a lost reply; mismatched items remain skipped.
- `task.release`: read the task. `pending` at the sent version with no PID
  means the release committed. `acquired` at a newer version means another
  acquisition superseded it. A retry that returns 409 does not by itself
  distinguish those cases.
- `task.suspend`: read the task. `suspended` means the 200 committed. If the
  response was 300, the task stayed acquired; repeat the same callbacks to
  recover the same preload. A 409 after a lost reply is expected once the
  task is suspended.
- `task.fulfill`: read the promise. The retained terminal state and value are
  authoritative even when a retry returns 409. A 404 means the task is absent.
- `task.fence`: repeat the same action while the task is acquired at that
  version. Compare the inner action's promise with the intended child create
  or settlement. A 409 means the task lease moved; read the child directly.
- `task.halt`: repeat the same request or read the task. A second halt is a
  200. A 409 means the task is fulfilled or its root is not live.
- `task.continue`: repeat the same request or read the task. `pending` means
  the continue committed even though the repeat returns 409.

### Schedules

- `schedule.create`: repeat the same create and compare `cron`, `promiseId`,
  `promiseTimeout`, `promiseParam`, `promiseTags`, and `createdAt`. The first
  schedule wins. Ignore `nextRunAt` and `lastRunAt` when comparing intent
  because the scheduler advances them.
- `schedule.delete`: read the schedule. A 404 on the retry and on the read
  means the desired absence is in effect. The engine cannot prove whether the
  lost reply followed a successful delete of an existing schedule or an
  already absent schedule. If that distinction matters, read the schedule
  before deleting or record the intent outside the engine.

### Signal inbox

- `signal.send`: repeat the same identity and payload. The response is the
  original receipt, including after rollover and terminal compaction. Compare
  `payloadHash` and `sequence`. A 409 `conflict` means a different payload won
  that identity; do not retry with a new id unless the intent really is a new
  message. A 429 `inbox_full` means nothing was accepted; consume queued
  messages and retry the same identity.
- `signal.receive`: repeat the same generation and cursor. A committed
  assignment replays the same message and does not increase
  `deliveryCount`. An empty non-waiting receive returns no message; a waiting
  receive suspends the task until a send arrives.
- `signal.bind`: repeat the same generation and task. A newer generation
  activates without consuming a message. A 409 `conflict` means the active
  generation belongs to another task, a 409 `generation_closed` means the
  named generation is older, and a 409 `workflow_finished` means the logical
  run is terminal. Bind the successor before the predecessor settles.
- `signal.receipt`: repeat the read. It is the reconciliation path for send
  and receive outcomes and reports `expired` after the deadline passes.
- `signal.close`: repeat the close or read a receipt. Terminal compaction is
  permanent for the logical run.

### Cancellation

- `cancel.request`: repeat the same `cancelId` and intent. The response is the
  retained record, including after a lost reply. A 409 `cancel_id_conflict`
  means the same id was used with different intent; read the record before
  deciding. A different cancel id returns the first record unchanged.
- `cancel.ack`: repeat the same lease holder and body. A different body is
  `ack_conflict`; a wrong holder is `lease_holder_mismatch`; a run with no
  recorded acquisition is `not_acquired`.
- `cancel.reconcile`: repeat the same outcome and evidence. A different body
  is `reconcile_conflict`. Reconciliation is the final effect evidence and
  does not rewrite the promise's terminal winner.

### Compensation

- `compensation.begin`: repeat the same record version, original failure,
  and action plan. Compare `intentDigest` and the reserved child mapping.
  A different plan is `compensation_plan_conflict`; read the first record.
- `compensation.action_report`: repeat the same action id and outcome. A
  different outcome is `compensation_action_outcome_conflict` on a live
  record and `compensation_closed` on a terminal or interrupted record. It
  never replaces the retained outcome. A new outcome needs the current
  lease; an exact replay does not mutate and can be answered without one.
- `compensation.intervention_open`: repeat the same action, failure,
  evidence, allowed resolutions, and wait id. A different body is
  `intervention_conflict`.
- `compensation.resolve`: repeat the same resolution and optional action
  outcome. Replay is checked across the retained intervention history before
  phase refusals, so an exact replay returns 200 in every phase. A different
  resolution is `resolution_conflict`; a non-replay on a `completed` or
  `interrupted` record is `compensation_closed`. `actionOutcome: "unknown"`
  is 400 `invalid_resolution` in every phase. Resolution does not rewrite the
  original failure or earlier action reports. A terminal
  `compensation_failed` record accepts `mark_completed` and `mark_failed`
  even when `allowedResolutions` does not list them; any other resolution
  must be allowed. A non-replay `retry` is `compensation_closed`, and an
  unsettled action needs a definite `actionOutcome`. Without
  `actionOutcome`, an unknown action stays unknown and the next definite
  worker report settles it once while the record remains open.
- `compensation.get`: read the record after any lost reply. If it returns
  404, no plan was declared. If the root is still pending, the record's
  `phase` and `blockingActionId` are the reconciliation path.

## Open limits

- Create, settle, and schedule create have no typed conflict status. Their
  conflict signal is the retained record in a 200 response. Callers must
  compare the record; a status-only retry is ambiguous.
- Heartbeat has no per-item result. The batch status is 200 whether every item
  renewed, some were skipped, or all were skipped. Task reads are the
  reconciliation path.
- Schedule delete has no tombstone. Absence is the only evidence, and it does
  not establish that this caller's delete removed an existing schedule.
- Signal inbox capacity bounds queued messages, not the dedupe index or
  payloads retained for replay. Signal operations are available on both the
  NATS envelope and the Connect-RPC `SignalService`.
- Cancellation has no authenticated principal in this slice. `requester` is
  caller-supplied and `requesterAuthenticated` is false. Cancel grants no
  more than `promise.settle` with `rejected_canceled` until principal binding
  lands.
- The contract is record-based, not a historical receipt. A later transition
  can replace the evidence of an earlier mutation, and origin KV retention is
  the outer limit on how long any evidence remains available.
