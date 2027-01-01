# trogon-decider-runtime

`DeciderRuntime` coordinates admission, authorization, replay, retries and
guarded appends for one stream per command. Choose `Native` for Rust commands
or the [WASM adapter](../trogon-decider-wasm-runtime/README.md) for a loaded
component. Both use the same storage contracts (`StreamRead`, `StreamAppend`,
`SnapshotRead`, `SnapshotWrite`) following
[ADR#0002](../../../../docs/adr/0002-rust-crate-boundaries.md).

For native commands, the outer `CommandError` variant identifies the
stage that failed (`Admission`, `Store`, `Replay`, `Decision`, or `Encode`). The inner
error preserves the operation and its typed cause. The runtime also owns snapshotting policy
(`SnapshotPolicy`, `SnapshotFailurePolicy`), event headers (`Headers`, distinct from event
payloads), and stream position semantics (`StreamPosition`, `ReadFrom`).

After an acknowledged append, `CommandSuccess` exposes the resulting state,
the complete event batch, the stream position and the optional terminal reason
as public fields.

```rust
use trogon_decider_runtime::{DeciderRuntime, Native};

let runtime = DeciderRuntime::new(&events, Native);
let success = runtime.execute(&command).await?;
let position = success.stream_position;
let batch = success.events;
let state = success.state;
let reason = success.terminal_reason;
```

When the stream has already ended, the runtime returns
`CommandError::Decision(DecisionError::Terminal { state, reason })`.
The caller can recover the original data from the replayed state. Reporting the
compact reason requires no payload clone.

Configure the store, snapshot policy and conflict retry limit on the runtime.
It can serve multiple commands. Set the ID, principal, headers and expected
revision on each invocation as needed.

```rust
let cadence = SnapshotCadence::every_events(config.snapshot_every_events);
let runtime = DeciderRuntime::new(&events, Native)
    .with_snapshot(Snapshots::new(&snapshots, cadence))
    .with_task_runtime(TokioSnapshotTaskScheduler)
    .with_conflict_retry(retry_limit);

let success = runtime.execute(&command).with_command_id(command_id).await?;
```

Zero selects `SnapshotCadence::Never`. An attached store still supplies snapshots
for replay, but writes and repairs are disabled. With a positive cadence and
`DiscardAndReplaySnapshotFailure`, the runtime replaces an unusable snapshot after
a successful append even below the threshold. A custom `SnapshotPolicy<C>`
receives `DecideSnapshot::discarded_snapshot` and chooses whether to repair it.

This crate has no dependency on any specific storage backend; `trogon-decider-nats` is one
adapter that implements its traits against NATS JetStream, and `#[cfg(feature =
"test-support")]`'s `InMemoryStore` is another used only in tests.

The [retained store contract](../../../../projects/decider-store-contract/README.md)
defines the guarantees a command relies on and shows how to run the
same conformance checks against a new adapter. If a caller retained the
original conditional append, it can use [`stream::recover_append`](src/stream/recover_append.rs)
to resolve a lost reply. This may resend the exact batch once with its
original guard. `DeciderRuntime` does not invoke recovery automatically.

See `src/lib.rs` for a runnable example, and
[Decider Platform](../../../../docs/architecture/decider.md) for the full `DeciderRuntime` flow,
including snapshot failure recovery and the header/[ADR#0013](../../../../docs/adr/0013-origin-stream-sequence-header.md) interaction.
