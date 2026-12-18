# System Event Model

[Architecture](../../explanation/system-architecture.md) · [Worked history](../../tutorial/scheduler-release.md) · [JetStream transaction](../coordination.md#transaction-contract) · [Journal histories](journal.md) · [Acceptance review](validation.md)

Read across each table. A person or live processor sees a view, sends a command to one owner and observes a new fact in that owner's history. The next view can combine several histories. **Each column connects a cause to its result.** Each accepted platform command advances one logical history. A final refusal records only the command result. Project decisions share a conditional append on the [project feed](journal.md). Product owners such as Scheduler commit in their own stores. Columns show a possible order. Independent checks run concurrently.

## Find a decision

| Question | Stream and local identity | Command specifications | Read side and recovery |
| --- | --- | --- | --- |
| Who can work under this policy? | Project per authorized scope | [Project](streams.md#project) | [Project directory and impact](views.md#projection-contracts-and-view-tests) |
| Which change carries the rule into code? | Change per design and implementation request | [Change](change.md#change) | [Design review, implementation desk, candidate ledger](change.md#screens-and-processor-tests) |
| What exactly is established and who may rely on it? | Claim per question with ordered revisions | [Claim](streams.md#claim) | [Obligations, review inbox, guarantee index](views.md#which-gaps-generate-work) |
| Who may contribute and what did they submit? | Task per authorized obligation and independence slot | [Task](streams.md#task) | [Work desk and submission history](views.md#projection-contracts-and-view-tests) |
| What happened on independent verification? | Check per submission, slot and round | [Check](streams.md#check) | [Check queue and evidence history](views.md#processor-swimlanes) |
| May we ship these bytes here? | Release per candidate build request and target | [Release](delivery.md#release) | [Release review](delivery.md#views-and-processor-tests) |
| What actually runs here? | Deployment per canonical target with increasing generations | [Deployment](delivery.md#deployment) | [Rollout console and recovery queue](delivery.md#dispatch-and-interruption) |
| Was the command legal? | Existing product history per schedule | [Scheduler](production.md#scheduler-runtime) | [Runtime timeline](production.md#runtime-views) |
| Where did the report come from? | Application-owned ReportRun per occurrence | [Report execution](production.md#report-execution) | [Report work](production.md#runtime-views) |
| Did a command commit? | Project journal by command ID | [Decision records](journal.md#record-forms) | [Result and checkpoint](journal.md#read-models-and-live-processor-tests) |
| May this external call be retried? | Delivery per operation | [Delivery](journal.md#delivery) | [External work](journal.md#read-models-and-live-processor-tests) |
| Can an object generation be reclaimed? | Object per stored generation | [Object retirement](journal.md#object-retirement) | [Retention inventory](journal.md#read-models-and-live-processor-tests) |
| What do we hold, investigate and feed back? | Finding per investigation with evidence revisions | [Finding](production.md#finding) | [Incident inbox and feedback queue](production.md#runtime-views) |

The platform owns the decisions in its [address registry](../coordination.md#addresses-and-messages). Atlas, Board, source control, execution providers, product histories and report storage keep independent authority. An adapter imports verifiable receipts from those owners. It cannot manufacture their success.

## Signed local decisions

The [local release](../../how-to/workflow.md) uses the same project journal for review and execution. A review request contains the project command, actor, role, policy, journal incarnation and previous project head. Its detached signature is stored as an object pin on the decision. Acceptance compares the project head before appending. Replaying a workflow rechecks each signature against the registered identities and original command. An exact repeat returns the prior receipt. A different head or a changed policy requires a fresh decision.

| Recorded decision or view                  | Next input                                                                            | Failure behavior                                                                                  |
| --- | --- | --- |
| Design approval and implementation request | Board and Harness receive a digest of the request decision and journal incarnation.   | A submission for another request cannot enter source review.                                      |
| Candidate and source claim                 | The source proof binds the checked file to the committed submission.                  | Baseline evidence cannot stand in for the edited checkout.                                        |
| Approved source and build request          | The builder signs the request, dependency inputs, recipe, tools and component digest. | Missing provenance pauses the build. A changed request or artifact blocks release.                |
| Release approval and deployment            | The Scheduler pins the project position, generation, deployment, artifact and expiry. | Missing authority stops intake. Reconciliation is required after restart.                         |
| Scheduled report                           | Each provider has its own occurrence, execution result and cleanup observation.       | A missing receipt leaves that result unknown. It cannot trigger automatic replay of the workload. |

## Timeline

### Establish a rule

| Lane | Pin design | State a requirement | Admit | Gather | Review design |
| --- | --- | --- | --- | --- | --- |
| Input | Attested export and accepted examples | Design review | Claim sheet | Obligations | Complete design packet |
| Person or processor | Product owner | Claim author | Independent reviewer | Reviewer after independent checks | Design reviewer |
| Command | OpenChange | ProposeClaim | AdmitClaim | AcceptClaim | ApproveDesign |
| Change | ChangeOpened | | | | DesignApproved |
| Claim | | ClaimProposed | ClaimAdmitted | ClaimAccepted | |
| Next view | Design review | Claim sheet | Obligations | Design review | Implementation desk |

Repeat the middle columns for each design requirement. If a reference is missing, follow [the task timeline](../../explanation/event-model.md#read-the-timeline-from-left-to-right). If the requirement is ambiguous, record the answer and effect before relying on it. Decline a contradicted design. A successor gets a new identity.

### Implement and verify the reviewed rule

| Lane | Request code | Associate work | Start session | Receive patch | Bind actual source | Gather implementation evidence |
| --- | --- | --- | --- | --- | --- | --- |
| Input | Approved design | Acknowledged issue | Board claim with epoch | Completed work and artifacts | Independently reviewed tree | Source and current decisions |
| Person or processor | Engineering owner | Board adapter | Board adapter | Board adapter | Code reviewer | Gate processor |
| Command | RequestImplementation | LinkIssue | StartPatchAttempt | SubmitPatch | AcceptSource | ConfirmCandidate |
| Change | ImplementationRequested | IssueLinked | PatchAttemptStarted | PatchSubmitted | SourceAccepted | CandidateConfirmed |
| Next view | Pending issue | Implementation desk | Session request | Diff and controls | Implementation obligations | Candidate ledger |

Harness and Sandbox act between the attempt and the submission. A completed patch needs code review. After source acceptance, run the [verification timeline](../../explanation/event-model.md) against new implementation subjects. A missing Hydro receipt creates verification work. A reproduced bug requires a patch. Returning a patch does not grant a new Board epoch.

### Build and activate

| Lane | Request bytes | Capture output | Verify bytes | Permit release | Reserve target | Install |
| --- | --- | --- | --- | --- | --- | --- |
| Input | Candidate ledger and plan | Builder receipt | Rehashed artifact and inventory | Release review | Approval and current baseline | Reserved generation |
| Person or processor | Release operator | Builder | Artifact checker | Release owner | Rollout controller | Rollout controller |
| Command | RequestBuild | RecordBuild | RecordArtifactChecks | ApproveRelease | StartDeployment | AuthorizeApply |
| Release | BuildRequested | BuildRecorded | ArtifactChecksRecorded | ReleaseApproved | | |
| Deployment | | | | | DeploymentStarted | ApplyAuthorized |
| Next view | Build queue | Check inventory | Release review | Rollout queue | Rollout console | Pending operation |

| Lane | Observe instance | Test route | Admit production | Confirm service | Detect mismatch | Contain |
| --- | --- | --- | --- | --- | --- | --- |
| Input | Isolated readback | Required probe | All required probes | Live route and observations | Actual inventory | Affected generation |
| Person or processor | Runtime observer | Probe runner | Rollout controller | Runtime observer | Runtime observer | Incident authority |
| Command | RecordActivation | RecordProbe | AuthorizeTraffic | CompleteDeployment | RecordDrift | HaltDeployment |
| Deployment | ActivationObserved | ProbeRecorded | TrafficAuthorized | DeploymentCompleted | DeploymentDriftDetected | DeploymentHalted |
| Next view | Rollout console | Outstanding slots | Pending route | Runtime timeline | Recovery queue | Settlement checklist |

The last columns show an adverse branch. An operator may also halt before traffic or after a confirmed incident. `ConfirmContainment` needs positive proof that superseded workers can no longer act. A rollback starts another Release and another generation on the same target.

### Observe and correct

| Lane | Detect | Triage | Prepare feedback | Deliver example | Link work | Reopen design |
| --- | --- | --- | --- | --- | --- | --- |
| Input | Authenticated runtime discrepancy | Incident inbox | Synthetic reproduction | Approved audience | Atlas receipt | Both receipts and new design |
| Person or processor | Observation adapter | Incident lead | Data reviewer | Feedback adapter | Feedback adapter | Product owner |
| Command | RecordFinding | TriageFinding | ApproveRegression | ConfirmFeedback | ConfirmFeedback | OpenChange |
| Finding | FindingRecorded | FindingTriaged | RegressionApproved | FeedbackConfirmed | FeedbackConfirmed | |
| Change | | | | | | ChangeOpened |
| Next view | Incident inbox | Required actions | Feedback queue | Board pending | Authorized links | Design review |

Containment and claim review run alongside the disclosure path. A new evidence revision invalidates permissions derived from the earlier assessment. A new design needs its own review. `ResolveFinding` requires evidence of the required corrective actions. The existence of a follow-up issue cannot close the incident.

## Human workspaces

The [verification screens](views.md#human-swimlanes) cover the project owner, claim author, domain expert, reviewer and verification contributor. These additional screen specifications cover the rest of the workflow. Each action requires authorization at the write boundary. Show the reason when disabled and the relevant receipt when complete.

| Role and view | Read or enter | Action | If blocked |
| --- | --- | --- | --- |
| Product owner in Design review | Atlas diff, cases, scope, policy, predecessor and regression acknowledgements | `OpenChange`, `SupersedeChange`, `StopChange` | Show invalid closure or reserved successor and preserve old history |
| Design reviewer in Design review | Accepted requirements, positive controls, conflicts, clause and rationale | `ApproveDesign`, `DeclineDesign` | Show missing decision or independence conflict |
| Engineering owner in Implementation desk | Base, Board destination, requested tests, limits | `RequestImplementation` | Show expired design approval or existing request |
| Developer or coding agent in Board and Harness | Authorized task, epoch, test oracle, workspace and patch | Claim and complete through Board. Adapter imports the resulting attempt and package. | Lost epoch prevents launch. Keep diagnostics for the owner. |
| Code reviewer in Implementation desk | Exact integrated diff, replay report, required reviews, failure | `ReturnPatch`, `AcceptSource` | Show mismatched tree or missing control |
| Release operator in Candidate ledger and Recovery queue | Candidate, prior bytes, target, baseline, compatibility, deadline | `RequestBuild`, `RequestRollback` | Show changed dependency or unsettled prior generation |
| Release owner in Release review | Signed plan, approvals, artifact digest, test inventory, holds, expiry and reason | `ApproveRelease`, `DeclineRelease`, `WithdrawRelease` | Show first invalid pin or missing remedy authorization |
| Schedule owner in the product | Schedule ID, recurrence, command and current result | `CreateSchedule`, `PauseSchedule`, `RemoveSchedule`, `ResumeSchedule` through the product host | Display the typed refusal. Do not imply a previously dispatched effect was cancelled. |
| On-call operator in Runtime timeline | Route, deployment, command identity, occurrence and observed anomaly | Submit a restricted observation for `RecordFinding` or `AddFindingEvidence` through the authenticated adapter | Show incomplete attribution. Preserve observations without guessing the target. |
| Incident lead in Incident inbox | Evidence revision, affected scope, owner, deadline, disposition, precise remedy | `TriageFinding`, `AuthorizeRemediation`, `RevokeRemediation` | Show changed evidence or conflicts with another hold |
| Incident authority in Recovery queue | Exact target, generation, cause and unsettled operations | `HaltDeployment` | A different current generation requires new attribution |
| Data reviewer in Feedback queue | Redacted case, controls, audience and review receipt | `ApproveRegression` | Keep raw data restricted and request a safer example |
| Independent incident reviewer in Incident inbox | Required action receipts, residual risk, active holds and resolution | `ResolveFinding` | List missing settlements, acknowledgements or probes |

A delegated service has its own principal, bounded purpose and recorded initiator. A single person may occupy more than one role only when no applicable independence rule conflicts. Distinguish the authorization to interrupt unsafe behavior from the authority to approve a replacement.

## Processor workspaces

A named queue below is a filtered view of durable work. The pending issue, session request and diff belong to the Implementation desk. The build queue and check inventory belong to Release review. The rollout queue, pending operation, probe slots and pending route belong to the Rollout console. The settlement checklist belongs to the Recovery queue. Each row has an initiating fact, a command or outside effect, and a completion marker. Discover pending work again after restart. [Dispatch rules](../coordination.md#from-a-committed-fact-to-work) govern all external calls.

| Live processor and input | Action | Remove pending work only on |
| --- | --- | --- |
| Resolver, dispatcher, coordinator, verifier and impact processor | [Verification command map](views.md#processor-swimlanes) plus `InvalidateCandidate` for a matching affected candidate | Requested grant, recorded check, terminal outcome or explicit cessation. A closed route cannot create more work. |
| Board and execution adapters on Implementation desk | `LinkIssue`, `StartPatchAttempt`, launch authorized Harness work, `SubmitPatch` or `EndPatchAttempt` | Matching receipts for each phase. Observe cleanup separately. |
| Gate processor on Candidate ledger | `ConfirmCandidate` after all mandatory evidence, controls and approvals | Current confirmation or a named blocker for that input set |
| Builder and separate artifact checker on Release review | `RecordBuild` or `FailBuild`, then `RecordArtifactChecks` for usable bytes | Build outcome and, if appropriate, terminal inventory |
| Rollout controller and target adapter on Rollout console | `StartDeployment`, `AuthorizeApply` and `AuthorizeTraffic`, performing only the permitted external phase | Authorized operation and independent observation or a halt with settlement |
| Observer, probe runner and reconciler on Recovery queue | `RecordActivation`, `RecordProbe`, `CompleteDeployment`, `ReportUncertainty`, `RecordDrift`, `ConfirmContainment` | Observed receipts, never an elapsed timer. Uncertainty stays visible. |
| Scheduler processors on a due occurrence | [Plan and record an occurrence](production.md#scheduler-runtime), dispatch only the allowed product message | Matching recorded occurrence and the product delivery outcome |
| Subscriber, planner, adapter and reconciler on Report work | [ReportRun commands](production.md#report-execution) for intake, skip, launch, uncertainty, completion or failure | Terminal occurrence result plus separate resource cleanup for an allocated lease |
| Observation adapter on Runtime timeline | `RecordFinding` or `AddFindingEvidence` for an authenticated discrepancy | Original scoped receipt, or quarantined input with reason |
| Dispatcher and reconciler on External work | `BeginDelivery`, `FlagDeliveryUncertainty`, `AuthorizeRedelivery`, `SettleDelivery` under the project guard | Authenticated transport settlement and separate owning decision. Redelivery of a notification cannot trigger a second send. |
| Retention processor on Retention inventory | `RetireObject` only for an eligible unpinned generation | Verified cleanup against the exact retired generation |
| Feedback adapter on Feedback queue | Send the reviewed bytes, retrieve the remote identity and `ConfirmFeedback` per destination | Correct audience, revision, example digest and acknowledged remote object |

An automated incident authority may only halt within its preapproved scope. No projector can approve work, publish a guarantee, authorize traffic, issue a remedy exception or initiate a customer effect. For data origins by field and the negative cases, use the [validation matrix](validation.md).
