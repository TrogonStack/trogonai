# TLA+ workspace

Formal models of protocols the code depends on, checked with TLC. A model
covers the design, not the Rust: a passing check means the design holds under
every interleaving within the model's bounds, and the code still needs its own
tests. TLA+ has its own toolchain (TLC), which is why it gets a workspace of its
own ([ADR#0005](../docs/adr/0005-polyglot-workspace-layout.md)).

## Checking

```sh
mise run --skip-tools tla:check                                   # every model config
mise run --skip-tools tla:check tlaworkspace/acp-commands/SharedFloor_TwoHosts.cfg
```

TLC runs in a container (`eclipse-temurin`, pinned by digest) with a pinned,
checksummed `tla2tools.jar` cached under `~/.cache/trogonai/tla`, so no host
needs Java. It uses whatever `docker` points at: OrbStack on macOS, or rootless
Podman on a Linux box. CI does not run it: the models check designs, not code,
so run it before merging a change to a spec, a config or the check.

Each `.cfg` states its expected result on its first line, and the check fails
when TLC finds anything else:

```
\* expect: pass
\* expect: violation NoStrandedCommand
\* expect: violation liveness
```

A violation names an invariant or an action property. A directory holding
several root modules names the one a config checks on its second line:

```
\* spec: JournalHandoffMutants.tla
```

Without it, the check uses the first `.tla` file in the directory.

A known gap stays as an expected violation, so fixing it shows up as a changed
result.

The harness journal handoff model is also checked against recorded runs of the
real stores:

```sh
mise run tla:harness-traces
```

It drives the walks through `cargo test` and replays each one with
`everystate conform` ([everystate](https://github.com/mattzcarey/everystate),
a TLC-compatible checker pinned in `.config/mise/config.toml`). The `CI Harness`
workflow runs it on pull requests that touch the harness crates or the model.

## Models

### Scheduler removal racing a resume

Both callers can read the same paused schedule and make valid decisions.
If removal commits first, replay can still show a deleted schedule even
when the broker wrongly accepted a later resume. Check the events the
broker accepted as well as the state they produce.

Run from the repository root with Docker available.

```sh
mise run --skip-tools tla:check tlaworkspace/scheduler-append/*.cfg
mise run tla:scheduler-traces
```

[SchedulerAppend.tla](scheduler-append/SchedulerAppend.tla) starts at a
valid paused, incomplete snapshot on one retained schedule stream.
Positions count events after the snapshot. They stand for ordered subject
positions, which can have gaps in the broker's global sequence. The model
assumes an atomic comparison and append for that subject. Each command
reads, decides and attempts its own append. On conflict the caller makes
a fresh attempt from the snapshot and the events after it.

| Given both commands read the paused revision | When the stale append conflicts | Then the fresh attempt must |
| --- | --- | --- |
| Removal committed first | Retry resume | Reject it and leave only removal after the snapshot |
| Resume committed first | Retry removal | Append removal after resume |

`Guarded.cfg` checks that each accepted write used the current position,
no resume follows removal and every settled history has the right order.
Both commands eventually settle under weak fairness if callers retry
conflicts and operations finish. The model excludes additional writers
on this subject, lost acknowledgements, timeouts, purges and failover.

`NoGuard` exposes a stale write. `NoGuardAfterRemoval` exposes a resume
after removal. `SnapshotOnly` reproduces that violation even with the
guard by pairing the latest position with the old snapshot and skipping
the winning event. `WitnessRemovalWins` and `WitnessResumeWins` negate
the corresponding completed conflict paths so TLC must find both.

The [integration tests](../rsworkspace/crates/scheduler/trogon-scheduler/tests/support/append_race_tests.rs)
pause one client before append, let the other commit, check the typed
conflict, reopen the store and retry from a real JetStream KV snapshot.
A write on another subject separates the global sequence numbers.
`tla:scheduler-traces` compares the observed phases, conflict and decoded
history with the guarded model. It allows up to two unlogged steps between
observations for reading and deciding. It also requires rejection of a
trace that changes the rejected resume to a commit. Conformance covers
these runs only. It leaves general Rust refinement and crash durability
open. The [Lean proof](../projects/scheduler-proof/README.md) covers
replay and the resume decision through encoding separately.

### `acp-commands`: agent hosts consuming COMMANDS

Agent hosts pull commands from one shared JetStream durable
(`acp-nats-agent`, `serve_js`). When the durable is lost, a host recreates it,
and where the recreated durable starts decides whether commands are skipped or
run twice. `AcpCommands.tla` describes the five designs it compares and its two
properties: `NoStrandedCommand` (no command is left that no host will ever
receive) and `NoDoubleRunOnAHost` (one host incarnation never runs a command
twice).

With N = 3 commands, one durable loss and one host crash, TLC finds:

| Design | Result | Config |
| --- | --- | --- |
| `LastSeen` (before #1493) | Strands a command still running when the durable is lost, once its host crashes. | `LastSeen_OneHost_NoRestart_Stranded` |
| | Runs a command another host settled again. | `LastSeen_TwoHosts_DoubleRun` |
| `OldestRunning` (#1493) | Holds on one host without restarts. | `OldestRunning_OneHost_NoRestart_Stranded` |
| | Strands a backlog published before the host subscribed: with nothing seen, the recreate starts at the subscribe time. | `OldestRunning_OneHost_Stranded` |
| | Strands a command a crashed host held: its pending state went with the durable. | `OldestRunning_TwoHosts_NoRestart_Stranded` |
| | Runs a settled command again on one host: it is pruned while nothing older runs, a redelivery of an older command then starts, and a recreate from that older command replays it. | `OldestRunning_OneHost_DoubleRun` |
| `AckFloor` | Holds on one host, and strands nothing on two. | `AckFloor_OneHost`, `AckFloor_TwoHosts_Stranded` |
| | A host recreating from a floor it read long ago replays commands another host settled and pruned since. | `AckFloor_TwoHosts_DoubleRun` |
| | A host starting while the durable is gone creates it at new commands (`DeliverPolicy::New`), skipping the backlog. | `AckFloor_TwoHosts_RestartCreates` |
| `SharedFloor` | Holds, for both properties, on two hosts with restarts and restarts that create the durable. | `SharedFloor_TwoHosts` |
| `WorkQueue` | Holds the same way, with COMMANDS on WorkQueue retention: acks delete commands and every durable starts at the beginning. A host must track a settled command until it sees it deleted; without that, a lost ack runs it twice. | `WorkQueue_OneHost`, `WorkQueue_TwoHosts` |
| | A successful double ack is no proof of deletion: while no durable exists, NATS 2.14 answers it and keeps the command. Trusting it runs a command twice. | `WorkQueue_OneHost_TrustDoubleAck` |

Configs whose results another one implies are left out: a one-host run is a
two-host run where the second host never acts, and turning an action off only
removes behaviours.

`SharedFloor` holds because of two details, the second found by TLC: a host
records the floor in the shared store before it prunes by it, and the recreate
starts at the shared floor alone rather than at the oldest command the
recreating host still runs.

`WorkQueue` holds with less machinery: the stream itself is the record of what
is unsettled, so there is no floor to keep. What it still needs is lost acks
handled: an ack can go to a durable that is gone, and an ack sent to a lost
durable may or may not delete the command, so a host keeps a settled command
until a double ack confirms it.

### `sandbox-operations`: broker replicas driving durable operations

Broker replicas drive sandbox operations (pause, resume, suspend, wake,
delete, rollback, create) by claiming their KV records
(`trogon-sandbox-broker`, `operations::ledger` and `core::operation_driver`).
A claim stamps `(owner, generation, renewed_at)`; another driver takes it over
once it is older than `STALE_CLAIM_AFTER`, and a starting broker takes over
claims at once during recovery. `SandboxOperations.tla` compares renewing the
claim or not, three startup rules, and fencing effects on the lease or not,
against two properties: `NoLiveTakeover` (a claim is never taken from a driver
that has not stopped since it claimed) and `NoLateEffect` (no effect lands on
the lease after its operation is done or a newer claim acted). The passing
design also checks `AllDone`, that every operation finishes.

With two brokers and two operations on one lease, TLC finds:

| Design | Result | Config |
| --- | --- | --- |
| The code: no renewal, startup takes every foreign claim, verbs unfenced | Takes a claim from a driver still working, with no crash or stall: `renewed_at` is written only by `claim`, so a claim reads as stale 60s after it was taken while a dispatch may run for 600s. | `Code_TwoBrokers_LiveTakeover` |
| | Lands the taken-over driver's effect after the operation finished, again with no fault: a pause from the first driver can undo the resume that followed. | `Code_TwoBrokers_LateEffect` |
| Fencing alone | Keeps the lease right with restarts and stalls, but drivers still run the same attempt side by side. | `Fenced_NoRenew` |
| Renewal, startup takes every foreign claim | A broker restart takes the claims of live peers: owner ids are per process, so every other owner looks like the previous process. | `Renew_StartupAll_LiveTakeover` |
| Renewal, startup takes only its own replica's claims, unfenced | Takes claims only from stopped drivers, but a driver that stalls past the timeout can lose its claim after it resumes, before it renews, and then act anyway. | `Renew_StartupOwn_Unfenced_LateEffect` |
| Renewal, own-replica startup, fenced | Holds for both properties, and every operation finishes, with a restart and a stall. | `Renew_StartupOwn_Fenced` |

So renewal is what stops healthy drivers from losing claims, and fencing is
what keeps a driver that did stall from acting on a superseded claim; neither
covers the other. The broker now follows the passing design: a driver renews
its claim every `CLAIM_RENEW_EVERY` while it runs, an owner id names its
replica so startup recovery takes only that replica's claims, and the
lifecycle verbs run inside a fence of their claim (`core::operation_fence`).
Creates fence their worker send through `save_dispatch`.

### `targeted-dispatch`: handing a lease to one worker and taking it back

A broker replica admits a lease in its attempt journal, sends the dispatch to
the worker it picked, and commits the grant with a compare-and-swap. A
timeout leaves the lease Pending for any replica to redrive the same attempt,
and a refusal, a release or the deadline cancels it: Cancelling, a cleanup
request, Released once the worker confirms (`trogon-sandbox-broker`,
`core::dispatch_transaction`). The worker keeps one ledger row per attempt and
never deletes it (`trogon-sandbox-protocol`, `AttemptLedger`), and its
authority guard purges a lease the broker no longer confirms
(`AuthorityGuard`). With the `Report` switch, the guard also reports each
started row a restart reopened for cleanup as lost, on the authority subject
every broker replica receives, and a broker that finds the attempt Pending or
Running in its journal moves it to Cancelling by compare-and-swap. With
`Sweep`, a restarted worker destroys what it owns and records the row's
backend gone, so the row's cleanup confirms with no teardown.
`TargetedDispatch.tla` models one lease on one worker
with two broker replicas, a worker restart, request timeouts at any moment
and stale puts to the active-lease index. It checks
`NoLivePurge` (the guard never purges a lease the broker still owns),
`ReleasedMeansGone` (a Released lease has no sandbox), `RunningIsServed` (a
running lease's row stays Ready), `ReadyHasSandbox` (a row the worker
serves has its sandbox), `EventuallyGone` (every lease ends
Released with nothing left on the backend), `UnservedEndsReleased` (a running
lease the worker no longer serves ends Released, under `ReportSpec`, where
the deadline is not forced) and `ReleasedIsFinal` (nothing reopens a Released
lease).

| Design | Result | Config |
| --- | --- | --- |
| The epoch comes from a second registry query | Purges a live lease. The dispatch carries an epoch only if that query still lists the chosen worker, which it does not once a newer heartbeat shows the worker full; the record always stores epoch 1, so the guard never confirms the lease. With the guard enforcing, it purges the sandbox; under the default `warn`, it reports a live lease as unconfirmed. | `Code_EpochRace_LivePurge` |
| Cleanup finds the sandbox by a receipt recorded once the backend has named it (Daytona, Vercel, E2B) | A failed launch leaves a Starting row with no receipt. Its cleanup is refused on every retry, so the lease stays Cancelling and its quota is never refunded. When the launch's best-effort delete of a sandbox it could not start also fails, that sandbox is never removed: the guard reports only rows with a receipt. | `Code_ReceiptAfter_Stuck` |
| By a receipt for an id the worker chose, recorded before the backend call (ACA) | The same loop, for an allocation that fails before it records the receipt. | `Code_ReceiptFirst_Stuck` |
| Receipt first, and a started attempt with no receipt is confirmed with no teardown | Holds for every property, liveness included: with the receipt recorded before the backend call, no receipt means nothing was created. | `ReceiptFirstAck` |
| A restart reopens Ready rows for cleanup (`AttemptLedger::open`) | A running lease loses its Ready row on a worker restart: the worker stops serving it, while the broker keeps it Running until its deadline. Workers that adopt coherent rows (`open_for_adoption`) keep it. | `Open_RestartUnserved` |
| A restart reopens Ready rows and sweeps their sandboxes, and the broker never hears (the code today) | With no deadline to fall back on, a running lease whose sandbox the restart destroyed stays Running forever: the guard reports only held rows, the broker confirms those, and the swept row is not held, so nothing tells the broker the lease is gone. | `Open_RestartUnreported` |
| The same, and the worker reports the rows it lost | Holds, liveness included, with no deadline: the report moves the lease to Cancelling and the swept row's cleanup confirms with no teardown. A grant or redrive that arrives after the report fails its compare-and-swap, and a second replica's copy of the report finds the lease already Cancelling. | `Open_RestartReported` |
| A restart adopts Ready rows without looking at the backend | A sandbox the backend lost while the worker was down is still served: the row stays Ready with nothing behind it. | `Adopt_VanishedUnchecked` |
| A restart adopts a Ready row only once the backend shows its sandbox, and reports the rest (e2b, daytona, vercel) | Holds, liveness included, with no deadline: a sandbox the backend lost is recorded gone and reported, one the lookup cannot confirm is reported and torn down by its cleanup, and a served row always has its sandbox. | `Adopt_Checked` |
| The worker loses its ledger file | A cleanup for the lost row is recorded with no teardown, so the lease is Released with its sandbox still running, and the guard has no row to report. | `LostLedger_Orphan` |
| The epoch always sent, cleanup by lease id, adopting restarts | Holds for every property, liveness included. | `Fixed` |

The races the protocol is built for hold in every design: a redrive racing a
cancel, a grant arriving after a cancel, a dispatch sent after its journal
write lost to a cancel, a lost report racing both, and stale index puts. The worker's row does the work:
it is never deleted, a cleanup that arrives first records the attempt
Cleaned so a later dispatch is refused, and an allocation a cleanup overtook
is torn down once it releases the lease's gate.

### E2B pause admission after worker replacement

The E2B worker records a native pause or resume on the exact targeted assignment
before sending it. The issuing worker clears its JetStream revision after a
definitive reply. A replacement that finds the marker retains the lease for exact
cleanup. A point-in-time provider inspection cannot prove that an earlier HTTP
request will never arrive.

`e2b-pause-transition/LateAdmission.cfg` allows the replacement to ignore the
marker and reproduces an older pause undoing its acknowledged resume.
`DurableFence.cfg` checks that a resumed sandbox stays running and a released
sandbox stays absent. Its progress property assumes exact cleanup is eventually
requested and succeeds for a held lease. The model assumes native sandbox IDs
are never reused.

### `harness-journal-handoff`: worker claims over a session journal

`JournalHandoff.tla` models the `HandoffStore` contract and the claimed
`JournalStore` writes in `trogonai-harness-host` (`handoff.rs`, `journal.rs`),
as `DurableJournalStore` and `MemoryJournalStore` implement them. It covers
claims and their predecessor CAS, start, claimed append with exact-retry
identity, reload, settlement, recovery budgets, terminal repair and halting,
admission hand-offs, crashes, the authority clock, and storage that fails
before a write or loses a success after it. Workers are adversarial within the
contract: any worker may call any operation at any time with what it knows,
including writing different bytes after an uncertain append.

Properties:

| Property | Claim |
| --- | --- |
| `AckedAppendsDurable` | An acknowledged append stays at its acknowledged position. |
| `WritesByCurrentClaim` | Every event was written by the claim holding its epoch, before that claim's deadline and settlement. |
| `EpochsOrdered` | Writer epochs never go backwards along the journal. |
| `ClaimChain` | Each claim supersedes exactly the claim its request named. |
| `RecoveryBounded` | An unresolved turn gets at most `Limit + 1` execution claims and `MaxTerminal` terminal repairs. |
| `StartedOnlyExecution` | Only execution claims start. |
| `AdmissionBound` | A destination holds a claim only through its admission, and no older epoch writes past the admitted prefix. |
| `NeverWedged` | Until the session halts, a fresh worker can always take it over, by an execution claim or by terminal repair that at worst halts it. |
| `HaltIsFinal` | A halted session takes no claim and no write. |
| `ReceiptsStable` | Receipts change only by start and settlement. |
| `CheckpointsByCurrentClaim` | A snapshot change covers the current journal prefix and comes from its active, unexpired owner. |

Configs, each exhaustive within its bounds:

| Config | Bounds | Result |
| --- | --- | --- |
| `LostAcks` | Two workers, two events, storage failing before and after writes | pass |
| `Admissions` | Two workers, two events, hand-offs | pass |
| `ThreeWorkers` | Three workers, no events: recovery, terminal repair and halting | pass |
| `Checkpoints` | Two workers, one event, one clock tick, claimed checkpoint writes | pass |

`JournalHandoffMutants.tla` holds deliberate defects, one per `Mutant_*`
config, each expected to violate a named property. They show the properties
are not vacuous: writes that skip the claim deadline, a claim that ignores its
predecessor, a recovery budget that resets on every claim, admission that
trusts its receipt instead of the journal, an exact retry recognised by
position rather than bytes, and exhausted terminal repair refused without a
halt, which wedges the session.

`JournalHandoffCheckpoints.tla` adds a snapshot to the logical journal.
Its writer identifies the snapshot bytes and its position identifies the
compacted prefix. A worker may present its cached cursor or read the latest
cursor from the journal. The cursor-only mutant lets a superseded worker
change the snapshot with a fresh cursor. Scope generations and repair
targets remain outside the model.

#### Trace validation

`rsworkspace/crates/harness/trogonai-harness-wasmtime-host/tests/journal_handoff_traces.rs`
drives random walks of three workers through the durable store, the memory
store, and the memory store with acknowledgements lost before and after
writes, choosing only steps the model's workers could take. Under plain
`cargo test` it asserts that the durable and memory stores answer every walk
alike and that no acknowledged append is lost. With
`TROGONAI_HARNESS_JOURNAL_TRACES` set, which `mise run tla:harness-traces` does, it
writes each walk as JSON Lines, one observation of the model's `op` record per
step, and `everystate conform` checks that `JournalHandoffCheckpoints.tla`
allows exactly that sequence of responses. The configuration written beside
the walks also applies the model's safety invariants, so a run whose responses
all match but whose states break one of them fails as well.

One walk is also written with a successful append answered `Fenced` instead.
`conform` must report that it does not conform, which shows the check compares
responses.

Two directed traces exercise checkpoint takeover on the memory and durable
stores. The successor appends and checkpoints. The previous worker attempts
to replace the snapshot using both its stale cursor and a freshly read one.
The test reads back the successor's bytes and checks the cursor and event tail.
The runner requires all 64 seeds for each of the three backends, both checkpoint
traces and the tampered control before checking any of them.

### `harness-external-dispatch`: external dispatch recovery

One worker sends a registered operation and a successor takes over its claim.
The local journal records `Attempted` before the send. If the worker loses
the reply, the journal looks the same whether the service performed the
operation or the request never reached it. The model lets the successor look
up the original identity in either case. It assumes a definitive absence
rules out a late effect from the earlier attempt. An inconclusive lookup
leaves the outcome uncertain. [ExternalInbox implementation](../rsworkspace/crates/harness/trogonai-harness-acp/src/external_inbox.rs)

The model bounds execution to one identity, one takeover and two sends.
It counts each accepted send as a separate remote effect. Three configs run
under `mise run --skip-tools tla:check`.

| Config | Expected observation |
| --- | --- |
| `Recovery` | Between any two sends there is an authoritative absence lookup. At most one remote effect occurs. |
| `ConfirmedAbsentRetry` | The checker reaches a successful second send after the first had no effect and the successor confirmed absence. |
| `Mutant_ResendOnTimeout` | Recording a timeout as confirmed absence lets the successor repeat an operation that already took effect. |

In the mutant counterexample, the service accepts the original send and the
reply is lost. The first worker records `ReconciledAbsent`. The successor
reads that evidence, records a fresh `Attempted` and sends again. The remote
effect count reaches two without a lookup.

The implementation tests exercise these boundaries with an independent
service process, a native journal and the outbound adapter. They run from `rsworkspace` with
`cargo test -p trogonai-harness-acp --test external_dispatch_process` and
`cargo test -p trogonai-harness-rap-host --test outbound`.

### `harness-external-result`: external result recovery

For one registered operation and one delivery identity, the first accepted
callback fixes the result bytes and receipt. An exact redelivery can return
the same receipt even after application. Changed bytes conflict. The worker
can lose either acknowledgement or crash after either commit.

`harness-external-result/Recovery.cfg` checks that acknowledged data stays stable
and the claimed journal records the accepted result at most once. It also
checks eventual application under weak fairness. An available successor
eventually recovers, reads pending work and applies it when those actions
remain enabled. The scope is application to the journal. The model assumes
one crash, a valid claim for the active worker and eventual storage progress.

A directed check loses the acceptance reply, crashes the worker, and
redelivers the callback while the worker is down. The successor applies the
result and retries after losing its reply. The checker must reach exactly one journal
application after both calls.

The replay mutant forgets that the first worker already applied the result.
The checker must find a second application by the successor. The Rust counterparts
exercise exact and conflicting redelivery, takeover and lost acknowledgements
through `cargo test -p trogonai-harness-acp --test external_inbox` in `rsworkspace`.

### `harness-journal-jetstream`: a journal on one JetStream stream

`JournalJetStream.tla` is a design model for a `JournalStore` on a replicated
NATS JetStream stream, below the contract `harness-journal-handoff` checks. No such
store exists in this repository yet, so there is no trace validation. The layout is the
one a 2026-11-27 spike ran against NATS 2.14:
- Every record carries the head it leaves behind, so the newest message alone
  describes the journal.
- Every publish carries one guard, `Nats-Expected-Last-Subject-Sequence` on the
  journal's wildcard subject.
- A takeover publishes an epoch marker one past the head's epoch.

Writers read the head with direct gets, which any replica may answer. The
model also restores the stream from a backup. A restore brings back the
backup's stream sequences, so later publishes reuse sequences the lost tail
had. The spec header describes each design option and what it leaves out.

| Property | Claim |
| --- | --- |
| `EpochsIssuedOnce` | No epoch, as the store compares it, is granted to two writers, across restores. |
| `NoStrayWrites` | Every event is written under the highest epoch granted when it is written. |
| `SeqsContiguous` | Event sequences along the journal are 1, 2, 3, ... |
| `EpochsOrdered` | Writer epochs never go backwards along the journal. |

Configs, two replicas and two events each. A config that expects a violation
checks only that property. One flawed step can break several properties at
once, and TLC with several workers reports whichever it reaches first.

| Config | Design | Result |
| --- | --- | --- |
| `SingleRead` | Head from one read of the newest message | pass |
| `TornHead` | Guard, epoch and sequence from three direct gets | violation `EpochsIssuedOnce`: a current guard with a stale epoch issues an epoch again |
| `Restore_Unfenced` | Restore, nothing else | violation `EpochsIssuedOnce` |
| `Restore_FenceRaces` | Operator fence marker after the restore | violation `EpochsIssuedOnce`: a takeover lands before the fence |
| `Restore_FenceFirst` | Fence marker before any writer publishes | violation `NoStrayWrites`: a publish decided before the restore lands on a reused sequence |
| `Restore_FenceFirst_StreamGuard` | Fence first, publishes expect their stream | pass |
| `TwoRestores_FixedFloor` | Each fence to the same epoch floor | violation `EpochsIssuedOnce` |
| `TwoRestores_IncarnationFloor` | Each fence above the last incarnation's floor | pass |
| `Restore_CursorIncarnation_SequenceGuard` | Cursors name their incarnation, sequence guard alone | violation `EpochsIssuedOnce`: a takeover decided before the restore lands after it |
| `Restore_CursorIncarnation` | Cursors name their incarnation, publishes expect their stream, no fence marker | pass |
| `TwoRestores_CursorIncarnation` | The same across two restores | pass |
| `Witness_CursorIncarnation_WritesResume` | `Restore_CursorIncarnation`, expecting no event after the restore | violation `NoEventAfterRestore`: writers do resume |

The leader checks the stream name and the sequence, never the epoch. So no
fence marker can stop a publish decided before a restore, and the design
that holds without an operator step racing the writers is
`Restore_CursorIncarnation`. A NATS 2.14 probe backs the two behaviours it
relies on:
- A publish guarded on a sequence read before a restore was accepted after
  it.
- After the journal moved to a new stream name, the same publish expecting
  the old name was refused with `10060 expected stream does not match`.
