# Client

The `Client` class is the main entry point. It manages the network
connection, function registry, and the `promises` / `waits` / `signals` /
`schedules` / `workflows` namespaces.

Use `client.object(definition, key)` for [durable object state](../../../docs/durable-objects.md)
that spans multiple runs.

## Creating a client

### `Client.connect(opts)`: networked backend

```ts
import { Client } from "@durable-nats/sdk";

const client = await Client.connect({
  natsUrl: "nats://127.0.0.1:4222", // required; work delivery and subscriptions
  httpUrl: "http://127.0.0.1:8080", // required; all requests via Connect-RPC
  group: "my-workers",              // required; routes execute messages
  pid: "client-1",                  // optional; defaults to random hex
  origin: "my-client",              // optional; defaults to group
  // codec: myCodec,                // optional; defaults to JsonBase64Codec
  // trace: myCollector,            // optional; defaults to NoOpTraceCollector
});
```

`ConnectOptions` fields:

| Field | Type | Required | Description |
|---|---|---|---|
| `natsUrl` | `string` | yes | NATS server URL; used for work delivery and subscriptions |
| `httpUrl` | `string` | yes | Connect-RPC gateway URL; all requests go over HTTP |
| `group` | `string` | yes | Worker group name; used to build `workflow:target` |
| `pid` | `string` | no | Process ID for task ownership; random hex by default |
| `origin` | `string` | no | Identifies this client in request heads; defaults to `group` |
| `codec` | `Codec` | no | Encode/decode promise payloads; defaults to `JsonBase64Codec` |
| `trace` | `TraceCollector` | no | Observability; defaults to no-op |

### Keep independent workflows in separate origins

