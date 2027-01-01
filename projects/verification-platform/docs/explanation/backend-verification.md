# How a backend change becomes verification work

[Documentation](../README.md) · [Event Model](event-model.md) · [Task walkthrough](../tutorial/verification-task.md) · [Work items](../../_TODO.md)

A maintainer changes how Decider NATS reads events after a snapshot. The scheduler's resume code is untouched. Can a removed schedule become active again?

The answer depends on what the store returns to the caller. A proof about replay can remain correct while the caller supplies an incomplete history. The platform should show **which premise changed, who can check it and what would restore confidence**.

The repository already has local checks. This page describes how the proposed platform would connect them. The task IDs, histories and report below are examples. They describe no observed defect or production deployment.

## Register the backend and define the promise

Register the scheduler as the project. Pin its source, build inputs, adapter and broker configuration, approved checks, trust policy and permitted execution environment. Describe the path from an incoming command through the Decider to persisted events and any downstream processor. Include the actual stream key, read boundaries, snapshot policy, append guard and retry behavior. A list of dependencies alone cannot establish how the application uses them.

An author proposes “once removed, a schedule cannot be reactivated.” The reviewer separates the lifecycle guarantee from the fate of work dispatched earlier. For this example the decision point is the **commit of removal** on one retained logical stream. After that commit, no resume may reactivate that identity. A resume that won before removal is a different history.

