# trogon-sandbox-wasmcloud-worker

A sandbox provider worker that runs each lease's `wasi:cli/run@0.3.0` guest as a workload on a wasmCloud v2 host.
It admits the guest, caps its memory, composes it with the stdio-capture and runner components, publishes the
result, invokes it once and deletes the workload.

## Tests

The conformance test starts a NATS container through Testcontainers. Make sure a Docker-compatible
container engine is running and accessible to your user.

Build the Wasm components from the repository root before running the worker tests.

```sh
mise run sandbox:wasmcloud-runner
cd rsworkspace
cargo test -p trogon-sandbox-wasmcloud-worker
```

The mise task builds the runner, stdio capture and the `guest-hello`, `guest-bulk` and `guest-env-probe` test guests.
Without them the `compose_runs_in_wasmtime` tests fail with `build the components first: mise run sandbox:wasmcloud-runner`. CI builds the
components in the `Cargo-only Wasm components` job before the worker tests run.

The live tests are ignored and need their own host and NATS setup; see the
[wasmCloud worker guide](../../../../docs/how-to/sandbox/wasmcloud-worker.md).
