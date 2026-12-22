# System acceptance review

[Event Model](system.md) · [Verification scenarios](scenarios.md) · [Worked history](../../tutorial/scheduler-release.md) · [Delivery work](../../../_TODO.md#deliver-a-reviewed-change)

**The design passes review with warnings.** The proposed decisions, local state, inputs, outcomes, readers and recovery paths are specified for the Scheduler workflow. These are acceptance specifications. They provide no runtime certification, formal proof of the platform or authorization to deploy. A live path remains disabled until its owner demonstrates the applicable checks below.

## Read a specification

Use each decision row in [verification](streams.md), [Change](change.md), [delivery](delivery.md), [production](production.md) and [operational histories](journal.md#delivery-and-evidence-maintenance) as a pair of fixtures. Fold the Given history into the state for the named command, validate the actor and inputs and compare the exact recorded payload. Change just the condition in the rejection column and require no new domain event, pending delivery or privilege. For project commands distinguish a [final refusal receipt](journal.md#record-forms) from an admission failure or an internal append conflict. An observed failure recorded as a domain outcome still commits its own fact. The existing Scheduler can emit a batch or a typed refusal under its own contract.

Apply these additional cases to every proposed command.

- Omit a required field, use the wrong tenant, principal class or parent revision, then replay from empty history. Check refusal and absence of information leakage.
- Supply a stale local version, an expired authorization, an unreadable required object and an unknown required event type separately. Require a specific failure or a blocked decision.
- Repeat the same accepted intent after a lost reply. Recover the same receipt. Change one semantic field under that ID. Reject it even if the original caller still holds authority.
- Race competing decisions, deliver notifications twice and out of order, rebuild projections with the executor disabled, then enable a live scan. Compare accepted versions, deduplicated effects and unresolved operations against a single ordered history.
- Check every read contract with an empty, current, lagging, contradictory and access-restricted source. A view that lacks a contiguous prefix must display that limitation.

## JetStream transaction checks

The [write contract](../coordination.md#write-algorithm) orders decisions over one project. Use the [withdrawal history](journal.md#withdrawal-against-approval) to check the model, the broker and the application separately. An expected counterexample demonstrates that a test can distinguish a specific defect.

### Bounded decision model

Run the [TLA+ model](../../../../../tlaworkspace/verification-journal/VerificationJournal.tla) from the repository root. The runner checks each configuration against its declared expectation.

```sh
mise run --skip-tools tla:check tlaworkspace/verification-journal/*.cfg
```

| Configuration | What changes | Observed TLC result |
| --- | --- | --- |
| [ProjectGuard](../../../../../tlaworkspace/verification-journal/ProjectGuard.cfg) | Compare the complete project prefix. Store decision, receipt and intent together. | 16 distinct states. No stale approval, duplicate command result, mismatched receipt or missing intent. The request terminates under weak fairness. |
| [TargetOnly](../../../../../tlaworkspace/verification-journal/TargetOnly.cfg) | Compare only the Release history. | `NoStaleApproval` fails. Withdrawal on Project can precede the prepared approval. |
| [RefreshAfterLoss](../../../../../tlaworkspace/verification-journal/RefreshAfterLoss.cfg) | Refresh the head after a lost reply and skip result lookup. | `OneResultPerCommand` fails. The original request can commit twice. |
| [SplitIntent](../../../../../tlaworkspace/verification-journal/SplitIntent.cfg) | Allow the approval record to omit the obligation to evaluate rollout. | `IntentMatchesDecision` fails at the first incomplete approval. |
| [WitnessRecovery](../../../../../tlaworkspace/verification-journal/WitnessRecovery.cfg) | Ask whether recovery of an approval after withdrawal is unreachable under the correct protocol. | `NoRecoveredApproval` fails as intended. This is a witness for the valid order approval, lost reply, withdrawal, original result recovered. |

The model starts with one eligible release. It explores one approval command, an independent withdrawal and at most one lost publish reply. The length of the abstract journal represents equality of matching heads. It assumes a complete retained prefix and atomic conditional append. It does not model JetStream internals, broker deduplication, provider calls or the rest of the release workflow.

### Work and publication races

The [work model](../../../../../tlaworkspace/verification-journal/VerificationWork.tla) starts with an admitted claim. Two 40-minute requests compete for 60 minutes. Two contributors can take the funded task over at most two lease generations. The clock ranges from 0 through 3. A writer can pause before submitting a decision. The model combines independent verification and acceptance in one event.

Run `python3 projects/verification-platform/evidence.py run journal-tlc` locally. The receipt records both guarded configurations, the named controls and each state count. Check the control name before interpreting a counterexample.

| Configuration | Expected observation |
| --- | --- |
| `WorkGuard` | The funded work fits the allowance. Only the current lease permits a submission. Rebuilding the queue dispatches nothing. |
| `SlotOnly`, `HolderOnly` | A narrower comparison permits overspending or simultaneous holders. |
| `ObsoleteTimer`, `InclusiveEnd`, `IgnoreGeneration` | An old timer expires a renewed lease, a submission arrives at expiry, or a former generation submits work. |
| `IdOnly`, `RecheckExpiry` | A changed request receives an old receipt, or an identical late retry loses it. |
| `ClaimOnly`, `DispatchOnReplay` | A stale approval survives withdrawal, or replay dispatches pending work. |
| `WitnessTakeover` | The correct protocol can renew a lease, expire it, accept a replacement, publish, withdraw and recover the original submission receipt. This is a reachability witness. |

### Journal transition laws

Run `python3 projects/verification-platform/evidence.py run journal-lean` to check the [Lean model](../../../Journal.lean) and retain its axiom reports. A matching retry must recover its original receipt even after later writes. Reusing a command ID with different intent must produce a conflict. A second reservation must fit the remaining allowance. A submission must arrive before expiry, and a timer must match both the generation and the current deadline. A withdrawal blocks publication for the required pin even after unrelated appends.

The model uses a complete newest-first list, authenticated input, natural numbers for time and budget, and one required evidence pin. It assumes other admission checks have passed. The laws describe those guards in isolation. Run the native tests separately to check the Rust implementation against JetStream.

### Production decisions over Hydro orders

Run `mise run --skip-tools verification:proof-orders` locally. [Hydro enumerates the client orders](../../../../hydro-verification/README.md#check-proof-funding-and-lease-races). The [Rust test](../../../../../rsworkspace/crates/verification/trogon-verification/tests/proof_orders.rs) pairs the funding and expiry orders and applies them to the platform's proof decisions. Every accepted event must replay to the same view and pending commands. Missing or repeated orders fail the run.

This checks the budget, holder, timer and lease generation guards in the bounded work example. The decision tests omit the JetStream writer and provider dispatch. For an actual restart, [exercise the project journal](../../how-to/run-platform.md#check-recovery-of-proof-submissions) separately.

### Isolated broker checks

Use a disposable account and fresh file-backed stream with the [journal subjects and retention settings](../coordination.md#channel-and-storage-contract). Pin the server version and capture the publish acknowledgements, stream state and matching messages. Omit `Nats-Msg-Id`. The following checks ran against NATS Server 2.14.10 with illustrative payloads.

| Setup and action | Observed result |
| --- | --- |
| One replica. Commit a withdrawal before the prepared approval on a different demo subject. Then write another project and publish a fresh demo decision using the withdrawal sequence. | The other project caused no conflict. The project comparison rejected the stale approval with error 10071. A control comparing only the Release subject admitted it. |
| One replica. Release two writers together against different subjects from the same project head. Repeat 40 times and restart with the same store. | Exactly one success per pair. All 47 records survived a clean restart. A stale comparison failed and a fresh write received sequence 48. |
| Three replicas on separate loopback processes and stores. Seed one record and run 40 pairs through different servers. Send a withdrawal and disconnect without reading the reply. | One success per pair. The withdrawal was readable at 42 and the stream reported both followers current. |
| Stop the current stream leader cleanly after replication. Wait for a new leader. Resend the withdrawal and submit the old approval each guarded on 41, then a fresh decision guarded on 42. | The new leader retained the withdrawal. Both stale attempts returned 10071. The fresh record received sequence 43. |

These runs exercise the broker comparison and orderly recovery on one machine. The broker treats event names as bytes. The application must decide what a withdrawal means and recover the caller's receipt. An orderly election after replication gives no evidence about a partition, simultaneous crashes, storage loss or a write interrupted before replication.

### Local implementation tests

[Run the platform suite](../../how-to/run-platform.md) to exercise the application against a disposable broker. The suite covers competing appends, replay, refusal and retry identity, independent review, queued delivery, a compiled Scheduler component and a finding after release. The [authority tests](../../../../../rsworkspace/crates/verification/trogon-verification/tests/authority.rs) inject acknowledgement loss. The [broker tests](../../../../../rsworkspace/crates/verification/trogon-verification/tests/jetstream.rs) cover a three-replica election and full storage. Neither substitutes for qualification of live provider permissions, network partitions or backup restoration.

### Adapter acceptance cases

Run these against the implemented writer and processors before enabling the shared profile. Preserve the ordered records, raw acknowledgements, command results, replayed state and provider readback for each case.

| Given and intervention | Required result |
| --- | --- |
| Broker ignores the comparison override, the project filter excludes a record kind or a client can publish directly | Fail the capability or permission check. Keep writers disabled. A single target check is insufficient. |
| Project positions 20 and 22 with 21 missing, wrong predecessor digest, unknown incarnation or no quorum | Block new decisions and dispatch until the prefix and authority are verified. A gap solely in physical sequences occupied by another project is valid. |
| Approval reply lost, evidence withdrawn, consumer and caches removed, broker duplicate window elapsed | Recover the original approval and its identity on every retry. Verify that the journal contains only one result for the command. Suppress deployment. Reject changed intent under the same ID. |
| Two registrations, two competing budget reservations or two commands with the same target version | Recompute after the winner. Preserve the original caller precondition. No duplicate registration, overspend or silently rebased change. |
| Withdrawal, hold or grant expiry competes with admission or dispatch | Recheck the ordered restriction and the trusted decision time. Do not issue a new grant under a hold. Reject expired dispatch independently at the target. |
| Cleanup races a new object reference | Only one wins at the old head. A live pin blocks retirement. Prior retirement blocks reuse of the generation. |
| Publisher crashes before notification or worker loses the provider reply | Recover pending work from the record. Reconcile any started attempt by operation key before redelivery. Unknown effects remain visible and blocked. |
| Stream fills, a quorum is lost during publish or a restore omits an acknowledged record | No eviction or assumed success. Reconcile ambiguous results, fence old publishers and keep an incomplete restore read-only. |

## Field origins and destinations

The [verification field matrix](scenarios.md#field-traceability) covers the inner cycle. This table covers the handoffs around it. Follow each reference to the event payload and the referenced immutable record. Rebuilding a decision must never require reading a mutable branch, issue title or current host alias.

| Source and verification | Captured field group and first consuming fact | Who reads it and why |
| --- | --- | --- |
| Authenticated edge, command writer and store | Scope, subject, actor, delegation, schema, intent, cause, correlation, issuer times, event ID, local version and project position in the envelope and receipt | Authorization, deduplication, replay, audit and projection checkpoint. Transport tracing cannot assert identity. |
| Journal writer and JetStream | Command digest, original guard, predecessor sequence and digest, project position and result in each record. Broker assigns physical sequence and storage time. | Rebuild the project prefix and return a prior receipt without reauthorizing its effects |
| Issuing decision, dispatcher and reconciler | Work descriptor, operation key, attempt, fence proof and provider receipt from `DeliveryStarted` through `DeliverySettled` | Work queue and observation handler separate an unknown send from a confirmed outcome |
| Evidence service and retention processor | Verified generation, digest, length and retention obligations in references, then eligibility proof in `ObjectRetired` | Reconstruct live pins and permit deletion only of a retired generation |
| Atlas writer and product owner | Export, closure, baseline, validation, signature, cases, gate requirements, exclusions, predecessor and authorized feedback in `ChangeOpened` | Design review identifies the rule and the source of each required check |
| Claim decisions and independent design review | Design subject, scoped decisions, bindings and approval in `DesignApproved` | Engineering owner selects only an approved rule. Stage and rule travel with every downstream packet. |
| Engineering owner, Board and execution host | Base, contract, attempt budget, request, issue, task, epoch, principal, isolation and launch identities in `ImplementationRequested`, `IssueLinked` and `PatchAttemptStarted` | Implementation desk and launch reconciler identify the only permitted attempt |
| Board completion, builder workspace and repository reviewer | Output manifest, patch, tests, controls, final tree and review in `PatchSubmitted` and `SourceAccepted` | Independent checker and code reviewer reproduce the precise change |
| Gate processor | Decision maps, policy, design, review, source and evidence closure in `CandidateConfirmed` | Release review traces each obligation and checks new holds before selecting a candidate |
| Release operator, builder and independent artifact checker | Baseline, target, plan, recipe, provenance, artifact digest, compatibility, inventory and actual results in `BuildRequested` or `RollbackRequested`, `BuildRecorded` when building, and `ArtifactChecksRecorded` | Release owner evaluates exact bytes, controls and migration safety |
| Release owner and active holds | Decision, expiry, evidence and limited remediation grants in `ReleaseApproved` | Controller admits one applicable target transition under the signed baseline |
| Controller, target and observer | Generation, operation key, previous baseline, loaded bytes, actual host, isolation, probe receipts and live route from `DeploymentStarted` through `DeploymentCompleted` | Rollout console compares desired, observed and serving state. Runtime timeline associates observations with matching instances. |
| Authenticated Scheduler and report sources | UUID, guard, response, history interval, occurrence, due time, expiry, payload, receipt, execution key and output in the [observation](production.md#proposed-observation-contract) and ReportRun | Determine what executed, which identity retried, and what still needs reconciliation |
| Detector and incident lead | Observation, credibility, evidence revision, scope, disposition, actions, deadline and exception in `FindingRecorded`, `FindingEvidenceAdded`, `FindingTriaged` and `RemediationAuthorized` | Incident inbox, current authority checks and containment processor apply restrictions to matching subjects |
| Data reviewer, remote recipients and independent closer | Redacted bytes, audience, approval, acknowledged versions and corrective receipts in `RegressionApproved`, `FeedbackConfirmed` and `FindingResolved` | Feedback queue, successor Change and incident history distinguish disclosure from resolution |

### Alternate and terminal outcomes

| Facts | Projection and next legal move |
| --- | --- |
| `DecompositionAdopted` or `DecompositionDeclined` | Obligations require all admitted children on the adopted route. A declined proposal retires only its own outstanding branch. |
| `ClaimRefuted`, `ClaimWaived` or `GuaranteeWithdrawn` | Claim sheet distinguishes a violation from an exception. Guarantee index and dependent users lose the applicable route. No automatic acceptance. |
| `DesignDeclined`, `ChangeStopped` or `ChangeSuperseded` | Design review exposes the reason and any reserved successor. Suppress work against the closed identity. |
| `PatchAttemptEnded` or `PatchReturned` | Implementation desk shows diagnostics, prior epoch and remaining allowance. A subsequent attempt requires Board authority. |
| `CandidateInvalidated` | Candidate ledger retains history and denies selection until the scope is independently requalified. |
| `BuildFailed`, `ReleaseDeclined` or `ReleaseWithdrawn` | Release review shows the cause. Reconcile any earlier effects and require fresh approval on a new request. |
| `DeploymentOutcomeUnknown`, `DeploymentDriftDetected` or `DeploymentHalted` | Recovery queue blocks competing actions. Reconcile an uncertain operation or verify containment for a halted generation. |
| `RemediationRevoked` or a newer evidence revision | Incident inbox invalidates the exception. Recheck other active holds and settle prior attempts. |

### Exercise the report boundary

| Given | When | Then in Report work |
| --- | --- | --- |
| Valid delivery with recorded expiry | `RecordOccurrence` then `SkipReport` | `OccurrenceRecorded` followed by `ReportSkipped`. No workspace. |
| Timely recorded slot | `RequestReportRun` then `BindReportLease` | `ReportRunRequested` and `ReportLeaseBound` identify the operation and allocation. On wasmCloud inspect the invocation already associated with creation. |
| Bound Kubernetes workspace | `RequestReportCommand` then `FlagUnknownRun` on lost response | `ReportCommandRequested` and `ReportRunUncertain` preserve one execution key. Inspect the original handle before acting. |
| Authenticated matching result | `CompleteReport` | `ReportCompleted` exposes one result and any outstanding cleanup. |
| Proved terminal failure | `FailReport` | `ReportFailed` shows the failed phase and evidence. No replay of the business effect. |

## Cross-system acceptance cases

| Given | When | Required outcome |
| --- | --- | --- |
| Reviewed baseline with a valid signature | An agent substitutes a partial bundle, drops a case or changes a refusal to a success | Reject the changed closure or open a new design. A successful data-flow walk cannot override the missing predicate. |
| Counterexample on a deliberately broken guard | The resolver receives a second witness for the actual intended guard | Keep the control result separate. Block approval on the real violation and preserve both traces. |
| An approved design, lost Board create reply and later transfer | A retry arrives for the old destination | Reconcile the same request key and destination under current authority. No duplicate issue or leaked attachment. |
| Board accepted a patch but a merge changes generated code | A reviewer tries to reuse the patch's old test packet | Recompute the integrated source closure. Require applicable evidence for the actual tree. |
| Hydro claimant and verifier are different sessions of one actor | The second session returns a plausible result | Refuse independent attestation. Keep the requirement visible. |
| A valid proof and a missing storage witness | Every other branch succeeds | Withhold the candidate. A passing serialized decision test cannot settle the storage premise. |
| Two writers at the same project head read the same budget or target baseline | Both attempt to reserve | At most one uses the contested capacity or generation. The loser reloads without creating an effect. |
| Complete proof packet in an open approval screen | An issuer withdrawal or credible finding commits first | Reject approval despite projection lag. Repeat the race at apply, traffic and completion. |
| Checked module name and version | Stored bytes change between publication and host load | Reject the loaded digest. A matching descriptor alone cannot establish artifact identity. |
| Isolated instance starts before traffic approval | A real recurrence becomes due | Probe identity only. No customer mutation, dispatch or checkpoint advance by the candidate. Reconcile pending work with the eventual owner. |
| Route update timed out before a halt | A late positive response arrives | Preserve possible exposure. Settle the old operation and verify isolation. Do not declare success. |
| Proposed rollback to retained bytes | A newly written event cannot be decoded by the older build | Refuse rollback. Prepare a compatible forward repair without truncating history. |
| Earlier Resume accepted, later removal | Native client retries the earlier exact request | A historical acceptance is compatible with removal. A new committed resume in the suffix is a different outcome requiring investigation. |
| Confirmed incident with an authorized replacement | New evidence arrives or a second hold appears | Invalidate stale permissions. Require every matching authorization for that release and keep defective evidence unusable. |
| Atlas export acknowledged, Board delivery unknown | Policy narrows the approved audience | Stop retries, investigate previous exposure and require a new permitted packet. |
| Primary failure, pending effects and unavailable object | A replacement starts from backup | Fence the old writer. Rebuild without dispatch. Keep decisions relying on the missing object blocked until recovery and readback. |

## Review findings and exit criteria

| Review question | Design finding | Required demonstration |
| --- | --- | --- |
| Does each decision have one owner and independent state? | Each proposed command names a stream, minimum Given state, authenticated role, typed input and outcome. ReportRun belongs to the application. | Replay command fixtures from empty and snapshot histories. Final refusal must leave the target version and work set unchanged. |
| Are recorded events immutable business facts? | Approved decisions, verified outcomes and recorded failures have identities. Readiness, completion ratios and outstanding work are views. | Recompute the dashboard using a new query without changing any event or signature. |
| Can people and processors find what they need? | [Human and processor workspaces](system.md#human-workspaces) map screens and live work to the owning commands. | Test each view against missing, duplicate and unauthorized sources and reproduce the first blocking input. |
| Can a rule be bypassed or a sequence deadlock? | Version checks, explicit interruptions, supersession and scoped remediation cover ordinary recovery. Unknowable external effects intentionally stop automatic progress. | Explore the bounded transitions below. Demonstrate the authorized recovery path with competing writers and interrupted providers. |
| Can each history evolve and recover independently? | Folds use local facts and retained references. Live reuse waits for current dependency checks. External systems have separate checkpoints. | Decode historical fixtures with new readers and restore at a common watermark without repeating work. |
| Can someone trace one request, change a calculation and implement this with the existing stack? | The [walkthrough](../../tutorial/scheduler-release.md) connects the identities. Derived calculations can change under a new policy. The proposed JetStream journal adapter serializes Rust Decider results within each project. | Have another engineer reconstruct a request, replay the resulting views and benchmark a real project partition before scaling it. |

**Verification of the platform itself.** Model a bounded project with competing reservations, lease generations, checker interruption, claim withdrawal, dual deployment attempts, an uncertain effect, hold revision and remediation in TLA+. Require no overspend, no stale submission, one terminal check, no promotion under an unapproved hold and no successor generation before settlement. Break each guard separately. Progress assumes fair retry, available authority, a responding provider and an eventual reviewer. Unknown provider outcomes may require permanent containment.

Prove selected local fold laws in Lean, identifying hand translations versus compiler-derived definitions. Enumerate real decision sequences in local Hydro with independent checks of the expected histories. Verify the JetStream writer, identity isolation, blob lifetime, routing fences, recovery and actual side effects separately under process failure. Preserve bounded results, assumptions and missing evidence. Keep automatic deployment disabled for any target that cannot enforce the [adapter contract](delivery.md#adapter-contracts).

The evidence covers document and source inspection, the bounded model and isolated broker checks. Application integration, performance, production behavior and stakeholder acceptance remain open. Track the work in the [implementation checklist](../../../_TODO.md#deliver-a-reviewed-change).
