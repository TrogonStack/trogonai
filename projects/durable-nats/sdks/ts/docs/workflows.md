# Workflows

A workflow is a generator function (`function*`) registered with `Client`.
The coroutine engine intercepts each `yield*` call, persists the result as a
durable promise, and replays settled children on resume - so the workflow can
survive process crashes and restarts.

## Generator-coroutine model

Plain async functions are durable too (they retry on failure), but they have no
replay semantics. Generator workflows add replay: if a process restarts mid-way,
the engine re-runs the generator from the top, but for every child that is
already settled it reads the stored value from the server instead of
re-executing the handler.

Every `yield*` call inside a workflow must go through a `ctx` method. Do not
perform side effects (network calls, writes) directly in the generator body -
side effects must live inside child functions passed to `ctx.step()`,
`ctx.rpc()`, `ctx.detached()`, or `ctx.beginStep()`.

## Registering a generator workflow

```ts
// Runnable source: docs/samples/generator-workflow.ts
import { Client } from "@durable-nats/sdk";
import type { Context } from "@durable-nats/sdk";

const client = Client.local({ group: "wf" });

async function step1(_ctx: unknown, x: unknown): Promise<number> {
  return (x as number) * 2;
}

async function step2(_ctx: unknown, x: unknown): Promise<string> {
  return `result: ${x as number}`;
}

client.register(
  "myWorkflow",
  function* (ctx: Context, n: unknown) {
    const doubled: number = yield* ctx.step(step1, n);
    const msg: string = yield* ctx.step(step2, doubled);
    return msg;
  },
);

const handle = await client.workflows.start("wf-1", "myWorkflow", [5]);
const result = await handle.result();
process.stdout.write(`${JSON.stringify(result)}\n`); // "result: 10"
await client.close();
```

## Typed workflow definitions

Use `defineWorkflow` when the same workflow is registered by a worker, started
by a client, and called as a child. The handler-carrying form infers the input
and output types from one declaration:

```ts
import { Client, Worker, defineWorkflow } from "@durable-nats/sdk";

const priceOrder = defineWorkflow({
  name: "priceOrder",
  handler: async (_ctx, input: { quantity: number; unitPrice: number }) => ({
    total: input.quantity * input.unitPrice,
  }),
});

const processOrder = defineWorkflow({
  name: "processOrder",
  handler: function* (ctx, input: { orderId: string; quantity: number; unitPrice: number }) {
    const priced = yield* ctx.rpc(priceOrder, {
      quantity: input.quantity,
      unitPrice: input.unitPrice,
    });
    return { orderId: input.orderId, total: priced.total };
  },
});

const worker = await Worker.connect({ url, group, pid: "worker-1" });
worker.register(priceOrder);
worker.register(processOrder);
await worker.start();

const client = await Client.connect({ natsUrl, httpUrl, group });
const handle = await client.workflows.start("order-1", processOrder, {
  orderId: "order-1",
  quantity: 2,
  unitPrice: 1_250,
});
const result = await handle.result();
// { orderId: "order-1", total: 2500 }
```

Definitions can also be metadata-only:

```ts
const processOrder = defineWorkflow<OrderInput, OrderOutput>("processOrder");
worker.register(processOrder, handler);
```