A connected client can borrow the same HTTP transport and lazy NATS connection
for many roots. Use a dedicated [worker pool](worker.md#workflow-origins) with
`workflowOrigins: true`. Set the same explicit `origin` on the owning client
and every participating worker, including workers in other groups.

```ts
const id = Client.workflowId("invoice.2026.43");
const scoped = client.forWorkflow(id);
const handle = await scoped.workflows.start(id, "charge", [43]);
const receipt = await handle.result();

// After reconnecting, use the same namespace and ID.
const retained = await client.forWorkflow(id).workflows.get(id);
```

`Client.workflowId(key)` converts any nonempty application string to a stable,
dot-free root ID. Use the same conversion for retries and reads. Applications
whose IDs never contain dots or null bytes can pass those nonempty IDs directly.
Choose one convention per namespace. The SDK reserves dots for child IDs.
Starting a different root on a scoped client throws.

The scoped client's `origin` identifies the physical state for that root.
Use the scoped client for reads, signals, cancellation and inspection. A
handle returned by that client already uses the correct origin. The owning
client continues to address its original state. Close that client once
all scoped work and result waits have finished. Closing a view leaves the
shared connection open. Local, nested and protected views are rejected.

Each distinct root adds a retained origin. Completed runs and their
idempotency records remain readable while storage is retained. A single
root and its descendants still share the [origin payload limit](payload-limits.md).
Budget broker storage for retained history. This opt-in layout does not
migrate previous runs. Drain them using their original workers and clients.

### `Client.local(opts)`: in-process backend

```ts
import { Client } from "@durable-nats/sdk";

const client = Client.local({
  group: "test",     // optional; defaults to "local"
  // codec: myCodec, // optional
  // trace: myCollector, // optional
});
```

`LocalOptions` fields:

| Field | Type | Required | Description |
|---|---|---|---|
| `group` | `string` | no | Group name; defaults to `"local"` |
| `codec` | `Codec` | no | Defaults to `JsonBase64Codec` |
| `trace` | `TraceCollector` | no | Defaults to no-op |

No NATS server or Docker is required. Functions registered on a local
`Client` instance execute inline in the same process.

## Engine discovery

`client.engineInfo()` reads the contract of the engine process that answers.
It uses Connect HTTP by default. Pass `transport: "nats"` to use the NATS
request path.

```ts
const connectInfo = await client.engineInfo();
const natsInfo = await client.engineInfo({ transport: "nats" });

process.stdout.write(`${connectInfo.instanceId}\n`);
process.stdout.write(`${connectInfo.protocolVersion}\n`);
process.stdout.write(`${connectInfo.capabilities.join(", ")}\n`);
```

The result is an `EngineInfo`:

```ts
interface EngineInfo {
  protocolVersion: string;
  engineVersion: string;
  instanceId: string;
  capabilities: string[];
  scope: string;
}
```

`scope` is `"responding_instance"`. The result does not establish the
capabilities of other processes in a deployment.

`EngineDiscoveryOptions` controls the call:

```ts
interface EngineDiscoveryOptions {
  transport?: "connect" | "nats";
  timeoutMs?: number;       // total budget for all attempts
  signal?: AbortSignal;     // cancels the call and its transport listeners
  retry?: RetryPolicy | false;
}
```

Timeouts, rate limits, 5xx responses, and connection failures are retried with
bounded backoff. An engine that answers 400, 404, or 501 does not support
discovery and raises `EngineIncompatibleError`. Authentication and
authorization failures retain the original transport error. Set
`retry: false` for a single attempt, or pass a `RetryPolicy` to control the
bounded retry behavior.

## `client.register(name, fn, opts?)`

Register a named handler. The same name must be used in `client.workflows.start()`.

```ts
client.register(
  "processOrder",
  async (ctx, orderId: unknown) => {
    return { done: true, orderId };
  },
  {
    retry: new Exponential({ maxAttempts: 5, baseDelayMs: 200, maxDelayMs: 10_000 }),
  },
);
```

The second argument can be a plain `async` function or a generator `function*`.
See [docs/workflows.md](workflows.md) for the generator model.

`RegisterOptions`:

| Field | Type | Description |
|---|---|---|
| `retry` | `RetryPolicy` | Retry policy; defaults to `Exponential({ maxAttempts: 3 })` |
| `version` | `string` | Deployment function version; omit for the legacy name |

## `client.workflows.start(id, fnName, args?, opts?)`

Start a durable workflow instance. Returns a `Handle<T>`.

```ts
const handle = await client.workflows.start(
  "order-42",        // unique execution ID; idempotent on repeat calls
  "processOrder",    // registered function name
  [42],              // args array; optional, defaults to []
  { version: "v2" }, // optional deployment function version
);
```

A plain name is legacy. Passing `version` writes `workflow:fn-version` next to
`workflow:fn`; omitting it writes no version tag, covered by
`a plain name is legacy and writes no function version tag` and
`a start without a version does not infer one from the local registry`.

> Note: on NATS backends, `client.workflows.start()` sets `workflow:target` to
> `nats://workers.<group>`. If your workers are registered under a different
> group name, the server will never route the execute message to them and the
> promise will remain pending indefinitely.

## `client.workflows.get(id)`

Fetch the current state of a workflow by its promise ID.

```ts
const p = await client.workflows.get("order-42");
// p.state: "pending" | "resolved" | "rejected" | ...
```

## `Handle<T>`

`Handle<T>` is a reference to a durable promise. It is returned by
`client.workflows.start()` and `client.promises.create()`.

### `handle.result()`

```ts
const value = await handle.result();
const bounded = await handle.result({ timeoutMs: 10_000, pollIntervalMs: 250 });
```

The client subscribes to an inbox and registers a listener while reading the
current result. If a notification is lost, the client can observe completion
on the next poll. The default delay between reads is 500 ms, with a 60-second
wait budget. Set `pollIntervalMs` to a positive integer in milliseconds.
A shorter delay increases engine reads for pending results. Subscribe or
registration failures are remembered but do not end the wait early.

`handle.result()` throws if the promise settles as `"rejected"` or if the
polling timeout expires. `timeoutMs` replaces the caller-side budget, and
`signal` cancels only the local wait. A timeout or abort leaves the durable run
intact. The listener and polling timers are retired when the wait finishes.
The deadline covers the whole wait, including transport failures between
polls. Expiry raises `ResultWaitTimeoutError` with `promiseId`, `timeoutMs`,
and `firstError`. A stored rejection still rejects immediately.

The listener address is stable for one client and promise, so repeated waits
for the same pending run register one engine listener address. See
[docs/resource-bounds.md](resource-bounds.md) for the caller, worker, and
transport measurements, and [docs/outages.md](outages.md) for the outage
traffic contract.

### `handle.inspect()`

```ts
const inspection = await handle.inspect({ timeoutMs: 5_000 });
process.stdout.write(`${inspection.reason.kind} ${inspection.reason.action}\n`);
```

Returns a point-in-time explanation of the run from the engine's read-only
`run.inspect` operation. `reason.kind` is `terminal`, `timer`, `approval`,
`interrupted`, `child`, or `unknown`. `reason.authority` distinguishes retained
facts from observations and unknown effect outcomes. `missingEvidence` explains
an `unknown` result, including the fact that worker registration and capacity
are not retained.

The default caller budget is 30 seconds. Like `result()`, `signal` and the
deadline affect only the local caller. A root promise can remain `pending`
briefly after an effect or result has completed elsewhere, so `unknown` or a
pending reason is not proof that no external effect happened.

### `handle.id`

```ts
process.stdout.write(`${handle.id}\n`); // the promise ID passed to workflows.start()
```

## `WaitNamespace` (one-time external waits)

Accessed via `client.waits`. A workflow waits by ID with
`yield* ctx.external(id)`; the client side settles that same ID without
building a wire envelope.

```ts
await client.waits.resolve("order-42/approval", { approved: true });
```

The helper creates the external promise first when necessary, so approval can
arrive before the workflow reaches its wait. It does not dispatch work and does
not claim a workflow sequence number.

### `client.waits.resolve(id, value?, opts?)`

Resolves the wait and returns its `DurablePromise`. `client.waits.settle()` is
an alias. Use `client.waits.reject(id, reason?, opts?)` to reject it.

`opts.timeoutAt` is a safe integer in epoch milliseconds. The helper uses it
when it creates the promise. It defaults to a far-future timestamp. If the promise
already exists, its recorded deadline is kept.

Settlement is first-write-wins:

- Repeating the same settlement returns the recorded outcome.
- A different value, or a resolve after reject and vice versa, leaves the first
  outcome unchanged and returns it.
- Settling an existing promise that is not tagged `workflow:external=true`
  throws instead of modifying it.

Use a distinct ID for each independent approval. If an ID already belongs to
an ordinary promise, both the workflow wait and the settlement helper raise an error.

### `client.waits.get(id)`

Fetches the promise backing an external wait.

## `PromiseNamespace` (advanced / low-level)

Accessed via `client.promises`. Provides low-level CRUD over durable promises.
Most applications should use `client.workflows.*` instead.

### `client.promises.create(id, opts)`

```ts
const handle = await client.promises.create("my-promise", {
  timeoutAt: Date.now() + 30_000,
  param: { input: "value" },     // optional; encoded with the configured codec
  tags: { env: "production" },   // optional; arbitrary key-value pairs
});
```

Returns `Handle<unknown>`. The promise starts in the `"pending"` state.

### `client.promises.get(id)`

```ts
const p = await client.promises.get("my-promise");
// p.state: "pending" | "resolved" | "rejected" | "rejected_canceled" | "rejected_timedout"
// p.value: Value (encoded payload)
// p.tags: Record<string, string>
// p.settlementSeq: number | undefined
```

Returns a `DurablePromise` object with the raw wire representation.
`settlementSeq` is absent while the promise is pending. After settlement it
is the origin-scoped settlement order, so it is only comparable with values
from the same origin. A record settled before the field existed keeps it
absent.

### `client.promises.resolve(id, value?)`

```ts
const settled = await client.promises.resolve("my-promise", { answer: 42 });
process.stdout.write(`${settled.state}\n`); // "resolved"
```

Encodes `value` with the configured codec and settles the promise. Idempotent
if the promise is already settled.

### `client.promises.reject(id, reason?)`

```ts
const settled = await client.promises.reject("my-promise", { error: "timeout" });
process.stdout.write(`${settled.state}\n`); // "rejected"
```

## `SignalNamespace` (durable signal inbox)

Accessed via `client.signals`. An inbox keeps named, repeated messages for
one workflow across worker replacements and generation rollover.

```ts
const sent = await client.signals.send({
  inbox: "order-42",
  signal: "approval",
  messageId: "approval-7",
  payload: { approved: true },
});

const received = await client.signals.receive<{ approved: boolean }>({
  inbox: "order-42",
  signal: "approval",
  generation: 1,
  cursor: 0,
});
```

Sends are deduplicated by `(inbox, signal, messageId)`. Retrying the same
identity and payload returns the original receipt with `duplicate: true`;
a different payload returns `conflict`. Receives are replay-stable per
`(generation, signal, cursor)`.

### `client.signals.send(opts)`

Returns `SignalSendResult` with `receipt`, `duplicate`, and
`activeGeneration`. `payload` is encoded with the client codec. Optional
fields are `timeoutAt`, `generation`, `inboxCapacity`, and `signalCapacity`.
A send that arrives after `timeoutAt` fails with status 410 and
`signalErrorCode(error) === "expired"`; a full queue fails with 429 and
`inbox_full`.

### `client.signals.receive(opts)`

Returns `SignalReceiveResult<T>` with `message`, `waiting`, `replay`,
`activeGeneration`, `compacted`, and an optional retained `receipt`.
`message` is `{ receipt, payload } | null`. Pass `wait: true` with the
running `taskId` and `version` to suspend the task until a send arrives.

### `client.signals.bind(opts)`

Activates or confirms a generation for a task. Returns
`{ inbox, activeGeneration, taskId }`.

### `client.signals.receipt(opts)`

Reads the retained receipt for `(inbox, signal, messageId)`. Returns 404 when
no dedupe record exists. Safe to repeat; does not create state.

### `client.signals.close(opts)`

Marks the inbox terminal and compacts payloads. Returns
`{ inbox, state }`. Repeating close returns `state: "terminal"`.

See [signals.md](signals.md) for identity, ordering, receipts, rollover, and
the workflow-context methods.

## `ScheduleNamespace`

Accessed via `client.schedules`. Manages durable cron schedules. The server
fires a `promise.create` + execute message for each scheduled tick.

### `client.schedules.create(opts)`

```ts
const schedule = await client.schedules.create({
  id: "nightly-report",
  cron: "0 2 * * *",                      // 5-field cron expression
  promiseTimeout: Date.now() + 86400_000, // per-invocation timeout
  promiseId: "{{.id}}/{{.timestamp}}",    // optional; template for promise IDs
  promiseTags: { "workflow:fn": "report" }, // optional; tags on fired promises
});
```

`ScheduleCreateOptions` fields:

| Field | Type | Required | Description |
|---|---|---|---|
| `id` | `string` | yes | Unique schedule ID |
| `cron` | `string` | yes | Cron expression (5 fields: min hour dom mon dow) |
| `promiseTimeout` | `number` | yes | Epoch ms timeout for each fired promise |
| `promiseId` | `string` | no | Template; defaults to `<id>/{{.timestamp}}` |
| `promiseParam` | `Value` | no | Encoded param attached to each fired promise |
| `promiseTags` | `Tags` | no | Tags attached to each fired promise |

Returns a `Schedule` object.

### `client.schedules.get(id)`

```ts
const s = await client.schedules.get("nightly-report");
// s.cron, s.nextRunAt, s.lastRunAt, ...
```

### `client.schedules.delete(id)`

```ts
await client.schedules.delete("nightly-report");
```

Throws (404) if the schedule does not exist.

## `client.close()`

```ts
await client.close();
```

Drains the NATS connection. Always call this in production code when the
client is no longer needed.
