# Screens, read models and live processors

[Event Model](../../explanation/event-model.md) · [Stream contracts](streams.md) · [Scenarios](scenarios.md)

## Human swimlanes

These are screen specifications for a local client first. Words in brackets represent actions. Reading a page, copying a command, downloading an allowed package or inspecting a diff issues no domain command.

```text
Owner       Project directory / scheduler
            Local only    policy P1    source S1    withdrawals 0
            [Register] [Replace policy] [Withdraw evidence]

Author      Claim sheet / removal r1
            Removed stays deleted under replay. Resume rejects.
            Outside scope   dispatched effects, persistence
            [Propose] [Revise] [Suggest split]

Expert      Review inbox / Q1
            If removal commits after dispatch, must the effect stop?
            Example sequence and affected requirement E
            [Record interpretation]

Reviewer    Claim sheet / removal r1                  Evidence history
            Replay L     applicable under binding B    Inspect B
            Scenario H   missing                       Open task H
            [Admit] [Decline] [Stop work] [Adopt split] [Decline split]
            [Resolve review] [Accept] [Refute] [Record exception]

Contributor Work desk / H     local Hydro     15 minute lease
            Source S1    one required scenario    previous attempt timed out
            [Take] [Renew] [Release with note] [Submit package]

Reviewer    Guarantee index / removal r1
            Accepted for S1    internal    no dispatched effects
            [Approve publication] [Withdraw publication]
```

| Role | Input or selection | Command from the screen | Alternate state |
| --- | --- | --- | --- |
| Owner | Name, source and reviewed policy, replacement or invalid receipt | RegisterProject, ReplacePolicy, WithdrawEvidence | Show prior policy mismatch and reload before resubmitting |
| Author | Predicate, examples, assumptions, inputs, controls, successor reason or child argument | ProposeClaim, ReviseClaim, ProposeDecomposition | Show missing fields or the dependency cycle path |
| Expert | Question, interpretation, effect on scope, affected examples and rationale | RecordPolicyDecision | If meaning changes, display “revision required” |
| Reviewer | Proposed revision, allocation, selected route, implication evidence or reason | AdmitClaim, DeclineClaim, StopClaim, AdoptDecomposition, DeclineDecomposition | Ineligible reviewer sees read-only mode and reason |
| Contributor | Capability and duration, lease generation, artifact digest or note | TakeTask, RenewLease, ReleaseTask, SubmitWork | Lost lease shows current generation and preserves local draft |
| Reviewer | Resolution evidence, argument, direct witness or named exception | ResolveReview, AcceptClaim, RefuteClaim, WaiveClaim | Conflicts disable acceptance. Show disputed clauses and both witnesses |
| Reviewer | Decision, permitted audience and independent approval, or reason to withdraw | PublishGuarantee, WithdrawGuarantee | Changed dependencies require reevaluation before publication |

## Which gaps generate work?

Evaluate in order for each obligation. The resolver must explain every exclusion. A UI action labelled “request verification” proposes or revises a claim. It cannot bypass admission by inserting a task.

| Condition | Display | Live response |
| --- | --- | --- |
| Unadmitted, superseded, closed or held | Awaiting admission, historical, decided or under review | No new offer. Stop obsolete grants |
| Meaning, obligation or permitted scope is ambiguous | Needs expert decision | RequestPolicyDecision once for the affected set. Unrelated admitted work continues |
| Current credible evidence conflicts | Disputed | RequireReview and suspend use. Preserve all evidence |
| Complete admissible match and valid consumer binding, no fresh-run rule | Reused with exact assumptions | Cite result in the candidate decision. No task |
| Matching provider guarantee with a missing application premise | Binding missing | Request only that premise or correspondence check |
| Incomplete input discovery | Reuse disabled | Select full approved check when possible. Block if a reproducible subject cannot be pinned |
| Waiting on an unadmitted child or unapproved route | Waiting for owner | Show the child or route. Allow a separately budgeted implication check for the proposal |
| Known check, prohibited environment or missing capability | Local only or unavailable | Suppress ineligible dispatch. Show eligible local path and preflight failure |
| Same authorized slot already exists | Offered, leased, checking, stopped or concluded | Reconcile existing work. Never mint another slot to retry |
| No budget, elapsed deadline or no approved method | Blocked with reason | Request revised admission or method policy. No automatic escalation |
| Eligible gap, reproducible package, unspent allowance and permitted method | Pending offer | AuthorizeWork under Claim, then OfferTask under Task, automatically |

An author can seed a claim with existing evidence. The resolver evaluates those references by the same policy. A raw contribution without independent attestation requires verification. Backlog ranking, interest and an agent's confidence never change eligibility.

## Projection contracts and view tests

