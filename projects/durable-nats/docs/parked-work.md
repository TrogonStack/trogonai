# Parked work

## What parked means

Parked is an operator description. Most parked conditions have no stored
engine state, no single parked inventory, and no persistent reason field. The
exception is a versioned task whose dispatch has not been claimed: it carries a
bounded `parked` record with reason `version_unavailable`, described in
[Origin and worker routing](routing.md#function-version-admission-and-routing).
Use the evidence for the particular condition, and keep the retained task and
promise IDs unchanged while investigating.

The request consumer has `max_ack_pending: 2`. A finite `--max-deliver N` is
what makes a persistently failing request stop redelivery and emit a
`MAX_DELIVERIES` advisory. The default is unlimited redelivery, so the advisory
is absent unless a delivery limit is configured.

## Conditions and recovery

| Condition | How it shows up | Automatic behavior | Operator action |
| --- | --- | --- | --- |
| The engine cannot read or decode an origin's state | Request processing logs `execute request` with a load or decode error. With `--max-deliver N`, the broker emits an advisory with stream, consumer, sequence, and delivery count, and the engine logs `request delivery quarantined at max-deliveries`. | Before the cap, another delivery can succeed after the state is repaired. After the cap, JetStream stops delivering that retained request. | Restore readable state, reconcile external effects, then inspect and repair the exact stream sequence. Do not replay over an unreadable or unrestored origin. |
| A worker cannot decode the task input | The engine stores `param` as opaque data, so this is a worker outcome, not an engine decode error. A worker that follows the decode-failure contract settles the task `rejected`; `promises inspect` shows a terminal root, `taskState: fulfilled`, and the retained error value. No delivery-cap advisory is emitted because the fulfill request succeeded. | No automatic retry. The task and promise are terminal and keep their IDs. | Fix the input, codec, or key material. Replaying the original create is a no-op and does not requeue the task. A same-identity requeue needs an explicit engine operation and is not currently provided. |
| No connected worker registers the function or version | `promises inspect` reports `reason.kind: unknown`, `reason.action: check_workers`, the root ID, and `missingEvidence` containing `worker registration and capacity`. The task remains pending when the worker leaves an unrecognized execute untouched. | The engine sends `execute` over core NATS and re-arms the task retry timer. A worker that arrives with the required registration can complete the same task. The retry timer is not a worker-fleet inventory. | Start or deploy a worker with the required function and target. If a worker receives an unknown function, its runtime may ignore it or reject it; an ignored execute remains automatic, while a rejection is terminal and needs the same owner decision as a decode failure. |
| A versioned task has no compatible claimant | The task carries `parked.reason: version_unavailable` with the required function, version, subject, dispatch count, and last dispatch time; `run.inspect` reports `reason.kind: version_unavailable`. This does not claim that no compatible capacity exists. | The engine re-offers the task on a worker announce that declares the exact function and version for the derived subject, or on the fixed 30 second backstop. | Start or deploy a worker that declares the required function and version for the target group. Evidence: `parked_task_reports_version_unavailable_and_announce_wakes_it` in [live version admission tests](../tests/version_admission_live_test.rs). |
| A request exhausted its delivery cap | The advisory is the reason signal. `repair --dry-run` reads the retained request and reports its kind, task ID, and promise ID. | None after the cap. The request remains in `WORKFLOW`, but the consumer does not deliver it again. | Validate the sequence and identity, restore any unreadable state, reconcile effects, then run repair. |

Task IDs and their backing promise IDs share the same value in this engine.
The repair receipt includes both fields so an operator can check the intended
identity before publishing anything.

## Inspect worker-side outcomes

For a task whose input cannot be decoded, start with the retained run:

```sh
durable-nats promises inspect decode-task \
  --nats-url nats://127.0.0.1:4222 \
  --origin parked-worker-input \
  --json
```

The live test captured this result:

```json
{
  "missingEvidence": [],
  "observations": {
    "children": [],
    "inflight": [],
    "taskState": "fulfilled",
    "timers": [],
    "waits": []
  },
  "observedAt": 1796817901346,
  "reason": {
    "action": "none",
    "authority": "authoritative",
    "detail": "The root promise is terminal. Its retained state is authoritative.",
    "kind": "terminal",
    "outcome": "rejected",
    "state": "rejected",
    "waitIds": []
  },
  "root": {
    "createdAt": 1796817900831,
    "function": "decode-fn",
    "id": "decode-task",
    "state": "rejected",
    "timeoutAt": 1796818500830,
    "value": "[decode_error] \"task input could not be decoded\""
  },
  "truncated": false
}
```

The error header and value are worker-provided data. The engine's authoritative
fact is that the task and promise settled. It cannot tell whether another
worker with a different decoder could have read the same input.

The live test uses a small protocol-level worker so this engine contract is
tested independently of any one SDK's error taxonomy.

For a task with no registered worker, the same command exposes a different
boundary:

```sh
durable-nats promises inspect needs-worker \
  --nats-url nats://127.0.0.1:4222 \
  --origin parked-no-worker \
  --json
```

The live test captured this result while a connected worker ignored the
unregistered function:

```json
{
  "missingEvidence": [
    "current wait edge",
    "worker registration and capacity"
  ],
  "observations": {
    "children": [],
    "inflight": [],
    "taskState": "pending",
    "timers": [],
    "waits": []
  },
  "observedAt": 1796817896947,
  "reason": {
    "action": "check_workers",
    "authority": "unknown",
    "detail": "Retained state does not identify the blocker. Worker registrations and capacity are not visible.",
    "kind": "unknown",
    "waitIds": []
  },
  "root": {
    "createdAt": 1796817896917,
    "function": "not-registered",
    "id": "needs-worker",
    "state": "pending",
    "timeoutAt": 1796818496916,
    "value": ""
  },
  "truncated": false
}
```

The live test also replayed the original create while the engine was stopped.
The raw state stayed unchanged, and the command did not create a second
promise or task. Recovery then came from starting a worker that registered
`not-registered`: the next execute acquired and resolved `needs-worker` with
the same promise and task IDs. Repair is not the recovery mechanism for this
condition.

## Dry-run a delivery-cap repair

Capture the advisory before it disappears from the log. The sequence below was
captured from a live `MAX_DELIVERIES` advisory for a retained `task.timeout`
request. The origin state was unreadable at the time, so the dry run also
proves that inspecting the request does not require reading that state.

```sh
durable-nats repair \
  --nats-url nats://127.0.0.1:4222 \
  --stream-seq 14 \
  --origin parked-engine-input \
  --task-id order-1 \
  --promise-id order-1 \
  --dry-run
```

```json
{
  "stream": "WORKFLOW",
  "stream_seq": 14,
  "message_id": "durable-repair-14",
  "reason": "max-deliveries",
  "payload_digest": "6e558352fcc0f5118e95347286058d30b3dc9b62e1747e912cc17bcef9456a4b",
  "subject": "workflow.requests.0",
  "origin": "parked-engine-input",
  "kind": "task.timeout",
  "promise_id": "order-1",
  "task_id": "order-1",
  "published": false
}
```

`reason` names the repair path; it is not an independent verification that an
advisory occurred. Keep the advisory as that evidence. `--task-id` and
`--promise-id` are optional guards. A mismatch exits non-zero before publishing.
The live test compared the raw origin bytes and revision before and after the
dry run and found them identical. It also compared the stream's last sequence
to prove that no message was published.

Before a real repair, restore the origin state and reconcile external effects.
Then run the same command without `--dry-run`:

```sh
durable-nats repair \
  --nats-url nats://127.0.0.1:4222 \
  --stream-seq 14 \
  --origin parked-engine-input \
  --task-id order-1 \
  --promise-id order-1
```

```json
{
  "stream": "WORKFLOW",
  "stream_seq": 14,
  "message_id": "durable-repair-14",
  "reason": "max-deliveries",
  "payload_digest": "6e558352fcc0f5118e95347286058d30b3dc9b62e1747e912cc17bcef9456a4b",
  "subject": "workflow.requests.0",
  "origin": "parked-engine-input",
  "kind": "task.timeout",
  "promise_id": "order-1",
  "task_id": "order-1",
  "published": true
}
```

## What retry does and does not re-execute

Repair republishes the retained payload bytes to the retained request subject.
It adds the no-reply route and a deterministic `Nats-Msg-Id` derived from the
stream sequence. It does not construct a new business request.

For the `task.timeout` case above, the retained timeout matched the pending
task's state, version, and deadline. It re-armed the same task and published a
new execute delivery. A worker acquired that same task at the next version and
read the already-resolved journal child. The test counted one child side
effect before the repair and one after it, so the child was not executed again.
The root and child promise and task IDs were unchanged. A second identical
repair produced no new stream message and no state change inside the broker's
duplicate window.

For a create request, the first record wins. Replaying a retained create for an
existing promise returns the retained record and does not replace its
parameters, create a second promise, or dispatch the child again. The live
decode-failure test replayed a settled create and compared raw state before and
after; the state was byte-identical and remained terminal. That is the limit of
replay: it does not resurrect a terminal task.

## Healthy-origin measurements

The live measurement used one engine, one request partition, one worker, and
20 healthy workflows per batch. It is a development-machine observation, not a
service-level guarantee. The command was:

```sh
mise exec -- cargo test --locked --test repair_parked_test \
  healthy_origins_progress_while_an_item_is_parked_and_repaired \
  -- --ignored --test-threads=1 --nocapture
```

One captured run reported:

```text
MEASURED healthy_batch count=20 baseline_ms=221 with_parked_ms=359 during_repair_ms=493 bound_ms=15000
```

All batches completed within the 15 second bound. The parked case had one
unreadable origin whose request had reached the delivery cap. The repair case
launched the healthy batch concurrently with the repair command. These numbers
do not establish a recovery-time objective.

The `repair_live_test` suite also records the important opposite case: with
unlimited delivery, two unreadable origins can occupy both acknowledgement
slots and prevent a healthy origin from completing within a 2 second
observation window. One parked item is not evidence of fairness under
sustained multi-origin failure.

## Limits and owner decisions

- There is no retained advisory inventory, no listing by reason, and no
  persistent parked marker. Capture the advisory sequence and deliveries in
  the log pipeline. Adding a queryable inventory requires a storage and
  retention design.
- `repair` accepts a stream sequence and optional task or promise identity
  guards. It does not filter a list of parked items by reason.
- Core NATS `execute` deliveries are not retained or capped by the request
  consumer. The retry timer re-publishes them. A worker fleet view and a
  registration protocol would be new engine surface.
- A worker-side decode rejection or an unknown-function rejection is terminal
  when the worker settles the task. Reusing the same task and promise IDs for a
  new attempt requires an owner-approved state transition, effect
  reconciliation rules, and audit semantics. Replaying the create is
  intentionally a no-op.
- Worker runtimes do not all make the same unknown-function choice. The engine
  cannot normalize that choice without a worker protocol decision.
- The measurements cover one local broker, one partition, and one worker. They
  do not cover clustered NATS, storage loss, retention expiry, multi-origin
  saturation, or external-effect reconciliation.
