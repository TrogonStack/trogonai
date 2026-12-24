# Scope of the execution contract

Consider a worker that acquires a task, completes it, and loses the reply. The contract must tell callers how to establish which task version acquired the lease, what the engine committed and whether they can safely repeat a provider operation. Only the first two answers can be derived from the engine's own state. [Lifecycle specification](../lifecycle-spec.md)

## What the fixtures observe

| Evidence | Observation | Limit |
| --- | --- | --- |
| State-machine tests | For a given origin state, request and time, a handler produces an outcome, updated state and publication intents. | The harness does not commit to a broker or establish message delivery. [Task state-machine tests](../../tests/task_state_machine_test.rs) |
| Promise settlement tests | Settling an awaited promise queues its caller for resumption. Settling a promise with registered listeners queues notifications. | These assertions inspect in-memory state and publication intent. Delivery to a subscriber needs a broker test. [Promise state-machine tests](../../tests/promise_state_machine_test.rs) · [Listener delivery tests](../../tests/listener_delivery_test.rs) |
| Conformance fixtures | The supported wire envelopes, routing subjects and HTTP translations have concrete, reviewable examples. | These fixtures cannot establish that a worker or operator can recover after process loss. [Protocol conformance](../../conformance/README.md) |
| Pipeline fault tests | The engine handles selected compare-and-swap conflicts, uncertain saves and publication failures under controlled conditions. | Storage topology, retention, broker leader changes and real-time recovery require deployment evidence. [Pipeline tests](../../tests/pipeline_fault_test.rs) |

An origin revision can settle a promise and wake its awaiters together. Dispatch may first project deadlines onto stored objects, so a read through the engine can cause work to advance. Cron catch-up persists a bounded amount of intent for due occurrences and publishes the resulting requests separately. Tests should describe what a caller can observe between those operations. [Promise settlement](../../src/promises.rs) · [Scheduling](../../src/schedules.rs) · [Run inspection](../inspect-a-run.md)

## Lease and fulfillment

Creating a promise with an existing identifier returns the retained record. Acquisition requires a pending task version and a live root. A successful acquisition advances the task version and arms the lease. A matching due wake can revoke that acquisition by committing a pending task and an execute intent. Fulfillment by the current acquired version settles the task and root in the same origin revision. [Task transitions](../../src/tasks.rs) · [Commit pipeline](../../src/pipeline.rs)

Hold the root live while its task lease becomes due. If the worker fulfills before revocation commits, a later wake must leave the terminal result intact. If revocation commits first, a stale fulfillment must fail and a replacement must acquire a new version. After the replacement fulfills, losing its reply must leave its result visible to an independent reader. Even a correct result says nothing about any earlier provider operation whose receipt is missing. [Worker recovery suite](../../sdks/ts/test/workerRecovery.test.ts)

## What a versioned contract must cover

- **Coordination.** Define identity scope, allowed promise and task transitions, callback ordering, version fencing and the point at which a successful response becomes observable to a different caller.
- **Delivery and recovery.** State when intent commits relative to a reply and input acknowledgement. Describe repeatable deliveries, retry boundaries, recovery responsibility, missing registrations and the assumptions behind a progress claim.
- **SDKs and effects.** Define durable call identity, payload admission, workflow branch changes, effect replay policy and how a caller learns that the provider outcome is unknown.
- **Deployment.** Declare the compatible artifact and schema versions, state retention, broker settings and recovery objectives. Exercise mixed readers and writers, lost replies, process replacement and restoration.

The draft proposes durable failure counts distinct from task versions, operation receipts bound to canonical intent, typed interruption reasons, generation-fenced cancellation and listener expiry, and payload provenance for rolling upgrades. These proposals require wire definitions and conformance tests before clients can rely on them. [Lifecycle draft](../lifecycle-spec.md) · [Research findings](DURABLE_EXECUTION_FINDINGS_RESEARCH.md)

## Worker recovery and leader loss

The historical worker recovery exercise used separate worker processes and a single engine partition. With the original heartbeat withheld, a replacement acquired a new task version. Before replacement fulfillment, the original worker received a conflict and the root remained pending. After a fulfillment reply was discarded at the SDK boundary, an independent reader observed the committed result. An attempted overwrite left the retained value intact. The suite also exercised lost create, acquire and schedule replies. [Worker recovery suite](../../sdks/ts/test/workerRecovery.test.ts)

The historical release notes also describe a request-stream leader loss on one host and one engine partition. The service recovered a prior committed result and accepted new work. Another fixture restored a terminal result and a timer on a single broker. The repository includes a summary of those observations. Measuring elapsed recovery time, acceptable data loss and provider reconciliation requires a rehearsal on the intended deployment. [Historical fixture results](../release-evidence-2026-11-19.md) · [Release gate](../release-gate.md)
