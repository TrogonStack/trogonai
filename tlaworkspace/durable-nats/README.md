# Durable NATS protocol checks

These TLA+ models explore bounded interleavings from the
[lifecycle specification](../../projects/durable-nats/docs/lifecycle-spec.md).
Each configuration checks one projection of the protocol. Their state spaces
are separate. The results establish no Rust refinement, Lean theorem, or
live JetStream or Connect behavior.

## Run the check

From the repository root, with mise and Docker available, run

```sh
mise run --skip-tools check:durable-nats-tlc
```

The [runner](../../.config/mise/tasks/check/durable-nats-tlc) verifies the
SHA-256 of tla2tools 1.7.4 (TLC 2.19), uses the digest-pinned Temurin image
from the workspace TLC check and runs breadth-first search with one worker,
seed 1 and fingerprint polynomial 0. The finite scenarios allow quiescence,
so TLC deadlock reporting is disabled. The Rust replay uses the repository
Rust toolchain, protoc 36.2 and the locked durable-nats dependencies.

Set `TLC_VERBOSE=1` on the same command to print each full counterexample,
including the liveness cycle. To explore a single configuration, run
`mise run --skip-tools tla:check tlaworkspace/durable-nats/Race.cfg`.
That workspace command uses parallel workers and skips the Rust replay.

## Configuration reference, version 1

The passing configurations exhaust the reachable states at these bounds.
Control runs stop at the requested violation. The dedicated check requires
TLC exit 0 for success, 12 for the named invariant and 13 for the temporal
failure. A `Witness_` configuration negates an allowed behavior so that a
counterexample demonstrates reachability in the unmodified model.

| Configuration | Distinct states | Checked behavior |
| --- | ---: | --- |
| [Race](Race.cfg) | 321,170 | Conditional saves, deadline safety, takeover, immutable records and settlement sequences |
| [History](History.cfg) | 29 | Terminal replies remain visible across a crash and replacement |
| [Delivery](Delivery.cfg) | 142 | Commit before effect, single settlement, retained intent and eventual drainage |
| [Replicated](Replicated.cfg) | 502 | Stale revisions are retried under both NATS refusal codes, for saves and outbox clears |
| [Child](Child.cfg) | 53 | A remote child's lease goes to its target worker, and only a crash lets it expire |

### Origin races

[Lifecycle](Lifecycle.tla) starts with one origin, one acquired task, its
pending root and an external promise. Either engine can accept either
worker's requests. Each engine can pause with one cached snapshot and a
proposed operation. The replica can retain an old revision or copy the
authoritative head. A save must match the head revision, including when
only the external promise changed. A conflict drops the proposal. A retry
loads and samples time again.

- Revisions range from 0 through 4. The root can time out or resolve.
  The external promise can resolve independently and has no modeled timeout.
  Retention covers the whole run. The monitor remembers the first state,
  value, settlement time and sequence for each record. New settlements
  receive 1 then 2 within this origin.
- Task version 1 has a lease due at tick 1. A matching wake can revoke
  it then, leaving the version unchanged. Worker 1 can still fulfill
  until revocation commits. Reacquisition installs worker 2 at version 2.
  Its lease extends beyond the root deadline at tick 2. The worker names
  represent version holders. This abstraction assumes no forged current
  version and asserts no independent PID check on fulfillment.
- Broker time ranges from 0 through 2. The engines' wall clocks run one
  tick ahead and behind. Local elapsed time advances at the broker's rate.
  Accepted samples lag by 0 or 1 tick. A lost probe disables new loads on
  that engine. A leader change from 1 to 2 invalidates both samples.
  In-flight decisions retain their sampled time. No early expiry or lease
  revocation depends on samples giving a lower bound and broker time
  remaining nondecreasing across leadership changes. A lower bound can
  delay expiry. The model gives no upper bound on that delay.
- Fencing, conditional writes and retention depend on serialized revision
  checks and durable records, independently of clock accuracy. Rejected
  requests with no durable effect are stuttering steps. Counter exhaustion,
  legacy unnumbered records, renewals and cross-origin routing are outside
  these bounds.

