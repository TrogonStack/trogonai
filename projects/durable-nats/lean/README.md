# Durable NATS lifecycle proofs

Lean proves properties of hand-translated transitions for the
[lifecycle contract](../docs/lifecycle-spec.md). **Equivalence to Rust remains
unproved for every group.** Keep this evidence separate from TLC model
checking, Rust test results and [release evidence](../docs/release-gate.md).

## Run the check

From the repository root, run

```sh
projects/durable-nats/lean/check.sh
```

The [launcher](check.sh) uses mise to select Python 3.14.5 and Lean 4.34.0.
The [verifier](verify.py) checks the Lean compiler commit, reads only Init
from the toolchain and compiles the proofs from source. No broker or Rust
build is needed. Save stdout with the tested checkout revision for CI evidence.
A nonzero exit invalidates the run.

The [inventory](inventory.py) gives the reviewed Rust revision, SHA-256 of
each complete file, theorem names and Rust declarations for each group.
The verifier checks the working tree against those hashes and declaration
names, even in a shallow checkout. For a change, compare each affected
function and its callers with the transition and assumptions below. Review
the corresponding Rust tests, amend the proof and mutation where needed,
then update the revision and digests together. A matching digest establishes
file identity. The revision label records the review base and does not
require Git history at runtime.

Each theorem must have a Lean axiom report. Only the standard
`propext`, `Quot.sound` and `Classical.choice` axioms are allowed. The
check rejects proof placeholders, unexpected commands, inventory drift
and warnings. Each [control](controls.py) first proves a closed example
on the original transition. A changed transition must then fail the named
proof and make Lean's `decide` report that same example false. A parser
error, a missing witness or an unrelated failure alone fails the check.
Only the unused simplification argument lint is relaxed for mutations.

## Theorem coverage and correspondence gaps

### [Settlement](Settlement.lean)

- **Retention** uses induction over any finite history of successfully
  committed settlements on one retained origin. Equality covers terminal
  state, opaque value, optional settlement time and optional sequence.
  An unnumbered legacy terminal stays unnumbered. A pending record that
  already has a number preserves it. Validated outcomes are terminal and
  the value string stands for a lossless encoding. The caller supplies
  the pending guard. [settle_promise](../src/promises.rs) itself writes
  state, time and value even on an unguarded repeat. Direct callers,
  cancellation, compensation, deletion, restore and reuse need separate
  review.
- **Allocation** models a single [origin counter](../src/store.rs).
  Each fresh unnumbered settlement gets the next number, including an
  expired create represented as a fresh slot. Two successful allocations
  strictly increase across any intervening history. Existing numbers must
  already fit the origin high-water mark for global uniqueness. There is
  no ordering across origins. At `u64::MAX`, allocation returns no successor
  in Lean. Rust's checked increment panics through `expect`. This assumes
  no partial attempt commits and gives no recovery guarantee.
  A zero counter is not serialized and reads back as zero, so the stored
  form is not part of this model.
- **Expiry** proves deadline priority and the ID tie break for a pair of
  due entries, in either input order for a tie. IDs are ranks in Rust
  string order. The model assumes distinct pending entries, enough counter
  space for successful assignments, and Rust's tuple sort and due-set
  selection. It does not verify the library sort or callback side effects.

Compare the [sequence tests](../tests/settlement_sequence_test.rs) and
[record compatibility tests](../tests/record_compat_test.rs).

### [Lease](Lease.lean)

- **Revocation** projects one task and lease-type wake. Early or obsolete
  deliveries leave the acquisition unchanged. An exact due wake returns
  the task to pending at its current version and rejects old fulfillment.
  Rearming, publication and retry scheduling are outside the projection.
