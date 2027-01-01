# trogon-decider-runtime

The `-runtime` suffix (per [ADR#0002](../../../../docs/adr/0002-rust-crate-boundaries.md)) marks
execution machinery built on top of the domain crate; this crate owns the storage-neutral
contracts a backend adapter implements (`StreamRead`, `StreamAppend`, `SnapshotRead`,
`SnapshotWrite`) and the runtime boundary that drives one command through them:
`CommandExecution`. `CommandExecution` reads a snapshot (if configured) and stream history,
folds it through the state's `Evolve<Event>` implementation, checks admission,
decides the command and appends the resulting events. The outer `CommandError` variant identifies the
stage that failed (`Admission`, `Store`, `Replay`, `Decision`, or `Encode`). The inner
error preserves the operation and its typed cause. The runtime also owns snapshotting policy
(`SnapshotPolicy`, `SnapshotFailurePolicy`), event headers (`Headers`, distinct from event
payloads), and stream position semantics (`StreamPosition`, `ReadFrom`).

After an acknowledged append, `CommandSuccess` exposes the resulting state,
the complete event batch, the stream position and the optional terminal outcome
as public fields.

```rust
let success = CommandExecution::new(&events, &command).execute().await?;
let position = success.stream_position;
let batch = success.events;
let state = success.state;
let outcome = success.terminal_outcome;
```

When the stream has already ended, the runtime returns
`CommandError::Decision(DecisionError::Terminal { state, outcome })`.
The caller can recover the original data from the replayed state. The outcome
is a compact reason, so reporting it requires no payload clone.

The host chooses a snapshot policy once per execution. It can use the same
cadence across commands and change it between executions.

```rust
let cadence = SnapshotCadence::every_events(config.snapshot_every_events);
let result = CommandExecution::new(&events, &command)
    .with_snapshot(Snapshots::new(&snapshots, cadence))
    .with_task_runtime(TokioSnapshotTaskScheduler)
    .execute()
    .await?;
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
original guard. `CommandExecution` does not invoke recovery automatically.

See `src/lib.rs` for a runnable example, and
[Decider Platform](../../../../docs/architecture/decider.md) for the full `CommandExecution` flow,
including snapshot failure recovery and the header/[ADR#0013](../../../../docs/adr/0013-origin-stream-sequence-header.md) interaction.
