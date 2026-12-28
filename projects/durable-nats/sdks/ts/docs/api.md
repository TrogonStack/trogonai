# API reference

Complete reference for every public export from `src/index.ts`, grouped by
category. All imports use ESM syntax.

```ts
import { ... } from "@durable-nats/sdk";
```

---

## `Client`

Main client class.

### `static async Client.connect(opts: ConnectOptions): Promise<Client>`

Connect to a durable-nats server and return a ready client. Requests travel over HTTP (Connect-RPC); work delivery and subscriptions use NATS.

```ts
const client = await Client.connect({
  natsUrl: "nats://127.0.0.1:4222",
  httpUrl: "http://127.0.0.1:8080",
  group: "my-workers",
  pid: "client-1",        // optional
  origin: "my-client",    // optional; defaults to group
  codec: myCodec,         // optional
  trace: myCollector,     // optional
});
```

### `static Client.local(opts?: LocalOptions): Client`

Create an in-process client backed by `LocalNetwork`. No server required.

```ts
const client = Client.local({ group: "test" });
```

### `async client.engineInfo(options?: EngineDiscoveryOptions): Promise<EngineInfo>`

Read the discovery metadata of the engine process that answers. The default
transport is Connect HTTP. Use `{ transport: "nats" }` for the NATS request
path. See [`EngineInfo`](#engineinfo) and
[`EngineDiscoveryOptions`](#enginediscoveryoptions).

### `client.register(name, fn, opts?)`

Register a named handler. `fn` may be a plain async function or a generator
`function*`.

```ts
client.register("myFn", async (ctx, arg: unknown) => arg, {
  retry: new Exponential({ maxAttempts: 3 }),
});
```

### `client.register(definition, handler, opts?)`

Register a typed workflow definition. When the definition carries its handler,
pass only the definition:

```ts
const greet = defineWorkflow({
  name: "greet",
  handler: async (_ctx, input: { name: string }) => `hello, ${input.name}`,
});

client.register(greet);
```

A metadata-only definition takes its handler at registration:

```ts
const greet = defineWorkflow<{ name: string }, string>("greet");
client.register(greet, async (_ctx, input) => `hello, ${input.name}`);
```

### `client.workflows: WorkflowNamespace`

Primary API for starting and inspecting workflow instances. See
[`WorkflowNamespace`](#workflownamespace).

### `client.waits: WaitNamespace`

One-time external wait settlement. See
[`WaitNamespace`](#waitnamespace).

### `client.signals: SignalNamespace`

Durable signal inbox operations. See [`SignalNamespace`](#signalnamespace).

### Durable actor submissions and workers

Use `client.actor(name, key)` to obtain an `ActorClient` and
`client.actorWorker(name, initialState, options?)` to create an `ActorWorker`.
Use `new ActorClient(network, name, key)` and
`new ActorWorker(network, name, initialState, options?)` for native NATS.
Both transports require `OBJECT_INVOKE_CAPABILITY`. See the
[shared contract](../../../docs/durable-actors.md) for rollout and recovery.

- `await actor.submit(method, input, { invocationId, maxAttempts? })` returns
  a retained invocation. A matching retry returns its current status.
  A changed request raises `ActorConflictError`. Use JSON null for empty
  input or output. The default attempt limit is three, including the first.
- `await actor.get(id)` reads status and any progress or result.
  `await actor.cancel(id)` stops future commits and preserves checkpoints.
- `await ctx.suspend(waitId)` releases the worker lease and keeps the invocation
  at the front of its queue. Use a distinct ID for each wait. A caller can also
  suspend queued work with `await actor.suspend(id, waitId)`.
- `await actor.resume(id, { waitId, value })` resumes the named wait on the
  same attempt. The optional value reaches the next worker as `ctx.resumeValue`.
  If its lease expires before a checkpoint, the replacement receives that value again.
  Use the ID from the original approval request. A stale or repeated ID
  returns a 409 conflict and leaves the current wait unchanged.
- `worker.register(method, handler)` installs a synchronous or async handler.
  It receives `(ctx, input)`. Update `ctx.state`, await `ctx.checkpoint(progress)`
  to publish it during the turn and return the final result. Each attempt
  starts at handler entry with `ctx.key`, `ctx.invocationId`, `ctx.attempt`,
  `ctx.progress` and `ctx.checkpointIndex`. An index of zero means no
  checkpoint. Pass `ctx.signal` to cancellable work. Throw `ActorTerminalError`
  to fail immediately. Other handler errors request a retry.
- `await worker.runOnce(signal?)` returns the updated invocation or
  `undefined` when idle. `await worker.run(signal)` polls until aborted
  or a transport or protocol error interrupts it. The default `pollMs` is 100
  and `leaseMs` is 30,000. Stopping a worker lets its lease expire.
  Use multiple workers for parallel keys.

Child waits, ordered steering and inspection additionally require
`OBJECT_COORDINATION_CAPABILITY` on every engine writer. See the
[Pi refund example](../examples/pi/refund.md) for a complete turn.

- `await ctx.callActor({ targetName, targetKey, childInvocationId, method, input })`
  submits or recovers a child. `await ctx.waitForChild(child)` returns its
  terminal record, including failure or cancellation. A pending child
  suspends the current invocation. Repeat the same calls on re-entry.
  A waiting record exposes `child` with `name`, `key` and `invocationId`.
- `await actor.steer(id, instruction, { instructionId })` enqueues a durable
  instruction once per ID. `ctx.steer(instruction, { instructionId })`
  requires the current lease. Without the options argument, both use the
  replaceable `ctx.steering` slot consumed at the next claim.
- `await ctx.readSteering()` returns new `{ sequence, instructionId, instruction }`
  items for this lease. The next checkpoint or successful completion commits
  their acknowledgement. A lost lease can redeliver uncommitted items.
  If an instruction races completion, `runOnce` returns `queued` and the
  next claim continues the same attempt from its last checkpoint.
- `await actor.inspect({ afterSequence, limit })` returns `name`, `key`,
  `entries` and an optional `nextSequence`. Both options are optional.
  See [inspect an actor queue](../../../docs/inspect-a-run.md#inspect-an-actor-queue).

After building, run `node docs/samples/durable-actor.ts`.
The [example](samples/durable-actor.ts) retries after publishing a checkpoint
and applies the addition once.

### `client.object(definition, key)`

Bind a definition made with `object({ name, initialState, handlers, views })`
to a key in the client origin. Binding does no I/O. The returned
`ObjectHandle` infers method names, input types and results from the
definition. To use a native NATS connection directly, construct
`new ObjectHandle(network, definition, key, codec)`. The codec is optional.

- `await handle.view(method, input?)` evaluates a view against a freshly
  decoded snapshot. A missing key uses the initial state.
- `await handle.call(method, input, { commandId })` evaluates a synchronous
  handler and conditionally commits the resulting state. The options are
  optional. With a command ID, a matching retry returns the stored result.
  Reuse with a different input or method raises `ObjectCommandConflictError`.
  Repeated version conflicts raise `ObjectContentionError`. An active turn
  or a pending queue can reject an optimistic commit with `ObjectTurnBusyError`.
- `await handle.callExclusive(method, input, options?)` waits for ownership,
  reads state and runs the handler at most once per invocation. It accepts
  synchronous `handlers` and methods registered under `exclusiveHandlers`.
  Only the latter can be async and receive `ctx.signal`. Keep the event loop
  responsive and pass this signal to any cancellable work.

Exclusive calls require `OBJECT_TURN_FIFO_CAPABILITY` and share the
[per-key FIFO queue](../../../docs/durable-objects.md#which-caller-goes-first)
with other SDKs. The engine orders registrations across both transports.
Cancellation withdraws a pending entry when possible. Abandoned entries
expire within five seconds of their last refresh.

`ObjectTurnOptions` accepts `commandId`, `leaseMs` (1,000 to 300,000,
default 30,000), `waitTimeoutMs` (default 60,000) and `signal`. Zero wait
allows one immediate attempt. `ObjectTurnTimeoutError` means the key stayed
busy. `ObjectTurnLostError` means the registration or lease was lost. A transport
failure can also interrupt renewal. Cancellation is cooperative. A commit
already in flight may still succeed. Use the same command ID to recover it.

Run `pnpm exec tsx docs/samples/exclusive-turn.ts` after building the SDK.
The [sample](samples/exclusive-turn.ts) holds Alice's first message while Bob
makes progress. Set `DURABLE_NATS_E2E=1` to run against a development engine.

See [durable objects](../../../docs/durable-objects.md) for retry rules,
storage limits and the [account example](samples/durable-object.ts).

### `client.schedules: ScheduleNamespace`

Schedule CRUD. See [`ScheduleNamespace`](#schedulenamespace).

### `client.promises: PromiseNamespace`

Low-level promise CRUD (advanced / escape hatch). See [`PromiseNamespace`](#promisenamespace-advanced--low-level).

### `client.group: string`

The worker group name configured at construction.

### `client.pid: string`

Process ID used when acquiring tasks.

### `client.origin: string`

Origin identifier forwarded in request heads.

### `async client.close(): Promise<void>`

Drain the NATS connection. Always call this when the client is no longer needed.

---

## `ConnectOptions`

```ts
interface ConnectOptions {
  natsUrl: string;   // NATS server URL; work delivery and subscriptions
  httpUrl: string;   // Connect-RPC gateway URL; all requests go over HTTP
  group: string;     // worker group name
  pid?: string;      // process ID; random hex by default
  codec?: Codec;     // payload codec; defaults to JsonBase64Codec
  origin?: string;   // request head origin; defaults to group
  trace?: TraceCollector; // observability; defaults to no-op
  requestTimeoutMs?: number; // Connect-RPC elapsed-time budget; 30_000 by default
  httpBodyLimitBytes?: number; // encoded HTTP body limit; 4_194_304 by default
}

const DEFAULT_HTTP_BODY_LIMIT_BYTES = 4_194_304;
```

## `EngineInfo`

```ts
interface EngineInfo {
  protocolVersion: string;
  engineVersion: string;
  instanceId: string;
  capabilities: string[];
  scope: string;
}
```

`scope` is `"responding_instance"`. The response describes the process that
answered and does not establish a deployment-wide capability contract.

## `EngineDiscoveryOptions`

```ts
type EngineDiscoveryTransport = "connect" | "nats";

interface EngineDiscoveryOptions {
  transport?: EngineDiscoveryTransport;
  timeoutMs?: number;        // total budget for all attempts
  signal?: AbortSignal;      // local cancellation
  retry?: RetryPolicy | false;
}
```

### `discoverEngine(network, options?): Promise<EngineInfo>`

Low-level discovery entry point used by `Client.engineInfo()`. A custom
`Network` can answer `engine.info` through `send()`. A transport that has both
HTTP and NATS paths can implement `sendViaNats()` for `transport: "nats"`.

The discovery constants are:

```ts
const ENGINE_INFO_KIND = "engine.info";
const ENGINE_INFO_CAPABILITY = "engine.info.v1";
const ENGINE_INFO_SCOPE = "responding_instance";
```

## `LocalOptions`

```ts
interface LocalOptions {
  group?: string;    // defaults to "local"
  codec?: Codec;
  trace?: TraceCollector;
  payloadLimitBytes?: number; // defaults to DEFAULT_LOCAL_PAYLOAD_LIMIT_BYTES
}
```

---

## `WorkflowNamespace`

Accessed via `client.workflows`. Primary API for workflow lifecycle.

### Typed workflow definitions

`defineWorkflow` creates one contract for worker registration, client starts,
and child calls. The handler-carrying form infers input and output types from
one declaration:

```ts
import { defineWorkflow } from "@durable-nats/sdk";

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

worker.register(priceOrder);
worker.register(processOrder);

const handle = await client.workflows.start("order-1", processOrder, {
  orderId: "order-1",
  quantity: 2,
  unitPrice: 1_250,
});
const result = await handle.result();
// result: { orderId: string; total: number }
```

For client-only metadata, provide the types once at the definition:

```ts
const processOrder = defineWorkflow<OrderInput, OrderOutput>("processOrder");
```

Typed starts encode the input as a one-element argument array, the same wire
shape used by string-based starts. The definition name becomes
`workflow:fn`; a definition `version` becomes `workflow:fn-version`, covered by
`uses a typed definition version at registration and start`.

#### Runtime input validation

A definition can carry `validate`, either a plain function or a structural
schema object:

```ts
const definition = defineWorkflow<OrderInput, OrderOutput>("order", {
  validate: (input): input is OrderInput => isOrderInput(input),
});

const withSchema = defineWorkflow<OrderInput, OrderOutput>("order", {
  validate: { parse: (input: unknown): OrderInput => parseOrderInput(input) },
});
```

A function validator accepts by returning `true` or `undefined`, and rejects by
returning `false` or throwing. A schema validator returns the parsed value;
throw to reject. The parsed value replaces the handler input, so schemas can
normalize input without changing the wire format.

The client does not run this validator before sending. The worker runs it after
decoding and before user code. `Client.local()` applies the same boundary in
its in-process executor. A string-based caller targeting a validator-carrying
definition must pass exactly one argument, for example `[input]`.

Rejected input settles the task as rejected with:

```ts
{
  headers: {
    "workflow:error": "invalid_input",
    error: JSON.stringify({ name: "WorkflowInputValidationError", message }),
  }
}
```

The handler does not run and the retry policy is not consulted. The exported
`WorkflowInputValidationError` has the same name on the local error object.

#### Registration conflicts

Typed registration has deterministic name ownership:

| Case | Outcome |
|---|---|
| Same definition object registered twice | Idempotent success; the first handler and options remain active |
| Two different definition objects with the same name | Throws |
| Typed definition after a string registration with that name | Throws |
| String registration after a typed definition with that name | Throws |
| String registration after another string registration | Existing overwrite behavior remains |
| Same name registered for different versions | Allowed; versions are separate registrations |

A registration may carry an opaque deployment `version`. A plain name is
legacy. `registers the same function name for legacy and for several versions`
covers that registration shape. `ctx.version()` versions workflow code changes
and is unrelated to registration identity.

### `async client.workflows.start<T>(id, fnName, args?, opts?): Promise<Handle<T>>`

Start a durable workflow instance identified by `id`. Idempotent; subsequent
calls with the same `id` return a handle to the existing promise.

```ts
const handle = await client.workflows.start("exec-1", "myFn", ["arg"], {
  version: "v2",
});
```

`opts.version` writes `workflow:fn-version`. Omitting it leaves the tag absent,
covered by `a plain name is legacy and writes no function version tag`.

### `async client.workflows.start(id, definition, input, opts?): Promise<Handle<Output>>`

Start a typed definition. The input and result types come from the definition:

```ts
const handle = await client.workflows.start("exec-1", processOrder, {
  orderId: "order-1",
  quantity: 2,
  unitPrice: 1_250,
});
const result: { orderId: string; total: number } = await handle.result();
```

### `async client.workflows.get(id): Promise<DurablePromise>`

Fetch the current wire state of a workflow promise.

```ts
const p = await client.workflows.get("exec-1");
// p.state, p.value, p.tags, ...
```

---

## `Handle<T>`

A reference to a durable promise. Returned by `client.workflows.start()` and
`client.promises.create()`.

### `handle.id: string`

The promise ID.

### `async handle.result(options?): Promise<T>`

Wait for the promise to settle and return the decoded value. An interrupted
effect rejects with `InterruptedError` and the handle's promise ID. Other
settled rejections include their state in the error message. The result wait
has a 60-second budget, including stalled reads and listener setup. A request
already issued can finish after the local wait ends. Transport failures during
the wait are remembered and do not end it early. Expiry raises
`ResultWaitTimeoutError` with `promiseId`, `timeoutMs`, and `firstError`.

The client reads immediately and races `promise.register_listener` against
repeated reads. If a notification is lost, the next successful poll can
observe completion. The default delay is 500 ms. A shorter delay increases
engine reads while callers are waiting. Use an integer from 1 to 2,147,483,647
milliseconds.

```ts
interface ResultWaitOptions {
  pollIntervalMs?: number;
  timeoutMs?: number; // caller-side budget, default 60_000
  signal?: AbortSignal; // local cancellation only
}
```

Timeout and abort reject locally and leave the durable run intact.

### `async handle.inspect(options?): Promise<RunInspection>`

Reads the same point-in-time run explanation as `promises inspect`. It uses a
read-only `run.inspect` request and does not need a function registry.

```ts
interface InspectOptions {
  timeoutMs?: number; // caller-side budget, default 30_000
  signal?: AbortSignal; // local cancellation only
}

interface RunInspection {
  root: { id: string; state: string; function: string | null;
          createdAt: number; timeoutAt: number; value: string };
  observedAt: number;
  reason: {
    kind: "terminal" | "timer" | "approval" | "interrupted" | "child" | "unknown";
    action: "none" | "wait_for_timer" | "settle_approval" |
            "reconcile_effect" | "inspect_child" | "check_workers" | "inspect_run";
    authority: "authoritative" | "observed" | "unknown";
    detail: string;
    state?: string;
    outcome?: string;
    childId?: string;
    function?: string;
    waitId?: string;
    waitIds?: string[];
    timerId?: string;
    dueAt?: number;
    markerId?: string;
  };
  observations: {
    children: Array<{ id: string; kind: string; function?: string;
                     state: string; errorKind?: string }>;
    timers: Array<{ id: string; state: string; dueAt: number }>;
    waits: Array<{ id: string; awaiter: string; state: string; timeoutAt: number }>;
    inflight: Array<{ markerId: string; childId: string; state: string }>;
    taskState?: string;
  };
  missingEvidence: string[];
  truncated: boolean;
}
```

An `interrupted` reason means the provider effect outcome is unknown, not that
it definitely happened. A targeted pending run with no retained blocker returns
`unknown` and lists worker registration and capacity as missing evidence.

---

## `WaitNamespace`

Accessed via `client.waits`. Settles the ID that a workflow awaits with
`ctx.external(id)`. The helper creates the external promise first when needed,
so approval can arrive before the waiter starts.

### `async settle<T>(id, value?, opts?): Promise<DurablePromise>`

Alias for `resolve()`.

### `async resolve<T>(id, value?, opts?): Promise<DurablePromise>`

Resolves the wait and returns the stored promise. First settlement wins;
identical and conflicting repeated calls return the existing outcome without
changing it.

### `async reject(id, reason?, opts?): Promise<DurablePromise>`

Rejects the wait with `reason`. The same first-settlement rule applies.

### `async get(id): Promise<DurablePromise>`

Fetches the promise backing the wait.

`ExternalWaitOptions` has one field:

```ts
interface ExternalWaitOptions {
  timeoutAt?: number; // epoch ms; used only when creating the promise
}
```

The default deadline is far in the future. Settling an existing promise that
is not tagged `workflow:external=true` throws rather than modifying it.

## `SignalNamespace`

Accessed via `client.signals`. Payloads are encoded and decoded with the
client codec.

### `async send(opts: SignalSendOptions): Promise<SignalSendResult>`

Sends a message. Retrying the same `(inbox, signal, messageId)` and payload
returns the original receipt with `duplicate: true`.

### `async receive<T>(opts: SignalReceiveOptions): Promise<SignalReceiveResult<T>>`

Consumes the next message for a signal. Repeating the same
`(generation, signal, cursor)` returns the same message with `replay: true`
and does not increase `deliveryCount`.

### `async bind(opts: SignalBindOptions): Promise<SignalBindResult>`

Activates or confirms a generation and binds the task that owns it.

### `async receipt(opts: SignalReceiptOptions): Promise<SignalReceiptResult>`

Reads the retained receipt. Throws 404 when no dedupe record exists.

### `async close(opts: SignalCloseOptions): Promise<SignalCloseResult>`

Marks the inbox terminal and compacts payloads.

### `SignalSendOptions`

```ts
interface SignalSendOptions {
  inbox: string;
  signal: string;
  messageId: string;
  payload?: unknown;
  timeoutAt?: number;
  generation?: number;
  inboxCapacity?: number;
  signalCapacity?: number;
}
```

### `SignalReceiveOptions`

```ts
interface SignalReceiveOptions {
  inbox: string;
  signal: string;
  taskId?: string;  // required when wait is true
  version?: number; // required when wait is true
  generation?: number;
  cursor?: number;
  wait?: boolean;
}
```

### `SignalReceipt`

```ts
interface SignalReceipt {
  inbox: string;
  signal: string;
  messageId: string;
  sequence: number;
  state: "accepted" | "delivered" | "expired";
  payloadHash: string;
  timeoutAt?: number;
  acceptedAt: number;
  deliveredAt?: number;
  deliveryCount: number;
  generation: number;
}
```

`signalErrorCode(error)` returns `conflict`, `expired`,
`workflow_finished`, `generation_closed`, or `inbox_full` when the engine
refused a signal operation. The HTTP transport maps the Connect error back to
the same engine status as NATS.

## `PromiseNamespace` (advanced / low-level)

Accessed via `client.promises`. Most applications should use `client.workflows.*`
instead.

### `async create(id, opts): Promise<Handle<unknown>>`

```ts
const handle = await client.promises.create("p-1", {
  timeoutAt: Date.now() + 30_000,
  param: { key: "value" },            // optional; encoded with the codec
  tags: { env: "prod" },              // optional
});
```

Creates a durable promise in the `"pending"` state. Idempotent.

### `async get(id): Promise<DurablePromise>`

```ts
const p = await client.promises.get("p-1");
```

Returns the raw `DurablePromise` wire object.

### `async resolve(id, value?): Promise<DurablePromise>`

```ts
await client.promises.resolve("p-1", { answer: 42 });
```

Settles the promise as `"resolved"`. Idempotent.

### `async reject(id, reason?): Promise<DurablePromise>`

```ts
await client.promises.reject("p-1", { error: "timeout" });
```

Settles the promise as `"rejected"`. Idempotent.

---

## `ScheduleNamespace`

Accessed via `client.schedules`.

### `async create(opts: ScheduleCreateOptions): Promise<Schedule>`

```ts
const s = await client.schedules.create({
  id: "nightly",
  cron: "0 2 * * *",
  promiseTimeout: Date.now() + 86400_000,
  promiseId: "{{.id}}/{{.timestamp}}",  // optional template
  promiseTags: { "workflow:fn": "report" }, // optional
});
```

Idempotent; returns the existing schedule if the `id` already exists.

### `async get(id): Promise<Schedule>`

```ts
const s = await client.schedules.get("nightly");
```

Throws (404) if the schedule does not exist.

### `async delete(id): Promise<void>`

```ts
await client.schedules.delete("nightly");
```

Throws (404) if the schedule does not exist.

---

## `ScheduleCreateOptions`

```ts
interface ScheduleCreateOptions {
  id: string;
  cron: string;              // 5-field cron expression
  promiseTimeout: number;    // epoch ms per-invocation timeout
  promiseId?: string;        // template; default "<id>/{{.timestamp}}"
  promiseParam?: Value;      // encoded param for fired promises
  promiseTags?: Tags;        // tags for fired promises
}
```

---

## `Worker`

Subscribes to `workers.<group>` on NATS and processes execute messages.

### `static async Worker.connect(opts: WorkerOptions): Promise<Worker>`

```ts
const worker = await Worker.connect({
  url: "nats://127.0.0.1:4222",
  group: "my-workers",
  pid: "worker-1",
  ttl: 30_000,        // task lease TTL ms; default 30000
  codec: myCodec,     // optional
  origin: "w-origin", // optional; defaults to group
});
```

### `static Worker.createLocal(network, group, pid, opts?): Worker`

Create a worker backed by an existing `Network`. The network is
application-owned. `worker.stop()` leaves it open.

```ts
const worker = Worker.createLocal(network, "test-group", "test-pid", {
  ttl: 2_000,
});
```

### `worker.register(name, fn, opts?)`

Register a handler. Same signature as `Client.register()`. `opts.version`
selects a deployment version; omit it for the legacy function name.

### `worker.register(definition, handler?, opts?)`

Register a typed definition. Use `worker.register(definition)` when the
definition carries its handler, or `worker.register(definition, handler)` for
metadata-only definitions. Duplicate-name behavior matches
[`client.register(definition, handler, opts?)`](#clientregisterdefinition-handler-opts).

### `async worker.start(options?: WorkerStartOptions): Promise<void>`

Subscribe to the legacy subject when at least one legacy name is registered,
and to `workers.<group>.<version>` for every versioned registration, covered
by `keeps the legacy subscription as today and adds versioned ones for a mixed
worker` and `subscribes a version-only worker to versioned subjects and queue
groups`. When capability sets are configured, discovery runs first and no
user handler can run before admission succeeds.

```ts
interface WorkerStartOptions {
  timeoutMs?: number;   // total discovery budget for this start
  signal?: AbortSignal; // cancels admission before subscribing
}
```

### `worker.engineInfo: EngineInfo | undefined`

The response observed during admission, or `undefined` when no discovery ran
or an optional-only check could not complete.

### `worker.readiness(): WorkerReadiness`

Synchronous, read-only snapshot of delivery, request, and shutdown state. It
never starts a request. The result is one of `startup`, `healthy`,
`degraded` with `transport: "delivery" | "request"`, `draining` with
`active`, or `closed` with `reason`. See
[docs/readiness.md](readiness.md).

### `worker.retryAttempt(taskId: string, origin?: string): number`

Application failures charged to `taskId`. It is `0` on the first execution and
increments only when an application failure is charged. Transport failures,
lease loss, suspension, and replay divergence do not increment it. When the
engine advertises `task.retry_accounting.v1`, the value is the retained
run-wide count from the latest acquire reply; otherwise it is the worker-local
count and a replacement worker starts at `0`. Read
`worker.retryAccountingMode()` for the accounting mode.

With [workflow origins](worker.md#workflow-origins), the worker uses the
active delivery's origin inside a handler. Outside a handler it derives the
origin from the root ID. For a scheduled task, pass the owning scoped
client's origin explicitly, as in `worker.retryAttempt(taskId, scoped.origin)`.

### `worker.retryAccountingMode(): "run-wide" | "worker-local"`

Reports whether the application retry budget is retained by the engine or held
in this worker process. Before the first task or retry decision resolves the
capability, it reports `"worker-local"` rather than claiming durability.

### `async worker.stop(): Promise<void>`

Unsubscribe from new execute messages and wait for active handler deliveries
to finish. A connection opened by `Worker.connect()` closes. A network passed
to `Worker.createLocal()` stays open. With no options, a handler that never
settles keeps the stop operation pending.

### `async worker.stop(options): Promise<WorkerStopResult>`

After a completed stop, `worker.readiness()` reports
`{ state: "closed", reason: "stopped" }`. While admitted handlers finish, it
reports `{ state: "draining", active }`.

`options.timeoutMs` bounds the drain wait. A completed drain returns
`{ outcome: "drained" }`. A deadline returns
`{ outcome: "deadline", unknownOutcome: true, activeDeliveries }` after closing
the connection. This result does not claim that an in-flight effect settled.

`timeoutMs` must be a finite non-negative number.

---

## `WorkerFn`

```ts
type WorkerFn = (ctx: Context, ...args: unknown[]) => unknown;
```

Type alias for handler functions accepted by `Worker.register()`. Can be a
plain async function or a generator `function*`.

## `WorkerOptions`

```ts
interface WorkerOptions {
  url: string;
  group: string;
  pid: string;
  ttl?: number;                              // default 30000
  codec?: Codec;
  origin?: string;
  maxConcurrency?: number;                   // positive integer; default unlimited
  requiredCapabilities?: Iterable<string>;
  optionalCapabilities?: Iterable<string>;
  discoveryTimeoutMs?: number;
  discoveryRetry?: RetryPolicy | false;      // default: three bounded attempts
}
```

`maxConcurrency` bounds handlers running in one worker process. Additional
deliveries remain held by the worker until a running handler finishes. The
bound does not change server lease timing, so set it with enough capacity for
the configured task TTL and handler duration.

## Engine discovery errors

```ts
class EngineDiscoveryError extends Error {}

class EngineIncompatibleError extends EngineDiscoveryError {
  readonly missingCapabilities: readonly string[];
  readonly engineInfo: EngineInfo | undefined;
  readonly status: number | undefined;
}

class EngineUnavailableError extends EngineDiscoveryError {
  readonly reason: unknown;
  readonly status: number | undefined;
}
```

`EngineIncompatibleError` covers missing required capabilities and engines
that predate discovery. `EngineUnavailableError` covers transient conditions
that can succeed on a later attempt. Access-denied responses retain their
transport error instead of becoming either discovery error.

---

## `Context`

Passed as the first argument to every registered handler. Provides coroutine
primitives.

### `ctx.corrId: string`

The promise ID of the current execution (parent ID).

### `ctx.retryAttempt: number`

Application failures already charged to this execution. It is `0` on the first
execution and increases only after an application failure is charged. With
`task.retry_accounting.v1` it is the retained run-wide count from the acquire
reply; otherwise it is worker-local. It is telemetry only and must not select
steps, arguments, or return values. See
[Retry, recovery, and replacement](retries.md).

### `ctx.retryAttemptScope: "run-wide" | "worker-local"`

Labels the counter exposed by `ctx.retryAttempt`. `"run-wide"` means the engine
retained it across workers. `"worker-local"` means this worker process owns it
and a replacement starts again. The field is telemetry and must not drive
workflow branching.

### `ctx.attempt: number`

Compatibility alias for `ctx.retryAttempt`, not a count of transport
redeliveries or lease replacements. The determinism linter reports direct
reads of both fields.

### `ctx.with(options: { group?: string, version?: string }): Context`

Returns a context view sharing the parent's child sequence. A non-empty
`group` changes the target of `rpc`, `beginRpc`, and `detached` calls. Both
workers must use the same durable origin. An explicit `version` selects the
deployment version for remote and local calls.

```ts
const child = yield* ctx.with({ version: "v2" }).rpc("charge", orderId);
```

Omitting `version` uses the typed definition's version when present.
Legacy calls omit the version tag.

### `*ctx.step(fn, ...args): Generator<RunEffect, T, unknown>`

Sequential local child step. Blocks until settled. Use with `yield*`.

### `*ctx.step(definition, input): Generator<RunEffect, Output, unknown>`

Sequential local child step for a typed definition. The child name, input, and
result type come from the definition.

### `*ctx.beginStep(fn, ...args): Generator<BeginRunEffect, Future<T>, unknown>`

When the child starts in this attempt, `beginStep` returns a `Future<T>`.
If the child fails, `yield* ctx.awaitFuture(future)` throws its error.

If replay finds an already rejected child, the runtime throws the stored
error into the generator while it is suspended at `yield* ctx.beginStep(...)`.
That call never returns a future to join. Put both calls in the same `try`
block to handle failures on either attempt.

### `*ctx.beginRpc(fn, ...args): Generator<BeginRpcEffect, Future<T>, unknown>`

Dispatches a remote child and returns its future. Accepts a name, function
or typed definition with its input. A definition preserves the output type.
On replay, a stored rejection throws at `yield* ctx.beginRpc(...)`, even
when the parent never joins the future.

### `*ctx.awaitFuture(future: Future<T>): Generator<AwaitFutureEffect, T, unknown>`

Joins a local or remote future created in the current generator attempt.
If a local child fails during this attempt, the join throws its error.
A pending durable child suspends the task for replay.
See [remote fan-out](workflows.md#dispatch-remote-children-before-joining).

### `*ctx.rpc(fn, ...args): Generator<RpcEffect, T, unknown>`

Remote dispatch. Suspends until the remote worker settles the child promise.
Use with `yield*`.

### `*ctx.rpc(definition, input): Generator<RpcEffect, Output, unknown>`

Remote dispatch for a typed definition. The child name, input, and result type
come from the definition.

### `*ctx.sleep(ms: number): Generator<SleepEffect, void, unknown>`

Durable sleep. Suspends until a timer promise expires. Use with `yield*`.

### `*ctx.external<T>(id: string, opts?: ExternalWaitOptions): Generator<SleepEffect, T, unknown>`

Awaits a one-time external value by ID, creating its promise if needed. The
ID is application-supplied and the call does not consume a sequence number.
Returns the recorded settlement on every replay. A rejected or timed-out wait
throws into the generator. Settle it through `client.waits` or
`WaitNamespace`. Use with `yield*`.

### `*ctx.signalBind(inbox: string, generation: number): Generator<SignalBindEffect, SignalBindResult, unknown>`

Activates or confirms a durable signal inbox generation and binds the running
task. Use with `yield*`.

### `*ctx.signalReceive<T>(inbox: string, signal: string, opts?: SignalReceiveContextOptions): Generator<SignalReceiveEffect, SignalReceiveResult<T>, unknown>`

Receives from a durable signal inbox. The `(generation, signal, cursor)`
assignment is replay-stable. Pass `wait: true` to suspend the task until a
send arrives. Use with `yield*`.

### `*ctx.race<T>(branches: readonly RaceBranch<T>[]): Generator<RaceEffect, RaceResult<T>, unknown>`

Waits for the first branch to settle in the engine and returns a
`RaceResult<T>`: `{ index, promiseId, value }`. A rejected winner throws its
stored outcome into the generator. Branch calls may be `ctx.rpc()`,
`ctx.step()`, `ctx.sleep()`, or `ctx.external()`. Every branch must have a
finite timeout. The race requires the engine capability
`promise.settlement_sequence.v1` and fails with `EngineIncompatibleError`
before creating anything when it is absent. Use with `yield*`.

### `*ctx.waitFor<T>(id: string, opts: TimedWaitOptions): Generator<RaceEffect, TimedWaitResult<T>, unknown>`

Races an external wait ID against a workflow-owned timer child. Also accepts a
branch generator instead of an ID. `TimedWaitOptions` requires exactly one of
`timeoutAt` (epoch ms) or `timeoutMs` (relative). Resolves to
`{ kind: "resolved", value }` or `{ kind: "timedOut" }`; a rejected awaited
branch throws. The timer wins at exactly the deadline. Use with `yield*`.

### `*ctx.version(changeId: string, latest: number): Generator<VersionEffect, number, unknown>`

Returns the version of a code change this run should follow, persisting the
decision at `<corrId>.version.<changeId>`. `latest` must be a positive integer
(`RangeError` otherwise); `0` means the code before the change. Never consumes a
sequence number. See [Versioning code changes](workflows.md#versioning-code-changes).

### `*ctx.now(): Generator<RecordedEffect, number, unknown>`

Wall-clock time as integer milliseconds since the Unix epoch. The value is
journaled as an inline child promise at `<corrId>.<seq>` tagged
`workflow:fn = durable-nats:now`, created and resolved by the calling worker
without a task. Replays return the stored value. Claims a sequence number like
any other call.

### `*ctx.random(): Generator<RecordedEffect, number, unknown>`

A float in `[0, 1)`, journaled the same way under `durable-nats:random`.

### `*ctx.uuid(): Generator<RecordedEffect, string, unknown>`

A canonical lowercase RFC 4122 version 4 UUID string, journaled the same way
under `durable-nats:uuid`. The first execution generates the UUID. Replay
returns the stored value and does not generate a replacement.

The `durable-nats:` prefix is reserved: `registry.register`,
`worker.register` and `client.register` throw when a name starts with it. The
constants `RESERVED_PREFIX`, `NOW_NAME`, `RANDOM_NAME` and `UUID_NAME` are
exported. See [Deterministic workflows](determinism.md) for safe usage and the
lint's limits.

### `*ctx.detached(fn, ...args): Generator<DetachedEffect, void, unknown>`

Fire-and-forget. Creates a root-level task; parent does not await it. Use with
`yield*`.

> Note: `ctx.run()` and `ctx.beginRun()` are deprecated aliases for `ctx.step()`
> and `ctx.beginStep()` respectively. They continue to work but will be removed
> in a future version.

---

## `ContextInfo`

Constructor argument for `Context`. Rarely used directly outside the engine.

```ts
interface ContextInfo {
  corrId: string;
  attempt: number;
  network: Network;
  codec: Codec;
  pid: string;
  ttl: number;
  group: string;
  registry: FunctionRegistry;
  parentTimeout?: number;
}
```

---

## `GeneratorFn<T>`

Type alias for generator functions accepted by the runtime.

```ts
type GeneratorFn<T = unknown> = (ctx: Context, ...args: unknown[]) => Generator<Effect, T, unknown>;
```

## `AnyFn`

```ts
type AnyFn = (ctx: Context, ...args: unknown[]) => unknown;
```

---

## `FunctionRegistry`

Internal registry of named handlers. Exported for advanced use (e.g.,
constructing `Worker.createLocal`).

### `registry.register(name, fn, opts?)`

Register a string-named handler. Re-registering a string name keeps the
existing overwrite behavior.

### `registry.registerDefinition(definition, fn, opts?)`

Register a typed definition. Repeating the same definition object is
idempotent. Different definitions with one name, or mixed string and typed
registrations with one name, throw.

### `registry.get(name, version?): RegisteredFn | undefined`

Returns the legacy registration when `version` is omitted, and the exact
versioned registration otherwise, covered by
`registers the same function name for legacy and for several versions`.

### `registry.has(name, version?): boolean`

### `registry.entries(): IterableIterator<[string, RegisteredFn]>`

---

## `RegisteredFn`

```ts
interface RegisteredFn {
  name: string;
  fn: (...args: unknown[]) => unknown;
  retry: RetryPolicy;
  idempotent: boolean;
  definition?: WorkflowDefinition;
  validate?: WorkflowInputValidator<unknown>;
}
```

## `WorkflowDefinition`

```ts
interface WorkflowDefinition<Input = unknown, Output = unknown, Name extends string = string> {
  readonly name: Name;
  readonly handler?: (ctx: Context, input: Input) => unknown;
  readonly validate?: WorkflowInputValidator<Input>;
}

type WorkflowInputValidator<Input> =
  | ((input: unknown) => boolean | void)
  | { parse(input: unknown): Input };

type WorkflowHandler<Input, Output> = (
  ctx: Context,
  input: Input,
) => Output | Promise<Output> | Generator<Effect, Output, unknown>;
```

`WorkflowInputOf<typeof definition>` and
`WorkflowOutputOf<typeof definition>` expose the inferred contract types.

## `RegisterOptions`

```ts
interface RegisterOptions {
  retry?: RetryPolicy;
  /** Defaults to true. `false` reports an interrupted run as InterruptedError instead of rerunning. */
  idempotent?: boolean;
}
```

---

## Retry policies

### `class Exponential implements RetryPolicy`

Exponential back-off. Default policy when none is specified.

```ts
new Exponential({
  maxAttempts?: number,   // default: unlimited
  baseDelayMs?: number,   // default: 1000
  maxDelayMs?: number,    // default: 30000
  multiplier?: number,    // default: 2
  jitter?: boolean,       // default: false
})
```

### `class Constant implements RetryPolicy`

Fixed delay between retries.

```ts
new Constant({
  maxAttempts?: number,  // default: unlimited
  delayMs?: number,      // default: 1000
})
```

### `class Never implements RetryPolicy`

Single attempt, no retries.

```ts
new Never()
```

### `defaultRetryPolicy: RetryPolicy`

`Exponential({ maxAttempts: 3 })`. Used when no `retry` option is supplied to
`register()`.

### `interface RetryPolicy`

```ts
interface RetryPolicy {
  nextDelayMs(attempt: number): number | null;
  readonly policyId?: string;
}
```

`attempt` is the application failure count. The plain and local-child paths
also evaluate the policy with `0` before the first execution. After the first
charged application failure it is `1`. Return `0` for no delay, a positive
number for a delay in ms, or `null` when retries are exhausted. See
[Retry, recovery, and replacement](retries.md) for how `maxAttempts` maps to
executions.

`policyId` is the stable identity used for run-wide accounting. Built-in
policies derive it from their configuration. A custom policy must set it
explicitly; registration and worker construction throw
`RetryPolicyConfigurationError` when it does not. See
[Retry policy identity](retries.md#retry-policy-identity).
`retryPolicyId(policy)` returns the same identity and throws the same error
for a custom policy without one.

---

## Codec types

### `interface Codec`

```ts
interface Codec {
  encode(value: unknown): Value;
  decode(v: Value): unknown;
}
```

### `class JsonBase64Codec implements Codec`

Default codec. Encodes values as JSON then base64url-nopad in `value.data`.
Matches the encoding used by the Go and Rust SDKs.

```ts
const codec = new JsonBase64Codec();
const codec = new JsonBase64Codec({ encryptor: myEncryptor });
```

With an `Encryptor`, use the async methods `encodeAsync` / `decodeAsync`.
the synchronous `encode` / `decode` throw if an encryptor is configured.

### `const defaultCodec: Codec`

A singleton `JsonBase64Codec` with no encryptor. Used by default.

### `interface Encryptor`

Plugin for transparent encryption of encoded payloads.

```ts
interface Encryptor {
  encrypt(data: string): Promise<string>;
  decrypt(data: string): Promise<string>;
}
```

---

## Network types

### `interface Network`

Low-level transport abstraction.

```ts
interface Network {
  send<D, R>(
    env: RequestEnvelope<D>,
    options?: NetworkRequestOptions,
  ): Promise<ResponseEnvelope<R>>;
  sendViaNats?<D, R>(
    env: RequestEnvelope<D>,
    options?: NetworkRequestOptions,
  ): Promise<ResponseEnvelope<R>>;
  subscribe(subject: string, cb: (raw: Uint8Array) => void): Promise<() => void>;
  publish(subject: string, data: Uint8Array): Promise<void>;
  now?(): number;
  onStatus?(listener: (status: NetworkStatus) => void): () => void;
  close(): Promise<void>;
}
```

`sendViaNats` is optional. It is present on transports that have both an HTTP
path and a NATS path so discovery can choose the NATS request path.
`now` is optional. `LocalNetwork` exposes its controllable clock so durable
deadlines use the same time source that settles them. Transports without a
clock omit it and callers use `Date.now()`.
`onStatus` is optional. `NatsNetwork` and `ConnectNetwork` implement it.
Transports without a connection lifecycle omit it.

### `class NatsNetwork implements Network`

NATS transport. Created internally by `Client.connect()` and
`Worker.connect()`.

### `class LocalNetwork implements Network`

In-process transport. Stores promises, tasks, and schedules in JavaScript Maps.
It exposes `capabilities`, accepts a `LocalClock` for durable timers, and
rejects unsupported operations with `LocalUnsupportedOperationError`. See
[local and live parity](local-parity.md).

```ts
interface LocalNetworkOptions {
  now?: () => number;
  clock?: LocalClock;          // overrides now; disables wall-clock wakeups
  payloadLimitBytes?: number;  // default 1_048_320; Infinity disables
}

class LocalClock {
  constructor(startMs?: number);
  now(): number;
  advanceBy(milliseconds: number): Promise<void>;
  advanceTo(epochMs: number): Promise<void>;
}

interface LocalNetworkCapabilities {
  objectState: boolean;
  objectTurns: boolean;
  objectTurnFifo: boolean;
  objectInvocations: boolean;
  durableTimers: boolean;
  taskHeartbeat: boolean;
  compensation: boolean;
  scheduleExecution: boolean;
  engineDiscovery: boolean;
  payloadLimit: boolean;
}
```

### `interface NetworkOptions`

```ts
interface NetworkOptions {
  url: string; // NATS server URL
}
```

### `interface NetworkRequestOptions`

```ts
interface NetworkRequestOptions {
  signal?: AbortSignal;
}
```

### `function publishSubject(origin: string): string`

Computes the NATS publish subject for a given origin:
`workflow.requests.<base64url-nopad(origin)>` for origins up to 1,024 UTF-8
bytes, or `workflow.requests.h1=<base64url-nopad(SHA256(origin))>` for longer
origins. The request envelope retains the full origin.

### `function workerSubject(group: string): string`

Returns `workers.<group>` for ordinary groups. Groups longer than 1,024 UTF-8
bytes or starting with `w1=` use `workers.w1=<base64url-nopad(SHA256(group))>`.
Use this helper when constructing a raw worker target or subscription.

### `function newCorrId(): string`

Generates a random 32-hex-character correlation ID.

---

## Replay safety

### `class NondeterminismError extends Error`

Thrown when a replayed call does not match the child stored under the same ID.
The worker releases the task on it and never settles the promise.

```ts
class NondeterminismError extends Error {
  readonly childId: string;
  readonly expected: CallIdentity; // from the stored child
  readonly found: CallIdentity;    // from the current call, or { kind: "returned" }
  readonly mismatch: Mismatch;
}

type Mismatch =
  | { kind: "identity" }                                 // different function or timer
  | { kind: "args"; expected: string; found: string }    // SHA-256 hex digests of canonical JSON arguments
  | { kind: "unconsumed" };                              // returned with stored children left
```

### `class RetryPolicyMismatchError extends Error`

The engine retained a run-wide retry budget under a different policy id. The
worker rejects the run terminally instead of executing under an incompatible
budget. `expectedPolicyId` is the retained id when the reply carried it;
`providedPolicyId` is the id derived from the registered policy. The rejection
value carries `workflow:error: retry_policy_mismatch`.

```ts
class RetryPolicyMismatchError extends Error {
  readonly taskId: string;
  readonly version: number;
  readonly expectedPolicyId: string | undefined;
  readonly providedPolicyId: string | undefined;
}
```

### `class RetryPolicyConfigurationError extends TypeError`

A custom retry policy has no explicit stable identity. The SDK raises it at
registration or worker construction, before a run can record the id.
`policyId` is the rejected id when the configured value was empty or invalid,
and `undefined` when the custom policy omitted it.

```ts
class RetryPolicyConfigurationError extends TypeError {
  readonly policyId: string | undefined;
}
```

### `class TransientError extends Error`

Base class for server problems while reading or writing journal state. Not a
failure of the function: the worker releases the task without fulfilling it or
consuming retries.

```ts
class TransientError extends Error {
  readonly subject: string; // promise ID involved
  readonly cause: unknown;
}
class JournalLoadError extends TransientError {}   // a journal probe failed with anything but 404
class InflightMarkerError extends TransientError {} // an in-flight marker probe or write failed
class VersionMarkerError extends TransientError {   // a ctx.version marker read or write failed
  readonly markerId: string;
}
class InfrastructureError extends TransientError {}  // a call or task.suspend failed with a server, network or timeout error
class NetworkError extends Error {}                  // thrown by a Network when no answer arrived: connection failure, timeout, closed subscription
class PayloadTooLargeError extends Error {           // transport body or engine state budget exceeded
  readonly code: "payload_too_large";
  readonly retryable: false;
  readonly operation: string;
  readonly size: number | undefined;
  readonly limit: number;
  readonly kind: "transport" | "state";
}
const PAYLOAD_TOO_LARGE_CODE = "payload_too_large";
class ResultWaitTimeoutError extends Error {         // Handle.result() reached its end-to-end deadline
  readonly promiseId: string;
  readonly timeoutMs: number;
  readonly firstError: unknown;
}
```

Only a `NetworkError` or a response with status 0 or 5xx counts as an
infrastructure failure. `PayloadTooLargeError` is never an infrastructure
failure. Any other error, such as a `TypeError` in the engine, propagates as a
normal failure. A `task.suspend` answered with 404 or 409 means the task is
gone or another worker owns it, so the worker stops without releasing; other
rejections propagate. See [Payload limits](payload-limits.md).

### `type CallIdentity`

```ts
type CallIdentity =
  | { kind: "function"; name: string }
  | { kind: "timer" }
  | { kind: "returned" }
  | { kind: "unknown" };
```

### `class InterruptedError extends Error`

Raised when a run registered with `idempotent: false` started and left no
recorded outcome. Both a child call and `Handle.result()` recognize a rejected
promise with the `workflow:error` value header set to `interrupted`. `childId`
holds the ID of the interrupted promise, including a root promise.

```ts
class InterruptedError extends Error {
  readonly childId: string;
}
```

### `identityOf(tags: Tags | undefined): CallIdentity`

### `describeIdentity(identity: CallIdentity): string`

### `replayPending(opts: ReplayPendingOptions): Promise<ReplayPendingSummary>`

Replays every pending root run of a function and reports a deploy verdict. Reads
only. See [Check pending runs before deploying](debugging.md#check-pending-runs-before-deploying).

```ts
interface ReplayPendingOptions {
  network: Network;
  registry: FunctionRegistry;
  fnName: string;
  codec?: Codec;
  pageSize?: number; // promises per search page
  limit?: number;    // maximum runs to replay
}

interface ReplayPendingSummary {
  fnName: string;
  runs: ReplayReport[];
  counts: Record<ReplayOutcome["type"], number>;
  safeToDeploy: boolean; // no diverged and no new-effect run
  truncated: boolean;    // limit stopped the scan early
}
```

### `replay(opts: ReplayOptions): Promise<ReplayReport>`

Re-runs a stored execution with the registered code and writes nothing. See
[Debugging with replay](debugging.md).

```ts
interface ReplayOptions {
  network: Network;
  registry: FunctionRegistry;
  rootId: string;
  codec?: Codec;
  trace?: TraceCollector;
}

interface ReplayReport {
  rootId: string;
  fnName: string;
  calls: ReplayCall[];
  outcome: ReplayOutcome;
  providerCalls: number; // requests attempted through the read-only network
}

type ReplayOutcome =
  | { type: "completed"; value: unknown; matchesStored: boolean | undefined }
  | { type: "failed"; error: unknown; matchesStored: boolean | undefined }
  | { type: "diverged"; error: NondeterminismError }
  | { type: "new-effect"; childId: string }
  | { type: "frontier"; childId: string };

interface ReplayCall {
  seq: number | null; // null for external waits and effects built outside Context
  childId: string;
  kind: "step" | "rpc" | "detached" | "sleep" | "external" | "race" | "version" | "now" | "random" | "uuid" | "signal-bind" | "signal-receive";
  fnName: string | undefined; // the change ID for a version call, the reserved name for a recorded value
  stored: StoredOutcome;
}

type StoredOutcome =
  | { state: "absent" }
  | { state: "pending" }
  | { state: "resolved"; value: unknown }
  | { state: "rejected"; error: unknown };
```

---

## Trace types

> Note: `TraceCollector` and `NoOpTraceCollector` are defined in `src/trace.ts`
> but are **not** re-exported from the package index. They are accepted as
> option types by `Client.connect()` and `Client.local()`. Derive the type as
> `NonNullable<LocalOptions["trace"]>` using the public `LocalOptions` export.

### `interface TraceCollector`

```ts
interface TraceCollector {
  spawn(id: string, fn: string, args: unknown[]): void;
  run(id: string): void;
  rpc(id: string): void;
  suspend(id: string, awaitedIds: string[]): void;
  resume(id: string): void;
  return(id: string, value: unknown): void;
  reject(id: string, err: unknown): void;
}
```

### `class NoOpTraceCollector implements TraceCollector`

Default collector. Discards all events.

---

## Wire types (advanced)

Exported for advanced use cases such as building interoperability tools or
custom network layers. Under normal usage you do not need these directly.

### `Value`

```ts
interface Value {
  headers?: Record<string, string>;
  data?: string;
}
```

Opaque encoded payload carried in promise param/value slots.

### `Tags`

```ts
type Tags = Record<string, string>;
```

### `DurablePromise`

```ts
interface DurablePromise {
  id: string;
  state: "pending" | "resolved" | "rejected" | "rejected_canceled" | "rejected_timedout";
  param: Value;
  value: Value;
  tags: Tags;
  timeoutAt: number;
  createdAt: number;
  settledAt?: number;
  readonly settlementSeq?: number;
}
```

`settlementSeq` is absent while the promise is pending and on a record that
was settled before the engine assigned settlement sequences. Once present, it
orders settlements within one origin. Numbers from different origins are not
comparable.

### `Task`

```ts
interface Task {
  id: string;
  state: string;
  version: number;
  resumes: string[];
  ttl?: number;
  pid?: string;
  readonly attempt?: number;
  readonly attemptCount?: number;
  readonly policyId?: string;
  readonly failureClass?: RetryFailureClass;
  readonly nextRetryAt?: number;
}
```

`attempt` is absent until the first acquisition. The first acquisition sets it
to 1. A release or lease expiry ends that attempt without changing the number,
and the next acquisition increments it. Suspend/resume and halt/continue keep
the same attempt. The field is intended for telemetry, not workflow branching.

`attemptCount`, `policyId`, `failureClass`, and `nextRetryAt` are the run-wide
retry envelope. They are absent until a worker commits a retry decision. Only
`task.release` with a `retry` decision changes them; acquisition, lease loss,
suspension, and transport redelivery leave them unchanged.

```ts
type RetryFailureClass =
  | "business"
  | "infrastructure"
  | "lease_loss"
  | "cancellation"
  | "timeout"
  | "unknown_provider_outcome";
```

### `isPending(p: DurablePromise): boolean`

Returns `true` when `p.state === "pending"`.

### `isSettled(p: DurablePromise): boolean`

Returns `true` when `p.state !== "pending"`.

### `Schedule`

```ts
interface Schedule {
  id: string;
  cron: string;
  promiseId: string;
  promiseTimeout: number;
  promiseParam: Value;
  promiseTags: Tags;
  createdAt: number;
  nextRunAt: number;
  lastRunAt?: number;
}
```

### `VERSION`

```ts
const VERSION: string; // wire protocol version, e.g. "2026-04-01"
```

### `RequestEnvelope<D>`

```ts
interface RequestEnvelope<D = unknown> {
  kind: string;
  head: RequestHead;
  data: D;
}
```

### `ResponseEnvelope<D>`

```ts
interface ResponseEnvelope<D = unknown> {
  kind: string;
  head: ResponseHead;
  data: D;
}
```

### `RequestHead`

```ts
interface RequestHead {
  corrId: string;
  version: string;
  "workflow:origin"?: string;
  "workflow:debug_time"?: number;
}
```

### Coroutine effect types

Exported for custom engine extensions. See `src/coroutine.ts`.

- `Effect`: discriminated union of all effects
- `RunEffect`: `ctx.step()` effect (kind `"run"`)
- `RpcEffect`: `ctx.rpc()` effect
- `BeginRpcEffect`: `ctx.beginRpc()` effect
- `AwaitFutureEffect`: `ctx.awaitFuture()` effect
- `SleepEffect`: `ctx.sleep()` effect
- `DetachedEffect`: `ctx.detached()` effect
- `VersionEffect`: `ctx.version()` effect
- `RecordedEffect`: `ctx.now()`, `ctx.random()` and `ctx.uuid()` effect (kind `"now"`, `"random"` or `"uuid"`)
- `RaceEffect`: `ctx.race()` and `ctx.waitFor()` effect
- `RaceResult<T>`: `{ index: number; promiseId: string; value: T }`
- `TimedWaitResult<T>`: `{ kind: "resolved"; value: T } | { kind: "timedOut" }`
- `SETTLEMENT_SEQUENCE_CAPABILITY`: `"promise.settlement_sequence.v1"`
- `CoroutineResult`: `{ type: "done"; value } | { type: "error"; error } | { type: "suspended"; awaiting }`

### `runCoroutine(promiseId, gen, opts): Promise<CoroutineResult>`

Low-level function that drives a generator to completion or suspension.
Used internally by `Client` and `Worker`. Exported for custom engine layers.

### `sendTaskSuspend(taskId, version, awaiting, network): Promise<{ shouldResume: boolean }>`

Send a `task.suspend` message with callback registrations. Returns
`{ shouldResume: true }` if the server responds with status 300 (resume
immediately).

### `PendingHandle`

```ts
class PendingHandle {
  readonly kind: "pending-handle";
  readonly id: string;
}
```

Internal sentinel; rarely used directly.

### `Future<T>`

The package exports `Future`. Obtain a future from `ctx.beginStep()` or
`ctx.beginRpc()` and join with `yield* ctx.awaitFuture(future)`. The
`id` field names the durable child. The native `promise` is local to one
attempt and can remain pending when the generator suspends.

### `isNotFound(error: unknown): boolean`

Returns true for an engine 404 on the error or its response envelope.
Unrecognized replies and transport failures return false.

## Determinism lint (`@durable-nats/sdk/lint`)

A static checker built on the TypeScript compiler API. `typescript` is an
optional peer dependency: the runtime entry point never imports it, so only
users of the lint need it installed.

### `durable-nats-lint [--strict] <file-or-directory>...`

Prints `file:line:column warning <message>; use <replacement>` for each hit and
exits `0`. With `--strict` it exits `1` when anything is reported. Directories
are searched recursively, skipping `node_modules` and `dist`.

### `lintSource(fileName, text): LintFinding[]`

### `lintPaths(paths): LintFinding[]`

### `formatFinding(finding): string`

```ts
interface LintFinding {
  file: string;
  line: number;
  column: number;
  call: string;        // source text of the offending expression
  message: string;
  replacement: string; // what to use inside a workflow body instead
}
```

`OPT_OUT_DIRECTIVE` is the comment text that disables the lint for one
function. See [Determinism and the lint](workflows.md#determinism-and-the-lint).