Materialize within the authorized project. Each row gives a view key, exact sources, update rule and a replay test. Views join by immutable domain identity. Keep checkpoints per source and display “incomplete” for gaps. Do not treat absence from a lagging join as proof of absence.

| View and key | Input and projection rule | Given / When / Then |
| --- | --- | --- |
| Project directory by project | ProjectRegistered sets name, source and policy. PolicyReplaced advances policy. EvidenceWithdrawn extends the blocked set | Given P1, when P2 arrives, show P2 and retain P1 for historical decisions |
| Claim sheet by claim and revision | ClaimProposed or ClaimRevised records the statement and predecessor. ClaimAdmitted or ClaimDeclined sets permission. ClaimStopped ends work and archives pending questions. Fold decisions, review and route events into status and argument history | Given accepted r1, when r2 is proposed, show pending r2 and historical r1 |
| Obligations by revision, route and requirement | Expand admitted manifests, proposed implications, adopted children and bindings. Join pins, work grants, submissions, checks and exceptions. Apply routing table. Sum unique reserved allocations | Given L and H, when only L matches, show one eligible gap H and a citation for L |
| Review inbox by question or issue key | PolicyQuestionRaised and ClaimReviewRequired open entries with affected IDs. PolicyQuestionAnswered and ClaimReviewResolved close the matching entries. Archive questions on stop or supersession. Preserve revision holds | Given questions Q1 and Q2, when Q1 is answered, Q2 remains |
| Dispatch queue by grant key | WorkAuthorized minus matching TaskOffered and CheckAuthorized minus matching CheckRequested. Suppress canceled, expired and obsolete grants | Given a grant, when the offer is replayed twice, no pending dispatch remains |
| Work desk by task and holder | TaskOffered supplies scope, package and limits. TaskLeased and TaskLeaseRenewed supply generation and deadline. Release, expiry and return clear holder. Submission moves to checking. Conclusion and retirement remove availability | Given a renewal, when a stale timer is delivered, the recorded deadline stays unchanged |
| Submission history by task and attempt | Preserve each TaskLeased, note on TaskReleased, WorkSubmitted, CheckAuthorized, TaskReturned, TaskConcluded and TaskRetired with permitted references | Given rejected A1, when A2 submits, both entries remain separately inspectable |
| Check queue by verifier and check | CheckRequested adds one request with deadline and inventory. Any terminal Check event removes only its own key | Given interrupted X, when retry Y is requested, only Y is runnable |
| Evidence history by submission and slot | Join requests and every terminal check with method, scope, provenance, observations, controls and diagnostics. Keep attempts and authority withdrawals | Given X interrupted and Y supported, when Y repeats, show one Y and retain X |
| Guarantee index by publication and pinned decision | GuaranteePublished adds scope and audience. Withdrawal, review, supersession, evidence loss or policy mismatch suppress current reuse. Reapproval creates a distinct entry | Given a withdrawn publication, when historical approval replays, no current guarantee reappears |
| Impact queue by input, consumer and decision | Index reverse edges from manifests, adopted arguments, packages, bindings and decisions. On changed pins, withdrawal, counterevidence or review, list every reachable dependent and first changed input | Given A used by B used by C, when A loses trust, show B and C once and leave independent D alone |

View history is a projection. A percentage complete, “ready to check” badge and list of due leases are queries. A live clock may filter a deadline index. Only a committed expiry changes the lease. Projection replay never compares to the wall clock.

## Processor swimlanes

Each processor reads a durable pending set, performs a live check of authority and submits a command. The event store is the source of durable intent. A notification is a wakeup hint. A crash between writes leaves work discoverable by a subsequent scan.