- **Ownership** assumes admitted acquisition, a pending live root, a valid
  same-ID settlement action, no compensation refusal and no signed version
  overflow or reuse. Fulfillment may win even at a due lease deadline.
  A following wake cannot revoke that winner. After revocation and takeover
  the former owner's version fails even if the PID repeats.
  [TaskFulfillData](../src/protocol.rs) carries no PID. A caller with the
  current version cannot be distinguished by identity here. This proves
  version fencing only. The commit orders assume atomic origin saves and
  re-evaluation of losing requests, with no external-effect guarantee.
- **Handoff** takes one pending offer. The first acquisition wins it, whoever
  asks, and every later acquisition at that version is refused until the
  lease ends. So a caller that acquires a child it will not run blocks the
  target worker for the whole lease. The
  [handoff model](../../../tlaworkspace/durable-nats/Handoff.tla) shows no
  caller does. Lean does not check the SDKs.
- **ID reuse** models one [eviction](../src/retention.rs) and subsequent
  acquisition from the new version floor. An old offer or lease at or below
  the removed task's version cannot acquire or fulfill the new task. The
  model assumes the floor survives storage and both increments fit. Rust
  retains families too close to the version limit to allow both increments.

Compare the [handlers](../src/tasks.rs) and
[task state-machine tests](../tests/task_state_machine_test.rs) with the
[retention regressions](../tests/settled_run_retention_test.rs).

### [Conflict](Conflict.lean)

- **Conflict** covers the refusal of one conditional write. Codes 10071 and
  10164 are conflicts and no other code is, so an unrelated refusal still
  fails at once. A save that meets only conflicts commits when a write is
  accepted within its budget, and otherwise ends exhausted. The model reads
  the code directly, while [Rust](../src/state_blob.rs) finds it in the error's
  source chain. The [broker test](../tests/replicated_conflict_live_test.rs)
  covers that lookup. `clear_published` gets its first attempt outside the
  counted loop, so its budget is one larger. Backoff, reload errors and
  payload-limit retries are outside the projection.

### [Clock](Clock.lean)

- **Receipt** uses [DeadlineSamples::now](../src/clock.rs). Let the
  broker stamp precede receipt on the same authority. From receipt to
  observation, local monotonic nanoseconds must advance by a nonnegative
  amount no greater than the broker's advance. The epochs and fractional
  millisecond phases may differ. Broker Unix timestamps are nonnegative
  and the conversions to signed milliseconds must fit. Flooring both
  local readings can add a fractional tick. Adding `max(0, age - 1)`
  milliseconds to the floored stamp with signed saturation gives a lower
  bound on floored broker time. For example, local time advancing from
  999999 to 1000000 ns while the broker moves from 10000000 to 10000001 ns
  makes the old rule report 11 ms when the broker still reads 10 ms.
  Faster local drift, broker rollback and undetected authority changes
  violate the assumptions.
- **Availability** checks saturated age and round trip against the exact
  inclusive ranges 0 to 65000 ms and 0 to 1000 ms. A rejected uncertain
  probe preserves a previous precise probe subject to its own age limit.
  The estimate concerns workflow deadlines only.
- **Installation** abstracts a single [probe loop](../src/clock_sync.rs).
  Authority identifies stream creation time and leader. An observed change
  or loss invalidates the sample. A detected suspension changes the wake
  counter, clears the sample and prevents installation even in the same
  millisecond. Assume no counter wrap, no concurrent replacement sample,
  no undetected intervening change, and a correctly paired revision and
  timestamp. Suspension detection and cluster timing remain external.
- **Retry** projects one failed compare-and-set and the next dispatch on
  NATS or Connect. Expiry includes exact equality. A retry uses the reading
  after reload, including loss of clock availability. Resampling means
  another deadline read and need not start a network probe. The
  [pipeline](../src/pipeline.rs) must discard the failed attempt, reload,
  and supply the new reading. Read-only request kinds drop cached origin
  state before the first attempt, so a read begins from fresh state and the
  projection starts at the reload. Lean does not verify async control flow,
  transport errors or the [Rust conflict fixture](../src/pipeline/deadline_tests.rs).
