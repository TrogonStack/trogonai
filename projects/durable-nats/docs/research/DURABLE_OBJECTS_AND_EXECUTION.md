# Does a durable object build on durable execution?

**Neither requires the other.** A durable object (DO) gives an entity a stable
key and state that survives between calls. Durable execution (DE) lets a
computation make progress across failures. To tell which one a system builds
on, ask what a replacement worker reads after a crash.

**Durable NATS implements both on the same state machine.** A workflow
recovers its progress from recorded promises. A [durable object](../durable-objects.md)
reads its latest committed state by key. Neither depends on the other.
[Durable actor submission](../durable-actors.md) adds a per-key inbox and
leased attempts to object state. A worker reads the last committed state and
progress when it starts the handler again. The older TypeScript chat example
builds an actor from workflow replay alone.

## What gets saved?

Imagine a transfer of $10 from Alice to Bob. The worker stops after Alice's
account records the debit. There are different questions to answer on restart.

| Question | Identity | Record needed |
| --- | --- | --- |
| What is Alice's balance now? | Object `account/alice` | Her balance and a receipt for the debit |
| How far did this transfer get? | Execution `transfer/42` | The recorded debit result and the status of the credit |

Alice keeps the same account for the next transfer. That transfer gets a new
execution ID. One object can serve many executions, and one execution can
coordinate many objects. Calling an account from a transfer is an application
choice. Storing the transfer's progress inside an object is a separate choice
about how to implement the workflow engine.

If the worker died before recording the debit result, the account might hold
the only receipt. The workflow needs a stable operation ID such as
`transfer/42/debit` to [reconcile the outcome](../external-effect-recovery.md)
before retrying. Replay alone cannot make the transfer atomic.

## Which layer supplies recovery?

Read each arrow as “uses to recover”.

```text
Durable NATS            object           -> keyed state     -> origin record
                        workflow         -> child promises  -> origin record
                        chat sample      -> workflow replay -> child promises
Cloudflare Workflows    workflow engine  -> Durable Object  -> SQLite
Restate preview         workflow         -> journal         -> shared runtime
                        durable actor    -> committed data  -> shared runtime
```

**Actor on durable execution.** In our [TypeScript example](../../sdks/ts/docs/samples/agent-actor.ts),
`chatAgent` starts with an empty `messages` array. It reads a message from
`ctx.external` and records the answer with `ctx.step`. On resume the generator
runs from the top. The stored inputs and settled answers reconstruct the
conversation. The array exists only in memory. The example runs locally
without a per-key database.

**Durable execution on objects.** In [Cloudflare's published Workflows
architecture](https://blog.cloudflare.com/building-workflows-durable-execution-on-workers/),
each workflow instance has an engine implemented as a SQLite-backed Durable
Object. The object stores step results and attempts. The engine adds the
rules for retries, scheduling and resuming the workflow. Here the object that
holds execution progress belongs to the workflow engine. Alice's account
would be a separate application object.

**Both on a shared runtime.** In the [Restate preview](https://restate.dev/blog/durable-actors),
workflows replay a journal. Durable Actors retry a turn using the data the
application committed to its per-key database. Both use the same underlying
replicated log. Restate's Virtual Objects combine keyed state and journaled
handlers, so the name “object” alone cannot tell us which recovery strategy
an implementation uses.

## What is fundamental in Durable NATS?

At the engine level, the common operation is a **conditional state transition
for one origin**. The [pipeline](../../src/pipeline.rs) computes a change and
commits it to JetStream KV if the stored revision still matches. That commit
can include the intent to send more work. [Outbox delivery](DURABLE_EXECUTION_LIFECYCLE_RESEARCH.md)
happens separately and may repeat. An origin can hold many operations.
Serializing these commits still allows different workers to run application
code concurrently.

At the execution level, the central record is a **durable promise**. It holds
one eventual outcome. A [task](../lifecycle-spec.md) gives a worker a versioned
lease to do the work. A replacement can acquire a new version while the
promise keeps its identity. The SDK uses recorded child promises as the
[workflow journal](../replay-semantics.md). Timers wake work later, and the
[signal inbox](../signal-inbox.md) retains repeated messages in order within
each signal name.

## Which state belongs to the object?

Use a workflow loop when replay reconstructs all the state a run needs.
Use a keyed object when state must survive independently across runs.
The [account example](../../sdks/ts/docs/samples/durable-object.ts) shows how
to read a balance without starting a workflow. Each successful write advances
one key's version. A stale writer must recompute from the latest state.

For example, a support session could own the transcript while each refund
runs as a separate workflow. The session could accept another question while
a refund waits for approval. The [agent showcase](DURABLE_ACTORS.md) can test
which state needs to survive independently of a run.

[Exclusive actor turns](../durable-objects.md#exclusive-actor-turns) queue by
key in engine registration order and acquire a lease before running the
handler. The engine persists the queue. The caller runs the handler and a
workflow can recover the operation. Optimistic evaluations may overlap. Both
modes publish a new version only at commit. Views read a committed snapshot.
A workflow can retry a failed turn with a stable command ID. For a submitted
actor invocation, the engine retains the input and FIFO position across worker
loss. A checkpoint advances the object version while the turn is still held.
Committing an
entity update together with an outgoing message remains an
[open design question](DESIGN_QUESTIONS.md#addressable-state-and-alarms).
