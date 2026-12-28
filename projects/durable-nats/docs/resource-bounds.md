# Resource bounds for finished runs

This note records what the engine retains after a fixed suspend and resume
workload reaches quiescence, what the state-chunk collector guarantees, and
how to repeat the measurement. The workload is a parent task that suspends on
a child promise, the child settling, and the parent resuming and settling.

The measurements come from `tests/resource_bounds_test.rs` and are pinned in
`tests/fixtures/resource_bounds/plateau.json`. They describe the tested
single-process, single-broker configuration only.

For workloads with many independent roots, see the
[benchmark qualification checks](research/BENCHMARK_GAPS.md#current-choices-and-evidence).
Routing each root to a distinct origin isolates its payload budget. The
total cost still grows with retained roots, children and counter receipts.

## What a finished run retains

Operators can report which runs are ready to archive without archiving or deleting records:

```sh
durable-nats promises retention-report --older-than 30d --json
```

The engine still processes the search through its normal request path, so an
overdue pending promise may be settled while the report runs. The report names
what still needs a run. A child is decided with its root and is listed as
unknown. To free the space, [archive the run](run-retention.md).

### Logical origin state

This measurement runs with automatic eviction disabled. Each finished
parent/child cycle adds two promises and two tasks. Serving commands also
support [settled run eviction](settled-run-retention.md), which can replace
eligible families with a receipt on a later write.

In the offline measurement, one finished cycle on one origin leaves 762 bytes
of serialized state. Four cycles leave 2557 bytes and eight cycles leave 4953
bytes. The slope is 599 bytes per additional finished cycle, with two promises
and two tasks added per cycle. The growth is linear, not a plateau. The 4-cycle
and 8-cycle measurements are the pinned values, and the test computes the
per-cycle slope from them.

After quiescence the offline state has no pending, acquired, or suspended
tasks, no acquisition bookkeeping, no timer outbox entries, no queued outbox
messages, no callbacks, and no listeners. Acquisition bookkeeping is exercised
by running the pipeline with an execution limit, so its absence is meaningful.

### Outbox and timers

Timer registrations and execute messages are outbox entries until published.
The tests drain the outbox before measuring, so no outbox entries remain. A
fulfilled task's lease timer and a settled promise's timeout are cancelled by
purge entries while the work settles. Once the outbox drains, those purge
entries are gone too. An empty outbox therefore says nothing about broker timers,
so a separate test checks that the last operation published for every timer
subject the workload touched is a purge.

Broker-scheduled timeout messages are a separate resource. Settlement purges
the corresponding subjects from the workflow stream. If a worker abandons
work, the retry and lease timers remain until they fire or an operator
intervenes.

### Stream messages

The workflow stream retains request messages according to its retention
configuration. The live measurement starts with an empty stream and finishes
with 96 messages and 42192 bytes for four origins running four cycles each.
That is exactly six requests per cycle. Consumed messages are not removed by
acknowledgement. They remain until stream limits, age-based retention, or an
operator purge removes them.

### Key-value state

The state bucket keeps one current root per origin plus reserved engine keys.
The live measurement starts with one reserved key, the collector control key,
and finishes with five keys: four origin roots and the same reserved key.
Key-value history for a root key is one, so replacing a root does not retain
older root values. The clock probe key is purged after each probe. The outbox
sweep key appears only when the periodic sweep claims it.

### State chunks and receipts

State chunks live in the state key-value bucket, not in an object store. The
fixed workload did not create chunks in the live measurement: both chunk keys
and receipt keys stayed at zero with a 32768 byte broker payload limit. The
state after four cycles is small compared with that limit.

Chunked persistence is exercised by the collector tests. When a generation is
chunked, the root points at a manifest, and the generation's chunks and receipt
are separate keys. Referenced generations are retained for as long as the
current root references them. Unreferenced generations become collectible
only after the receipt is at least 60000 ms old and a sweep reaches it. The
sweep runs immediately at startup, then every 60 seconds, or every 100 ms while
a captured scan has more work.

### Consumers and pending work

The durable pull consumer remains configured after the work finishes. In the
live measurement the consumer count was one before and after the workload,
and both pending and ack-pending counts returned to zero.

## Collector guarantees

The collector treats the current authoritative origin root as the reachability
reference. A manifest root that names a generation makes that generation
referenced, and the collector leaves its chunks and receipt alone. A root
restored from an earlier snapshot therefore protects the generation named by
that snapshot, even if a newer generation exists.

For an unreferenced generation the collector does the following:

- It rechecks that the receipt's root key is the authoritative key for the
  origin.
- It fences the root with a compare-and-swap before deleting anything. A
  concurrent root publication either wins the race, in which case the
  collector rechecks and keeps the generation, or loses it and cannot make the
  generation reachable.
- It rechecks the root after the fence. A lost fence, an unexpected revision,
  ambiguous origin authority, or a corrupted manifest defers deletion.
- It keeps the receipt when the receipt phase is open. A paused writer may
  still be creating chunks, so a later pass must see the receipt again.
- It deletes the chunks before deleting a sealed receipt, so a failed cleanup
  leaves the receipt available for a later pass.

The interleaving test writes a new chunk while a purge is in progress. The
collector visits chunks in index order, so a chunk written after its index was
visited can survive that pass. The open receipt is retained, and the next pass
removes the late chunk. This is the window the open-receipt rule covers. The
test also covers a restored snapshot root and an entirely unreferenced
generation.

## Measured values

Offline workload parameters:

| Parameter | Value |
| --- | ---: |
| Origins | 4 |
| Cycles per origin in the finished-workload test | 1 |
| Plateau N | 4 cycles on one origin |
| Plateau 2N | 8 cycles on the same origin |
| Task TTL | 60000 ms |
| Execution limit | 300000 ms |
| Promise timeout-at | 4000000000000 |

Offline retained state:

| Measurement | Value |
| --- | ---: |
| Bytes per finished origin after one cycle | 762 |
| Promises per finished origin | 2 |
| Tasks per finished origin | 2 |
| Pending tasks after quiescence | 0 |
| Acquired tasks after quiescence | 0 |
| Suspended tasks after quiescence | 0 |
| Acquisition bookkeeping entries | 0 |
| Timer outbox entries | 0 |
| Queued outbox messages | 0 |
| Bytes at N = 4 cycles | 2557 |
| Bytes at 2N = 8 cycles | 4953 |
| Growth per additional cycle | 599 |
| Promises added per cycle | 2 |
| Tasks added per cycle | 2 |

Live broker and engine parameters: four origins, four cycles per origin, one
partition, NATS 2.14.6 with JetStream, broker max payload 32768 bytes.

| Measurement | Before | After quiescence |
| --- | ---: | ---: |
| Workflow stream messages | 0 | 96 |
| Workflow stream bytes | 0 | 42192 |
| State stream messages | 1 | 5 |
| State stream bytes | 221 | 11375 |
| State keys | 1 | 5 |
| Origin root keys | 0 | 4 |
| Chunk keys | 0 | 0 |
| Receipt keys | 0 | 0 |
| Reserved keys | 1 | 1 |
| Consumers | 1 | 1 |
| Consumer pending | 0 | 0 |
| Consumer ack pending | 0 | 0 |

The fixture stores explicit tolerances: 16 bytes for offline state sizes, 8
bytes for the per-cycle slope, 8 messages for live stream counts, 16384 bytes
for live byte counts, and 8 keys for live key counts. Count invariants such as
consumer pending and origin key counts are exact.

## How to rerun

From the engine component directory:

```sh
mise exec -- cargo test --locked --test resource_bounds_test
```

The Docker-backed measurement is ignored by default. Run it with Docker
available:

```sh
mise exec -- cargo test --locked --test resource_bounds_test -- --include-ignored --test-threads=1
```

Use `--nocapture` to see the `MEASURED` lines. To regenerate the fixture after
an intentional workload or engine change, copy the measured values into
`tests/fixtures/resource_bounds/plateau.json`, including the workload
parameters, and keep the tolerances explicit. The assertion messages repeat
this instruction.

## What was not measured

- SDK-side listeners and their delivery queues.
- Abandoned result waits, including a caller that stops waiting after a
  request is committed.
- Worker shutdown, replacement, and in-flight handler behavior.
- Process memory, allocator retention, and broker disk usage.
- Clustered brokers, concurrent writers, cross-version restore, and retention
  behavior after the 60 second collector age threshold.