| Processor and source | Ready when | Action and completion marker | Retry or stop |
| --- | --- | --- | --- |
| Resolver / Obligations | Admission, answer, split, changed binding or completed work changes coverage | RequestPolicyDecision for ambiguity or AuthorizeWork for eligible gap. Close on corresponding question or reservation | Recompute after version conflict. Budget and holds are hard stops |
| Dispatcher / Dispatch queue | Valid work authorization lacks its Task | OfferTask with stable work key. TaskOffered removes row | Lost reply reads back the same key. A superseded authorization cannot start work |
| Coordinator / Work desk | Stop, supersession, changed policy, declined route, exhausted limits or closed claim | RetireTask on each affected open grant. ReportInterruption for active checks | Unissued grants stay suppressed. Independently funded child claims keep their own lifecycle |
| Coordinator / Work desk | Lease due at recorded instant | ExpireLease with exact generation and deadline | Newer renewal or submission cancels this timer |
| Coordinator / Submission history | Authorized submission lacks a required slot or prior round was interrupted | AuthorizeCheck per slot and round. CheckAuthorized records the spend | Same submission on retry. Exhaustion retires the task and shows blocker |
| Dispatcher / Dispatch queue | Valid check grant lacks a Check | RequestCheck with fixed key, profile, input and deadline | Reconcile by key. If grant expires before launch, retire the task with the failed grant reference |
| Verifier / Check queue | Request remains open, allowed host available | Execute exact reviewed method in isolation. RecordSupport, RecordRefutation, RejectSubmission or RecordInconclusive | Read back ambiguous completion before repeating execution. Report environment failures to coordinator |
| Coordinator / Check queue | Deadline reached before or after dispatch, runner stopped or authority canceled | ReportInterruption with diagnostic. CheckInterrupted closes that round | Resolve lost acknowledgement first. Never overwrite a verdict |
| Coordinator / Evidence history | Latest required slots terminal | ConcludeTask for support or confirmed witness, ReturnTask for repairable failure, RetireTask for exhaustion or cancellation | A conflict suspends closure and triggers review. A credible contrary result must enter review even if a sibling check is still pending. Reconcile abandoned and superseded work even without results |
| Impact processor / Impact queue | Contradiction, changed source, policy, withdrawn publication or untrusted dependency | RequireReview per affected current revision and cause. Propagate transitively and withdraw eligibility immediately | Deduplicate by cause and affected revision. Incomplete graph blocks claims of currency |

Resolve a contested result by checking independent evidence, documenting why a result was inapplicable or withdrawn and issuing ResolveReview. If the original task was retired and still needs work, revise the claim with explicit new funding. The resolver cannot replenish spent slots.

### Decision packet assembly

Join the claim sheet and obligations by exact revision, then join each required slot to its latest authorized round and immutable receipt. Reject mismatched input digests. A supporting row must show its control verdict, scope, verifier and dependency pins. For a split, include the implication and complete child mapping. Include the full set of objections, negative evidence and exceptions even if an alternative route is selected. Present this packet to the reviewer without changing any stream. A reviewer command is the only way to record the decision.

For a claim with no reusable results, the dispatcher creates an offer for each funded independent obligation. For a claim with every requirement already satisfied, build the packet directly. A local reviewer may cite another accepted decision within one argument when policy allows. Reuse as a published guarantee additionally requires an active publication, allowed audience and a verified binding for that consumer.

## Budget and concurrency

Admission specifies maximum contributor attempts, verifier rounds per slot, total compute allocation, wall deadline, allowed profiles and independence slots. The resolver reserves worst-case spend for a whole package, including retries. Compare each unit separately. For example, a 60 minute allowance cannot fund two concurrent 40 minute packages. The first conditional Claim append leaves 20 minutes. The loser recalculates and reports a shortfall. No implicit refunds in the pilot. Unused capacity is visible in history.

A contributor lease limits submission rights. Runtime enforcement separately caps actual resource use and stops a runner at its deadline. Do not promise budget enforcement on arbitrary personal machines. The private pilot may dispatch only where limits can be enforced. A local observational run can still be reported with its restrictions.

## Currency at the write boundary

A receipt proves what was checked for pinned inputs. A current action additionally requires a stable view of authorizations and dependencies.

1. Collect the exact current project policy and withdrawals, claim revision and holds, grant and task phase, relevant check results, dependency decisions, publication statuses and artifact identities. Restrict the set to the proposed action. Verify the subject from an immutable snapshot. Pin a dirty tree by content or leave it unresolved.
1. Bind all project inputs to the same complete retained prefix. Follow the [project transaction](../coordination.md#transaction-contract). Validate the original business preconditions and deadline. Publish the result, fact and work together using the last sequence matching the entire project.
1. If JetStream rejects the comparison, discard the prepared decision, look up its command ID and evaluate again from the new prefix. Recompute dependency membership and cycle checks. A new Finding or edge can invalidate a decision even if the target stream never changed. If an external prerequisite cannot be established under its owner's contract, mark current authority unknown.
1. A review hold, withdrawal or superseding revision denies affected work and use immediately at the authority boundary. The eventual processor cleans up desks, interrupts runners where possible and retires pending tasks. Outputs already produced remain historical. A dashboard may lag. It cannot grant permission.

For replay, verify [project positions and predecessor links](journal.md#read-models-and-live-processor-tests), fold contiguous logical stream versions, ignore exact duplicates, quarantine conflicting identities and recover gaps before advancing. Replace a rebuilt view at a recorded checkpoint. Enable live processing separately, reconciling outstanding intent against actual effects. Execution keys bound duplicate requests. They cannot prove a process ran exactly once. If an external runtime cannot report whether work executed, expose an unknown outcome and require reconciliation before retry.
