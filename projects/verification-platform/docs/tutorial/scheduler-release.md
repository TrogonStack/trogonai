# Trace a late Resume from design to production

[Architecture](../explanation/system-architecture.md) · [Event Model](../reference/event-model/system.md) · [Run a real local check](../how-to/first-check.md)

Use this as a tabletop exercise. The names below stand for imaginary records, signed packets and digests. Assume the proposed integrations and extra tests exist for the exercise. No production incident, verified deployment or test result is being reported.

## Begin with the observable promise

Put a paused, unfinished schedule on two devices. On the laptop remove it. Let the phone send a delayed Resume. Ask the team to predict both the response and the history.

| Case | Given | When | Then |
| --- | --- | --- | --- |
| Removed | Removal has committed | A fresh Resume reaches this ID | Deleted refusal. The command appends nothing. |
| Still paused | No removal and a reachable unfinished paused schedule | A fresh Resume arrives | One `ScheduleResumed`. Rejecting all requests would fail this case. |
| Competing writes | The phone read paused history at position p and proposed Resume | Removal wins before the phone appends | The old conditional append conflicts. After a complete reread, a fresh decision refuses. |
| Lost reply | Resume committed earlier, then removal committed | The earlier request identity is retried under the native retry contract | Returning the recorded outcome cannot append another resume. Inspect the original identity and suffix. |
| Report already running | An occurrence was dispatched before removal | A report finishes later | Investigate that occurrence separately. This observation alone does not establish a new Resume. |

The promise covers a particular schedule and an ordered history. Capture the last case as an explicit exclusion. Do not guess the cancellation contract.

## Admit the design

The owner registers project `scheduler` under policy `P1`. The product owner exports the reviewed Atlas baseline and the ordered cases as `D1`. The gate manifest lists each mandatory predicate, expected control, allowed method and reviewer. The product owner opens Change `C1`. Its local version is now 1.

An author proposes design claims for the cases and the concurrency protocol. An independent reviewer admits each with finite work allowances. In one branch the team walks the Atlas examples. In another it explores the bounded two-writer model. The deliberately broken guard lets an old proposal through and produces the expected witness. The intended variant must pass within its declared bounds. If the intended variant also fails, decline the design, revise in Atlas and open a successor. Do not give a developer permission to implement an unresolved rule.

For this exercise the reviewer accepts both scoped claims. `ApproveDesign` records `DesignApproved` on C1 at version 2. That decision authorizes a bounded implementation request. It says nothing about an executable yet.

## Turn the example into code

| C1 version | Recorded fact | What the next actor sees |
| --- | --- | --- |
| 3 | `ImplementationRequested` | The Board adapter receives the pinned base, permitted paths, controls, deadline and request key. |
| 4 | `IssueLinked` | A Board issue and its execution work are associated with the request. A duplicate create reply maps to this same link. |
| 5 | `PatchAttemptStarted` | Board has granted a coding task at epoch 4. The Harness receives the approved tools and Sandbox profile. |
| 6 | `PatchSubmitted` | Board accepted the output at epoch 4. A reviewer can fetch the exact patch and replay the base and changed cases. |
| 7 | `SourceAccepted` | The reviewed integrated revision is `S1`. Every implementation requirement uses its actual source closure. |

Inject a failure at version 3. Board has created the issue but the reply was lost. The adapter must recover a unique match by the external request identity or leave the link unresolved. No second issue should appear. At version 5 an expired Board epoch cannot hand in a new patch. If the change is returned, a new Board grant is required.

The intended implementation preserves the position used for the original decision. A failed append causes a complete reread before any new decision. If the existing base is already correct, use an independently reviewed broken variant to demonstrate that the test detects the defect. Never report that control as a bug in the original base.

## Watch independent work converge

Open the candidate view for S1. Each row has its own source, binding, outcome and reason for any missing work.

```text
Implementation review     C1 / D1 / S1                    P1
  Source-linked replay    applicable with binding B       decision pending
  Finite orderings        missing local Hydro receipt    Task H offered
  Contested append        snapshot plus suffix           check in progress
  Owner checks            exact integrated revision      passed
  Candidate               blocked                        H and append pending
```

