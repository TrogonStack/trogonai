# Gaps against the durable-execution benchmark

The durable-execution benchmark compares self-hosted durable execution systems on the
same AWS hardware. It currently covers Restate, Temporal and DBOS.

- **Workloads:** sequential steps (W1), remote activities (W2), parallel steps (W3),
  sub-workflows (W4), keyed actor updates (A1).
- **Load-shape tests:** a soak (S2), overload (S3) and scale-out (S4).
- **Failover tests:** app pod kills (F1) and the loss of one availability zone (F2).

Its rules require untuned configurations taken from each system's documentation,
every acknowledged write replicated to a second zone, and reproducible pinned
artifacts.

This page records where durable-nats falls short of those rules. For each gap it
gives the evidence in this repository, what the gap means for the benchmark, and the
design options. The decisions are still open.

The findings come from three sources:
- a reading of the engine and SDK source;
- a benchmark app written against the TypeScript SDK;
- a local stack with one NATS node, `connect-serve` with one partition, and the app
  serving every workload over HTTP.

Nothing here has been measured on the benchmark hardware.

## Summary

| Gap | Benchmark impact | Severity |
|---|---|---|
| [G0. Origin state grows without bound](#g0-origin-state-grows-without-bound) | No workload runs longer than a few seconds | Blocker |
| [G1. Keyed actors are unproven at A1 scale](#g1-keyed-actors-are-unproven-at-a1-scale) | A1 needs G0 for actor records | Medium |
| [G2. Partitions are fixed at bootstrap](#g2-partitions-are-fixed-at-bootstrap) | S4 cannot run as defined | Hard for S4 |
| [G3. No partition ownership across engine instances](#g3-no-partition-ownership-across-engine-instances) | Multi-node and F2 results are in doubt | High |
| [G4. Serial processing per partition](#g4-serial-processing-per-partition) | Sets the throughput ceiling | High |
| [G5. Engine round trips per step](#g5-engine-round-trips-per-step) | Sets the latency floor | High |
| [G6. Bootstrap creates single-replica storage](#g6-bootstrap-creates-single-replica-storage) | Violates the two-zone write rule unless pre-provisioned | Medium |
| [G7. No production configuration guidance](#g7-no-production-configuration-guidance) | The configuration cannot be derived from the docs | Medium |
| [G8. No published server image or SDK package](#g8-no-published-server-image-or-sdk-package) | Weakens reproducibility | Medium |
| [G9. Result waits rely on polling](#g9-result-waits-rely-on-polling) | Latency tail and collector load | Medium |
| [G10. Recovery time follows the lease TTL](#g10-recovery-time-follows-the-lease-ttl) | Sets the F1 tail latency | Low to medium |
| [G11. No scale-out procedure](#g11-no-scale-out-procedure) | S4 has no documented path | Medium |
| [G12. No global pending-work signal](#g12-no-global-pending-work-signal) | Idle and verify checks rely on consumer counters | Low |
| [G13. `ctx.rpc` cannot target another worker group](#g13-ctxrpc-cannot-target-another-worker-group) | W2 and W4 need a routing workaround | Medium |
| [G14. SDK composition gaps](#g14-sdk-composition-gaps) | W3 and W4 need workarounds that add durable layers | Low to medium |

These benchmark requirements already fit, with no gap:
- durable steps through `ctx.run`;
- client-chosen workflow IDs with an idempotent `workflows.start`;
- workers in separate processes;
- parallel branches joined in one run;
- asynchronous start with the result read later.

## G0. Origin state grows without bound

Each origin keeps its promises in one state document. The TypeScript SDK uses the
worker group as the origin unless told otherwise. Settled workflows are never removed
from that document. The pipeline rejects any transition whose resulting state
exceeds one NATS payload ([pipeline.rs](../../src/pipeline.rs),
`ExecuteError::StateTooLarge`).

On the local stack, a workflow with one step succeeded 757 times in a row on a fresh
origin. Request 758 failed with `resulting state of 1049893 bytes exceeds the 1048320
byte payload limit`. That is about 1.3 KB of retained state per settled workflow.
Every later request on that origin failed. The server also logged
`timer reconciliation stalled: candidate count 1560 exceeds 64`.

A benchmark load step offers thousands of workflows per second for ten minutes, so
any single origin reaches the limit within seconds. The chunked state format in
[state_blob.rs](../../src/state_blob.rs) caps a manifest at `MAX_CHUNKS` chunks. Even
on that path, the size stays bounded and growth stays unbounded.

Options:
- **Retention for settled runs.** Evict a settled root run and its children after a
  retention window, and keep a small receipt so that a repeated start with the same
  ID still deduplicates. The other systems in the benchmark have retention, and the
  benchmark requires the same retention across systems.
- **Per-promise storage.** Store each promise under its own key instead of one
  document. This removes the size limit but keeps unbounded growth.
- **Spread work over many origins in the application.** This multiplies the limit
  without removing it, and it is not a primitive the benchmark can attribute to the
  system.
- **One origin per workflow.** Use the request ID as the origin. This depends on
  starting a workflow under an origin other than the client's without a client per
  origin, and on what each origin costs (roots, timers, subjects) at millions of
  origins.

## G1. Keyed actors are unproven at A1 scale

A1 sends exactly-once increments to counters on a million keyed actors. Updates to one
key are serialized, and a fifth of the traffic goes to a hot subset of 100 actors.
Restate uses a Virtual Object, Temporal an entity workflow, and DBOS a database
transaction.

[Durable actors](../durable-actors.md) now provide the primitive. State belongs to
(origin, name, key), calls to one key run in FIFO order, and `submit` deduplicates
by invocation ID. That makes a submission exactly-once, but not every retry: a
replacement worker starts at handler entry with the last checkpointed state, so the
A1 handler must read its checkpoint to skip an increment it already applied
([recovery](../durable-actors.md)). What remains is scale:

- The engine retains actor records, including inputs and results, with no expiry
  or pruning, and they share the [origin payload budget](../payload-limits.md). A
  million keys in one origin hit [G0](#g0-origin-state-grows-without-bound) almost
  at once, so the keys must spread across many origins.
- Every origin maps to one partition, so the hot subset of 100 keys concentrates on
  a few partitions and meets [G4](#g4-serial-processing-per-partition).
- No test covers a million keys or a hot-key skew.

Options:
- **Skip A1** until G0 covers actor records. The benchmark allows a system to skip
  a workload it lacks the capability for, and the report lists the gap.
- **Hash keys across origins.** Map each counter key to one of a fixed set of
  origins, and accept the per-origin retention limit for the length of a run.
- **Add actor record retention** alongside the G0 fix, so a settled invocation
  leaves only its deduplication receipt.

## G2. Partitions are fixed at bootstrap

S4 grows the server tier from three nodes to six under load and expects the system to
use the new nodes. The maximum-throughput search also assumes the server tier scales
with its hardware.

`--partitions` must stay the same from the first bootstrap onward. The engine neither
discovers nor rebalances partition assignments ([self-hosting](../self-hosting.md)).
The stream's subject transform encodes the count, and a mismatch stops startup.

Options:
- **Over-partition up front and scale only engine processes.** S4 then adds engine
  capacity without moving storage, and the report notes the difference.
- **Repartitioning.** A live migration from one partition count to another.
- **Dynamic assignment.** Engines claim partitions and rebalance as members join or
  leave. This builds on the leases described in
  [G3](#g3-no-partition-ownership-across-engine-instances).
- **Skip S4.**

## G3. No partition ownership across engine instances

The benchmark runs the server tier on three nodes in three zones, and F2 removes one
zone. Each engine binds the durable consumer `workflow-consumer-<i>` for each
partition it selects ([stream.rs](../../src/stream.rs)). `--subscribe` chooses a
subset, and the operator must make sure the subsets together cover every partition.

When every engine selects every partition, the engines pull from the same durable
consumer. Its `max_ack_pending: 2` lets two engines hold two requests from one
partition at the same time, and those requests can belong to the same origin. The
comment beside that setting assumes one request loop per partition. Then the
conditional write on the origin's revision is the only guard. Under load this means
conflicts, retries and redeliveries. Any path that mishandles a conflict becomes a
correctness bug. This has not been tested with multiple engines on one partition.

Options:
- **Static split.** Each engine takes a disjoint subset with `--subscribe`. With no
  failover, the partitions of a lost zone stop until its engine returns, and F2
  fails on them.
- **Partition leases.** Each engine holds a lease per partition in KV, and a peer
  takes over when the lease expires.
- **Shared consumer with one pending message.** The other engines become standbys for
  that partition, which tightens [G4](#g4-serial-processing-per-partition).
- **Shared consumers proven safe.** Add a conformance case with two engines on one
  partition and one origin, and document the contention.

## G4. Serial processing per partition

Each partition processes one request at a time. A request loads the origin's state,
writes it back conditionally, and publishes the outbox. On a three-replica stream
across zones, each of those writes waits for a quorum. With one engine per
partition, throughput is therefore roughly the partition count divided by the time
a request takes. When several engines share a partition's consumer, two requests
can be pending at once ([G3](#g3-no-partition-ownership-across-engine-instances)),
so this is not a ceiling there, but the extra concurrency comes with contention on
the origin's revision.

Options:
- **Accept the ceiling and report it.**
- **Process different origins concurrently within a partition,** and keep the order
  per origin.
- **Batch conditional writes or outbox publishes within a partition.**
- **Recommend a partition count in the docs** ([G7](#g7-no-production-configuration-guidance)).
  The benchmark forbids tuning per run, so the count has to come from documented
  guidance.

## G5. Engine round trips per step

The [latency baseline](../../conformance/latency/README.md) counts engine requests
per operation as a function of history length H:

| Operation | Engine requests |
|---|---|
| First execution | 2H + 6 |
| Resume with replay | H + 6 |
| Fan-out | 2H + 14 |

SDK requests travel over HTTP and work arrives over NATS, so every step crosses the
worker, HTTP, the engine, replicated writes and NATS. Systems that keep the journal
with the invocation need about one round trip per step.

Options:
- **Accept the cost and report it.**
- **Record step completions without a separate round trip** when no suspension point
  separates the steps.
- **Allow SDK requests over NATS** as well as HTTP.
- **Read a journal snapshot on replay** instead of loading each child in turn.

## G6. Bootstrap creates single-replica storage

The benchmark requires every acknowledged write to exist in two zones. The engine
creates the `WORKFLOW` stream and the `WORKFLOW_STATE` bucket with one replica. If
either already exists, the engine uses it as it is ([self-hosting](../self-hosting.md)).

Options:
- **Pre-create both with three replicas** and the settings listed in the self-hosting
  guide before the first engine starts. The benchmark setup does this today. Three
  replicas meet the two-zone requirement only when the NATS servers are spread
  across zones and the placement is zone-aware, for example with server tags. The
  operator checks it by reading the replica placement of `WORKFLOW` and
  `WORKFLOW_STATE`, and neither the engine nor the self-hosting guide does this.
- **Add a replicas setting to `serve` and `connect-serve`,** so the documented setup
  becomes one command.

## G7. No production configuration guidance

The benchmark freezes one configuration per system, taken from that system's
production guidance, with a source for every non-default value. The self-hosting
guide lists defaults and operator responsibilities, but recommends no values for:
- partition count;
- replica count;
- NATS memory, storage and sync interval;
- engine instances per node;
- worker `maxConcurrency`;
- lease and retry timeouts.

Without that guidance, the benchmark setup has to record these values as stated
choices rather than documented ones.

Options:
- **Add a production deployment section** to the self-hosting guide, with values and
  reasons.
- **Run with stated choices,** which the benchmark allows but marks as weaker.

## G8. No published server image or SDK package

The benchmark pins every image by digest and uses each system's released SDK.
`@durable-nats/sdk` is not published, so the benchmark app vendors the SDK source
during the image build. Each build of the SDK tarball has a different integrity hash,
so the app cannot commit a lockfile. No public server image exists, so the benchmark
builds the server from source.

Options:
- **Keep building from source** and record the commit in the run manifest.
- **Publish a server image and the SDK packages,** and pin them.

## G9. Result waits rely on polling

`Handle.result()` races a `register_listener` push against a poll every 500 ms. The
poll is authoritative because unblock is delivered fire-and-forget, with no
redelivery ([client.ts](../../sdks/ts/src/client.ts)). After a lost push, the caller
waits for the next poll, which runs every 500 ms. The poll itself is a
`promises.get` request and retries after a transport error, so the added latency
can exceed one interval. Under a large backlog, many waiting
callers add polling load to the engine.

Options:
- **Accept it** after measuring how often the push is lost.
- **Make completion notification durable,** for example through JetStream or a KV
  watch, so polling becomes a slow fallback.
- **Make the poll interval configurable and document a value.**

## G10. Recovery time follows the lease TTL

F1 kills app containers. The benchmark keeps failure-detection timeouts at their
defaults. Each worker sets its lease TTL when it acquires a task
([lease limits](../lease-limits.md)). When a lease expires, the engine offers the
task again at once, unless the task carries a later retry time from a delayed retry,
in which case that time applies. `--retry-ttl` only arms the timer for an offer that
no worker picks up. The F1 tail latency is therefore close to the lease TTL plus the
time a surviving worker takes to claim the task. The documented defaults are the
values the benchmark will use.

Options:
- **Document the defaults and their reasons,** as part of
  [G7](#g7-no-production-configuration-guidance).

## G11. No scale-out procedure

A NATS node joins a JetStream cluster without trouble, but existing three-replica
streams do not move to it without an operator step. An engine process can be
added either by reassigning `--subscribe` ([G2](#g2-partitions-are-fixed-at-bootstrap))
or by starting it without `--subscribe`, so it selects every partition and shares
each consumer with the engines already running. The shared-consumer path needs no
reassignment, but its safety is untested
([G3](#g3-no-partition-ownership-across-engine-instances)). The self-hosting guide
does not describe either procedure.

## G12. No global pending-work signal

The benchmark waits for each system to go idle between load steps, and it verifies
the deployment before a run. `durable-nats status --all` aggregates at most 128
origins ([self-hosting](../self-hosting.md)), while a benchmark run creates far more.
The benchmark setup falls back to the pending and ack-pending counts of each
partition's consumer. It has not been confirmed that this covers timers waiting in
`workflow.timeouts.>`.

Options:
- **Confirm that the consumer counters cover timers** and document the check.
- **Expose a global count** of open runs and pending tasks.

## G13. `ctx.rpc` cannot target another worker group

W2 and W4 run their remote steps and children on a separate pool of app pods. In the
TypeScript SDK, `ctx.rpc` always dispatches to the caller's own worker group. The
benchmark app therefore runs one group and reaches the branch pods through function
versions that only those pods register.

Options:
- **Keep version routing** and document it as the supported pattern.
- **Add a group option** to `ctx.rpc` and `ctx.with` in every SDK.

## G14. SDK composition gaps

These came up while writing the benchmark app against the TypeScript SDK:
- **No in-generator join.** No `awaitFuture` exists. The app collects branch results
  through promise reactions before the result is encoded.
- **Blocking `ctx.rpc`.** A parallel fan-out of remote calls has to wrap each call in
  a `beginStep` child. That adds a durable layer per branch that the other systems
  do not have, and it likely costs W4 latency.
- **No queue group on the unversioned worker subject.** Every worker process on
  `workers.<group>` receives each execute message, and all but one then log lost task
  ownership. Versioning every function avoids this.
- **`isNotFound` is not exported,** so callers check for status 404 themselves.

## Suggested order

1. [G0](#g0-origin-state-grows-without-bound). No measured workload runs until it is
   resolved.
2. [G3](#g3-no-partition-ownership-across-engine-instances). It decides whether
   results from several engines are valid.
3. [G6](#g6-bootstrap-creates-single-replica-storage) and
   [G7](#g7-no-production-configuration-guidance). Both are small and make the setup
   derivable from the docs.
4. [G1](#g1-keyed-actors-are-unproven-at-a1-scale). Decide whether A1 is skipped
   or mapped onto actors.
5. [G4](#g4-serial-processing-per-partition),
   [G5](#g5-engine-round-trips-per-step) and
   [G9](#g9-result-waits-rely-on-polling), after a first measured baseline.
6. [G2](#g2-partitions-are-fixed-at-bootstrap) and
   [G11](#g11-no-scale-out-procedure), if elastic scale-out becomes a goal.

## Roadmap qualification evidence

The implementation work in this branch also needs controlled evidence before
performance or roadmap items can close. Local unit tests are separate from a
same-engine transport comparison and from release qualification.

| Area | Evidence available | Missing evidence |
| --- | --- | --- |
| Journal recovery batching | Rust handler coverage and SDK tests cover bounded pages, short pages, legacy 400 responses and slash, dot and detached child IDs. | A controlled NATS versus Connect run on the same engine with the same journal sizes and a fresh process for each trial. |
| Application checkpoints | Existing guests use the signed 64-bit checkpoint import. Structured byte checkpoints add a size cap, version marker and recovery tests. | Replacement-worker measurements for 50 and 100 entries, plus replay and oversize failure results from the release toolchain. |
| Retention | [Archive and deletion](../run-retention.md) with interruption, race and retry tests. | A sustained load run that archives while it accepts work, automatic expiry, and retention for tombstones and actor records. |
| Protected actors | The [payload protection contract](../payload-protection.md) defines the actor bindings. [Python](../../sdks/python/tests/test_actors.py) and [TypeScript](../../sdks/ts/test/actors.test.ts) exercise local key rotation. | Replace a suspended worker with a different SDK on NATS and Connect. Verify key rotation, authenticated bindings and rejection of tampered values. |
| Tracing | Engine and SDK spans document transport and journal boundaries. | A sampled production-like trace run with bounded resource use and an explicit latency budget. |

Every comparison must use one engine revision, one broker configuration and the
same workload. Record the host, tool versions, memory pressure, run order, warm
up policy, journal size, sample count, median, p95 and failure count. Run NATS
and Connect in separate rotated trials. Keep tracing disabled for baseline
latency and enable it only for a diagnostic trial.
