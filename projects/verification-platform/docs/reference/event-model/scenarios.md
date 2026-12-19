# Event Model review and acceptance scenarios

[Event Model](../../explanation/event-model.md) · [Per-command specifications](streams.md) · [View tests](views.md#projection-contracts-and-view-tests) · [Worked history](../../tutorial/verification-task.md)

These are specifications for implementation and review. The [bounded journal model](validation.md#jetstream-transaction-checks) covers a withdrawal race and lost replies. The [local release tests](../../how-to/run-platform.md) exercise selected transitions. Scenarios involving live external systems remain acceptance criteria. The command tables supply the success, state and rejection cases for individual writes. The cases here exercise handoffs between writers.

## Intake and funding

| Given | When | Then |
| --- | --- | --- |
| A new policy without permitted issuer classes | Owner registers a project | Reject before accepting any requests |
| A proposed claim with a known check | An agent asks for the next task | Nothing is offered until an independent admission commits |
| A complete binding and a current reusable receipt for every requirement | Resolver evaluates the admitted revision | Present a decision packet without creating work |
| Unresolved in-flight cancellation and a separate precise replay requirement | Resolver finds both | Open one expert question for cancellation and fund the eligible replay work |
| A policy answer changes “all events” to “well-formed events” | Author tries to reuse the admission | Require a new revision, review its narrower domain and preserve the old wording |
| Two independent slots require 40 minutes each and 60 remain | Two processors try to reserve against the same revision | One reservation commits. On reload the second has only 20 available |
| A funded package with no matching Task | Dispatcher restarts and receives the same wakeup twice | Create one TaskOffered at the stable key |
| An eligible local Hydro task | Only a CI worker is online | No lease or dispatch there. Retain the local offer |
| An unexpired authorization | Owner closes project policy before OfferTask commits | Reject using the protected policy version and suppress pending dispatch |

## Assignment, retries and cancellation

| Given | When | Then |
| --- | --- | --- |
| H is available at version 1 | Finch and Wren both request a lease | One TaskLeased at version 2. Other request reloads and loses |
| Generation 1 due 10:15, extended to 10:20 | Old 10:15 timer fires | No expiry. Compare generation and exact deadline |
| A valid lease due 10:15 | A hand-in is decided at exactly 10:15 | Refuse it. The interval excludes its end, even if the timer is late |
| A submitted package committed at 10:14 | Same command and bytes retried at 10:16 after a lost response | Return existing receipt. No new check or lease |
| The same prior command ID | Different bytes are uploaded | Reject conflicting intent even if the holder is unchanged |
| Finch releases a failed approach with notes | Wren takes the task | Preserve notes, start a new generation and refuse Finch's late hand-in |
| Blob staging stops halfway | Holder submits a missing digest | Reject before WorkSubmitted. Unreferenced staged bytes cannot be evidence |
| A worker exits without submitting on the final attempt | Coordinator observes deadline | Expire the lease, retire the exhausted task and show the unmet obligation |
| An admitted claim has an active lease | Reviewer issues StopClaim | Deny new effects, retire its open tasks, interrupt pending checks, keep all prior attempts |
| A candidate split is declined | Its implication task is still running | Stop work for that route. Keep unrelated child efforts under their own grants |
| A reconciler cannot tell whether an invocation started | A second wakeup arrives | Keep unknown execution visible. Read back by operation key before starting another process |

### Trace an interruption without a second upload

| Stream | Ordered facts | Invariant |
| --- | --- | --- |
| Task H versions 1 to 4 | TaskOffered, TaskLeased A1, TaskLeaseExpired A1, TaskLeased A2 | Only A2 can still submit |
| Task H versions 5 and 6 | WorkSubmitted U2, CheckAuthorized X | The submission survives loss of the contributor |
| Check X versions 1 and 2 | CheckRequested, CheckInterrupted | X has no admissible result |
| Task H version 7 | CheckAuthorized Y with X as predecessor | Spend a new authorized round on U2 |
| Check Y versions 1 and 2 | CheckRequested, ClaimSupportVerified | Y supplies the receipt for this slot |
| Task H version 8 | TaskConcluded with Y | No return to contributor. X remains visible |
| Claim removal | No automatic acceptance | Other requirements, review and publication are separate |

## Evidence and argument

| Given | When | Then |
| --- | --- | --- |
| A hand-in is structurally valid | Verifier cannot start the tool | Interrupt the check. Treat the proposition as unresolved |
| All check rounds consumed | Another retry is requested | No new authorization. Retire with a budget blocker |
| A verifier reports a timeout and a result concurrently | Both try to finish X | Commit one terminal event. Quarantine any late contradiction for review |
| A contributor also has a verifier role | The same principal is selected to check its work | Reject assignment even with a different session ID |
| A complete slot plus a required missing slot | Coordinator attempts conclusion | Keep checking. Missing work cannot vanish from the denominator |
| A malformed submission is independently rejected | Another contributor attempt remains | Return the task, preserve the diagnostic, require a new submission |
| A checked implication and two required child claims | Only one child is accepted | Show the other child as missing. Keep parent open |
| Two independent complete routes are permitted | A required child of route A fails but route B succeeds | Block A, evaluate B. Investigate direct contradictions to the parent regardless of route |
| Concurrent proposals A depends on B and B depends on A | Reviewers try to activate both | Recheck the graph after a project head conflict. Reject the edge completing the cycle |
| A valid witness to the parent's own quantified rule | Reviewer verifies exact scope and no unresolved conflict | Refute this revision and stop outstanding work. Never publish it as support |
| A result conflicts with an accepted claim | Impact processor receives it | Suspend eligibility immediately, open review, retain both artifacts. No majority vote |
| Required evidence is too expensive to obtain | Reviewer records a permitted exception | Display waived and unproved. A consumer cannot bind it as a guarantee |
| The contributor tries to approve a publication | All tool results are green | Deny the publication. Require independent approval |

## Method-specific acceptance fixtures

| Method and subject | Supporting evidence | Deliberate control | Outcome that must remain unresolved |
| --- | --- | --- | --- |
| TLC journal guard | Pinned Guarded configuration completes the required search with named properties, bounds and fairness recorded | RefreshGuard violates exactly AtMostOnce with the expected trace. Record control success on the mutant | Timeout, wrong violated property, lost state constraint, incomplete search or omitted configuration |
| Lean store law | Exact statement of DeciderStore.immutableGuardAtMostOnce, approved hypotheses, theorem inventory and axiom report | Remove the fixed guard premise and require the intended failure or witness | Placeholder, unexpected axiom, wrong statement or unrelated compile failure |
| Lean scheduler projection | Fresh extraction or specifically permitted freshness verification for the matching source, accepted projection inventory and proof | Reject resume everywhere and see the reachable positive case fail | Missing generated source, drifted compiler, stale receipt or unsupported correspondence |
| Durable NATS | Transition theorem under the named assumptions plus its required witnesses | Stale completion is rejected under the modeled generation rule | Treating a hand translation as Rust equivalence or claiming an external provider effect |
| Hydro removal | Named test, exact ordered clients, complete finite enumeration, typed decisions, event identity and replay | An intentionally broken transition must trip the expected assertion in a separate fixture | Empty selection, truncated count, CI refusal, missing oracle or claim about broker crashes |

A mutation is a different subject. Record an expected violation as evidence for the control obligation. Never attach that witness as a refutation of the unmodified target. See [producer boundaries](../producers.md).

## Publication and change

| Given | When | Then |
| --- | --- | --- |
| A reviewer is viewing an accepted decision | A dependency is withdrawn before approval commits | Recheck protected inputs, refuse publication and show the first changed pin |
| An active publication uses an invalidated checker | A consumer asks for a current result while the impact view lags | Deny current reuse from authoritative state. Historical publication remains inspectable |
| A consumer changes its retry guard | The unchanged provider theorem is still valid | Reopen the consumer binding and dependents. Preserve the provider result |
| An unknown transitive input | The planner tries to exclude a producer | Disable reuse, widen selection or block if the input cannot be pinned |
| A disputed result is resolved in favor of the old evidence | Review closes | Reevaluate, issue a new decision and obtain explicit approval before restoring current reuse |
| A new revision is proposed while a verifier finishes | Late evidence for the old revision arrives | It cannot move the new head. Keep diagnostics tied to the original scope |
| A projection sees versions 1 and 3 | Recovery later obtains version 2 | Mark incomplete until contiguous, fold once in order, send no work on replay |
| A grant references a different project | A caller knows its digest | Deny access before looking up or disclosing the object |

## Field traceability

Read these field groups with the exact payloads in [streams](streams.md). All references that affect a decision must have a pinned identity and a permitted read path. Derived labels stay in views.

| Origin | Captured facts | Destination and validation |
| --- | --- | --- |
| Event store and command gateway | Event identity, local order, recorded time, command identity and digest, actor, cause and correlation | Replay, audit and deduplication. Authenticate the initiator independently |
| Owner and policy registry | Name, source scope, policy, prior digest, withdrawal target and reason | Project directory, authorization, impact and dispatch filters |
| Author and immutable input snapshot | Objective, revision, manifest, assumptions, source closure, required methods, controls, exclusions and successor reason | Claim sheet, requirements, verifier target and applicability |
| Reviewer admission and resolver comparison | Allowance, policy digest, rationale, gap reference, work key, obligation, route, package and allocation | Budget fold, dispatch queue, task offer and eligibility |
| Expert and reviewer inboxes | Question, issue keys, affected IDs, examples, interpretations, resolutions, dispositions and rationale | Holds, review history, eligibility and revision requirements |
| Split author, graph validator and reviewer | Children, premise map, implication, route and closure digest | Obligations, cycle check and composition packet |
| Grant authority and trusted time | Grant, holder, attempt, generation, expiry, deadline, profile and limits | Work desk, timers, fencing and authorization checks |
| Contributor and verified blob intake | Notes, submission key, artifact, package digest, kind and release reason | Submission history, reproduction and diagnostics |
| Coordinator and independent checker | Check key, slot, round, predecessor, inventory, verifier, observations, missing items, diagnostic, control report, receipt and witness | Check queue, evidence history, task outcomes and dispute detection |
| Coordinator and stop authority | Attempt, terminal checks, outcome, retirement authority and reason | Work desk, retry accounting and outstanding obligations |
| Independent reviewer and validated packet | Scope, decision, evidence, bindings, dependency pins, clause, exceptions, approval, audience and publication key | Claim sheet, guarantee index, impact and consumer eligibility |

## Review verdict

See also the [system acceptance review](validation.md) for change, release, deployment and incident handling beyond the pilot.

**Pass with warnings for product design.** The ownership, command, projection and failure paths are specified. The full pilot verdict is a document review. The narrow journal checks do not certify the other transitions.

| Check | Design finding | Implementation evidence still required |
| --- | --- | --- |
| Identity and causality | Each recorded event has one owner, one initiating command and a defined consumer. Stream versions order local decisions | Round-trip fixtures and rejected malformed inputs |
| Independent decisions | Each command declares its own minimum Given state. Processors bring validated facts to the boundary | Executable folds and race tests against the chosen store |
| Traceability | Human actions and processor work have recorded sources, an outcome and a recovery path | Replay at every crash point with duplicate and missing deliveries |
| Trust | Publication, applicability and verifier independence are separate decisions | Protected identities, actual policy enforcement and artifact readback |
| Composition | Scope, bindings, controls, alternatives and invalidation are explicit | A checked pilot argument and a deliberate broken consumer |
| Coverage | This pilot model describes verification. The wider design assigns delivery, runtime and feedback to separate owners | [Delivery work](../../../_TODO.md) and [unresolved evidence](../../../_PENDING.md) |

Before implementing remote execution, exercise the lease, timeout, withdrawal and budget races with a bounded TLA+ model. Prove local transition invariants in Lean over exact definitions or state the translation gap. Exercise real decision sequences under an independent oracle in Hydro. Test guarded JetStream publishes, process interruption and external effects separately.
