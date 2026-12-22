# What a durable agent should survive

Start with **Kill my agent**. Stop a worker after it records the third step of a
five-step task. Start a replacement on another machine. Show the fourth step
running alongside independent counts of model requests and tool effects.
A viewer should be able to tell exactly what survived and what ran again.

This is a showcase proposal based on the [Restate Durable Actors developer
preview](https://restate.dev/blog/durable-actors) of December 17, 2026 and a
source review of Durable NATS at `1239cf6f74`. The scenarios below are acceptance
criteria. The [durable object API](../durable-objects.md) was added after
that review. The [runnable examples](../../README.md#try-a-durable-agent-on-jetstream)
cover specific crash points. The broader scenarios below remain targets.

Use the [durable actor capability matrix](DURABLE_ACTOR_MATRIX.md) to track
runtime work and its acceptance tests. The priorities here apply to the
showcase. Runtime recovery is covered separately by the [four-SDK crash tests](../../conformance/interop.md#durable-actors).

## Which recovery model are we demonstrating?

The [counter sample](../../sdks/ts/docs/samples/durable-actor.ts) retries from a checkpoint. The chat sample uses workflow replay. [Durable objects and
durable execution](DURABLE_OBJECTS_AND_EXECUTION.md) explains how the reverse
arrangement works and how keyed state now shares the Durable NATS engine.

Restate describes two ways to recover. Its Virtual Objects combine keyed state
with journaled execution. Its new Durable Actors give each key a SQLite-compatible
database. Application code chooses what to commit. After a crash, the runtime
retries the turn against committed state. This lets existing libraries such as
Pi, OpenCode and LangGraph use their own persistence conventions.

Our [TypeScript agent](../../sdks/ts/docs/actors.md) rebuilds a conversation by
replaying a generator and reading settled children. That is closer to the
Virtual Object model. A replacement can reconstruct earlier answers even if
the original process and its memory are gone. A library that expects to open
a database and mutate it directly needs a different integration.

Both designs separate compute from durable storage. Show the JetStream broker
and workflow server staying up while every agent worker disappears. Distinguish
the worker's local files, the engine's recorded results and the provider's
record of external effects.

## What the current code supports

| Capability | Evidence today | What the showcase still needs |
| --- | --- | --- |
| Identity and turn order | The [actor example](../../sdks/ts/docs/samples/agent-actor.ts) uses a workflow ID and a sequential loop. [Exclusive calls](../durable-objects.md#exclusive-actor-turns) share a FIFO queue per key across SDKs. [Durable submissions](../durable-actors.md) retain their position across attempts. | Show independent conversations under contention and distinguish registration order from message order across retries. |
| Durable mailbox | The [signal inbox](../signal-inbox.md) assigns sequences per signal name, deduplicates by message ID and carries pending messages across generations. | Replace the sample's slot scan. Show retry, conflicting payload and full-inbox behavior. There is no total order across signal names. |
| Idle suspension and recovery | [Offline approval](../../sdks/ts/docs/offline-approval.md) accepts a decision after the worker exits. [Pi recovery](../../sdks/ts/examples/pi/README.md) resumes from a tool result and counts model requests and tool executions. | Combine both in a multi-turn session with cancellation and a durable transcript. |
| Streaming | The [agent example](../../sdks/ts/docs/actors.md#streaming-is-a-side-channel) uses a simulated model and transient token events. | Reconnect, recover the settled answer and reset partial output on a new attempt. Token replay would require a durable stream. |
| Steering and views | Signals can carry instructions. Object views read the last committed state independently of a workflow. | Define when an active turn acts on a signal and demonstrate a committed transcript while that turn is waiting. |
| Agent and workflow calls | [Replay](../replay-semantics.md) can reuse settled children. | Exercise calls in both directions and verify recovery at each handoff. |
| State and dispatch | [Actor checkpoints](../durable-actors.md#compose-actor-work-with-other-durable-operations) commit state and same-origin message intents together. | Kill the coordinator at each dispatch boundary and verify recipients and effects separately. |
| Sandbox placement | [Sandbox workers](../../sdks/ts/docs/sandbox-workers.md) run separate jobs and recover with an empty workspace. | Repeat with a persistent volume and account for artifacts that survive independently of a checkpoint. |
| Operator experience | [Operational events](../operational-events.md) and inspection provide evidence. | Combine attempts, waits, receipts, worker identities and recovery actions in a timeline. Compare pause, resume, cancel and process termination separately. |

The [actor guide](../../sdks/ts/docs/actors.md#known-gap-a-message-that-lands-mid-turn)
says a message arriving mid-turn can wait for lease expiry. The reviewed
[TypeScript worker](../../sdks/ts/src/worker.ts) handles `shouldResume` by decoding
the preload and continuing immediately. Reproduce the race against the live
engine and update the warning from that result. Keep this distinct from
steering a model request already in flight.

## Kill my agent

Use a real harness and record the run ID, step ID, attempt, worker and provider
operation ID. Keep the provider's request log outside the worker. Display
requests, committed effects and settled results in separate columns. Run each
failure independently so the viewer can attribute the outcome to a specific crash point.

| Stop the worker when | Evidence to show after replacement |
| --- | --- |
| Step three has settled | Replay reads the recorded result. The provider sees no new request for that step. Step four begins on the replacement. |
| A model is streaming an unsettled response | The original partial output is marked interrupted. If the model is called again, the timeline shows another attempt and the client discards the old partial answer. |
| A tool has committed an effect but its receipt is missing | Look up the original operation key. Reuse a confirmed receipt or surface an unknown outcome. Show the provider's effect count. |
| A shell command is interrupted and has no reliable lookup | Report the interruption to the agent and require a recovery decision before repeating a potentially destructive command. |

Follow the [external effect recovery contract](../external-effect-recovery.md).
A provider can finish work before the engine records the result. A claim that
every completed model request runs once would require provider evidence for
that interval too.

## An agent that exists without running

Send concurrent messages to `assistant/alice` and `assistant/bob`. Hold Alice
at a tool approval while Bob finishes a turn. Read Alice's committed transcript
during the wait. Show that a queued chat stays queued while a steering signal
takes effect at a documented checkpoint.

Stop all workers. Submit another chat and the approval, then retry the chat
with its original message ID. Display the accepted receipts while no worker
is available. Start fresh workers and verify independent histories, one logical
delivery of the retried message and no outstanding task lease during idle
suspension. Define how a late approval competes with cancellation.

## An agent that delegates a refund

A support agent invokes a refund workflow as a tool. The workflow verifies the
purchase, invokes a fraud investigation agent, waits for human approval,
executes the refund and reports the outcome to the support agent.

Stop the caller after dispatch and again after the callee settles but before
the caller observes the result. Trace both directions by logical call ID.
Show the caller suspended while waiting, the investigation result reused on
recovery and the refund reconciled against an independent ledger.

## A software factory under failure

Restate's SwarmCity demonstration makes recovery visible by crashing builders
while a city takes shape. Use a working software project as the visible result
here. A coordinator maintains a task graph. Builders produce artifacts,
reviewers inspect them and testers report results from isolated sandboxes.
Workers return results asynchronously so the coordinator can keep scheduling
independent work.

Show a live board with ready, running, interrupted and completed tasks. Kill
selected workers while others make progress. Replace a sandbox with an empty
filesystem, then repeat with a persistent volume. Identify which outputs
came from durable records, published artifacts or the volume.

Crash the coordinator between recording a graph change and dispatching work.
Repeat after dispatch but before acknowledgement. Check for missing tasks,
duplicate assignments and duplicate effects separately. If recovery requires
reconciliation, show that step. Claim atomic dispatch only after establishing
a shared commit boundary. Finish by running the assembled project's tests.

## Suggested engineering order

| Priority | Deliverable | Evidence for the next decision |
| --- | --- | --- |
| P0 | Live signal inbox sample, real harness integration, worker replacement and two-way workflow calls | Publish a reproducible command, crash controls, expected timeline and provider counters alongside the order quickstart. |
| P1 | Agent integration with exclusive turns, steering checkpoints and committed views | Demonstrate lease loss, cancellation and generation rollover with a live agent. |
| P1 | Visual timeline, failure controls and sandbox routing | Demonstrate the software factory with repeatable worker loss, workspace replacement and reconciliation. |
| P2 | Evaluate per-key SQLite-compatible state without journal replay | Identify a harness whose persistence requirements fail under replay. Document its transaction, migration, isolation and recovery needs before selecting storage. |

The [open design questions](DESIGN_QUESTIONS.md) cover ownership, decisions in
flight, resumable output and long-running sessions. Keep those decisions open
until the examples establish which guarantees callers need.
