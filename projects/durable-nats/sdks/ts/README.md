# @durable-nats/sdk

TypeScript SDK for the [durable-nats](../../README.md) server: durable promise
execution, generator-coroutine workflows, retry, heartbeat, and schedules over
NATS.

## 30-second hello world

```ts
import { Client } from "@durable-nats/sdk";

// No Docker, no NATS: runs entirely in-process.
const client = Client.local({ group: "hello" });

client.register("greet", async (_ctx, name: unknown) => {
  return `hello, ${name as string}`;
});

// id uniquely identifies this execution; calling workflows.start() again with
// the same id is idempotent.
const handle = await client.workflows.start("greet-world", "greet", ["world"]);
const result = await handle.result();

process.stdout.write(`${JSON.stringify(result)}\n`); // "hello, world"
await client.close();
```

Switch to a real server by replacing `Client.local()` with:

```ts
const client = await Client.connect({
  natsUrl: "nats://127.0.0.1:4222",
  httpUrl: "http://127.0.0.1:8080",
  group: "my-workers",
});
```

Requests travel over HTTP (Connect-RPC gateway); work delivery stays on NATS.

See [docs/getting-started.md](docs/getting-started.md) for the full setup.

## Try a support agent

[Recover a refund after losing the reply](docs/support-recovery.md). Start with
`pnpm run demo:support:local` after installing dependencies. Then run the same
handler on JetStream and watch a second worker pick up the conversation.

Try the other live examples with Docker and a local engine.

