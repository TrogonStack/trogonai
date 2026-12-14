# Decider store contract

A command must decide from the same history its write guard protects.
For example, removal could follow a paused snapshot. A store that returns
the position of removal but omits the removal event lets a caller decide
from the paused state and submit a resume with a current guard.

## Verify a checkout

Run from the repository root with mise, Rust, Python 3 and Docker available.

```sh
mise run verification:decider-store
```

The task checks the Lean theorem inventory for axioms, runs TLC with the
[workspace toolchain](../../tlaworkspace/README.md), exercises the Rust
adapters and checks the live JetStream trace with `everystate conform`.
It requires the expected counterexamples and rejects a copy of the trace
that omits the winning events from replay. A missing test result, missing
trace or checker error fails the task. Run it when changing the runtime,
a store adapter or the contract. The full task runs locally.

## What a retained store promises

The unit of consistency is one logical stream. Assume an ordered, retained
history, unique event IDs, nonempty batches, faithful encoding and a valid
snapshot taken at an actual prefix. A position identifies a prefix within
that stream. Each committed append advances it. Positions can have gaps
and must never be reused for another prefix.

| Given | When | Then |
| --- | --- | --- |
| An empty stream | Append with `NoStream` | Accept the whole batch and return its last position |
| A nonempty stream | Append with `NoStream` | Report a conflict and leave history unchanged |
| An observed position | Append with `At(position)` | Atomically compare and append the whole ordered batch or conflict without writing |
| Another stream advances | Append against an unchanged position | Only the target stream determines whether the guard holds |
| A full read | Another writer commits during the read | The events and returned position describe the same prefix, without a partial batch |
| A snapshot at position p | Read from `ReadFrom::after(p)` | Return every later event through the observed position, in order, with its original identity, type, payload and headers |
| A start beyond the end | Read the stream | Return no events and preserve the current position |
| The commit acknowledgement times out | Decide whether to retry | Treat the outcome as unknown. Reconcile before issuing another write |

`ReadFrom::Position(p)` includes p. A bounded read can stop early and
still report the stream head. A caller must establish completeness before
using that head to guard a decision. `Any` and `StreamExists` do not guard
the position observed by a command. Use `At` or `NoStream` for that purpose.

## Evidence and limits

| Status | Evidence | Scope |
| --- | --- | --- |
| Proved | [Lean laws](StoreLaws.lean) | Arbitrary finite histories, nonempty batches and deterministic folds in the abstract specification |
| Model-checked | [TLA+ protocol](../../tlaworkspace/decider-store/DeciderStore.tla) | Two writers with the same observed prefix, distinct two-event batches, one suffix read and possible loss before or after commit |
| Tested | [Shared Rust suite](../../rsworkspace/crates/decider/trogon-decider-runtime/src/store_contract.rs) | In-memory and [JetStream](../../rsworkspace/crates/decider/trogon-decider-nats/src/store/tests/command_execution_tests.rs) stores, concurrent read, conflicting appends, stream isolation, every read boundary and persisted snapshot replay |
| Tested | [Publisher timeout](../../rsworkspace/crates/decider/trogon-decider-nats/src/stream_store/tests.rs) | A simulated acknowledgement timeout preserves the specific publish error |
| Assumed | Adapter and broker semantics | Correct stream identity, retention, fresh positions, atomic comparison and atomic batch visibility |
| Unknown | Production failure recovery | General Rust refinement, cluster failover, crash durability and how a caller resolves a lost acknowledgement |

`snapshotReplay` assumes a valid snapshot and a complete split of history.
`currentAppendsWholeBatch` and `staleWritesNothing` characterize the atomic
operation defined in Lean. `secondWriterConflicts` requires a changed
position. `replayAfterContention` combines these results so a losing batch
cannot change the recovered state. `timeoutIsAmbiguous` exhibits identical
missing replies with different committed histories. These theorems concern
the specification. They do not establish that arbitrary Rust or NATS
executions implement it.

TLC checks the guarded model. `Partial`, `Unchecked`, `SnapshotOnly` and
`TimeoutAsConflict` must each violate the named invariant. `LostRequest`
and `LostCommit` require witnesses for different histories with identical
unknown replies. The model checks safety and makes no promise about time
to completion.

The live trace records the initial prefix, both append outcomes with the
retained history, and the suffix read after the snapshot. The Rust suite
checks actual positions before the trace maps them to prefix lengths.
The checker allows one unlogged step because both replies are collected
together. The trace covers that execution. The timeout paths use the
model and a test publisher.

## Add an adapter

Enable the runtime's `test-support` feature in the adapter's development
dependencies. Supply a fresh store implementing `StreamRead<str>`,
`StreamAppend<str>`, `SnapshotRead<RecordedOrder, str>` and
`SnapshotWrite<RecordedOrder, str>`. The fixture owns the logical IDs
`primary` and `other` and needs a fresh event ID namespace.

```rust
use trogon_decider_runtime::store_contract::assert_store_contract;

let race = assert_store_contract(&store).await;
```

Register the adapter test with the verification task and require its
result. Keep the [domain proof](../scheduler-proof/README.md) separate.

## Open decision on retries

The runtime's `AppendFailure::Fatal` stops its conflict retry loop. It
cannot tell a caller whether a timed-out commit took effect. No automatic
retry or idempotency policy is assumed here. A caller needs a way to
identify the original operation and establish its outcome before retrying.
The choice of durable operation identity and reconciliation policy is
open. No guarantee above is waived.
