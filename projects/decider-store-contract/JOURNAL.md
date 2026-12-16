# Durable RRULE wakeup recovery

A repeated wakeup can arrive after its worker has crashed. Its command ID
is stable, but deciding again reads a new clock and can produce different
event bytes. The recovery journal preserves the first conditional append
before any event is sent.

## Use the durable processor

Connect the scheduler store with `connect_store`, then obtain its durable
wakeup processor with `store.durable_wakeup_processor().await?`. Feed the processor
the original subject and payload on every delivery. Acknowledgement belongs
to the caller and may follow a successful result. An error must remain
unresolved and retain the message for retry or administrative handling.

The processor calls the existing `RecordScheduleOccurrence` Decider only
when there is no persisted request. The journal captures its append through
the storage interface. It preserves the event order, IDs, type names,
payload bytes, headers, stream ID and original `At` or `NoStream` guard.

The existing `RRuleWakeupProcessor` constructor keeps its current behavior.
This repository exposes the processors as library APIs. A production
consumer must select the durable API and implement the acknowledgement
contract.

## Persistence decisions

| Decision | Reason |
| --- | --- |
| Use a dedicated JetStream KV bucket | The scheduler already uses JetStream for its event stream and worker state |
| Use the deterministic wakeup command ID as the journal key | Redelivery and another worker identify the same operation |
| First create wins | Concurrent workers may propose different timestamps or observe different stream heads |
| Keep the full original request after confirmation | A later delivery must recover the same operation without regenerating it |
| Keep pending and confirmed records without automatic deletion | Removing a record can erase evidence while an original delivery remains in flight |
| Reject incompatible journal retention settings | Expired or evicted records break the recovery assumptions |
| Preserve uncertain or inconsistent records | A read failure or missing acknowledgement cannot establish rejection |
| Return errors for superseded or inconsistent requests | Resolving a different domain decision requires an explicit policy |

A journal creation acknowledgement can be lost. The worker must establish
which record exists before sending any event. A failed creation must not
be interpreted as permission to use a local candidate.

A successful event append can also lose its acknowledgement. Recovery
reads the fully retained stream and identifies the complete original
batch immediately after its guard. It can resend the same request while
that guard still holds. The resend and delayed original share one guard,
so only one can commit under the retained-store contract.

Confirmation updates the journal with compare-and-set. It retains the
original request. A lost confirmation reply leaves uncertainty that a
fresh worker resolves by reading the journal and the event history.
The stored terminal position must agree with the recovered batch end.

## Crash boundaries

| Durable evidence when the process stops | What a fresh processor does |
| --- | --- |
| No prepared record and no stream send | Reads state and prepares a request |
| Prepared record, before a stream send | Loads and recovers the stored request |
| Original append committed, reply missing | Finds the whole batch in retained history |
| Append reply received, confirmation not saved | Rechecks retained history and records confirmation |
| Confirmation saved, reply missing | Reads and verifies the original record |
| Confirmation claims a batch absent from history | Returns an error without sending any events |
| Another worker prepared the operation | Uses the first stored request |
| Another command superseded the original guard | Returns an error with the original record retained |
| Read, decode or evidence mismatch | Returns an error and preserves uncertainty |

A fresh processor must have no access to the previous process's local
prepared request. Tests reconstruct its clients and journal from durable
storage. A broker restart and an application restart exercise different
failure boundaries.

The live tests cancel a task at adapter boundaries before publication or
after a real commit reply. They do not interrupt a socket write. An
outstanding original request surviving cancellation is explored by the
model. Process termination by the operating system, network partitions,
and replicated broker failover remain separate verification work.

## Verification

Run from the repository root.

```sh
mise run verification:scheduler-journal
```

[JournalLaws.lean](JournalLaws.lean) specifies durable preparation,
immutable original requests and valid confirmation.
The [TLA+ model](../../tlaworkspace/decider-journal/JournalRecovery.tla)
explores worker interleavings, process crashes and missing replies.
The gate requires the declared theorem inventory, expected model results
and named Rust test results.

The model's progress property permits a successful result or an unknown
result after its bounded attempts. It assumes fair execution, returning
backend operations and bounded crashes. It proves no completion deadline
or eventual success.

The Lean journal uses a guard as a history-prefix index. Its terminal
position is the prefix length plus the batch length. Actual broker
positions can have gaps. Rust compares their ordering and checks the
original batch's recorded last position. A general mapping between those
representations remains part of the unproved refinement boundary.

The Lean and TLA+ results concern their specifications. Rust tests exercise
the adapter and scheduler operation. General refinement of the Rust
implementation to these specifications remains unproved.

The separate [journal implementation gate](../scheduler-journal-proof/README.md)
checks properties against projections of the original Rust compiler output.
It covers record preservation and receipt evidence under explicit library
contracts. It uses actual ordered positions, including gaps. Its compiler
and Python translation remain trusted; it does not establish general Rust
refinement or prove the broker.

## Assumptions and open decisions

The journal and event stream must retain their records and identities.
The journal bucket is `SCHEDULER_WAKEUP_JOURNAL_V1`. Its backing stream
uses file storage, one retained value per key, no expiry, no global
eviction limit, and disabled deletion and purge APIs. Each replacement
value keeps the original request. Opening an incompatible existing
stream fails without changing its configuration.
Conditional append must compare and write atomically. Reads must return
complete immutable histories. Journal create and update must enforce
compare-and-set, and durable acknowledgements must survive the failures
claimed by the deployed storage configuration.

Operators must restore the journal and event stream consistently.
Deleting or recreating either breaks this contract. Single-server tests
do not establish replicated failover or power-loss durability.

We don't know yet what retention period, capacity limit or supported
cleanup protocol is appropriate for long-running deployments. There is
no automatic cleanup. We also don't know which administrative workflow
should resolve superseded or inconsistent operations. Keep their records
and surface their errors until that policy is specified.

This work covers one schedule stream per operation. It establishes no
exactly-once guarantee for external delivery or other side effects.
