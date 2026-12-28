# Recover an accepted actor call

Use `submit` when the caller may exit before a worker starts. The engine
stores the method, input and place in line under **(origin, name, key,
invocation ID)**. A registered worker can finish the call later. Any client
with the address can retrieve the outcome with `get`.

| Choose | Where the code runs | What survives process loss |
| --- | --- | --- |
| [Exclusive object call](durable-objects.md#exclusive-actor-turns) | In the caller | Committed state and any command receipt. An abandoned registration expires. |
| Durable actor invocation | In a worker registered for the method | Input, FIFO position, attempt count, committed state, latest progress and final outcome. |
| [Workflow](replay-semantics.md) | In a workflow worker | The journal lets replay reuse settled steps and resume durable waits. |

On clear origins, objects and actors share the same state for a key.
Use a separate origin for [protected actors](payload-protection.md#protected-origin-rules).
Ordinary object handles cannot read or update their state. Actor workers start each
attempt at handler entry. **The handler uses its checkpoint to decide what
to skip.** A workflow journal is unnecessary for this recovery path.

## Wait for an external decision

Call `suspend` with a stable wait ID to free the worker lease. The invocation
keeps its place in line until a matching resume or cancellation. There is no
five-minute deadline. Other keys can still make progress. To impose a business
deadline, have the application cancel the invocation when the deadline passes.

Give each new wait on an invocation a distinct ID. Store the ID with the
approval request and send that same ID back. Looking up the latest ID when
an old response arrives could approve a different decision.

| SDK | Resume invocation `refund` for Alice with a decision |
| --- | --- |
| TypeScript | `await actor.resume("refund", { waitId: "review-1", value: "approve" })` |
| Python | `await actor.resume("alice", "refund", wait_id="review-1", value="approve")` |
| Elixir | `ActorClient.resume(actor, "refund", "approve", wait_id: "review-1")` |
| Rust | `actor.resume("refund", "review-1", "approve").await?` |

Resuming a handler continues its current attempt, even at the retry limit.
The next worker starts at handler entry with the optional decision. If it
loses its lease before acknowledging the decision, a retry can receive it
again. Checkpoint the decision or its effect before relying on it later.
Checkpoint, completion, explicit failure and a new handler suspension clear
the pending value. See [offline approval](../sdks/ts/docs/offline-approval.md)
for a runnable example with a separate worker process.

Update callers that omitted the wait ID. Upgrade every engine writer before
relying on indefinite waits. Older writers can expire a suspension after
five minutes. A new writer ignores the old deadline on a retained suspension.
An invocation that already failed stays failed.

## Compose actor work with other durable operations

The [Pi refund demo](../sdks/ts/examples/pi/refund.md) combines child
results, steering and [queue inspection](inspect-a-run.md#inspect-an-actor-queue).
These operations use `object.coordination.v1` over NATS and Connect. Upgrade
[every writer](compatibility.md#discovery-and-capability-requirements) and
use a worker that understands the same handler contract. Rust, Python,
TypeScript and Elixir support these operations on both transports and
in their local backends.

| SDK | Wait for a submitted child | Read steering in the handler | Inspect the first page |
| --- | --- | --- | --- |
| [Rust](../sdks/rust/durable-nats-sdk/README.md#coordinate-an-actor-with-other-workers) | `ctx.wait_for_child(&child).await?` | `ctx.read_steering().await?` | `actor.inspect(0, 50).await?` |
| [Python](../sdks/python/README.md#wait-for-another-actor) | `await ctx.wait_for_child(child)` | `await ctx.read_steering()` | `await actor.inspect("alice")` |
| [TypeScript](../sdks/ts/docs/api.md#durable-actor-submissions-and-workers) | `await ctx.waitForChild(child)` | `await ctx.readSteering()` | `await actor.inspect()` |
| [Elixir](../sdks/elixir/durable_nats_sdk/docs/objects.md#wait-for-a-child-without-holding-a-worker) | `ActorWorker.wait_for_child(ctx, child)` | `ActorWorker.read_steering(ctx)` | `ActorClient.inspect(actor)` |

The Python client takes the key on each call. Bind the other clients to
the key when creating the handle. The [mixed-language test](../conformance/interop.md#durable-actors)
lets one SDK suspend the parent and a different SDK finish it. Every worker
uses the same JSON shape for state, progress and results.

### Wait for a child actor

Submit a child under a stable address in the same origin. The example
reuses the parent key and reserves the `refunds/` prefix for calls from
the `refunds` actor. This keeps calls from different parent actors distinct
even if they share a key and invocation ID. Repeat the same call on recovery
after loading the checkpointed authorization.

```ts
const child = await ctx.callActor({
  targetName: "payments", targetKey: ctx.key, childInvocationId: `refunds/${ctx.invocationId}`,
  method: "refund", input: authorizedOrder,
});
const outcome = await ctx.waitForChild(child);
if (outcome.status !== "succeeded") throw new ActorTerminalError("Reconcile the payment");
return outcome.result;
```

A terminal child returns immediately. Otherwise the engine records the
dependency and releases the parent's lease, keeping its FIFO position.
Success, failure or cancellation makes the parent eligible on the same
attempt. If settlement races registration the parent is immediately
eligible. The handler starts from entry and reads the retained outcome.
An exhausted child lease is recognized on the next child operation or
parent lookup, inspection or claim.

Child waits reject manual resume. Waiting on work behind the parent,
including through a chain of keys, returns `child_cycle`. Cancelling the
parent leaves the child independent. A late child result cannot revive it.
This wait covers actor invocations. A workflow started with `callWorkflow`
still uses the workflow promise API.

### Apply instructions during a turn

Send instructions separately from chat. The same ID and encoded payload
retry an instruction without appending another copy. A protected steering
call creates a fresh envelope, so repeating it can return
`instruction_conflict` even for the same input. See
[protected retries](payload-protection.md#protected-origin-rules).
The limit is 100 pending instructions
per invocation. At capacity a new ID returns `instruction_limit`.

| SDK | Send one ordered instruction |
| --- | --- |
| Rust | `actor.enqueue_instruction("refund", "amount", "Include the amount").await?` |
| Python | `await actor.steer("alice", "refund", "Include the amount", instruction_id="amount")` |
| TypeScript | `await actor.steer("refund", "Include the amount", { instructionId: "amount" })` |
| Elixir | `ActorClient.steer(actor, "refund", "Include the amount", instruction_id: "amount")` |

Reuse the original encoded payload on retries, including when another SDK
sends the retry. A new instruction needs its own ID.

Choose safe points in the running handler, such as between tool calls.
Read again on re-entry after a suspension. Each read returns new items in
sequence order for the current lease.

```ts
for (const item of await ctx.readSteering()) {
  ctx.state.directions.push(item.instruction);
}
await ctx.checkpoint({ phase: "ready" });
```

Checkpointing acknowledges only the prefix the worker read. A lost lease
before that commit redelivers the instructions. A successful completion
also acknowledges reads. If an instruction arrives between the last read
and completion, the engine discards the draft result and requeues the same
attempt from its last checkpoint. Protect external effects against retries.
A handler that never reads the queue receives `steering_pending` on completion
with unread instructions. Deploy readers before using this mode.

On the wire, `ackSteeringThrough` is the highest sequence the handler
applied from this lease. Send zero for an empty read. The engine rejects
an out-of-range acknowledgement with `invalid_ack`. Once acknowledged,
the instruction body leaves the queue. Its ID and payload fingerprint stay
with the retained invocation for duplicate detection.

### Existing steering and submission APIs

Without an instruction ID, `steer` records one pending instruction for an
unfinished invocation. The next claim includes that instruction and
consumes it. This makes a signal visible to
the replacement worker at handler entry. A later steering instruction replaces
an earlier one that has not been claimed.

Actor-to-actor helpers submit a normal durable child invocation. Choose a child
invocation ID derived from the parent invocation and reuse it on retries. The
engine deduplicates a matching child submission and rejects a changed method or
input. Actor-to-workflow helpers use the same rule for a stable workflow ID and
return the normal workflow promise handle.

Checkpoint and completion calls accept outgoing actor message intents. The
engine validates all intents before changing state, then persists the state and
new intents in one origin mutation. Reusing a message ID with the same target
and payload is idempotent. Reusing it with different data returns
`message_conflict`. The delivery dispatcher accepts each intent into the
same-origin recipient inbox as a durable invocation with method `message`, the
intent's `messageId` as invocation ID and the encoded payload as input. It marks
`delivered` only after that recipient invocation is durably accepted. A retry
or restart scans retained undelivered intents, and recipient invocation
deduplication makes that scan safe. `delivered` does not mean that the
recipient handler has settled the invocation.

## Submit and serve

Upgrade [all engine writers](compatibility.md#discovery-and-capability-requirements)
to `object.invoke.v1` first. Use the same origin, actor name, state schema
and method contract in every client and worker. The examples below use the
public SDKs. Local clients keep data in memory. Use NATS or Connect for
recovery across processes.

| SDK and example | Submit the operation | Poll once | Serve continuously |
| --- | --- | --- | --- |
| [Rust](../sdks/rust/durable-nats-sdk/README.md#submit-a-call-that-survives-the-caller) | `actor.submit("add", "a", 3_i64).await?` | `worker.run_once().await?` | `worker.run().await?` |
| [Python](../sdks/python/README.md#submit-a-durable-actor-invocation) | `await actor.submit("alice", "add", 3, invocation_id="a")` | `await worker.run_once()` | `await worker.run()` |
| [TypeScript](../sdks/ts/docs/samples/durable-actor.ts) | `await actor.submit("add", 3, { invocationId: "a" })` | `await worker.runOnce()` | `await worker.run(signal)` |
| [Elixir](../sdks/elixir/durable_nats_sdk/docs/objects.md#submit-a-durable-actor-invocation) | `ActorClient.submit(actor, "add", 3, invocation_id: "a")` | `ActorWorker.run_once(worker)` | `ActorWorker.start_link(worker)` |

Registration lives in the worker process. Each worker polls for an eligible
head matching its actor name and method. Start multiple workers to serve
independent keys concurrently. If no worker knows the method, the call and
all later writers on that key wait until a compatible worker starts or the
call is cancelled. Acceptance has no deadline.

## What a replacement sees

Suppose Alice's counter starts at zero. Submit A to add 3, then B to add 4.

1. The caller exits. A and B retain sequences 1 and 2. Retrying A with the
   same ID, method, encoded input and attempt limit reads A's current record.
2. A worker claims A. It adds 3 and checkpoints state 3 with progress
   `"added"`. A view now reads 3. B is still queued.
3. The worker dies. Once the lease expires, another worker claims A on
   attempt two with a new token. It sees `"added"`, skips the addition and
   completes with result 3. A stale worker cannot publish another write.
4. B can now run. Its result is 7. A later lookup of A still returns 3.

Live [FIFO waiters](durable-objects.md#which-caller-goes-first) and accepted
calls run in engine registration order per key. A live waiter keeps its
place while refreshing its registration. A durable invocation keeps its
place across attempts. A new optimistic commit cannot bypass either queue.
On clear origins a view reads the latest committed object version.

## Failures and cancellation

- The default lease is 30 seconds. Workers renew while executing. Lease
  expiry is evaluated on the next poll, lookup or competing operation.
  A retryable handler failure immediately makes the same head eligible
  again. The default limit is three total attempts, configurable from 1 to 100.
- An exhausted invocation or explicit terminal error becomes `failed`.
  Use `ClientError::ActorTerminal` in Rust, `ActorTerminalError` in Python
  and TypeScript, or `{:error, :terminal}` in Elixir.
- `cancel` changes queued, suspended or running work to `cancelled` and invalidates
  ownership. Whichever terminal transition commits first wins. Completion,
  failure and cancellation release the key. Committed checkpoints survive.
  A paused worker may still execute application code after losing ownership.
- Await each checkpoint before continuing. A checkpoint advances the object
  version and the invocation's checkpoint index together. Completion publishes
  state and result together. After a lost reply, [inspect the invocation](mutation-outcomes.md#actor-invocations)
  before deciding what to do next.

For an external charge, checkpoint the intent and a stable operation key
before calling the provider. If the worker dies after the charge but before
saving its receipt, the checkpoint alone cannot tell whether money moved.
Look up the operation with the same provider key. Reconcile an uncertain
answer before charging again. See [external effect recovery](external-effect-recovery.md).
The [ledger test](../sdks/ts/test/actorsE2E.test.ts) exercises this gap with
a real engine and a simulated provider backed by separate files.

## Wire contract

Use NATS `object.invoke` or Connect
[`durable_nats.v1.ObjectService/InvokeObject`](../proto/durable_nats/v1/object.proto).
Supply the origin in the NATS head or Connect body. Every request includes
`name` and `action`. Every action except `claim` requires `key`. Supply
`invocationId` for all actions except `claim` and `inspect`. Identifiers must
be nonempty and contain no NUL bytes.

| Action | Additional fields | Effect |
| --- | --- | --- |
| `submit` | `method`, `input`, optional `maxAttempts` | Persist or return the original invocation. |
| `get`, `cancel` | None | Read the record or request terminal cancellation. |
| `claim` | `method`, `leaseMs` | Return `{"status":"idle"}` or a running record with a private `turnToken` and any existing `state`. |
| `renew` | `turnToken`, `leaseMs` | Extend this attempt's lease by 1,000 to 300,000 ms. |
| `suspend` | `waitId`, optional `turnToken` | Persist a wait, release the lease and retain the invocation's FIFO position. A token is required when a running worker suspends itself. |
| `resume` | `waitId`, optional encoded `value` | Wake only the matching wait. The next claim can carry the decision as `resumeValue`. |
| `waitchild` | `turnToken`, `targetName`, `targetKey`, `childInvocationId` | Register a child wait or requeue the same attempt if the child has settled. |
| `enqueueinstruction` | `instructionId`, encoded `instruction`, optional `turnToken` | Append once to the invocation's ordered inbox. |
| `readsteering` | `turnToken` | Return pending `instructions` with sequence numbers and IDs to the current owner. |
| `inspect` | Optional `afterSequence` and `limit` | Return `inspected`, the key, ordered metadata entries and a cursor when more remain. |
| `steer` | encoded `instruction`, optional `turnToken` | Persist one instruction for the next claim. An in-turn caller supplies its lease token and is fenced if it has lost ownership. |
| `send` | `messageId`, `targetName`, `targetKey`, encoded `payload`, optional `turnToken` | Persist and deduplicate a standalone outgoing message intent. The dispatcher accepts it as a recipient invocation with method `message`. |
| `checkpoint` | `turnToken`, `checkpointIndex`, `state`, `progress`, optional `messages` and `ackSteeringThrough` | Commit a snapshot, acknowledge the read prefix, advance the index and persist new message intents while retaining ownership. |
| `complete` | `turnToken`, `checkpointIndex`, `state`, `result`, optional `messages` and `ackSteeringThrough` | Commit the final state, result, acknowledgements and intents together or requeue on a racing instruction. |
| `fail` | `turnToken`, `retryable` | End the attempt without publishing draft state. |

The public record contains `name`, `key`, `invocationId`, `method`, `input`,
`sequence` (from 1), `attempt` and `checkpointIndex` (from 0), `maxAttempts`,
`status`, any latest `progress`, `waitId`, `child` and `steering`, and the
`result` on success. Status is `queued`, `running`, `suspended`, `succeeded`,
`failed` or `cancelled`. A successful
request returns 200, including when the invocation has failed. Malformed
requests return 400 and missing IDs return 404. Conflicting submissions
return 409 `invocation_conflict`. An invalid lease or stale checkpoint
index returns 409 `turn_lost`. A missing, stale or already resumed wait ID
returns 409 `not_suspended`. If a client suspends a queued invocation that
already has a pending decision, supplying a second value returns 409
`resume_pending`. Resume without another value to keep the original decision.

The default SDKs encode values as unpadded base64url UTF-8 JSON. They sort
object keys in submissions. Deduplication compares encoded bytes and headers.
Preserve key order when retrying clear messages from TypeScript or Python,
and preserve number representations across SDKs, since `1` and `1.0` can
differ. Use JSON null for an empty input or result.

TypeScript, Python and Elixir support protected actor payloads. The engine
returns 409 `state_protection_conflict` if a new invocation or message
would mix clear and protected state on a key. A conflicting message in a
checkpoint or completion rejects the entire update. See the
[deployment limits](durable-objects.md#deployment-limits).

The engine retains records, including inputs, progress and terminal results,
without an expiry or pruning API. [Settled run retention](settled-run-retention.md) does not cover them. Budget for [origin payload limits](payload-limits.md).
Restrict both transports to trusted clients. A caller with origin access can
also claim or cancel work. Run the [mixed-SDK crash tests](../conformance/interop.md#durable-actors)
to exercise the [engine implementation](../src/invocations.rs).
