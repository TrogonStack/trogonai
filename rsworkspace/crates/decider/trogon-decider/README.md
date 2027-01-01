# trogon-decider

The `trogon-*` prefix (per [ADR#0002](../../../../docs/adr/0002-rust-crate-boundaries.md)) marks
first-party platform crates whose public contract does not depend on this repository's own
product assumptions. This crate defines the pure `Decider` trait (`stream_id`, `decide`).
Each command's state implements `Default` for initialization, `Evolve<Event>` for replay,
and [`Terminal`](../../../../docs/architecture/decider.md#when-state-is-terminal) for its lifetime.

Use `new` or `TryFrom` to reject malformed inputs before loading a stream.
Keep the checked fields private so callers cannot invalidate a command.
For example, a permission change must include a policy. Whether the subject
already has an initialized policy depends on the stream, so `decide` checks
that rule. Replay checks recorded events independently in `evolve`.

Applications use [`trogon-decider-runtime`](../trogon-decider-runtime/README.md)
to configure a runtime and submit commands.

```rust
let runtime = DeciderRuntime::new(&store, Native);
let success = runtime.execute(&command).await?;
```

A command that ends the stream succeeds. A subsequent attempt returns
`DecisionError::Terminal { state, reason }` before `decide` runs.
Use a `Copy` enum for the reason and keep the payload in state.
Implement `evolve(self, event: &Event)` and use `let mut state = self;`
only when the transition needs to update fields.

The crate also provides the `Decision` enum
(`Decision::Events` and the `Decision::act()` multi-step builder), `WritePrecondition`, and the
`EventEncode`/`EventType`/`EventDecode` codec traits events must implement to be replayed and
persisted. It knows nothing about storage, transport, or WASM; those live in
`trogon-decider-runtime`, `trogon-decider-nats`, and `trogon-decider-wasm-runtime` respectively.

For domain tests, add [trogon-decider-testing](../trogon-decider-testing/README.md)
to dev-dependencies. Its `TestCase` builder checks a command against a history
without a storage adapter.

See the crate's own doc comment (`src/lib.rs`) for a complete `Decider` implementation, and
[Decider Platform](../../../../docs/architecture/decider.md) for how this trait's output flows
through the native and WASM execution paths.