Compare [deadline sampling](../../projects/durable-nats/src/clock.rs),
[conditional saves](../../projects/durable-nats/src/pipeline.rs) and
[task transitions](../../projects/durable-nats/src/tasks.rs).

### Client history and simulator replay

[ClientHistory](ClientHistory.tla) follows one promise from revision 1
(pending) to revision 2 (resolved). After a settlement reply, the writer
crashes and a cold replacement handles two non-overlapping reads. The
clients alternate between NATS and Connect in either direction. The
replica can catch up at any step after commit and must catch up before the
last read. The safety rule depends on authoritative reads and retained
commits, with no timing assumption.

The stale reader uses the replica on a cold cache. `TerminalHistory` checks
every prefix. `RecoveredHistory` deliberately waits for the last read and
then checks the whole history. The runner extracts the latter counterexample's
events from TLC and requires an exact match with [the trace](../../projects/durable-nats/tests/fixtures/tlc-stale-read.jsonl).

The [Rust test](../../projects/durable-nats/tests/tlc_history_test.rs) uses
`SimEngine` for create and settle, snapshots both states and drops the writer.
The replacement uses `load_origin` and the promise handler with a test storage
adapter. Returning the lagging snapshot for an authoritative lookup produces
`resolved → pending → resolved`. Honoring the lookup preserves the complete
terminal record on both reads. The revisions label the snapshots. Transport
names identify client observations in the trace. Replay runs in process and
does not send wire requests or test the production cache.

### Outbox recovery

[Outbox](Outbox.tla) models one due wake, one duplicate, one retained
settlement and one listener intent. Saving, receiving or losing the save
acknowledgement, delivering or dropping the reply, sending and clearing
are separate steps. Recovery can send even if the caller never saw success.
A failed clear makes the intent retryable after the abstract lease expires.
The send count saturates at 2, representing two or more copies.

The safety rules require an atomic settlement and intent write. They do
not depend on clocks, acknowledgement delivery or fair scheduling.
`Drains` requires eventual stable broker recovery and weak fairness for
recovery, sending and clearing. Once recovered, clears cannot fail. A
continuously eligible retry must eventually run. Lease expiry and scanning
are folded into retry eligibility. Permanent outages, stopped recovery
workers and end-to-end listener delivery are outside that guarantee.
Compare [outbox recovery](../../projects/durable-nats/src/recovery.rs) and
[terminal race tests](../../projects/durable-nats/tests/terminal_outcome_race_test.rs).

### Conflicts on a replicated stream

[Lifecycle](Lifecycle.tla) assumes an engine recognizes every conflict.
[Conflict](Conflict.tla) checks that assumption. Two engines each save a
request and then clear their outbox entry on one origin. The stream holds one
write in flight. While it does, NATS refuses another write to the key with
code 10164. A revision behind the committed head gets 10071. When both apply,
either code can come back.

- A refused engine reloads the committed head, which can still be the
  revision that was just refused. It gives up after 2 retries, standing in
  for the engine's budget of 16.
- A save may fail, and a clear may strand its entry until the outbox lease
  expires, only when that budget is spent. `Mutant_UnknownCode` and
  `Mutant_StrandedClear` recognize 10071 alone and break each rule on the
  first refusal.
- Recognizing the code must not relax the condition on the write.
  `Mutant_Unconditional` retries without it and overwrites a commit.
- Leader changes, lost acknowledgements and backoff times are outside these
  bounds.

Compare [error classification](../../projects/durable-nats/src/state_blob.rs),
the [Lean proof](../../projects/durable-nats/lean/Conflict.lean) and the
[broker test](../../projects/durable-nats/tests/replicated_conflict_live_test.rs).

### Remote child handoff

[Handoff](Handoff.tla) follows one child from a parent's `promise.create` to
fulfillment by the worker its target names. Creation commits the child and its
offer together. The parent can crash and replay, and the target can crash
while it holds the lease, twice in total.

- `HolderRunsChild` and `ExpiryNeedsCrash` say who may hold the lease and when
  it may expire. `Mutant_CallerLease` and `Mutant_IdleLease` add a
  `task.create` from the parent, which takes the lease and then suspends.
