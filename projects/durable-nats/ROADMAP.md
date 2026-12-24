# Roadmap

Version removal is supported by `durable-nats versions check`, which conservatively checks pending runs before removing a branch or the call itself. It uses ordinary version-marker promises without changing the protocol. See [`docs/removing-version-branches.md`](./docs/removing-version-branches.md).

The Wasmtime worker prototype in [`runtimes/wasm-worker`](./runtimes/wasm-worker) runs guest modules with journaled host imports only. Coarse calls use child promises; fine-grained clock and random values are batched in the next child's param headers. The server treats those headers as opaque, so this adds no state-machine operation. Current capabilities, test coverage, and remaining design questions are in [`docs/wasm-runtime.md`](./docs/wasm-runtime.md).

Run inspection is available through `promises journal`, `promises runs`, and the SDK replay debuggers. See [`docs/inspect-a-run.md`](./docs/inspect-a-run.md).

## Build

### `race` / `select`

A first-one-wins counterpart to the Futures join, in every SDK.

- Protocol impact: none for the race itself. Cancelling the losing branches may need a cancel primitive; check the spec's `rejected_canceled` path before designing one.
- Open decision: cancel the losers or let them run detached.

### `sleepUntil` and per-step `timeout`

Absolute-time sleep and a deadline on a single step.

- Protocol impact: none. Both map onto the existing timer promise and promise `timeoutAt`.

### `tryStep` / `try`

Return a step's failure as a value instead of throwing it.

- Protocol impact: none. SDK-side only.

### Saga compensation and `onError`

Per-step rollback functions run when a later step fails, plus a workflow-level error hook.

- Protocol impact: none expected; compensations are ordinary steps.

### Typed queues

A typed wrapper over one promise per message, with request/response and batch reads.

- Protocol impact: none if built on promises. Check whether the spec's listeners or callbacks give a cheaper fan-in than polling.

### Durable loops

Loops whose state is checkpointed so replay does not walk every past iteration.

- Protocol impact: unknown; depends on how checkpoints are stored.

### Inspector UI

A UI over the existing journal, run-listing commands, and SDK replay reports.