Follow the [worked Task H history](verification-task.md#read-the-events-in-order). Suppose the resolver committed `WorkAuthorized` and then lost its wakeup. A scan finds the unmatched authorization, offers H once and reserves no additional budget. A local contributor submits the package. A different approved verifier reproduces the finite inventory. A successful check closes that slot. The independent reviewer still needs to accept the scoped claim.

In parallel the [JetStream test](../explanation/backend-verification.md#follow-a-contested-append) captures the stale write and the complete winning suffix. A broken reader that drops the removal must trip the oracle. A serialized Hydro pass cannot discharge this requirement. If the implementation fails, return the patch, bind the successor source and reevaluate affected inputs.

For the successful path assume both branches and the required controls now satisfy their reviewers. The accepted decisions and binding B qualify for D1 and S1. `CandidateConfirmed` records candidate `K1` at C1 version 8. The reviewer may independently publish an eligible guarantee for reuse. The release operator still needs a target-specific decision.

## Deploy the exact artifact

Choose a native Scheduler target `reports` at generation 7. Its previous artifact is `A0`. The release operator requests release `R1` with K1, expected generation 7 and the observed baseline. The builder records artifact `A1`. A separate checker verifies the actual binary, platform image, command cases, journals, old events and configuration. The release owner approves R1 for this target and expiry only.

| Generation 8 | Evidence required before the next action |
| --- | --- |
| `DeploymentStarted` | Generation 7 matched. A competing release expecting 7 must reload and obtain a suitable approval. |
| `ApplyAuthorized` | The adapter respects the generation fence, drains prior writers and starts the pinned process with customer ingress, timers and delivery isolated. |
| `ActivationObserved` | The observer confirms the loaded bytes, configuration, instance, route and isolation. A successful upload is insufficient. |
| `ProbeRecorded` for each slot | Use disposable schedules and a dedicated sink. Verify deleted refusal, no extra event, valid paused resume, access denial and stale generation protection as required by the plan. |
| `TrafficAuthorized` | Current pins, probes, policy, expiry and holds permit opening the route and enabling the assigned timer owner. |
| `DeploymentCompleted` | Read back the serving route, sole writer, live artifact and health window. A missing observation leaves the generation incomplete. |

Try losing the response after enabling traffic. `DeploymentOutcomeUnknown` freezes progress. Look up the original operation. A verified live readback can finish the same generation. A mismatch requires containment. Never run the cutover again merely because the client timed out.

For the [WebAssembly alternative](../reference/event-model/delivery.md#adapter-contracts), start with a separate candidate plan and artifact. The Decider host loads a checked component into Wasmtime. Prove which process owns recurrence and dispatch before treating this arrangement as a complete Scheduler. Do not install both writers against the same live history.

### Race the approval against a withdrawal

Rewind the exercise to the review of R1. Have the reviewer read an eligible packet. Before the writer publishes the approval, have the owner withdraw one of its receipts on the Project subject. The Release version has not moved. The last matching **project** sequence has. JetStream must reject the prepared publish. Reload the project, evaluate again and return the reason the approval is now blocked. R1 cannot start generation 8 on that evidence.

Swap the order. If approval won and its response was lost, the release owner can still recover that approval. The withdrawal now prevents activation under the old packet. Compare the [ordered histories](../reference/event-model/journal.md#withdrawal-against-approval) and [run the guarded and broken models](../reference/event-model/validation.md#jetstream-transaction-checks). Continue the original successful path below with current evidence.

## Follow a report, then investigate an anomaly

A different active schedule records occurrence 7. Its subscriber records the fixed input once. Lose the acknowledgement and deliver the same occurrence again. The report service must return its receipt. For the [wasmCloud path](../reference/event-model/production.md#report-execution) reconcile execution associated with the lease creation. For Kubernetes track command execution separately from allocation. Output, receipt and cleanup each need their own evidence.

Now suppose a customer reports that the removed schedule ran again. Distinguish the late report, a retry of a previously accepted request and a **new** resume after removal. Follow this adverse branch only if the authoritative suffix actually shows the third case.

1. A trusted observation binds the offending request to A1 at generation 8. `FindingRecorded` on `F1` establishes a provisional hold. Triage confirms an affected decision and target. Open claim review and halt generation 8. Confirm containment only after all relevant operations settle and old writers are fenced.
1. The team derives a synthetic failing sequence. A data reviewer approves the exact example and audience. Confirm the new Atlas example, then the Board link. A lost Board response leaves only that destination pending.
1. Reserve successor `C2` by superseding C1. The product owner opens C2 with the new baseline, F1 and both receipts. Repeat the design and source checks. Preserve unchanged, applicable evidence. Keep disputed premises out of the replacement argument.
1. Build and check corrected bytes `A2` in isolation. While the target is held, require an explicit remediation authorization for F1's current evidence revision, exact replacement release, generation 8 baseline and expiry. Any other applicable hold must also permit this action. The release owner must still approve.
1. Generation 9 requires fresh probes and observed service. Restoring A0 instead would require a fresh rollback release and evidence that A0 can read every intervening event. Preserve the committed history either way.
1. An independent reviewer checks claim dispositions, containment, service recovery, the regression, disclosure receipts and outstanding effects. Only then can `FindingResolved` close F1. It cannot restore the withdrawn guarantee or settle another finding.

The final audit should let a reader start at the request and recover the serving generation, artifact, release, source, accepted claims, original design and corrected example. If any link is missing, label that part of the account unknown.