| Boundary | What the reviewer needs to establish | Evidence and remaining work |
| --- | --- | --- |
| API and command mapping | The request targets the intended schedule and stream. The caller reports the correct outcome | Inspect the [wire conversion](../../../../rsworkspace/crates/scheduler/trogon-scheduler-domain/src/commands/proto_wire.rs). Exercise the actual API boundary separately, including gRPC if used. A valid message alone cannot establish routing or persistence |
| Scheduler Decider | Replay after removal preserves deletion and rejects resume. A paused incomplete schedule can still resume | [Lean projection](../../../scheduler-proof/README.md) under its translation assumptions and [local Hydro scenarios](../../../../docs/how-to/verify-scheduler-with-hydro.md) for finite serialized decisions |
| Decider runtime and store | A decision sees exactly the prefix protected by its write guard. A stale writer cannot commit | [Lean store laws](../../../decider-store-contract/StoreLaws.lean), [bounded TLA+ model](../../../../tlaworkspace/decider-store/DeciderStore.tla) and evidence that the caller uses the correct read and guard |
| NATS adapter and JetStream | Guarded batches commit atomically or conflict. Full reads and snapshot recovery return the winning events | [Rust store contract](../../../../rsworkspace/crates/decider/trogon-decider-runtime/src/store_contract.rs), adapter tests and trace conformance for the tested configuration |
| Durable work and external effects | What happens to a job already dispatched when removal commits? | [Durable NATS models](../../../durable-nats/lean/README.md) cover selected transitions. The [effect policy](../../_PENDING.md#pending-001) and an observed worker or provider test are separate requirements |

The reviewer must also check the **composition argument**. A writer that read before removal must lose its old guard if removal committed first. A writer that reads after removal must see it and reject resume. A writer that reloads after a conflict must decide again against the complete history. Together these cases explain why the rule should hold, provided every write path satisfies those premises. An unchecked bypass or incomplete read leaves the argument open.

## Follow a contested append

Assume A and B both read a paused schedule at position `p10`. The names identify prefixes. Positions can have gaps.

| Moment | Writer A | Writer B | Independent observation |
| --- | --- | --- | --- |
| Read | Decides to remove | Decides to resume | Both read through `p10` |
| Commit removal | Appends removal with `At(p10)` | Still holds its original decision | The stream advances to `pR` |
| Attempt stale resume | | Appends its candidate with `At(p10)` | Conflict. No event from B appears |
| Recover | | Reloads from the paused snapshot through `pR` and decides again | Replay includes removal. Resume is rejected |
| Verify | | | A fresh reader compares full history with snapshot plus suffix. Both yield deletion |

**The subtle failure** occurs if B receives the current position `pR` with an empty suffix. B could then decide from the paused snapshot and append with a current guard. The store could perform the comparison correctly while the application violates its rule. The verifier must inspect both returned history and position. A bounded page that reports the head is insufficient until the caller establishes completeness.

A missing acknowledgement is another branch. Treat the write as unknown, reconcile the original batch against retained history and preserve its original guard. Never convert a timeout into a conflict or retry the old decision with a newer guard. See the [journal recovery argument](architecture.md#prove-once-establish-applicability-per-consumer).

## What can run today?

From the repository root, inspect the catalog entry or run the owning local suite. The [store suite](../../../decider-store-contract/README.md#verify-a-checkout) uses mise, Rust, Python, Docker and everystate. Catalog inspection runs none of the verification tools.

```sh
python3 projects/verification-platform/catalog.py show decider-store
mise run verification:decider-store
```

The [suite launcher](../../../../.config/mise/tasks/verification/decider-store) checks distinct kinds of evidence.

| Check | What it contributes | What would invalidate the result |
| --- | --- | --- |
| Lean | Abstract laws including `staleWritesNothing`, `secondWriterConflicts`, `replayAfterContention` and `timeoutIsAmbiguous` | Wrong theorem inventory, axiom policy failure or missing premises for this caller |
| TLC | Explores the declared writer, read and recovery models. Deliberately broken configurations must expose specific problems | Wrong violation, incomplete search or missing expected witness |
| Rust | Exercises in-memory and JetStream adapters, snapshot replay, conflict handling and selected recovery paths | A required test never ran, actual positions disagree, or the recovered events differ |
| Trace conformance | `everystate conform` checks a captured JetStream execution against the guarded model. The checker must reject a copy missing the winning suffix | Original trace fails, altered trace passes, or checker fails for an unrelated reason |

The existing store fixture races generic batches. It does **not** execute the scheduler story above. The original trace has one committed batch, one conflict and a suffix containing the winning events. The deliberately altered copy must fail conformance with exit code 20. This expected rejection checks the verifier. It is not a finding against JetStream.

The [scheduler proof and Hydro walkthrough](../tutorial/verification-task.md) supplies distinct domain evidence. Hydro's current scheduler harness serializes each decision and fold. It cannot reproduce a stale append between them. The [Scheduler integration test](../../../../rsworkspace/crates/verification/trogon-verification/tests/scheduler_resume.rs) holds the resume append until removal commits. It checks the attempted guard and conflict position on real JetStream, then opens a fresh connection to compare full replay against the paused snapshot and suffix. Dropping the suffix from the comparison must produce a mismatch. A fresh resume must return `CommandError::Decision(DecisionError::Terminal { state, reason: ScheduleTerminalReason::Removed })` without changing history. [Run the test](../how-to/evidence.md#race-a-resume-against-removal) on the exact revision under review.

The launcher currently uses a temporary directory and removes it on exit. A future importer needs an explicit export of the original trace, control, inventories, configuration, checker identities and outcomes before cleanup. Console success alone cannot supply a reproducible receipt. Keep producer checks authoritative and preserve all their required runs.

## How the platform raises a task and checks the answer

Suppose revision R1 has an accepted decision. R2 changes the NATS suffix reader. The impact processor follows its dependencies to the scheduler binding. R1 stays historical. The author pins R2 and an independent reviewer admits its obligations, limits and policy.

| Obligation at R2 | Example desk state | Reason |
| --- | --- | --- |
| Abstract store law | Reusable | Identical theorem and assumptions under an eligible policy |
| Scheduler proof and finite Hydro cases | Reuse candidates | Confirm unchanged input closures and mandatory rerun rules first |
| Adapter conformance | Offered | The changed reader needs current evidence |
| Scheduler race | Run on the changed reader | The generic fixture cannot show which guard the Scheduler used |
| Composition | Waiting | Needs the caller binding and completed adapter evidence |
| Previously dispatched effect | Expert decision | Excluded from the narrower lifecycle claim |

1. **Reserve and offer.** The resolver issues `AuthorizeWork` for an eligible gap under the approved budget. `WorkAuthorized` reserves capacity. A dispatcher issues `OfferTask`. Only `TaskOffered` puts the package on the desk. Repeated notifications use the same work key.
1. **Take and submit.** The holder receives a lease, pinned R2 inputs, an approved producer, required controls, an artifact inventory and a deadline. For the adapter task, submit the run manifest, test inventory, raw trace, control trace and diagnostics by digest. For a suspected failure, include the smallest reproducer and expected versus observed history. `WorkSubmitted` acknowledges custody and ends the lease.
1. **Check independently.** The coordinator records `CheckAuthorized`. The dispatcher requests a new Check for the exact submission. An independent verifier reads back the bytes, checks the pins and runs the approved producer in isolation. A race may choose either winner. Check each trace against the allowed outcomes and require replay of its actual winner. Timestamps and winner IDs may differ across runs.
1. **Return the result.** Use the outcome table below. A task conclusion closes one obligation. The reviewer still needs the complete argument, binding, controls and unresolved objections.
1. **Publish deliberately.** `ClaimAccepted` records the scoped decision. An independent reviewer must separately approve `GuaranteePublished`. A consumer rechecks applicability and freshness before relying on it.

| Verifier observation | Recorded outcome | What happens next |
| --- | --- | --- |
| All required checks and controls match | `ClaimSupportVerified` | Conclude the task when all required slots agree |
| The unmodified reader reproducibly omits a committed event | `CounterexampleVerified` | Preserve the witness against the exact violated clause. Suspend conflicting decisions for review. A reviewer may refute that claim |
| Submitted bytes target a different revision | `SubmissionRejected` | Return work for a corrected attempt if funded |
| A required case or trace is absent from an otherwise valid run | `CheckInconclusive` | Keep the requirement open. Identify the missing observation |
| Docker stops or the checker times out | `CheckInterrupted` | Reconcile the execution, then retry the same submission under a new check identity if funded |

A confirmed defect can motivate a regression case and a correction. Preserve the failing trace, establish that the regression catches it, then evaluate the fix against a new revision. Fund any new task through admission. A failed run cannot create an unlimited retry loop or authorize a code change.

## Read the report after a change

A useful report answers “what can we rely on for this revision?” For example, while the R2 scheduler race is still missing, the platform should show the following.

```text
Scheduler removal / R2                         UNRESOLVED
Changed input     Decider NATS suffix reader
Affected path     Full read → snapshot recovery → scheduler decision
Proved            Conditional store laws under the abstract specification
Model-checked     Guarded protocol within recorded bounds
Observed          Adapter race on the recorded local JetStream configuration
Missing           Scheduler race evidence for this revision of the reader
Available work    Run scheduler_resume on the changed revision
Excluded          Cluster failover, power loss, already dispatched effects
Publication       Blocked pending the binding, composition and review
```

The impact processor follows reverse dependencies transitively. A changed scheduler caller can invalidate its binding while leaving a provider law intact. A withdrawn checker can affect many consumers without any code change. Unknown dependency coverage disables reuse and widens selection. A delayed dashboard cannot authorize current use. Apply the [decision fence](../reference/event-model/views.md#currency-at-the-write-boundary) before acting.

For a different event store, keep the same question and replace the adapter evidence. Establish how the store represents a stream, compares the expected position, commits a batch and reads a consistent prefix. For a different API or worker, replace the routing, acknowledgement and effect evidence as well. Reuse a theorem only where its premises still hold.
