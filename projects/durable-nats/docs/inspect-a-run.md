# Inspect a run before replaying it

How to inspect a run's recorded summary and list runs of a function before you deploy a change to it. These commands issue `promise.get` and `promise.search` requests in the selected origin. They do not directly replay application functions, but normal engine processing can expire promises, migrate timers, persist state, and publish outboxes whose deliveries cause workers to execute application code. These commands are not a non-mutating store export.

For a read-only snapshot of a Wasm run, use [offline capture and replay](how-to/replay-a-wasm-run.md).

These commands also read a run whose journal was [archived](run-retention.md).

The journal layout they read is defined in [`replay-semantics.md`](./replay-semantics.md).

## Inspect an actor queue

Use the [actor client's inspection API](durable-actors.md#compose-actor-work-with-other-durable-operations)
in Rust, Python, TypeScript or Elixir. To inspect a queue from the terminal,
run the [inspection command](../sdks/ts/docs/samples/inspect-actor.ts)
from `projects/durable-nats/sdks/ts` after installing dependencies. Supply
the origin, actor name and key. The optional trailing arguments are the last
sequence you saw and a page size from 1 to 100 (default 50).

```sh
pnpm run inspect:actor default assistant alice 0 20
```

Set `DURABLE_NATS_URL` and `DURABLE_NATS_HTTP_URL` for a remote broker and
Connect endpoint. Defaults are local ports 4222 and 8080. The command prints
JSON. Pass `nextSequence` as the next cursor if present. Each page reflects
the state when requested. Refresh from zero to see changes to older entries.

- Read unfinished entries in sequence order. A suspended head keeps later
  messages queued. A `waitId` identifies an external decision. A `child`
  identifies the actor invocation whose settlement will wake the parent.
- `attempt` is zero before the first claim. `checkpointIndex` counts
  committed checkpoints. `leaseExpirations` counts observed worker lease
  losses. A matching resume or a child wake continues the same attempt.
- `pendingInstructions` counts unacknowledged ordered instructions. The
  response omits their contents, application input, state, progress, results
  and lease tokens. Treat keys and IDs as visible metadata.

Inspection can apply lease expiry. It never claims work. Stopping a worker
can lead to recovery after expiry. To end an invocation use `actor.cancel(id)`.
To pause queued work use `actor.suspend(id, waitId)` and resume the named wait
with `actor.resume(id, { waitId })`. A running handler must suspend itself.
See [the refund walkthrough](../sdks/ts/examples/pi/refund.md).

## Browse an actor timeline

From `projects/durable-nats/sdks/ts`, complete the [Pi setup](../sdks/ts/examples/pi/README.md#run-it)
and export `PI_BASE_URL` and `PI_MODEL`. Choose a new file for each recording.

```sh
DURABLE_NATS_TIMELINE=../../target/refund.jsonl pnpm run demo:refund approve
pnpm run inspect:timeline replay ../../target/refund.jsonl
```

Use **←** and **→** to move through observations. Find Alice waiting for
`review-A17`, then follow the payment child. After the worker dies, the
next observation of that child shows attempt two and one expired lease.
The parent resumes on attempt one. Use **↑** and **↓** to select a call,
**j** and **k** to scroll, **Home** or **End** to jump, and **q** to quit.
Outside an interactive terminal the command prints newline-delimited JSON.

The [local support agent](../README.md#recover-a-support-agent-after-a-refund),
[offline approval](../sdks/ts/docs/offline-approval.md),
[Pi session](../sdks/ts/examples/pi/session.md) and
[OpenCode](../sdks/ts/examples/opencode/README.md) demos also support
`DURABLE_NATS_TIMELINE`. The supervisor records selected observations,
including committed conversation text in cleartext. Use a private directory.
The recorder refuses to overwrite a file and stops at 8 MiB. Replay needs
neither the broker nor the model.

For a running actor, supply an origin, name and key. Use the same connection
settings as `inspect:actor`. The [LangGraph demo](../sdks/python/examples/langgraph/README.md#inspect-the-conversation)
prints a ready-to-run command with `--inspect`.

```sh
pnpm run inspect:timeline live default assistant alice
pnpm run inspect:timeline live default assistant alice --transcript
```

Press **r** to sample again. The inspector keeps the latest 100 live
observations in memory. Each shows up to 500 retained calls in queue order.
If more remain, continue with `inspect:actor` and the displayed sequence.
Only use `--transcript` on a trusted actor. It reads the committed object
and displays the examples' `history` or `messages` fields. The queue and
transcript are separate reads. Changes between observations can be missed.
Worker exit labels come from the demo supervisor. Lease expiry alone cannot
identify which worker took over.

## Inspect an agent team

Use the [software factory](../sdks/ts/docs/software-factory.md) to watch
assignments, checkpoints, publication receipts and worker loss across
actors. Pause at an event, select a task and press **k** to arm a crash.
Use **←** to reconstruct the board before the crash and **End** to return
to live execution. The factory records each application boundary and checks
its history against the final engine inboxes.

## Explain the wait

`promises inspect` turns the same retained records into an actionable reason. It
uses one `run.inspect` request in the selected origin. It does not scan other
origins and it does not claim to know which workers are registered.

```sh
durable-nats promises inspect <root-id> --nats-url nats://127.0.0.1:4222 --origin default
```

```text
run order-1042
function checkout
state pending
observedAt 1770000000000
reason approval
authority authoritative
action settle_approval
A retained callback shows the run is waiting on an external approval. Settle the listed wait ID.
wait order-1042/approval
waits order-1042/approval
task suspended
```

Add `--json` for the full read model. The reason object has a stable shape:

```json
{
  "kind": "approval",
  "action": "settle_approval",
  "authority": "authoritative",
  "detail": "A retained callback shows the run is waiting on an external approval. Settle the listed wait ID.",
  "waitId": "order-1042/approval",
  "waitIds": ["order-1042/approval"],
  "state": "pending"
}
```

The TypeScript handle returns the same reason:

```ts
const inspection = await handle.inspect({ timeoutMs: 5_000 });
process.stdout.write(`${inspection.reason.kind} ${inspection.reason.action}\n`);
```

The SDK sends `run.inspect` over the NATS request path, including when the
client uses Connect-RPC for its other operations. It does not require a worker.

### Reasons and authority

| `kind` | What was read | `authority` | Action |
|---|---|---|---|
| `terminal` | The root promise is settled. `outcome` is `resolved`, `rejected`, `canceled`, `timed_out`, `interrupted`, or the stored state. | `authoritative` | Use the retained outcome. An interrupted terminal outcome still needs effect reconciliation. |
| `timer` | A pending timer child and its `timeoutAt`. `dueAt` is the earliest pending timer deadline. | `authoritative` | Wait until the due time, or inspect timer recovery if it is overdue. Actual delivery can happen later. |
| `approval` | A pending external wait and retained callback edges from this run or its recorded dependencies. `waitId` is the settlement target. Callback traversal is cycle-safe. | `authoritative` | Settle the listed wait. This works for arbitrary wait IDs that do not consume a journal sequence. |
| `needs_intervention` | An open compensation intervention, including one retained on a terminal `compensation_failed` record. | `authoritative` | Resolve the named action through `compensation.resolve`. An exact replay of a retained resolution returns 200 in every phase. On `compensation_failed`, the matching `mark_failed` or `mark_completed` acknowledges a settled action even when `allowedResolutions` does not list it; any other resolution must be allowed, and a non-replay `retry` is refused. An `unknown` or `in_progress` action also needs a definite `actionOutcome`; `actionOutcome: "unknown"` is 400 `invalid_resolution`. `completed` and `interrupted` records refuse a non-replay resolution with `compensation_closed`. |
| `interrupted` | An in-flight marker with no outcome, or a child rejection carrying `workflow:error=interrupted`. | `unknown` | Reconcile the external effect before retrying. A pending marker can also belong to an attempt that is running now. |
| `child` | A pending journal child. | `observed` | Inspect the child. Concurrent children mean this does not prove the child is the only blocker. |
| `unknown` | Retained state does not identify a blocker. | `unknown` | Use `missingEvidence`. For a targeted run, check worker registration and capacity. |

`authority` describes the evidence, not a promise that nothing changes after
the read. `observedAt` is the engine time of this snapshot. `observations`
contains the timer, wait, child, in-flight and task records used to choose the
reason. `missingEvidence` names evidence the backend does not retain.

Worker registration and capacity are not retained in run state. A targeted run
with no timer, approval, child or interrupted-effect evidence therefore returns
`unknown` with `action: "check_workers"`; it does not fabricate a fleet view.

### Compensation

`run.inspect` includes the compensation record when one exists. The record's
`phase`, `outcome`, `blockingActionId`, `externalWaitId`, action outcomes, and
intervention are authoritative. While compensation is open the root remains
pending, and leased `task.fulfill`, direct `promise.settle`, and a
`task.fence` nested `promise.settle` are refused with `compensation_open`.

Compensation waiting on an external wait reports `reason.kind=approval` with
that wait id. An open action that needs an operator reports
`reason.kind=needs_intervention` and `action=resolve_intervention`. A terminal
`compensation_failed` record with an open intervention reports the same reason
until an operator acknowledges it; afterward it reports the terminal reason
and the root retains its original failure. If cancellation wins while
compensation is open, inspection reports `reason.kind=interrupted` with
`authority=unknown` and a detail that does not claim a clean rollback. The
absolute root deadline can win the same race: the root becomes
`rejected_timedout` and inspection uses the same `interrupted` reason with a
timeout-specific detail. On `compensation_failed` with an open intervention,
`blockingActionId` names the intervention's action and `reason.childId`
names that action's target child; after acknowledgment they name the failed
action. Completed and failed action outcomes remain in the record. See
[compensation](compensation.md).

### Deadlines, cancellation and races

`handle.inspect({ timeoutMs, signal })` bounds the caller's wait. Its default is
30 seconds. `handle.result({ timeoutMs, signal })` bounds a result wait, whose
default is 60 seconds. Aborting or timing out either call is local: it does not
settle, cancel or retry the durable run. The result wait retires its listener
and poll timers. A transport read already in flight can finish late; its result
is ignored after the caller has stopped waiting.

The CLI inspection is one request with a 30 second reply bound. A timeout or a
missing root exits non-zero.

Status can briefly lag a completed effect or result. A worker can finish a
provider call before it records the outcome, and a timer or approval can be
settled just before the run resumes. A root `pending` state is therefore not
proof that no effect happened. A terminal root state is authoritative once
observed, but a later inspection can legitimately differ from this snapshot.

## Show one run's journal

```sh
durable-nats promises journal <root-id> --nats-url nats://127.0.0.1:4222 --origin default
```

The command loads the root promise, then probes its children from position 0 the way the SDKs do. At each position it checks both `<root>/<seq>` and `<root>/d<seq>`, tries the `.` separator as well until the layout is known, and stops at the first position where nothing exists. It then lists the version markers and in-flight markers under the root.

```text
run order-1042
function checkout
state pending
layout /

SEQ  CHILD                      KIND      IDENTITY             STATE     VALUE
0    order-1042/0               call      charge               resolved  {"ok":true}
1    order-1042/1               sleep     timer                resolved
2    order-1042/2               call      ship                 pending
-    order-1042/version/fraud   version   fraud                resolved  1
-    order-1042/inflight/0      inflight  0                    pending
```

| Column | Meaning |
|---|---|
| `SEQ` | Position in the journal; markers have none |
| `CHILD` | Promise ID of the child or marker |
| `KIND` | `call`, `detached`, `sleep`, `now`, `random`, `version`, `inflight`, or `unknown` when the child carries no identity tag |
| `IDENTITY` | The function name (`workflow:fn`, falling back to `workflow:target`), `timer` for sleeps, the reserved name for `now` and `random`, the change ID for version markers, the marker index for in-flight markers |
| `STATE` | The promise state |
| `VALUE` | The settled value decoded and shortened; a rejection carrying `workflow:error` is prefixed with its kind, such as `[interrupted]` |

A pending in-flight marker means an attempt of a non-idempotent function started and left no outcome. A pending child is where a live run is waiting.

Add `--json` for machine use. The output has `root`, `layout` (`slash`, `dot`, or `null` when the run has no children), `entries`, `versions`, and `inflight`. JSON still uses shortened value summaries and the same child discovery that stops at the first missing position. Neither format is a lossless export of parameters, values, or raw records.

## List the runs of a function

```sh
durable-nats promises runs --fn checkout --state pending
```

This searches on the `workflow:fn` tag, follows cursors until the results are exhausted, and filters journal children. It excludes every promise carrying `workflow:parent`, including cron roots whose parent is their own id. The search is scoped to the selected `--origin`; it is neither a global run inventory nor a lossless cron inventory. `--state` is optional; without it matching runs in every state are listed. With `--json` the output is an object with a `runs` array, each item carrying `id`, `state`, `function`, `createdAt`, `timeoutAt`, and a shortened `value`.

## Replay pending runs before a deploy

1. List the pending runs of the function you are about to change with `promises runs --fn <name> --state pending --json`.
1. For a run that looks suspicious, read its journal with `promises journal <id>` to see where it is waiting and which version markers it already carries.
1. Run your SDK's batch replay (see [Replaying every pending run](./replay-semantics.md#replaying-every-pending-run)) with the code you are about to deploy, and deploy only when it reports safe to deploy. Account separately for runs omitted by the inventory filters above.

The journal command summarizes stored records without directly replaying application functions; its engine requests can still change state and trigger delivery as described above. Divergence is reported by the SDK replay, which compares the stored identities against the calls your code makes.
