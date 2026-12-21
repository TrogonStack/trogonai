# Deterministic workflows

A generator workflow runs from the top on every attempt. A call on `ctx`
claims a sequence number, and the promise at `<parentId>.<seq>` is the journal
entry for that call. Replay matches the same call at the same position to the
stored promise. A value read from the process can change between attempts and
break that match.

The examples here use the public API and are covered by the SDK tests. Run the
lint before the workflow, then use replay to diagnose values the lint cannot
see.

## Recorded values

Use `ctx.now()`, `ctx.random()`, and `ctx.uuid()` for values that must stay
fixed for the life of a run:

| Helper | Recorded value | Journal identity |
|--------|----------------|------------------|
| `yield* ctx.now()` | Integer milliseconds since the Unix epoch | `durable-nats:now` |
| `yield* ctx.random()` | Float in `[0, 1)` | `durable-nats:random` |
| `yield* ctx.uuid()` | Canonical lowercase RFC 4122 version 4 UUID string | `durable-nats:uuid` |

### Safe: recorded values

```ts
import type { Context } from "@durable-nats/sdk";

export function* safeValues(ctx: Context) {
  const startedAt: number = yield* ctx.now();
  const jitter: number = yield* ctx.random();
  const requestId: string = yield* ctx.uuid();
  return { startedAt, jitter, requestId };
}
```

Each call claims the next sequence number and stores an ordinary child promise
at `<parentId>.<seq>`. Its `workflow:fn` tag is the reserved identity from the
table. On replay, the child is found at the same ID and its stored value is
returned without generating a replacement. Calling `ctx.uuid()` twice claims
`<parentId>.0` and `<parentId>.1`, so the two operations have distinct values.
A different run starts a different journal and records its own values.

Two attempts can race at the same workflow position, for example when a lease
replacement starts while the first worker is still running. Each attempt may
generate a local value, but the engine retains only the first settlement. The
helper returns the value in the record the engine returns, not the locally
generated one. Code after the helper therefore uses the same value that every
later replay reads.

## Unsafe: ambient read

```ts
import { randomUUID } from "node:crypto";
import type { Context } from "@durable-nats/sdk";

async function remember(_ctx: Context, requestId: unknown): Promise<unknown> {
  return requestId;
}

export function* ambientUuid(ctx: Context) {
  const requestId = randomUUID();
  yield* ctx.step(remember, requestId);
  return requestId;
}
```

`randomUUID()` reads fresh process randomness every time the body runs. The
step's argument is part of its journal identity, so a different generated value
is a replay divergence even though the function names and call order still
match.

The determinism lint catches this direct call before the workflow runs:

```sh
pnpm exec durable-nats-lint src
```

It reports `crypto.randomUUID()`, `globalThis.crypto.randomUUID()`,
`randomUUID` imported from `node:crypto` or `crypto`, including aliases, and
`v1`, `v4`, `v6`, and `v7` imported from `uuid`, including aliased and
namespace imports. Each finding points to `yield* ctx.uuid()`.

The lint only scans calls written directly in workflow bodies. It does not
follow helper functions or library internals. For example:

```ts
import { v4 as makeId } from "uuid";
import type { Context } from "@durable-nats/sdk";

export function newRequestId(): string {
  return makeId();
}

export function* ambientUuidViaHelper(ctx: Context) {
  const requestId = newRequestId();
  yield* ctx.step(remember, requestId);
  return requestId;
}
```

This form passes the lint when the helper is outside the workflow body, even
in another module. On the first run, the child at `<parentId>.0` records the
digest of the first UUID argument. On replay, the helper returns another UUID,
and the engine raises `NondeterminismError` with `mismatch.kind === "args"` and
different `expected` and `found` digests. That replay error is the diagnosis
for an ambient value the lint cannot see.

A step body is different. Its outcome is recorded and reused, so generating an
identifier inside `yield* ctx.step(fn)` is safe from replay's point of view.

## Attempt counters are process reads

`ctx.retryAttempt` and its compatibility alias `ctx.attempt` are application
failure counters. They are `0` on the first execution and change only when an
application failure is charged. With `task.retry_accounting.v1` they are
run-wide; otherwise they are worker-local and a replacement starts with a
fresh counter. `ctx.retryAttemptScope` labels which contract applies. They are
telemetry, not replay inputs.

The lint reports direct reads of either field in a workflow body. It does not
follow a read into a helper, including one in another module, and it does not
track aliases or destructuring. Use the opt-out directive only when the read
is intentionally telemetry. See
[Retry, recovery, and replacement](retries.md) for the full budget inventory
and safe provider reconciliation.

## Supported nested child workflows

A workflow can call another generator workflow with `ctx.step`. Nesting is
supported; the child gets its own sequence below the child promise ID:

```ts
import type { Context } from "@durable-nats/sdk";

export function leafEffect(_ctx: Context, value: unknown): string {
  return `leaf:${String(value)}`;
}

export function* childWorkflow(ctx: Context, prefix: string) {
  const requestId = yield* ctx.uuid();
  return yield* ctx.step(leafEffect, `${prefix}:${requestId}`);
}

export function* parentWorkflow(ctx: Context) {
  return yield* ctx.step(childWorkflow, "child");
}
```

For parent promise `root`, this journal layout is stable across replay:

| Promise | Call |
|---------|------|
| `root.0` | `childWorkflow` step |
| `root.0.0` | Recorded UUID inside the child |
| `root.0.1` | `leafEffect` step |

Use a leaf effect for one operation whose outcome should be recorded, such as
a provider call or a computation. Use an orchestrating child when a subworkflow
needs its own sequence of durable calls. A child generator can be either, but
its role should be clear. Keep every call in a stable order, just as in a
top-level workflow.

## What the checks can tell you

The lint catches direct nondeterministic calls before execution. Replay checks
the journal after execution starts and catches consequences the lint cannot
see: a helper-generated argument that changes, a different call at the same
sequence position, or a return that leaves stored children unconsumed.

Neither check proves that a step body is deterministic. A step's outcome is
recorded and reused, which is what makes its side effects safe on replay. The
replay debugger can also compare a stored run with changed workflow code
without writing anything; see [Debugging with replay](debugging.md).
