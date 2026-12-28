# Worker

A `Worker` subscribes to `workers.<group>`, acquires task leases, runs
registered handlers, and renews each lease with a heartbeat. It uses NATS for
work delivery and for the requests it sends while executing a task. See
[docs/readiness.md](readiness.md) for the readiness and reconnect contract.

## Creating a worker

```ts
import { Worker } from "@durable-nats/sdk";

const worker = await Worker.connect({
  url: "nats://127.0.0.1:4222",
  group: "orders",
  pid: "worker-1",
  ttl: 30_000,
});

worker.register("charge", async (_ctx, orderId: unknown) => {
  return { orderId, charged: true };
});

await worker.start();
```

## Workflow origins

For [independent workflow origins](client.md#keep-independent-workflows-in-separate-origins),
enable routing on every worker that can execute a root or its descendants.

```ts
const worker = await Worker.connect({
  url: "nats://127.0.0.1:4222",
  group: "my-workers",
  origin: "my-client",
  workflowOrigins: true,
  unversionedQueue: true,
  pid: "billing-worker-1",
});
```

The SDK derives a delivery subject from the origin namespace and group.
Use `Worker.workflowSubject("my-client", "my-workers")` when configuring NATS
permissions. Append `.<version>` for a versioned registration. Reserve worker
groups starting with `wg1-` and origins starting with `wf1-` for generated
routes. Subject separation does not replace broker authorization.

The worker uses `data.task.origin` from the execute message for acquisition,
heartbeats, children and settlement. It tracks tasks separately by origin,
so schedules in different origins can use the same promise ID.

If an older engine omits the origin, the worker derives it from the part of
the task ID before the first dot. This fallback works for TypeScript roots
and their dot-delimited descendants. A schedule can generate an unrelated
ID such as `report/1767225600000`. Use an engine that sends the origin
before routing scheduled work through a shared worker.

The base origin handles worker discovery and announcements.
Versioned tasks in scoped origins can rely on the
engine's periodic redispatch when a compatible worker comes online.
Protected codecs are rejected because they bind to a fixed origin.

## Sharing unversioned work

Use `unversionedQueue: true` on all replicas serving the same set of
unversioned functions. The queue name equals the unversioned delivery
subject. NATS selects one subscriber in that queue for each delivery.
A worker with different handlers needs its own group. The default remains
fan-out for compatibility. Versioned queue names stay unchanged.

To test replicas locally, pass the same `LocalNetwork` to each
`Worker.createLocal()` call. The local transport rotates deliveries among
members of each queue. NATS can select queue members in a different order.

## Typed registrations

A typed definition carries the name and contract to registration:

```ts
const charge = defineWorkflow({
  name: "charge",
  validate: (input): input is { orderId: string } => isChargeInput(input),
  handler: async (_ctx, input) => ({ orderId: input.orderId, charged: true }),
});

worker.register(charge);
```

Use `worker.register(definition, handler)` for a metadata-only definition.
Registering the same definition object twice is idempotent. Two different
definitions with one name, or mixing a typed definition and string
registration under one name, throws. Re-registering string names keeps the
existing overwrite behavior.

## Deployment versions

Pass `version` to register the deployment version a handler serves. The token
is opaque and case-sensitive, and must match `[A-Za-z0-9_-]{1,64}`, covered by
`accepts the token alphabet and rejects malformed versions at registration`:

```ts
worker.register("charge", chargeV2, { version: "v2" });
```

A plain name is legacy and writes no `workflow:fn-version` tag. The test
`a plain name is legacy and writes no function version tag` pins that
behavior. Register before `worker.start()`; registering after the worker has
started throws, covered by `rejects registration after the worker starts`.

A worker may register the same function name for several versions and for
legacy in one process, covered by
`registers the same function name for legacy and for several versions`. Each
versioned registration subscribes to
`workers.<group>.<version>` in queue group `<function>.<version>`, verified by
`subscribes a version-only worker to versioned subjects and queue groups`.
A version-only worker does not serve legacy runs, covered by
`a version-only worker never subscribes to the legacy subject`. A versioned
run is never delivered to the legacy worker, covered by
`a versioned run is never delivered to the legacy worker`.

Start a versioned run with the `version` option:

```ts
const handle = await client.workflows.start("order-42", "charge", [42], {
  version: "v2",
});
```

For a child call, derive a versioned context:

```ts
const charged = yield* ctx.with({ version: "v2" }).rpc("charge", orderId);
```

The child tag is covered by `writes the version tag on every child start path
through a derived context`. The version is never inferred from the local
registry, covered by
`a start without a version does not infer one from the local registry`.

A parked task means no compatible claimant has acquired the dispatch. The
task stays pending with an unchanged lease version and reports
`parked.reason: "version_unavailable"`, the required function, version, and
subject. It resumes when a worker announces that function and version, or on
the engine's 30 second backstop. The test
`a parked task means no compatible claimant has acquired the dispatch and
announce wakes it` covers the wake path.

The worker validates typed input after decoding the stored argument array and
before invoking user code. A validator can return `false` or throw to reject.
A `{ parse(input) }` schema can return a normalized value. Rejected input
settles with `workflow:error: invalid_input` and does not consume the retry
policy. String-based callers must pass exactly one argument when the target
definition has a validator.

`Worker.connect()` accepts these fields:

| Field | Type | Required | Description |
|---|---|---|---|
| `url` | `string` | yes | NATS server URL |
| `group` | `string` | yes | Work group; subscribes to `workers.<group>` |
| `pid` | `string` | yes | Process ID used when acquiring task leases |
| `ttl` | `number` | no | Lease TTL in milliseconds; defaults to 30_000 |
| `codec` | `Codec` | no | Payload codec; defaults to `JsonBase64Codec` |
| `origin` | `string` | no | Request origin; defaults to `group` |
| `maxConcurrency` | `number` | no | Active handler limit in this process |
| `requiredCapabilities` | `Iterable<string>` | no | Capabilities required before subscribing |
| `optionalCapabilities` | `Iterable<string>` | no | Capabilities reported as missing without blocking |
| `discoveryTimeoutMs` | `number` | no | Total discovery budget for each `start()` |
| `discoveryRetry` | `RetryPolicy \| false` | no | Transient retry policy; defaults to three bounded attempts |

## Engine capability admission

Discovery is opt-in. A worker with no capability sets subscribes directly and
performs no discovery request.

```ts
const worker = await Worker.connect({
  url: "nats://127.0.0.1:4222",
  group: "orders",
  pid: "worker-1",
  requiredCapabilities: ["engine.info.v1"],
  optionalCapabilities: ["engine.recovery.v1"],
});

await worker.start();
```

When either set is non-empty, `start()` performs discovery over NATS before it
subscribes. No registered handler can run before the check succeeds. The
response observed during admission is available as `worker.engineInfo`, or
`undefined` when no check ran or an optional-only check could not complete.

The response describes only the engine process that answered. During a
rolling upgrade, another process can report a different contract. Verify each
serving instance when a capability is required across a deployment.

### Admission outcomes

- A required capability absent from a successful response rejects `start()`
  with `EngineIncompatibleError`. `missingCapabilities` names the absent
  required capabilities and `engineInfo` contains the response.
- An engine that predates discovery rejects `start()` with the same error
  type. NATS reports status 400 and Connect reports 501 for this case.
- A missing optional capability logs a warning and does not block the worker.
- Timeouts, HTTP 408, HTTP 429, server 5xx responses, and connection failures
  are retried with bounded backoff. The default policy makes three total
  attempts, with 100 ms and 200 ms delays.
- Authentication and authorization failures keep their transport error. They
  are not converted into `EngineIncompatibleError` and are not retried.

Use `worker.start({ timeoutMs, signal })` to bound one admission attempt or
cancel it with an `AbortSignal`. An aborted admission rejects before the
worker subscribes. A supervisor can call `start()` again after a transient
failure or a caller abort.

## Shutdown

`await worker.stop()` stops intake, waits for active handlers, and closes a
connection opened by `Worker.connect()`. A network passed to
`Worker.createLocal()` is application-owned and stays open. Stopping applies
three admission gates:

- Subscription: `stop()` marks the worker as stopping and unsubscribes. A
  delivery callback that arrives after that point is ignored, including a
  callback buffered by the old subscription or one retained from an earlier
  `start()` on the same worker object.
- Concurrency slot: a delivery that already passed the subscription gate but
  is still waiting for a `maxConcurrency` slot is removed from the queue. Its
  handler never starts and it never acquires a lease, so another worker can
  claim the task.
- Lease: a delivery that acquired a concurrency slot before stopping is
  admitted work. It may finish acquiring its lease, run its handler, and
  settle the task. `stop()` waits for that settlement before reporting
  success. Heartbeat requests already in flight are also awaited, and no new
  heartbeat is sent after a successful stop.

Work that was never admitted is left for the broker and another worker. The
worker does not invoke its handler, acquire its lease, or hold it locally.

Pass `{ timeoutMs }` for a bounded drain:

```ts
const result = await worker.stop({ timeoutMs: 10_000 });
if (result.outcome === "deadline") {
  // Active effects may not have reached a confirmed settlement.
  process.stderr.write(`active deliveries: ${result.activeDeliveries}\n`);
}
```

A deadline result has `unknownOutcome: true`. Reconcile the task identities
before assuming that their effects did or did not happen. `activeDeliveries`
counts handlers that were still admitted when the deadline expired. Those
handlers are not rolled back, and their eventual effects are not confirmed by
the deadline result.

## Losing ownership

An engine started with `--task-execution-limit` can end an acquisition before
its lease expires. The task returns to pending and a replacement worker can
acquire it at a new version. The old worker is not notified directly:

- A heartbeat at or past the limit still receives `200` with an empty body.
  That reply does not prove the lease was renewed.
- A `task.fulfill`, `task.release`, or `task.suspend` from the old owner
  receives `409 conflict`. The worker stops the heartbeat for that task
  version, does not retry the settlement, does not run the handler again in
  that attempt, and does not report a success or an application failure. It
  logs one warning with the task ID and leaves the task to its new owner.
- A `task.acquire` that loses a race receives `409` and does not run the
  handler.

A 409 on a child `promise.settle` is different: it means another attempt
already settled that child, so the step keeps its idempotent replay behavior.
An unrecognized reply is never treated as either kind of 409.

The handler may already have run on both workers. The replacement's
settlement is the workflow result, and the old worker's late settlement
cannot change it. A step author must assume that side effects from the fenced
attempt may have happened, so external effects need an idempotency key or a
reconciliation path.
