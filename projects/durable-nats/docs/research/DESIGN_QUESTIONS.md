# Open execution design questions

## Addressable state and alarms

An origin already has an address, an authoritative revision and durable timed wake-ups. A request loads that revision, runs a transition and attempts a conditional write. Oversized state uses immutable chunks referenced by a root manifest. Concurrent requests for the same origin may retry a conflicting write. [Routing](../routing.md) · [State storage](../../src/state_blob.rs) · [Timer recovery](../timer-recovery.md)

[Durable objects](../durable-objects.md) expose versioned reads and conditional commits per key. They share the origin commit pipeline with promises, tasks, schedules and [signal inboxes](../signal-inbox.md). [Exclusive calls](../durable-objects.md#exclusive-actor-turns) acquire a renewable lease before invoking the handler. [Actor workers](../durable-actors.md) pull accepted calls for registered methods. Suspension during a wait and committing outgoing message intents with a state update are implemented for actor invocations. Per-key alarms and the recipient delivery and recovery dispatcher remain open design questions. [Dispatch](../../src/handler.rs)

Should a session rebuild its state from a workflow journal or persist it independently under the session key? [Durable objects and durable execution](DURABLE_OBJECTS_AND_EXECUTION.md) explains the recovery choices. Per-key alarms remain open. Actor message delivery is implemented as a same-origin durable recipient invocation with method `message`; recovery retries accepted intents and deduplicates by `messageId`. Recipient handler settlement is recorded on the recipient invocation, separately from the sender's delivery receipt.

## A decision while work is in flight

Suppose a workflow starts collecting payment and then receives a cancellation. The charge result and the cancellation can arrive in either order. Durable signals and child calls let applications retain these inputs, but an application still needs rules about which facts precede completion, which can be held while work runs and who reconciles a charge with an unknown result. Replaying a completed child call reconstructs its recorded result. It cannot establish the outcome of an unrecorded provider operation. [Lifecycle specification](../lifecycle-spec.md) · [Replay semantics](../replay-semantics.md)

## Resuming a stream of output

Retaining the final value of a workflow makes the result readable after reconnect. Resuming incremental output also requires a durable ordered sequence, a reader cursor, a retention policy, and a defined outcome when a cursor has expired. An ephemeral notification or a snapshot of current state cannot establish which intermediate records a disconnected reader missed. A stream interface would need to specify the transition from reading history to tailing new writes under concurrent append. [Run inspection](../inspect-a-run.md)

## Long-running sessions

A session can span many tasks, effects and reconnects. An ordered append-only session log would need rules for durable effect intent, immutable operation identity, conflicting writers, compaction and restart after a partially completed turn. A task version fences state updates within the engine. A provider that accepts external writes needs a compatible idempotency or reconciliation contract of its own. Whether session history belongs beside the promise tree or in a separately versioned service remains an architectural decision. [Research findings](DURABLE_EXECUTION_FINDINGS_RESEARCH.md)
