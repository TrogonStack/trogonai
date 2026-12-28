# Durable NATS roadmap

Start with **history retention**. A checkpoint lets a worker skip earlier
effects during recovery, but each finished run still adds records to its
origin. Before deleting anything, we need to know which records a retry,
a pending caller or an operator will still need.

This is the project checklist for functional gaps. Priorities are proposed
work order. Each unchecked item describes the evidence needed to close it.
When a capability ships, update the matrix, link its tests and remove the
open item. Keep protocol details in the linked specifications and deployment
checks in the [release gate](docs/release-gate.md).

## SDK coverage

These entries describe public workflow APIs and worker behavior. A shared
API name does not guarantee identical branch types or failure handling.

| Capability | [Rust](sdks/rust/durable-nats-sdk/src/context.rs) | [TypeScript](sdks/ts/src/context.ts) | [Python](sdks/python/src/durable_nats_sdk/context.py) | [Elixir](sdks/elixir/durable_nats_sdk/lib/durable_nats/context.ex) |
| --- | --- | --- | --- | --- |
| First branch to settle | `race` | `race` | `race` | `race` |
| Wait with a deadline | `timed_wait_until` | `waitFor` | `wait_for` | `wait_for` |
| [Actor checkpoints](docs/durable-actors.md) | Yes | Yes | Yes | Yes |
| [Application checkpoints for workflow loops](docs/wasm-runtime.md#application-checkpoints) | Opt-in | Missing | Missing | Missing |
| [Batched workflow journal reads](sdks/rust/durable-nats-sdk/tests/journal_batch_test.rs) | Up to 32 | Up to 32 | Up to 32 | Up to 32 |
| [Durable compensation plans](docs/compensation.md) | [Manual example](sdks/rust/durable-nats-sdk/tests/booking_compensation_test.rs) | `compensate` | `compensate` | `compensate` |

TypeScript, Python and Elixir fall back to individual reads when an older
server rejects the journal page limit.

An actor checkpoint saves a turn's state and progress. An application
checkpoint saves enough state for a workflow to resume a loop. The Wasm
worker uses the Rust SDK, but guests can only call operations exposed by
the [guest interface](runtimes/wasm-worker/wit/worker.wit).

## P0. Protect retained data

### History retention and garbage collection

Operators can [archive and delete the journal](docs/run-retention.md) of a
finished run. The settled root stays as a tombstone, so a retry returns the
recorded result. [Pipeline tests](tests/run_archive_test.rs) cover interruption,
retries and pending parents, and a [live test](tests/run_archive_live_test.rs)
compares the replay capture before and after archiving.

The engine [evicts eligible settled runs](docs/settled-run-retention.md)
and keeps bounded receipts. [Pipeline tests](tests/settled_run_retention_test.rs)
cover retries, payload pressure and pending descendants. Roots that still
reference an archive remain in the origin.
[Actors](docs/durable-actors.md) retain invocation inputs, progress and results.

- [ ] Define the retention window for the records an archive does not cover:
  tombstones, actor invocations, signal deduplication keys and object receipts.
  Extend the dry run to explain why a pending actor still needs a record.
- [x] Keep small results in eviction receipts so retries can recover them
  after the engine drops the original input.
- [ ] Collect archive objects left by interrupted attempts. Verify that the
  sweep yields to live requests.

### Protected actor payloads

[Actor invocations](docs/durable-actors.md) in TypeScript, Python and Elixir
support [protected codecs](docs/payload-protection.md). The engine still
needs visible routing metadata to dispatch a turn.

- [ ] Verify the payload protection contract for inputs, checkpoints,
  outgoing messages and results across all four SDKs.
- [ ] Replace the worker and rotate keys during a suspended turn. Verify
  recovery across SDKs on NATS and Connect. Reject tampering and missing
  keys without exposing cleartext or committing a new turn.

## P1. Recover and operate workflows

### Structured Wasm checkpoints

The Wasm guest can save and restore a bounded, versioned byte state. The
legacy signed 64-bit checkpoint remains available for existing guests.

- [x] Round-trip bounded, versioned application state containing multiple
  fields. Resume after worker loss without repeating earlier effects.
  Tests cover existing integer guests, unknown formats and schemas, oversize
  state, live NATS recovery and offline replay. Keep [guest version pinning](docs/wasm-runtime.md#module-identity) intact.

### SDK parity and durable loops

- [ ] Bring workflow checkpoint and restore support to the missing SDKs
  in the matrix. Run the same loop through worker replacement, including
  an interrupted marker, a pending child and a protected payload.
- [ ] Verify [paged recovery](docs/wasm-runtime.md#application-checkpoints)
  in every SDK on both transports. Cover short pages, older engines,
  malformed responses and the first missing child. Replay existing
  [TypeScript](sdks/ts/src/coroutine.ts) histories with `.N` and `.dN`
  children as well as the `/N` children used by
  [Python](sdks/python/src/durable_nats_sdk/durable.py) and
  [Elixir](sdks/elixir/durable_nats_sdk/lib/durable_nats/journal.ex).
- [ ] Resolve Rust compensation API parity. Demonstrate recovery after a
  rollback action succeeds but its reply is lost. Verify the same action
  identity, outcome and intervention state as the other SDKs.

### Wasm deadlines and cancellation

An [external guest wait](docs/wasm-runtime.md#release-policy-for-this-prototype)
uses the existing promise deadline. The guest can now choose an absolute
deadline with `timed-wait-until` and inspect the worker's cancellation signal
with `is-canceled`.

- [x] Expose the bounded guest operations. Focused tests verify reply,
  deadline and canceled-promise races, late replies, and worker replacement
  replay. Each race produces one durable outcome. A late reply does not reopen
  the wait or imply provider rollback. Cancellation inspection is nonblocking
  because the worker-local signal cannot be a replayed blocking operation.

### Inspector UI

The [CLI and replay tools](docs/inspect-a-run.md) already explain waits,
list runs and show journal entries.

- [ ] Find a run by ID or function, identify the blocking child or approval,
  and compare a replay divergence with its recorded entry. Distinguish
  retained evidence from inferred causes. Cover parked work and missing
  history. Use the [actor matrix](docs/research/DURABLE_ACTOR_MATRIX.md#p2-operate-actors-and-integrate-agent-frameworks)
  for per-key controls.

## P2. Simplify workflow authoring

### Typed queues

- [ ] Specify typed request and reply messages, batch reads, ordering and
  acknowledgement. Test a consumer crash between processing and acknowledgement,
  redelivery and duplicate suppression. Compare the contract with existing
  [signal inboxes](docs/signal-inbox.md) and per-key actor queues.

### Workflow helpers

- [ ] Decide whether absolute sleep and per-step deadlines need dedicated
  helpers beyond timed waits. Test the exact deadline boundary and document
  what happens to losing branches and external effects.
- [ ] Evaluate failure-as-value helpers (`tryStep`) and workflow error hooks
  (`onError`) against [error decisions](docs/error-decisions.md) and
  [compensation](docs/compensation.md). Show which failures a handler may
  catch and which must still suspend or retry the run.

## Related references

- [Benchmark gaps and qualification plan](docs/research/BENCHMARK_GAPS.md) records measured evidence and release qualification requirements.
- [Actor capability matrix](docs/research/DURABLE_ACTOR_MATRIX.md) covers
  actor-specific implementation status, acceptance cases and integrations.
- [Removing version branches](docs/removing-version-branches.md) explains
  how to check pending runs before retiring a version marker.
- [Wasm runtime](docs/wasm-runtime.md) covers guest imports, replay,
  checkpoints and runtime limits.
