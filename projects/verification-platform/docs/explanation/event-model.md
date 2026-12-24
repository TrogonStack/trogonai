# Event Model of the verification platform

[Project](../../README.md) · [Walk a task](../tutorial/verification-task.md) · [Stream contracts](../reference/event-model/streams.md) · [Views and processors](../reference/event-model/views.md) · [Scenarios](../reference/event-model/scenarios.md)

For the larger workflow, use the [system Event Model](../reference/event-model/system.md). It places this verification cycle before implementation and again on the integrated source, then follows the tested artifact to its production target.

**Product design for the local pilot.** The executable CLI provides [catalog discovery](../../README.md). The [bounded transaction model](../reference/event-model/validation.md#jetstream-transaction-checks) checks one part of this design. The screens, events, policies and histories below describe the system we want to test. The example IDs are fictional. No scheduler command is sent to a running system.

## Where does a task come from?

A maintainer asks, “On this revision, can a removed schedule become active again?” A reviewer narrows that to a statement someone can check. They agree what would count as evidence and how much work may be spent. The resolver checks each requirement against existing results.

Suppose a matching Lean proof already covers the specified replay rule. The reviewer also requires an independent exercise of the production decisions over specific interleavings. That exercise is missing. **The missing requirement is an obligation. It becomes work someone can take only when `TaskOffered` commits.** Before that, an independent reviewer must have approved the allowance and the resolver must have reserved the work against it. The contributor gets an exact question and a way to test an answer. Eligible work opens automatically within the approved budget. Ambiguity goes to the decision inbox.

Start with the [worked scheduler history and sample upload](../tutorial/verification-task.md). Use the [command tables](../reference/event-model/streams.md) to see who can change each stream, and the [processor tables](../reference/event-model/views.md) to see what happens next.

A contributor hands in a candidate. A separate checker reproduces the result. The task can finish with a supporting result or a counterexample. The claim still needs a decision about the entire argument. Publishing that decision for reuse is a further act. Another consumer must show that the result applies to its own inputs.

## Read the timeline from left to right

Each column is one interaction. Start at a screen or a processor's pending work, follow the command to a recorded fact, then read the view that enables the next interaction. Each write touches one stream. The tables continue the same story.

| Lane | Define scope | Ask a question | Permit work | Find the gap | Make it available |
| --- | --- | --- | --- | --- | --- |
| Person | Owner opens project setup | Author drafts removal rule | Reviewer checks rule and budget | | |
| Processor | | | | Resolver compares requirements and receipts | Dispatcher sees an unused authorization |
| Command | RegisterProject | ProposeClaim | AdmitClaim | AuthorizeWork | OfferTask |
| Project | ProjectRegistered | | | | |
| Claim | | ClaimProposed | ClaimAdmitted | WorkAuthorized | |
| Task | | | | | TaskOffered |
| View | Project directory | Claim sheet | Obligations | Dispatch queue | Work desk |

| Lane | Take it | Hand it in | Commission a check | Prepare execution | Reproduce it |
| --- | --- | --- | --- | --- | --- |
| Person | Contributor selects offer | Holder uploads immutable package | | | |
| Processor | | | Coordinator sees a submission | Dispatcher sees a check authorization | Independent verifier runs reviewed producer |
| Command | TakeTask | SubmitWork | AuthorizeCheck | RequestCheck | RecordSupport |
| Task | TaskLeased | WorkSubmitted | CheckAuthorized | | |
| Check | | | | CheckRequested | ClaimSupportVerified |
| View | Work desk | Submission history | Dispatch queue | Check queue | Evidence history |

| Lane | Finish work | Evaluate argument | Make reusable | Discover drift | Protect consumers |
| --- | --- | --- | --- | --- | --- |
| Person | | Reviewer inspects decision packet | Reviewer selects scope | Owner withdraws trust in a receipt | |
| Processor | Coordinator joins required results | | | | Impact processor follows dependent decisions |
| Command | ConcludeTask | AcceptClaim | PublishGuarantee | WithdrawEvidence | RequireReview |
| Task | TaskConcluded | | | | |
| Claim | | ClaimAccepted | GuaranteePublished | | ClaimReviewRequired |
| Project | | | | EvidenceWithdrawn | |
| View | Work desk | Claim sheet | Guarantee index | Impact queue | Guarantee index and review inbox |

An author can also propose a split. The implication gets its own check, a reviewer adopts the route, and child claims follow the same timeline. A complete prior result can skip all task columns. A question about the meaning of “remove” goes to an expert. No worker gets to invent the answer.

## Who owns each decision?

| Role | What they see and control | Limit |
| --- | --- | --- |
| Project owner | Project directory, permitted producers, trust policy and evidence withdrawals | Cannot turn a tool exit code into a proof |
| Claim author | Claim sheet, dependency graph, questions and suggested splits | Can propose a revision or route. Cannot admit their own proposal under the independent review policy |
| Domain expert | Review inbox with affected requirements and examples | Answers the business question. A meaning change requires a revised claim |
| Reviewer | Claim sheet, counterexamples, evidence history, review inbox and guarantee index | Admits scope, selects routes, stops work, decides claims, records exceptions and controls publication. Must be independent of the author and relevant contributors |
| Contributor | Work desk, task package, own attempts, submission history and permitted diagnostics | Human or TrogonAI session acting under a grant. May propose a split as an author. Cannot attest to its own result |
| Resolver | Obligations and eligible reuse candidates | Can request bounded work only under an admission |
| Dispatcher | Dispatch queue | Creates offers and check requests. Owns neither lease nor verdict |
| Coordinator | Due leases, submissions, outstanding checks and work outcomes | Reconciles timers, retries, cancellation and closure within limits |
| Verifier | Check queue, pinned inputs, allowed producer and controlled artifact store | Independent execution identity authorized for that method. Cannot change the question or accept the claim |
| Impact processor | Reverse dependencies, policy changes and evidence conflicts | Requests review. Cannot silently rewrite a historical conclusion |

These roles describe responsibilities. One person may perform compatible roles. A local shell can host several processors. Independence requires different authorized principals and isolation of checker inputs. A second invocation by the same contributor does not establish independence. An unsupported local trust arrangement yields a useful observation with no publishable guarantee.

## Why these streams?

These are logical histories within a [retained JetStream project feed](../reference/event-model/journal.md). Each command still folds the facts it owns. One conditional publish stores the event, its result and work together. A competing change to any project input forces the writer to read again. A receipt-only refusal never increments the rejected stream's version.

A stream orders decisions that can invalidate each other. Separating screens, records or teams does not automatically create a new stream.

| Candidate concept | Proposed home | Race this resolves |
| --- | --- | --- |
| Project | **Project**, one per authorized scope | A policy replacement or withdrawal must have an ordered history even before a claim exists |
| Claim and revisions | **Claim**, one per stable question, including successive revisions | Revision versus acceptance, budget reservation versus closure and review versus publication each need one winner |
| Decomposition | Proposal and route decision in the parent Claim. Each child is an independent Claim | Two reviewers cannot adopt incompatible meanings for one route. A child may support many parents |
| Task and attempt | **Task**, one per authorized unit of work | Take, expire, renew, release, retire and submit compete at the same version |
| Submission | Immutable package and a WorkSubmitted fact in Task | The hand-in consumes the lease in the same write. There is no independently mutable submission status |
| Verification | **Check**, one per authorized independent execution | Timeout and result compete. A fresh execution gets a separate history |
| Guarantee | Publication and withdrawal in Claim. Searchable index is a projection | A decision under review cannot be republished from a stale screen. Consumers pin a specific publication |
| Binding, receipt and evidence | Immutable content addressed records cited by decisions | A later upload cannot change the bytes underlying an earlier conclusion |
| Obligation, queue, progress and coverage | Derived views over requirements, authorizations and outcomes | Rebuilding a list cannot spend budget or create permission |

The smaller Claim, Task and Check design assumed project policy came from outside. The pilot adds Project to record who authorized a policy and why trusted evidence was withdrawn. The more granular design treated submissions, splits and guarantees as independent writers. Keep their identities and histories, with a single writer for each contested decision. Revisit that choice if, for example, a guarantee gains a separate owner with an independent lifecycle.

## How a claim becomes a work list

1. Pin the exact subject, predicate, domain, assumptions, exclusions, required methods and policy. A requirement specifies what would satisfy it, including controls, not just a tool name.
1. Resolve required premises and permitted alternative arguments. A complete route needs all its children, all common requirements, applicable bindings and the exact implication. A background citation contributes context only. Detect cycles on the complete proposed dependency closure. Include the proposed edge. Reject incomplete or circular justifications.
1. Match immutable evidence by subject, statement, method, inputs, trust, scope and freshness. A theorem can be reused while an application binding remains missing. Only reuse where the policy permits it. A required fresh run always generates a gap.
1. Classify each gap with the [routing rules](../reference/event-model/views.md#which-gaps-generate-work). A missing proof, a missing premise, an unclear product rule and unavailable hardware need different responses.
1. For eligible gaps, reserve a bounded package on Claim. A live dispatcher creates the corresponding Task once. Losing a notification delays delivery. It never requires a new authorization.
1. Evaluate the complete argument again after each relevant result. Closing the last visible task is insufficient if a dependency is stale, a control is absent or another result contradicts the route.

## What a split buys us

For natural numbers, to establish `x = y`, a contributor proposes children `x ≤ y` and `y ≤ x`. The implication can be checked in Lean with both inequalities as hypotheses. This permits a precise progress message, “Implication checked. Still need both inequalities.” It does not supply the hypotheses.

Admission can reserve capacity for proposed implications. The resolver funds an eligible implication check automatically within that allowance before the reviewer adopts the route. Only an adopted route can drive new work on its children, and each child needs its own admission. An existing child can be reused by several parents. A failed child blocks this argument. Another independent route may still work. A counterexample to the parent must violate the parent's own statement. A modified hypothesis changes the argument digest and requires reevaluation.

### Follow a split across claims

| Point in time | Parent P | Child A | Child B | Work visible |
| --- | --- | --- | --- | --- |
| Author suggests a route | DecompositionProposed with exact manifests A1 and B1 | Existing admissible A1 | B1 proposed | Implication check only, subject to budget |
| Independent checker certifies the implication | Reviewer can adopt the route | A1 still available | No proof yet | Reviewer sees the supported implication |
| Reviewer adopts and B1 receives admission | P waits on A1 and B1 | No repeat proof | Resolver finds missing proof | One child proof task |
| B1 accepted with valid scope | P can be evaluated again | A1 cited | B1 cited | Reviewer inspects the complete argument |
| A1 loses trust | P suspended | A1 under review | B1 unchanged | Only the affected dependency path needs investigation |

Parent acceptance must cite the adopted route, the implication receipt, each child decision and any required application bindings. A child outside the authorized local scope cannot be silently imported. A competing route has its own argument and child set. Do not mix half of each route.

### Apply this to the journal

For the [journal example](architecture.md#prove-once-establish-applicability-per-consumer), a fixed-guard theorem covers an abstract append. A separate binding must show retries retain the same guard. A backend must meet the append and history premises. A finite TLC search and concrete adapter traces offer different evidence. Combining them into a report does not derive a mathematical implementation theorem. Record the actual conclusion at the weakest justified scope.

The [backend example](backend-verification.md#how-the-platform-raises-a-task-and-checks-the-answer) applies the same work cycle to a changed NATS adapter. It distinguishes a missing receipt from a counterexample against the actual reader.

## Boundaries with TrogonAI

| Owner of the work | Interface | Responsibility that stays outside |
| --- | --- | --- |
| Verification domain using Deciders | Validated commands, pure per-command decisions and conditional event append | Product Deciders own schedule, journal and payment facts |
| Verification runtime | Live processors, effect identities, retries and reconciliation | Durable NATS may resume workflows, schedule timers and settle branches. It must never grant a second contributor lease |
| Method owners | [Catalog entrypoints](../reference/producers.md), pinned toolchains, observation and control inventories | Existing producer restrictions and required gates remain authoritative |
| Evidence storage | Immutable packages, digests, readback and authorized access | A successful blob upload carries no decision |
| Atlas, Board and CLI | Ask questions, read views and send explicitly authorized commands | No ownership transfer from a drag, badge, session completion or workflow join |
| Repository and policy owners | Supply trusted inputs, changed revisions and restrictions | Platform approval cannot authorize release or external effects |

The pilot design uses Task as the only contributor lease authority. If deployment chooses an existing Board or Durable authority, replace that grant path entirely and consume its fenced decisions. Internal execution leases for running a checker confer no contributor rights. See [open decisions](../../_PENDING.md) and [validation limits](../reference/event-model/scenarios.md#review-verdict).