- `Runs` alone does not catch that fault. Expiry returns the child to its
  target, so the child still finishes, a full lease late. A liveness rule
  accepts any finite delay.
- `Mutant_Unoffered` commits the child without an offer. It shows that the
  handoff depends on `promise.create` making the offer.
- Offer redelivery, version routing and cancellation are outside these bounds.

Compare [child creation](../../projects/durable-nats/src/promises.rs) and the
[SDK handoff test](../../projects/durable-nats/sdks/ts/test/remoteHandoff.test.ts).

### Counterexample reference

These counts are from the single-worker check with the version 1 bounds.
Parallel exploration can reach the same violation after visiting a different
number of states. The configuration links select the fault and the property
to replay.

| Configuration | Distinct states | Evidence in the trace |
| --- | ---: | --- |
| [Mutant_BlindSave](Mutant_BlindSave.cfg) | 233 | A write from the old replica overwrites the sibling commit. |
| [Mutant_WallClock](Mutant_WallClock.cfg) | 146 | The fast clock reaches deadline 2 at broker tick 1. |
| [Mutant_EarlyWake](Mutant_EarlyWake.cfg) | 89 | A wake revokes version 1 at tick 0. |
| [Mutant_OldWake](Mutant_OldWake.cfg) | 11,900 | The version 1 wake revokes version 2. |
| [Mutant_StaleOwner](Mutant_StaleOwner.cfg) | 11,893 | Worker 1 fulfills after version 2 commits. |
| [Mutant_Rewrite](Mutant_Rewrite.cfg) | 884 | A retry changes the retained value. |
| [Mutant_Renumber](Mutant_Renumber.cfg) | 884 | A retry replaces the original sequence. |
| [Mutant_ReuseSeq](Mutant_ReuseSeq.cfg) | 259 | The sibling reuses sequence 1. |
| [Witness_Fulfillment](Witness_Fulfillment.cfg) | 146 | Worker 1 fulfills at the lease deadline. |
| [Witness_Takeover](Witness_Takeover.cfg) | 11,882 | Revocation commits first and worker 2 fulfills. |
| [Mutant_StalePrefix](Mutant_StalePrefix.cfg) | 13 | The first replacement read returns pending. |
| [Mutant_StaleRead](Mutant_StaleRead.cfg) | 17 | A later resolved read leaves the bad prefix visible. |
| [Mutant_Premature](Mutant_Premature.cfg) | 3 | A notification leaves before settlement. |
| [Mutant_Resettle](Mutant_Resettle.cfg) | 4 | The duplicate wake settles again. |
| [Mutant_Forget](Mutant_Forget.cfg) | 8 | A clear loses the only unsent intent. |
| [Mutant_Strand](Mutant_Strand.cfg) | 82 | A failed clear strands the intent forever after recovery. |
| [Witness_Duplicate](Witness_Duplicate.cfg) | 118 | A lost reply and failed clear lead to a second send and successful clear. |
| [Witness_AckLoss](Witness_AckLoss.cfg) | 51 | A duplicate wake and lost save acknowledgement still allow drainage. |
| [Mutant_UnknownCode](Mutant_UnknownCode.cfg) | 11 | A save refused with 10164 fails without a retry. |
| [Mutant_StrandedClear](Mutant_StrandedClear.cfg) | 53 | A clear refused with 10164 leaves its entry to the outbox lease. |
| [Mutant_Unconditional](Mutant_Unconditional.cfg) | 59 | A retry without its revision overwrites the write that was in flight. |
| [Witness_InFlight](Witness_InFlight.cfg) | 240 | A request refused with 10164 still commits and clears. |
| [Mutant_CallerLease](Mutant_CallerLease.cfg) | 3 | The parent acquires the child it just offered. |
| [Mutant_IdleLease](Mutant_IdleLease.cfg) | 10 | The child's lease expires with no crash. |
| [Mutant_Unoffered](Mutant_Unoffered.cfg) | 9 | The child stays pending because nothing offers it. |
| [Witness_Rescue](Witness_Rescue.cfg) | 35 | Expiry hands a crashed target's child to a new acquisition. |
