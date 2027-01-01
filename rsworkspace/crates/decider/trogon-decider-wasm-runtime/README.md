# trogon-decider-wasm-runtime

The `-runtime` suffix (per [ADR#0002](../../../../docs/adr/0002-rust-crate-boundaries.md)) marks
execution machinery, here for deciders compiled to WASM components rather than linked in
natively. `WasmDeciderModule::load` compiles a component, structurally enforces it declares
zero imports (by instantiating it against an empty `wasmtime::component::Linker`), and probes
its `descriptor()` once. `WasmDeciderEngine`/`WasmEngineConfig` configure one shared wasmtime
`Engine` per process with fuel metering and epoch-based interruption, giving every guest call a
bounded instruction count and a bounded wall-clock deadline.

Select the `Wasm` adapter when constructing the runtime. The caller submits
a command envelope and receives the acknowledged position and encoded events.

```rust
use trogon_decider_runtime::DeciderRuntime;
use trogon_decider_wasm_runtime::Wasm;

let runtime = DeciderRuntime::new(&events, Wasm::new(&module));
let success = runtime.execute(&envelope).await?;
let position = success.stream_position;
let events = success.events;
```

The runtime coordinates admission, authorization, conflict retries and the
guarded append. Each attempt uses a fresh guest session. The guest owns
the state through replay, decision and snapshot serialization.

`DeciderRegistry`/`DeciderRegistryHandle` route command types to
modules and support activating a new module version or retiring a route while executions are
in flight, with snapshot identity (`WasmSnapshotId`) keyed by module name and version so a
version swap never has to migrate or invalidate a prior version's snapshots.

This crate reuses `trogon-decider-runtime`'s storage-neutral ports (`StreamRead`,
`StreamAppend`, `SnapshotRead`, `SnapshotWrite`) rather than depending on any specific backend.

See [Decider Platform](../../../../docs/architecture/decider.md) for the exact engine budget
values, the decide/snapshot call ordering, and registry rollout semantics in full.
