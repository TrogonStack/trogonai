# Durable actor capability matrix

The [project roadmap](../../ROADMAP.md) tracks cross-SDK gaps and priorities.
The priorities below apply to actor milestones only.

**Accepted-call recovery is implemented in Rust, Python, TypeScript and Elixir
over NATS and Connect.** [Submit a durable call](../durable-actors.md) for work that must
survive caller or worker loss. A [live FIFO turn](../durable-objects.md#which-caller-goes-first)
still runs in the caller. [Actor composition](#p1-compose-actors-workflows-and-messages)
includes external waits, child submission and outgoing messages. All four
SDKs support [automatic child actor wake-up, ordered steering and per-key
inspection](../durable-actors.md#compose-actor-work-with-other-durable-operations)
over NATS and Connect. The original next-claim slot remains available.

This matrix compares Durable NATS with the [Restate Durable Actors developer
preview](https://restate.dev/blog/durable-actors) and its
[actor semantics](https://github.com/restatedev/actors/blob/main/docs/semantics.md).
It tracks implementation work. The [agent showcase](DURABLE_ACTORS.md)
tracks what to demonstrate with a real model, tools and sandboxes.

## How to update this matrix

**Implemented** means the linked code and tests cover the stated scope.
**Partial** identifies an existing primitive that still needs actor integration.
**Missing** means the actor API lacks that capability. Priorities and acceptance
checks are proposed. When a row changes, update its status and link the
implementation and a reproducible test. For shared APIs, record coverage for
Rust, Python, TypeScript and Elixir over NATS and Connect. Name any remaining
SDK or transport gaps explicitly.

## Current foundation

| Capability | Status | Behavior to preserve and evidence |
| --- | --- | --- |
| Persistent state per key | Implemented | State belongs to `(origin, name, key)` across [workflow runs](../../sdks/ts/test/objectsE2E.test.ts) and [engine replacement](../../tests/object_connect_live_test.rs). |
| Exclusive actor turns | Implemented | Exclusive calls acquire a renewable lease before reading state. A stale owner cannot commit. Optimistic handlers may still evaluate concurrently. [Turn contract](../durable-objects.md#exclusive-actor-turns) and [fencing tests](../../tests/object_state_machine_test.rs) |
| FIFO ordering | Implemented | Live waiters share engine registration order across SDKs. The head can poll last and still go first. An expired registration loses its place. [State machine tests](../../tests/object_state_machine_test.rs) and [interoperability cases](../../conformance/interop.md#durable-objects) |
| Concurrent read-only views | Implemented | During a held turn, a view reads the last committed version and another key can progress. [Live SDK tests](../../sdks/ts/test/objectsE2E.test.ts) |
| Command idempotency and receipts | Implemented | With a command ID, matching retries recover the original committed result. A conflicting input fails. External effects need separate protection. [Receipt contract](../durable-objects.md#recover-a-lost-reply) |
| Compute independent of storage | Implemented | Handlers run outside the storage cluster. A replacement process can read committed state from the same JetStream broker. [Object contract](../durable-objects.md#what-a-call-commits) and [replacement test](../../tests/object_connect_live_test.rs) |

## P0. Recover an accepted call

| Capability | Status | How it works | Acceptance evidence |
| --- | --- | --- | --- |
| Durable actor inbox and invocation results | Implemented | [The engine](../../src/invocations.rs) stores the address, method, input, stable ID, per-key sequence and retry limit before acknowledgement. It retains status and the final result. | [Mixed-SDK recovery](../../conformance/interop.md#durable-actors) disconnects both submitters, deduplicates the call and reads its result from a fresh process. [Conflict tests](../../tests/object_state_machine_test.rs) reject a changed request. |
| Registered handlers and worker activation | Implemented | Workers poll for the oldest eligible head matching a registered method. [Actor tasks](../../src/invocations.rs) share lease and attempt transitions with [workflow tasks](../../src/tasks.rs). | [SDK tests](../../sdks/python/tests/test_actors_live.py) exercise late startup and unrelated keys. [Two engines race](../../tests/object_connect_live_test.rs) for one head after restart. Only one gets the lease. |
| Automatic retry of a crashed turn | Implemented | Retries keep the ID and FIFO position and receive a new token. The [retry and cancellation rules](../durable-actors.md#failures-and-cancellation) release a terminal head. | [Eight cross-language cases](../../conformance/interop.md#durable-actors) kill A's worker after step three. A different SDK runs step four before B. An independent file records every increment. [Engine tests](../../tests/object_state_machine_test.rs) reject stale writes and cover exhaustion and cancellation. |
| Mid-turn checkpoints | Implemented | Each checkpoint publishes object state and invocation progress together. The handler restarts at entry and uses progress to choose the next step. | [Python](../../sdks/python/tests/test_actors_live.py) and [TypeScript](../../sdks/ts/test/actorsE2E.test.ts) resume at step four. [Rust](../../sdks/rust/durable-nats-sdk/tests/actor_test.rs) and [Elixir](../../sdks/elixir/durable_nats_sdk/test/e2e/actor_e2e_test.exs) reconcile an interrupted effect using independent simulated ledgers. |

A waiter ID identifies a live registration, a token authorizes one attempt,
a command ID recovers an object receipt and an invocation ID identifies
accepted work across attempts. The [SDK examples](../durable-actors.md#submit-and-serve)
show each language's worker API.

## P1. Compose actors, workflows and messages

| Capability | Status | What to add | Acceptance check |
| --- | --- | --- | --- |
| Suspension without a running process | Implemented | `suspend` persists a wait ID, releases the lease and retains the invocation at the FIFO head. Only a matching `resume` or cancellation ends the wait. | [Offline approval](../../sdks/ts/docs/offline-approval.md) verifies a decision after the worker exits, rejects stale decisions and runs the next message in order. [Engine tests](../../tests/object_state_machine_test.rs) reload an old snapshot and advance the clock by a week. |
| Signals and in-turn steering | Implemented | Use a stable instruction ID for the [ordered inbox](../durable-actors.md#apply-instructions-during-a-turn). A checkpoint confirms reads. Without an ID the original next-claim slot is replaceable. Workflow signals use [separate cursors](../signal-inbox.md). | [Live SDK tests](../../sdks/ts/test/actorsE2E.test.ts) interrupt a reader and race a read with completion. The [mixed-language test](../../conformance/interop.md#durable-actors) retries a committed instruction from another SDK and delivers a new one while the parent waits. |
| Durable actor-to-actor calls | Implemented | A [parent waiting on a child](../durable-actors.md#wait-for-a-child-actor) keeps its FIFO position. A terminal result makes it eligible on the same attempt. | [Engine tests](../../tests/invocations/coordination.rs) cover completion before registration, lost workers, cancellation, cycles and reload. The [interop harness](../../conformance/interop/harness/run_matrix.py) rotates all four SDKs across both transports. |
| Durable calls between actors and workflows | Implemented | SDK helpers create a stable workflow promise with a workflow target and function tags. Reusing the workflow ID returns the same promise. Result waiting remains the normal promise API. | Run the [refund scenario](DURABLE_ACTORS.md#an-agent-that-delegates-a-refund). Replace each caller at the handoff and verify one refund in the ledger. [SDK actor tests](../../sdks/ts/test/actors.test.ts) |
| Atomic state updates and outgoing messages | Implemented | Checkpoint and completion validate every message, persist state and message intents in one origin mutation, and deduplicate by `messageId`. The dispatcher accepts same-origin intents into recipient inboxes with method `message` and retries retained undelivered intents during recovery. `delivered` records recipient invocation acceptance, while handler settlement remains the recipient invocation lifecycle. | [Engine state and recovery tests](../../tests/object_state_machine_test.rs) and [pipeline recovery test](../../tests/pipeline_fault_test.rs) cover atomicity, retry and deduplication. [Rust](../../sdks/rust/durable-nats-sdk/tests/object_live_test.rs), [Python](../../sdks/python/tests/test_actors_live.py), [TypeScript](../../sdks/ts/test/actorsE2E.test.ts) and [Elixir](../../sdks/elixir/durable_nats_sdk/test/e2e/actor_e2e_test.exs) live tests cover NATS submission, Connect-side recipient execution, restart and duplicate suppression. |

## P2. Operate actors and integrate agent frameworks

| Capability | Status | What to add or evaluate | Acceptance check |
| --- | --- | --- | --- |
| Actor timeline and operational controls | Partial | [Inspect a key](../inspect-a-run.md#browse-an-actor-timeline) or [pause and replay the factory](../../sdks/ts/docs/software-factory.md). The factory records every application boundary and supports manual crash injection. General actor inspection still samples state. | [Board tests](../../sdks/ts/test/factoryInspector.test.ts) cover historical navigation and control gating. [Recovery tests](../../sdks/ts/test/factoryRecovery.test.ts) verify the recorded attempts against the engine. |
| SQLite-compatible storage per key | Missing | Evaluate a real framework's schema, transaction and migration requirements against the existing versioned object value. | Demonstrate isolated keys, schema upgrades, rollback and recovery after worker replacement. Record the storage decision and any compatibility gaps. |
| Per-key sandbox routing | Partial | [Place a replacement sandbox](../../sdks/ts/docs/software-factory.md#replace-the-sandbox-on-a-different-host) on another Docker daemon. Routing in this example is explicit. Automatic placement policies remain open. | [Sandbox tests](../../sdks/ts/test/factorySandbox.test.ts) check empty and retained workspaces. Run the factory across contexts and verify a clean test from recovered files. |
| Pi conversation recovery | Implemented | The [session example](../../sdks/ts/examples/pi/session.md) restores committed text turns, discards interrupted output, cancels an active turn and asks before retrying a command with no receipt. | Run both decisions and compare command launches with model requests. [Session tests](../../sdks/ts/examples/pi/session.test.ts) also lose the retry receipt. |
| OpenCode session recovery | Implemented | The [OpenCode example](../../sdks/ts/examples/opencode/README.md) restores a native session export on a fresh worker. Cancelling a shipping request leaves its receipt for reconciliation. | [CLI tests](../../sdks/ts/examples/opencode/recovery.test.ts) verify tool history, cancellation and the unknown outcome. |
| LangGraph recovery | Implemented | The [LangGraph example](../../sdks/python/examples/langgraph/README.md) resumes a serial JSON graph from actor progress. It keeps completed conversation messages in actor state. Parallel writes and subgraphs are outside this example. | [Graph tests](../../sdks/python/examples/langgraph/test_agent.py) cover a missing receipt, recovery after the final checkpoint and cancellation before delivery. |

## Recovery and scope

Restate's [explicit recovery model](https://github.com/restatedev/actors/blob/main/README.md#when-an-attempt-fails)
restarts the handler at its entry point. Application code decides what to
skip based on committed data. Durable NATS workflows can already recover
recorded steps through [journal replay](DURABLE_OBJECTS_AND_EXECUTION.md).
The actor tests exercise explicit progress and independent ledgers.
A committed checkpoint alone cannot establish whether a provider
completed an unrecorded request.

The Restate preview uses an external router for a sandbox per key. Its
transactional send groups database changes with a send. Ordinary RPCs and
effects outside the runtime still need their own retry and idempotency rules.
