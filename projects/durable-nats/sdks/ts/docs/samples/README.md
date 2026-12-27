# Doc samples

Each file here is the runnable source of the code block it mirrors, so the
docs can't silently drift into code that no longer compiles.

| Sample | Mirrors |
|---|---|
| `generator-workflow.ts` | `docs/workflows.md` § Registering a generator workflow |
| `retry-attempt.ts` | `docs/workflows.md` § Retry → `ctx.retryAttempt` and `ctx.attempt` |
| `retry-reconcile.ts` | `docs/retries.md` § Reconcile provider state before retrying |
| `worker-processOrder.ts` | `docs/workflows.md` § Worker |
| `onboarding-workflow.ts` | `docs/getting-started.md` § Generator workflows |
| `order-workflow.ts` | `docs/testing.md` § Testing generator workflows |
| `mocking-dependencies.ts` | `docs/testing.md` § Mocking dependencies |
| `trace-collector.ts` | `docs/testing.md` § Trace assertions with `RecordingCollector` |
| `agent-actor.ts` | `docs/actors.md` §§ The mailbox is a promise → Streaming is a side channel |
| [factory/main.ts](factory/main.ts) | [Build a project while workers disappear](../software-factory.md) on a live board or replay a recording |
| [support-agent.ts](support-agent.ts), [support-local.ts](support-local.ts), [support-recovery.ts](support-recovery.ts) | [Recover a refund after worker loss](../support-recovery.md) in memory and on JetStream |
| [exclusive-turn.ts](exclusive-turn.ts) | [Exclusive actor turns](../../../../docs/durable-objects.md#exclusive-actor-turns) with simultaneous calls and a committed view |
| [durable-object.ts](durable-object.ts) | [Durable objects](../../../../docs/durable-objects.md) with a local client or a live engine |
| `typed-workflow.ts` | Typed definitions shared by worker registration, client start, and child calls |
| `agent-actor-generations.ts` | `docs/actors.md` §§ Generations replace the infinite loop, Sending |
| `agent-actor-mailbox.ts` | `docs/actors.md` § Slot claiming with concurrent senders (imported by `agent-actor-generations.ts`) |
| `determinism-values.ts` | `docs/determinism.md` § Safe: recorded values |
| `booking-workflow.ts` | `docs/workflows.md` § Undoing completed steps |
| `booking-compensation.ts` | `docs/compensation.md` |

Use Node.js 26.15.1 or newer for these native TypeScript commands. From the SDK directory, build the package and
type-check the examples:

```sh
pnpm run build
pnpm run typecheck:samples
```

The samples import the SDK through its public package exports, which resolve to
the built `dist` files. Run the local samples with Node's native TypeScript
support (no NATS server needed):

```sh
node docs/samples/generator-workflow.ts
node docs/samples/retry-attempt.ts
node docs/samples/retry-reconcile.ts
node docs/samples/onboarding-workflow.ts
node docs/samples/order-workflow.ts
node docs/samples/mocking-dependencies.ts
node docs/samples/trace-collector.ts
node docs/samples/agent-actor.ts
node docs/samples/agent-actor-generations.ts
node docs/samples/determinism-values.ts
node docs/samples/booking-workflow.ts
node docs/samples/booking-compensation.ts
```

`worker-processOrder.ts` needs a live NATS server (it uses `Worker.connect`,
not `Client.local`), so it only executes when run with `DURABLE_NATS_E2E=1`:

```sh
DURABLE_NATS_E2E=1 node docs/samples/worker-processOrder.ts
DURABLE_NATS_E2E=1 node docs/samples/typed-workflow.ts
```