- [Build a project across sandbox failures and inspect the live task graph](docs/software-factory.md)
- [Steer Pi, approve a refund offline and recover its receipt](examples/pi/refund.md)
- [Approve a refund while every worker is offline](docs/offline-approval.md)
- [Resume a Pi conversation after a tool call](examples/pi/README.md)
- [Kill a streaming Pi worker and handle an interrupted command](examples/pi/session.md)
- [Move an OpenCode conversation to a fresh workspace](examples/opencode/README.md)
- [Inspect recorded or live actor timelines](../../docs/inspect-a-run.md#browse-an-actor-timeline)
- [Coordinate workers in isolated sandboxes](docs/sandbox-workers.md)

## Feature checklist

- [Durable actors](../../docs/durable-actors.md) retain calls and results
  when the caller exits. A registered worker can [recover a checkpoint](docs/samples/durable-actor.ts)
  with the same invocation ID and FIFO position.
- [Durable objects](../../docs/durable-objects.md) store application-owned
  state per key across workflow runs. Bind a typed definition with
  `client.object(account, "alice")`, then use `call` for optimistic updates,
  [`callExclusive`](docs/samples/exclusive-turn.ts) for per-key FIFO turns and
  `view` for reads.
- **Generator coroutines + replay**: write workflows as `function*` generators;
  the engine replays settled children on resume without re-executing side effects
  ([docs/workflows.md](docs/workflows.md)).
- **Typed workflow definitions**: define a name, input, and output once, then
  reuse the definition for worker registration, client starts, and typed child
  calls with optional runtime input validation
  ([docs/workflows.md#typed-workflow-definitions](docs/workflows.md#typed-workflow-definitions)).
- **One-time external waits**: `yield* ctx.external(id)` suspends on an
  ID-addressed approval, and `client.waits.resolve(id, value)` settles it even
  before the workflow starts
  ([docs/client.md](docs/client.md#waitnamespace-one-time-external-waits)).
- **Durable signal inbox**: `client.signals.send/receive/bind/receipt/close`
  keeps named, repeated messages across worker replacements and generation
  rollover, with idempotent sends, replay-stable receives, and bounded
  capacities. Workflow code uses `yield* ctx.signalBind(...)` and
  `yield* ctx.signalReceive(...)`
  ([docs/signals.md](docs/signals.md)).
- **Durable run cancellation**: `client.cancellations.cancel/get/reconcile`
  records one cancel intent, reads the retained outcome, and reconciles
  external effects. Workers observe cancellation through heartbeats, expose
  `ctx.cancelled` and `ctx.signal`, run a bounded cleanup hook, and
  acknowledge once per lease
  ([docs/cancellation.md](docs/cancellation.md)).
- **Durable run compensation**: `ctx.compensate(...)` declares a stable plan,
  runs each action as a recorded child, reports completed, failed, or unknown
  outcomes, and surfaces interventions and operator resolution. Requires
  `run.compensation.v1`
  ([docs/compensation.md](docs/compensation.md)).
- **Retry**: `Exponential`, `Constant`, and `Never` retry policies per
  registered function, with run-wide application attempt accounting when the
  engine advertises `task.retry_accounting.v1`, and a labeled worker-local
  fallback otherwise ([docs/retries.md](docs/retries.md)).
- **Heartbeat**: the `Worker` class sends `task.heartbeat` on a `ttl/2`
  interval while a task is in-flight, preventing the server from reclaiming the
  lease.
- **Bounded admission**: configure `maxConcurrency` to cap active handlers in
  one worker process while retaining queued deliveries for later execution.
- **Engine capability admission**: opt in to `requiredCapabilities` so a
  worker verifies the responding engine before subscribing, with typed
  incompatibility and transient-unavailability errors
  ([docs/worker.md](docs/worker.md#engine-capability-admission)).
- **Schedules**: `client.schedules.create({ id, cron, promiseTimeout })`
  fires durable promises on a cron expression
  ([docs/client.md#schedulenamespace](docs/client.md#schedulenamespace)).
- **Encryption hook**: `JsonBase64Codec` accepts an optional `Encryptor` plugin
  for transparent encrypt/decrypt of promise payloads
  ([docs/api.md#codec-types](docs/api.md#codec-types)).
- **Protected payloads**: `payloadProtection` encrypts params, results,
  actor inputs, checkpoints, messages, failures, and signal payloads with AES-256-GCM, keyed argument
  fingerprints, read-only key rotation, typed protection errors, and redacted
  replay/inspection output ([docs/payload-protection.md](docs/payload-protection.md)).
- **Push-based result via `register_listener`**: `Handle.result()` tries NATS
  inbox subscription before falling back to polling, giving lower latency on
  real backends ([docs/client.md#handlet](docs/client.md#handlet)).
- **LocalNetwork**: fully in-process backend, no NATS server required; ideal
  for unit tests ([docs/testing.md](docs/testing.md)).
- **`ctx.beginStep` parallel fan-out**: start multiple local children
  concurrently; the engine flushes them with `Promise.all` when the generator
  returns ([docs/workflows.md#fan-out-with-ctxbeginstep](docs/workflows.md#fan-out-with-ctxbeginstep)).
- **TraceCollector**: pluggable observability interface; implement
  `spawn / run / rpc / suspend / resume / return / reject` to emit spans or
  metrics ([docs/observability.md](docs/observability.md)).
- **Worker operational events**: bounded, identifier-free worker events for
  admission, replay, wait latency, and ownership changes, with isolated
  observers ([docs/operational-events.md](docs/operational-events.md)).

- **Recorded `ctx.now()`, `ctx.random()` and `ctx.uuid()`, plus a determinism lint**:
  wall clock, random and UUID values that stay stable across replays, and a
  `durable-nats-lint` command that warns about direct nondeterministic calls in
  workflow bodies ([docs/determinism.md](docs/determinism.md)).

- **Strict replay checks**: a call replayed with different arguments, or a
  function that returns while stored children are left unconsumed, raises
  `NondeterminismError` and releases the task; the replay debugger reports both
  ([docs/workflows.md#divergence](docs/workflows.md#divergence)).

## Docs

| Document | Contents |
|---|---|
| [docs/getting-started.md](docs/getting-started.md) | Install, server setup, first example |
| [docs/client.md](docs/client.md) | `Client`, `Handle`, promises, schedules |
| [Durable objects](../../docs/durable-objects.md) | Keyed state, typed handlers, views and command receipts |
| [docs/signals.md](docs/signals.md) | Signal inbox: send, receive, bind, receipts, close, workflow context |
| [docs/cancellation.md](docs/cancellation.md) | Cancel a run, read winner/stage/effect, reconcile effects, handler cleanup |
| [docs/compensation.md](docs/compensation.md) | Declare compensation, run recorded undo actions, resolve interventions |
| [docs/worker.md](docs/worker.md) | Worker lifecycle and engine capability admission |
| [docs/readiness.md](docs/readiness.md) | Worker readiness, liveness, reconnect, connection ownership |
| [docs/workflows.md](docs/workflows.md) | Generator semantics, ctx methods, retry, replay safety, versioning, determinism lint |
| [docs/retries.md](docs/retries.md) | Application retry budget, transport recovery, replacement, attempt telemetry |
| [docs/outages.md](docs/outages.md) | Outage traffic bounds, caller waits, recovery, and owner decisions |
| [docs/resource-bounds.md](docs/resource-bounds.md) | SDK resource counters, plateaus, cleanup bounds, and what is not proven |
| [docs/errors.md](docs/errors.md) | Error decisions, safe actions, unrecognized replies |
| [docs/payload-limits.md](docs/payload-limits.md) | Typed transport and state payload-limit errors, external references, worker settlement |
| [docs/payload-protection.md](docs/payload-protection.md) | Protected-origin configuration, envelopes, errors, rotation, replay redaction |
| [docs/actors.md](docs/actors.md) | Actor-shaped agents: mailbox promises, streaming, generations |
| [docs/testing.md](docs/testing.md) | `Client.local()`, trace assertions, DI mocking |
| [docs/local-parity.md](docs/local-parity.md) | Local capability flags, live gaps, recovery cases |
| [docs/live-tests.md](docs/live-tests.md) | Live broker profiles, ownership rules, cleanup, watchdog, environment variables |
| [docs/debugging.md](docs/debugging.md) | Replaying a stored execution against patched code |
| [docs/determinism.md](docs/determinism.md) | Recorded values, replay-safe UUIDs, nested children, determinism lint |
| [docs/observability.md](docs/observability.md) | `TraceCollector` interface and recipes |
| [docs/operational-events.md](docs/operational-events.md) | Worker event inventory, observer isolation, bounds, and limits |
| [docs/api.md](docs/api.md) | Complete public API reference |