Typed calls send the same one-element argument array as string calls. The
worker validates an optional definition validator after decoding and before
the handler. Rejected input is a non-retryable `invalid_input` settlement. The
client does not validate before sending. See
[the API reference](api.md#typed-workflow-definitions) for validator and
duplicate-name semantics.

## Context methods

All context methods are generator methods - use `yield*`, not `yield` or
`await`.

### `ctx.step(fn, ...args)` - sequential local child

Executes `fn` as a durable local step. The parent generator blocks at this
point until the child settles. On replay, the engine reads the already-settled
promise value and feeds it back without re-running `fn`.

```ts
function* parent(ctx: Context, n: unknown) {
  const a: number = yield* ctx.step(
    async (_c, x: unknown) => (x as number) + 10,
    n,
  );
  const b: number = yield* ctx.step(
    async (_c, x: unknown) => (x as number) * 3,
    a,
  );
  return b; // ((n + 10) * 3)
}
```

Child promise ID: `<parentId>.<seq>` where `seq` is a monotonically increasing
counter starting at 0. The first `ctx.step()` in a given function call produces
`<parentId>.0`, the second `<parentId>.1`, etc.

`fn` can be a plain async function or another generator `function*`.

### `ctx.rpc(fn, ...args)` - remote dispatch

Dispatches `fn` to a remote worker and suspends the current coroutine until
the child settles. By default the worker belongs to the caller's group.

```ts
function* orchestrator(ctx: Context, orderId: unknown) {
  const result: { ok: boolean } = yield* ctx.rpc(processPayment, orderId);
  return result;
}
```

> Note: `ctx.rpc()` requires a real NATS server. The `LocalNetwork` backend
> does not dispatch remote workers, so an rpc call in a LocalNetwork-backed
> workflow suspends and never resumes unless you manually settle the child
> promise.

Use `ctx.with({ group: "branch" }).rpc("quote", orderId)` to send a child to
another group. Set the same explicit `origin` on the client and both workers.
With per-workflow origins, enable `workflowOrigins` on both workers and start
the root through `client.forWorkflow(id)`. The worker group selects the NATS
delivery subject. The child stays in the parent's durable origin.

### Dispatch remote children before joining

Use `beginRpc` to create a remote child without suspending the parent for its
result. Each call uses one journal position. The join uses none.

```ts
function* quotePair(ctx: Context, orderId: unknown) {
  const branch = ctx.with({ group: "branch" });
  const standard = yield* branch.beginRpc<number>("quote", orderId, "standard");
  const express = yield* branch.beginRpc<number>("quote", orderId, "express");
  return [yield* ctx.awaitFuture(standard), yield* ctx.awaitFuture(express)];
}
```

Both calls reach the engine before the first join. The return order follows
the joins even if the express quote finishes first. A pending child suspends
the parent. On resume, `beginRpc` throws a stored rejection before it can
return a future. To handle a remote failure, include the `beginRpc` call
inside your `try` block. Returning with unfinished children also waits for
them. Use `ctx.detached` when the parent should complete independently.

### `ctx.sleep(ms)` - durable sleep

Creates a timer promise on the server and suspends the coroutine until the
timer expires. The promise has `workflow:timer=true` in its tags.

```ts
function* pollingWorkflow(ctx: Context) {
  yield* ctx.sleep(5_000); // suspend for 5 seconds
  const status: string = yield* ctx.step(checkStatus);
  return status;
}
```

On replay, if the timer promise is already settled the coroutine continues
immediately without re-suspending.

> Timer settlement follows the engine in every backend. A timer created with
> a future `timeoutAt` stays pending until the backend clock reaches the
> deadline, then settles as `"resolved"`. A timer created at or past its
> deadline settles as `"resolved"` immediately; an ordinary promise at or
> past its deadline settles as `"rejected_timedout"`.
>
> `LocalNetwork` accepts a controllable clock:
> `new LocalNetwork({ clock: new LocalClock(start) })`. Advance it with
> `await clock.advanceBy(ms)` or `await clock.advanceTo(epochMs)` to fire due
> timers without a wall-clock wait. A worker subscribed to the local network
> resumes from the timer. The timer and worker-resume behavior is pinned by
> `test/localCapabilities.test.ts` (`resolves an expired timer and times out
> an ordinary promise`, `resumes a worker from the controllable clock without
> a wall-clock sleep`).

### `ctx.external(id, opts?)` - one-time external wait

Creates or awaits a promise tagged `workflow:external=true` and returns its
settled value. The ID is supplied by the application, not derived from the
parent, and the call does not consume a sequence number. A pending wait
suspends the workflow until somebody settles that promise through the client.

```ts
function* approveOrder(ctx: Context) {
  const approval = yield* ctx.external<{ approved: boolean }>("order-42/approval");
  return approval.approved ? "ship" : "cancel";
}
```

The optional `timeoutAt` is an epoch-millisecond deadline. Without it, the wait
uses a far-future deadline. A rejected or timed-out wait throws into the
generator.

Settle the same ID from outside the workflow with `client.waits.resolve(id,
value)` or `client.waits.reject(id, reason)`. The client helper creates the
external promise when it is absent, so approval may arrive before the waiter
starts. Settlement is first-write-wins; repeated calls return the stored
outcome. See [client.md](client.md#waitnamespace-one-time-external-waits) for
the sender API and race outcomes.

### `ctx.signalBind(inbox, generation)` - signal inbox handoff

Activates or confirms the generation that owns a durable signal inbox and
binds the running task to it. This is the non-consuming handoff used during
rollover.

```ts
function* orderWorkflow(ctx: Context) {
  yield* ctx.signalBind("order-42", 2);
  const delivery = yield* ctx.signalReceive("order-42", "approval", {
    generation: 2,
    cursor: 0,
  });
  return delivery.message;
}
```

### `ctx.signalReceive(inbox, signal, opts?)` - consume a signal

Receives the next message for a signal. The `(generation, signal, cursor)`
assignment is replay-stable, so keep `cursor` explicit. The result contains
`message`, `waiting`, `replay`, `activeGeneration`, and `compacted`.
`message` is `{ receipt, payload } | null`; the payload is decoded with the
client codec.

Pass `wait: true` to suspend the running task until a send arrives. The
engine registers the waiter and returns the task to pending on the next
accepted send; the worker does not send a second `task.suspend`. Use the same
generation and cursor when the workflow runs again.

See [signals.md](signals.md) for the client API, receipts, errors, and
rollover semantics.

### `ctx.race(branches)` - first settlement wins

`ctx.race()` waits for the first branch to settle in the engine. Branches are
ordinary context calls: `ctx.rpc()`, `ctx.step()`, `ctx.sleep()`, or
`ctx.external()`. The result names the winning branch and carries its value:

```ts
function* approveOrder(ctx: Context) {
  const result = yield* ctx.race([
    ctx.rpc<Decision>("decide", "order-42"),
    ctx.external<Decision>("order-42/approval", {
      timeoutAt: (yield* ctx.now()) + 60_000,
    }),
  ]);
  return { branch: result.index, decision: result.value };
}
```

Every branch must have a finite timeout. A branch with no timeout is rejected
before the race creates its choice child. The test `rejects a race branch
without a finite timeout before creating a choice` in `test/race.test.ts`
covers this rule.

The race claims one choice child at `<corrId>.<seq>`, then creates every
child-producing branch at a fixed sequence position before it waits. External
wait IDs are recorded in the choice. Replay reads the choice first and still
claims every branch position, so the unconsumed-journal check does not fire.
The tests `runs a local child branch at a fixed position and replays without
re-executing it` and `runs child calls at fixed positions and keeps the faster
child` in `test/race.test.ts` and `test/raceE2E.test.ts` cover this rule.

"First" means the lowest engine `settlementSeq` in the origin, not the order a
worker observed the branches. A rejection counts as a settlement. The engine
assigns a distinct sequence to every settlement; due timeouts are settled in
`(timeoutAt, id)` order, so two timers due in one dispatch still have a
deterministic winner. The tests `chooses the branch with the lower settlement
sequence when delivery is reversed` in `test/race.test.ts`, `keeps the
settlement-order winner when replay reads branches in reverse order` and
`orders two timers that become due in one dispatch` in `test/raceE2E.test.ts`
cover these rules.

An error can win. The race throws the first-settled branch's typed outcome, or
returns its value when it resolved. A catch in the workflow sees the same
outcome on replay. The tests `throws a rejected winner and replays the same
typed outcome` in `test/race.test.ts` and `records and replays a rejected
winner` in `test/raceE2E.test.ts` cover this rule.

Losers keep running and are ignored. There is no cancellation of a losing
child, external wait, or timer, and a late loser cannot change the completed
root. The tests `leaves a late loser readable without changing the completed
root` and `runs child calls at fixed positions and keeps the faster child` in
`test/raceE2E.test.ts` cover this rule. A root deadline is also terminal: the
test `does not let a late child change a root that reached its deadline`
covers the root-deadline case.

`race` and `waitFor` require the engine capability
`promise.settlement_sequence.v1`. On an engine without it they fail with
`EngineIncompatibleError` before creating anything; there is no fallback to
worker observation order. The test `fails with the typed capability error
before creating anything` in `test/race.test.ts` covers this rule.

### `ctx.waitFor(idOrBranch, opts)` - deadline as a timer branch

A timed wait is a race between the awaited external wait or child and a
workflow-owned timer child. Pass an external wait ID, or a branch from
`ctx.rpc()`, `ctx.step()`, `ctx.sleep()`, or `ctx.external()`, and one of
`timeoutAt` or `timeoutMs`:

```ts
function* approveOrder(ctx: Context) {
  const approval = yield* ctx.waitFor<Decision>("order-42/approval", {
    timeoutMs: 60_000,
  });
  return approval.kind === "resolved" ? approval.value : "timed out";
}
```

The timer wins at exactly the deadline; approval must settle strictly before
it. The test `uses the deadline rule at D-1ms, exactly D, and D+1ms` in
`test/raceE2E.test.ts` and `lets the timer win at the deadline` in
`test/race.test.ts` cover this rule.

After the choice is recorded, the SDK settles its own losing timer so the
engine purges the timer registration. It never settles a caller's external
wait. The tests `settles the losing timer after approval and keeps
registrations bounded` in `test/raceE2E.test.ts`, `returns a typed timeout
and settles the losing timer after approval wins`, and `lets the timer win at
the deadline` in `test/race.test.ts` cover the cleanup rule.

A rejected awaited branch throws; a timeout returns `{ kind: "timedOut" }`.
The test `throws a rejected external branch from a timed wait` in
`test/race.test.ts` covers the rejection rule. The same recorded choice is
returned on every replay.

### `ctx.detached(fn, ...args)` - fire-and-forget

Spawns a root-level durable task whose lifecycle is independent of the calling
coroutine. The parent does not wait for the child to settle.

```ts
function* handler(ctx: Context, eventId: unknown) {
  // Spawn an audit log task - parent does not wait.
  yield* ctx.detached("auditLog", eventId);
  return "handled";
}
```

Detached child promise IDs follow the pattern `<parentId>.d<seq>` and share the
sequence counter of `ctx.step()`. A `ctx.detached()` call made first produces `<parentId>.d0`. The detached task has a 7-day timeout by default.

> Note: on `LocalNetwork`, the detached task is created as a promise but no
> worker is dispatched. The child remains pending unless a `Worker` is
> subscribed to `workers.<group>`.

### `ctx.beginStep(fn, ...args)` - parallel fan-out {#fan-out-with-ctxbeginstep}

Start local work with `yield* ctx.beginStep` and read its result with
`yield* ctx.awaitFuture`. The child can itself suspend on durable work.

```ts
function* fanOut(ctx: Context, ids: unknown) {
  const pending: Future<number>[] = [];
  for (const id of ids as string[]) {
    pending.push(yield* ctx.beginStep<number>(processItem, id));
  }
  const values: number[] = [];
  for (const future of pending) values.push(yield* ctx.awaitFuture(future));
  return values;
}
```

Import `type Future` from `@durable-nats/sdk` or let TypeScript infer it.
Join only futures returned by this generator attempt. A repeated join
returns the same outcome. Keep the future in the generator and use its
`id` for diagnostics. Its native `promise` belongs to this attempt and may
remain pending after suspension.

## Replay semantics

When a worker restarts or the coroutine is re-delivered after suspension, the
engine replays the generator from the top. The full contract lives in
[`docs/replay-semantics.md`](../../../docs/replay-semantics.md); this section
describes how the TypeScript SDK applies it.

The SDK requests up to 32 consecutive children per `promise.get`. The engine
can return a shorter page at the reply size limit. The SDK validates the
sequence before caching a page, probes detached IDs at gaps, and stops when
a position holds neither `<parentId>.<seq>` nor `<parentId>.d<seq>`. Older
engines can return individual children instead. Pending and settled children
both count toward the journal length.

For each `yield*` in the replay:

1. The engine looks up the deterministic child ID (`<parentId>.<seq>`) in the
   journal.
2. It compares the call with the child stored under that ID (see
   [Divergence](#divergence)).
3. If the child promise is already settled, the stored value is fed back
   to the generator without re-executing the handler.
4. If the child promise is still pending, the coroutine suspends again, or
   runs it inline for a `ctx.step()`.

This guarantee means the generator body must be deterministic: given the same
inputs and the same sequence of `yield*` calls, it must produce the same child
IDs. Do not introduce non-determinism (random UUIDs, current timestamps) in the
generator body itself - only in leaf functions called via `ctx.step()`.

### Divergence

Every child records the call that created it: `ctx.step()`, `ctx.rpc()` and
`ctx.detached()` by function name (the `workflow:fn` tag, falling back to
`workflow:target`), `ctx.sleep()` by the `workflow:timer` tag. External waits
have no function or timer identity and do not consume a sequence position. A
stored child with neither identity is not checked.
When a replayed call claims an ID whose stored child belongs to a different
call (a `ctx.step()` swapped for a `ctx.sleep()`, or a function renamed), the
engine throws `NondeterminismError` carrying `childId`, `expected` (what is
stored) and `found` (what the code just did).

Two further checks raise the same error, told apart by `error.mismatch.kind`:

- `args`: `ctx.step()`, `ctx.beginStep()`, `ctx.rpc()` and `ctx.detached()` write
  the `workflow:args` tag, the lowercase hex SHA-256 of the canonical JSON of the arguments.
  When the stored child carries the tag and the digest of the current call
  differs, the call diverges, and `mismatch.expected` and `mismatch.found` hold
  the two digests. The JSON is compact with object keys sorted recursively and is
  computed before the codec encodes or encrypts, so key insertion order does not
  matter and an encryptor does not disable the check. A stored child without the
  tag, or a call whose arguments cannot be serialized, is not checked. The identity check runs first.
- `unconsumed`: when the function returns or throws while stored children are
  left past the last position it claimed, the code took a different path than
  the stored run. `childId` and `expected` name the first unconsumed child and
  `found` is `{ kind: "returned" }`. Version, `now` and `random` markers never
  trigger it.

A divergence is not a failure of the function:

- The worker releases the task without consuming the retry policy and logs the
  task ID, child ID, the reason for the divergence at error level.
- The promise is never settled, so a corrected deploy resumes the run where it
  stopped.
- A divergence inside an inline child propagates to the parent unchanged.

`Client.local()` has no task to release; it logs the divergence and leaves the
root promise pending.

### Interrupted effects

Functions are idempotent by default, so an interrupted attempt is simply run
again. Register a function with `idempotent: false` when running it twice is
unsafe:

```ts
client.register("chargeCard", chargeCard, { idempotent: false });
```

If an earlier attempt started such a function and left no recorded outcome, the
caller receives `InterruptedError` (with `childId`) instead of a second run.
Catch it to tell "the effect failed" apart from "the effect may or may not have
happened":

```ts
function* checkout(ctx: Context, orderId: unknown) {
  try {
    return yield* ctx.step(chargeCard, orderId);
  } catch (err) {
    if (err instanceof InterruptedError) {
      return yield* ctx.step(reconcileCharge, orderId);
    }
    throw err;
  }
}
```

How the interruption is detected depends on where the function runs:

- **Inline step** (non-generator function run by `ctx.step()`): the child
  promise is the marker. A child that is already pending in the loaded journal
  was opened by a previous attempt that never settled it, so the engine rejects
  it with the header `workflow:error` equal to `interrupted` and does not run
  the function.
- **Task** (a function delivered to a worker on its own task): before running,
  the worker probes `<promise>.inflight.0`, `.inflight.1`, ... If the last marker is
  still pending, the worker resolves it and fulfills the task as rejected with
  the interrupted value. Otherwise it creates the next marker, runs the
  function, and resolves the marker when the attempt ends in success, failure,
  suspension or divergence.

Generator functions are never interrupted inline, because a pending generator
child is normally one that suspended and must resume.

### Undoing completed steps

When a later step fails, undo the work that already completed by running a
compensating step. The rejection of a child is thrown into the generator at
the `yield*`, so a `catch` around the step can continue with the cleanup:

```ts
const reserveKey = `${ctx.corrId}/reserve`;
const chargeKey = `${ctx.corrId}/charge`;
const releaseKey = `${ctx.corrId}/release`;

const seat = yield* ctx.step<string>(reserveSeat, { key: reserveKey, seat: "12A" });
try {
  const receipt = yield* ctx.step<string>(chargeCard, {
    key: chargeKey,
    seat,
    card: "4242",
  });
  return { status: "booked", seat, receipt };
} catch (err) {
  if (err instanceof InterruptedError) {
    const charged = yield* ctx.step<boolean>(reconcileCharge, {
      key: chargeKey,
    });
    if (charged) {
      return { status: "booked", seat, reconciled: true };
    }
  }
  yield* ctx.step<void>(releaseSeat, { key: releaseKey, seat });
  return { status: "cancelled", seat, seatReleased: true };
}
```

Runnable source: [docs/samples/booking-workflow.ts](samples/booking-workflow.ts).

Required cleanup is a recorded step in a `catch`. A `ctx.detached()` child is
not a cleanup mechanism: the run neither waits for it nor sees it fail, so the
run can finish as cancelled while the seat is still reserved. On a local
network nothing runs it at all. Use a detached child only for work whose
outcome the run does not depend on.

Each external effect takes an idempotency key derived from the run and step
identity, such as `<runId>/charge`. A replacement worker may reach the provider
again after a crash, and the provider uses that key to deduplicate the effect.

An `InterruptedError` means the effect may have happened. Reconcile with the
provider by idempotency key, and release only when the provider reports that
the charge did not happen. Treating an interrupted charge as a plain decline
can release a seat that was paid for.

A `finally` block is not the compensation path. The engine records a step
yielded from `finally` and replays it without running it again, but `finally`
also runs when the charge succeeds, so it would release a paid seat. Put
required cleanup in `catch`, where it runs only for the failure it undoes.

For engine-visible compensation, use `ctx.compensate(...)` with a
`CompensationPlan`. It declares stable action ids, runs each action as a
reserved recorded child, preserves the original failure, and exposes
`needs_intervention` plus operator resolution. See
[Durable run compensation](compensation.md) and the
[booking compensation sample](samples/booking-compensation.ts).

### Versioning code changes

`ctx.version(changeId, latest)` returns the version of a code change a run
should follow. `latest` is a positive integer; `0` means the code as it was
before the change existed.

```ts
function* checkout(ctx: Context, orderId: unknown) {
  const v: number = yield* ctx.version("add-fraud-check", 1);
  if (v >= 1) {
    yield* ctx.step(fraudCheck, orderId);
  }
  return yield* ctx.step(chargeCard, orderId);
}
```

The decision is persisted as a marker promise at
`<parentId>.version.<changeId>`, so later attempts read the same answer:

1. A resolved marker returns its stored value.
2. Otherwise, if the current sequence position is before the end of the
   journal, the run already went past this point under old code and the
   version is `0`.
3. Otherwise the run reaches the point for the first time and the version is
   `latest`.

The marker is created with a never-expiring timeout. Failing to read or write
it is a transient error, not a failure of the function: the engine throws
`VersionMarkerError`, and the worker releases the task without consuming the
retry policy. A failed journal load (`JournalLoadError`) and a failed in-flight
marker probe or write (`InflightMarkerError`) are handled the same way. A call that fails with a
server, network or timeout error surfaces as `InfrastructureError`; it is thrown
out of the engine and never into the function, so the function cannot swallow it,
and the worker releases the task without consuming the retry policy. All
four extend `TransientError`. `Client.local()`
logs it and leaves the root promise pending. If a previous attempt crashed
between creating and resolving the marker, the next attempt resolves it with
the version stored in the marker's param.

`ctx.version` never consumes a sequence number, so adding it does not shift the
IDs of existing children. Once no run that can return `0` is still in flight,
delete the `0` branch and then the call itself. To rehearse a change before
deploying it, see [Debugging with replay](debugging.md).

### Determinism and the lint

Workflow code is re-run on every attempt, so anything that returns a different
answer each time diverges from the journal. Three recorded helpers cover the
common cases:

```ts
function* wf(ctx: Context) {
  const startedAt: number = yield* ctx.now();   // ms since the Unix epoch
  const jitter: number = yield* ctx.random();   // float in [0, 1)
  const requestId: string = yield* ctx.uuid();  // canonical lowercase v4 UUID
  return { startedAt, jitter, requestId };
}
```

Each call claims the next sequence number and is journaled as a child promise
at `<parentId>.<seq>`, tagged `workflow:fn` with the reserved name
`durable-nats:now`, `durable-nats:random`, or `durable-nats:uuid`. The calling
worker creates and resolves it in the same attempt; there is no task and no
routing. Replays return the stored value. The identity check applies, so
replacing a `now` with a step at the same position is reported as a
`NondeterminismError`, and the replay debugger lists them as calls of kind
`now`, `random`, and `uuid`. Registering a function whose name starts with
`durable-nats:` throws. See [Deterministic workflows](determinism.md) for
safe examples, the race rule, and the lint's limits.

`durable-nats-lint` finds direct nondeterministic calls in workflow bodies
before they ship. A workflow body is a generator function whose first
parameter is typed `Context` (or is named `ctx`), or a generator passed to a
`register` call. It reports `Date.now`, `new Date()` without arguments,
`performance.now`, `Math.random`, `crypto.randomUUID` and `getRandomValues`,
`process.env`, `fs` and `http` imports, `fetch` and `setTimeout`/`setInterval`.
It also reports `randomUUID` imported from `crypto` and `v1`, `v4`, `v6`, and
`v7` imported from `uuid`, including aliases and namespace imports. Each finding
includes the file, line and the ctx replacement. Code inside the callback of
`ctx.step`, `ctx.rpc` and the other call methods is not reported, because it
runs as its own recorded child.

```sh
pnpm add --save-dev typescript
pnpm exec durable-nats-lint src
pnpm exec durable-nats-lint --strict src
```

It warns and exits `0` by default; `--strict` makes findings fail the command.
To opt one function out, put the directive directly above it:

```ts
// durable-nats-allow-nondeterminism
function* legacy(ctx: Context) {
  return Date.now();
}
```

## Retry

Retry policies are configured per registered function. The default is
`Exponential({ maxAttempts: 3 })`.

### `Exponential`

```ts
import { Exponential } from "@durable-nats/sdk";

client.register("myFn", myHandler, {
  retry: new Exponential({
    maxAttempts: 5,       // total attempts (first + retries); default: unlimited
    baseDelayMs: 500,     // delay before first retry; default: 1000
    maxDelayMs: 30_000,   // cap on delay; default: 30000
    multiplier: 2,        // backoff multiplier; default: 2
    jitter: true,         // add random jitter; default: false
  }),
});
```

### `Constant`

```ts
import { Constant } from "@durable-nats/sdk";

client.register("myFn", myHandler, {
  retry: new Constant({
    maxAttempts: 3,  // default: unlimited
    delayMs: 1_000,  // fixed delay between retries; default: 1000
  }),
});
```

### `Never`

```ts
import { Never } from "@durable-nats/sdk";

client.register("myFn", myHandler, {
  retry: new Never(), // single attempt; fail immediately on error
});
```

### How retry works in the worker

For an application exception, the worker increments an in-process application
failure counter and asks the policy for a delay. If a delay remains, the
worker sleeps, sends `task.release`, and the server re-delivers the execute
message. When `maxAttempts` is exhausted, the worker calls `task.fulfill`
with `"rejected"`. Transport recovery, lease loss, suspension, and replay
divergence do not increment this counter.

For **generator functions**, the same policy applies to a coroutine error. If
retries remain, the generator is re-invoked from scratch. On the next
iteration, the engine replays settled child promises without re-executing
them.

`ctx.retryAttempt` is the application failure count for the current execution.
`ctx.attempt` is a compatibility alias for the same value.
`ctx.retryAttemptScope` labels the counter as `"run-wide"` when the engine
retains it and `"worker-local"` when this worker process owns it. Both attempt
values are telemetry only and must not choose steps, arguments, or return
values. `worker.retryAttempt(taskId)` reads the same counter outside workflow
code.

```ts
// Runnable source: docs/samples/retry-attempt.ts
client.register("withAttempt", async (ctx) => {
  process.stdout.write(`retryAttempt ${ctx.retryAttempt}, attempt ${ctx.attempt}\n`);
});
```

See [Retry, recovery, and replacement](retries.md) for the counter inventory,
delay formula, transport recovery, replacement semantics, lint limitations,
and provider reconciliation.

## Worker

To run workflows on a NATS-backed server you need a `Worker` process
subscribing to `workers.<group>`:

```ts
// Runnable source: docs/samples/worker-processOrder.ts
import { Worker, Exponential } from "@durable-nats/sdk";
import type { Context } from "@durable-nats/sdk";

const worker = await Worker.connect({
  url: "nats://127.0.0.1:4222",
  group: "my-workers",
  pid: "worker-1",
  ttl: 30_000,       // task lease TTL in ms; default 30000
});

worker.register(
  "processOrder",
  function* (ctx: Context, orderId: unknown) {
    const validated: boolean = yield* ctx.step(validateOrder, orderId);
    if (!validated) return { error: "invalid" };
    const shipped: boolean = yield* ctx.step(shipOrder, orderId);
    return { shipped };
  },
  {
    retry: new Exponential({ maxAttempts: 3, baseDelayMs: 1_000 }),
  },
);

await worker.start();
// Blocks, consuming execute messages from `workers.my-workers`
```

`Worker.connect()` options:

| Field | Type | Required | Description |
|---|---|---|---|
| `url` | `string` | yes | NATS server URL |
| `group` | `string` | yes | Subscribes to `workers.<group>` |
| `pid` | `string` | yes | Process ID for `task.acquire` |
| `ttl` | `number` | no | Task lease TTL ms; default 30000 |
| `codec` | `Codec` | no | Defaults to `JsonBase64Codec` |
| `origin` | `string` | no | Defaults to `group` |
| `requiredCapabilities` | `Iterable<string>` | no | Checked before subscribing |
| `optionalCapabilities` | `Iterable<string>` | no | Missing capabilities warn without blocking |
| `discoveryTimeoutMs` | `number` | no | Total discovery budget for each `start()` |
| `discoveryRetry` | `RetryPolicy \| false` | no | Defaults to three bounded attempts |

The worker sends `task.heartbeat` every `ttl/2` milliseconds while a task is
in-flight, keeping the server from reclaiming the lease.

See [Worker engine capability admission](worker.md#engine-capability-admission)
for the admission contract.

Call `await worker.stop()` for graceful shutdown. Intake stops first, active
handler deliveries finish, and the connection closes afterward. Pass
`{ timeoutMs }` when the process has a shutdown deadline. The deadline-aware
call returns `drained` when every active delivery joined. It returns
`deadline` with `unknownOutcome: true` and the active delivery count when the
connection closes before the join, so the caller can classify any effect whose
final acknowledgement was not observed.
