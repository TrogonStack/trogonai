# Local and live parity

`Client.local()` and `Worker.createLocal()` use `LocalNetwork`, an in-process
backend. It is for fast tests. A local pass is not an engine qualification.

## Capability flags

`LocalNetwork.capabilities` reports the gaps explicitly. An operation whose
capability is false rejects with `LocalUnsupportedOperationError`, carrying
the operation and the capability name, instead of returning a silent success.
An unknown operation rejects with the same typed error and an undefined
capability. The flags and rejections are pinned by
`test/localCapabilities.test.ts` (`reports the explicit capability flags`,
`rejects engine discovery with the capability that is missing`, `rejects an
unknown operation with a typed error`).

| Flag | Local behavior |
| --- | --- |
| `objectInvocations` | True. The shared network stores [actor calls](../../../docs/durable-actors.md), checkpoints and results in memory. The local clock controls lease expiry. |
| `objectTurnFifo` | True. Exclusive calls register in order on the shared local network. A local clock controls waiter expiry. |
| `objectTurns` | True. Callers sharing the local network contend for the same leases. A local clock controls expiry. The client uses wall time to schedule renewal. |
| `objectState` | True. Each local network holds [object state](../../../docs/durable-objects.md), versions and command receipts in memory. |
| `durableTimers` | True. Timer promises settle when the local clock reaches `timeoutAt`, and a subscribed worker resumes. The clock is `LocalClock`; advancing it does not wait on a wall-clock sleep. |
| `taskHeartbeat` | True. `task.heartbeat` renews the lease deadline recorded for the matching task and version. |
| `promiseSettlementSequence` | True. Settled promises expose the origin-scoped `settlementSeq`, including timeout ordering and already-expired creates. |
| `taskAttempt` | True. Task records and acquire responses expose `attempt`, with release, lease-expiry, suspension, and re-acquisition rules matching the engine. |
| `taskRetryAccounting` | False by default. `new LocalNetwork({ retryAccounting: true })` emulates the run-wide envelope, including one charge per retry decision, policy retention, and preservation across lease expiry. The default keeps the worker-local fallback contract. |
| `scheduleExecution` | False. Schedule records can be created, read, and deleted, but no scheduler dispatches them. |
| `compensation` | True. Compensation plans, action reports, intervention history, lease fencing, and root settlement are retained in memory. The capability is local to this backend; `engineDiscovery` remains false. |
| `engineDiscovery` | False. `engine.info` is rejected; a local worker with required capabilities cannot use it for admission. |
| `payloadLimit` | True when a finite limit is configured. State writes are checked against `payloadLimitBytes`, which defaults to `DEFAULT_LOCAL_PAYLOAD_LIMIT_BYTES` (1,048,320 bytes). A rejected write raises `PayloadTooLargeError` with status 400 and leaves no partial state. It is false when the limit is `Infinity`. |

The payload limit is pinned by `test/localCapabilities.test.ts` (`rejects a
write with the engine status and leaves no partial state`, `does not emit
listener traffic for a write rejected by the limit`) and
`test/payloadLimits.test.ts` (`raises the same typed state error`,
`ends a local run rejected when its result is too large`).

## What local does not prove

- Local state lives in the `LocalNetwork` instance. A replacement worker in a
  recovery case uses that same retained instance; a real process crash loses
  it. Local runs do not prove JetStream persistence or process-loss recovery.
- Local delivery is an in-process subscription. It does not exercise NATS
  reconnects, redelivery timing, broker limits, Connect-RPC, or engine
  admission.
- `promise.create` offers a remote child to its target worker, but not a root:
  `Client.local()` runs roots inline. A target with no subscriber leaves the
  child pending, and a worker that subscribes later is not offered it again.
- Local timers use `LocalClock`. They do not exercise the engine timer wheel,
  late timer handling, or broker delay.
- Schedule execution and engine discovery are explicitly unsupported.
- Run cancellation is not modeled: `cancel.request` rejects as an unknown
  operation. `test/compensationWireVectors.test.ts` runs every compensation
  wire vector against `LocalNetwork` except the two that cancel a run.
- The decoder failure case proves the worker settles malformed input once.
  It does not prove broker-level payload limits.

## Recovery cases

The language-neutral cases live in `conformance/recovery/cases.json`. The
TypeScript runner is `test/recovery.test.ts`; it builds the workflow from the
same fixture for both backends and checks the result, per-step executions,
and provider calls.

Run the local cases from `sdks/ts`:

```sh
pnpm exec vitest run test/recovery.test.ts
```

Run the same cases against a disposable live engine. This needs Docker and an
engine binary; set `DURABLE_NATS_E2E_BINARY` when it is not at the default
build path.

```sh
DURABLE_NATS_E2E=1 pnpm exec vitest run test/recovery.test.ts
```

The recovery plane in `conformance/interop/matrix.json` keeps same-SDK
affinity: a TypeScript run is qualified only on the TypeScript local backend
and a live engine, never against another SDK's journal.
