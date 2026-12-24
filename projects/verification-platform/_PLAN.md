# Verification platform delivery plan

Proposed direction · 18 December 2026 · [Work items](_TODO.md) · [Decisions and evidence gaps](_PENDING.md)

[System architecture](docs/explanation/system-architecture.md) · [System Event Model](docs/reference/event-model/system.md) · [Implementation checklist](_TODO.md)

## Goal

A maintainer changing a Decider should find the relevant TLA+, Lean and Hydro checks, get the smallest useful result, and see exactly which guarantees need review. A second project should reuse a checked theorem by establishing its assumptions. A reader should be able to reproduce a finding after the original session ends.

The wider product connects an approved Atlas design to a reviewed implementation, an independently checked build and an observed deployment. Production findings can become reviewed regressions. [Walk through the Scheduler example](docs/tutorial/scheduler-release.md). The initial release focuses on local development. Later capabilities require separate evidence before activation.

Start with [existing producers](docs/reference/producers.md). The source baseline is TrogonAI revision `52499916aae203d80fc5281db937e37be3625277`. Today a developer must find separate commands, distinguish a successful violation control from a failing invariant and interpret different scopes of evidence. The [catalog](README.md) addresses discovery. The [bounded journal model](docs/reference/event-model/validation.md#jetstream-transaction-checks) exercises one proposed concurrency protocol. The [local dashboard](docs/how-to/dashboard.md) exercises staged review, product receipts, local component delivery and native Scheduler event comparison through two report providers. The [work items](_TODO.md) describe outstanding acceptance criteria, including production qualification.

## Return each check to the product requirement

The [requirements report](docs/how-to/trace-requirements.md) provides an authoring surface: keep Given/When/Then, original implementation references, assumptions and unanswered questions connected to validated observations. Its initial state is deliberately unproved. The report does not alter existing publication authority.

The [delivery boundaries](docs/explanation/verification-delivery.md) distinguish this reusable capability from Scheduler-specific proof work. Backend qualification blocks the affected implementation claim; independent product work can continue. Bind reviewed Atlas requirements to admissible implementation evidence before describing the full conversation-to-proof workflow as delivered.

## Boundaries

- Keep the project in this repository. Define portable data contracts before deciding whether any part needs a service or independent release.
- Use [JetStream as the authority for project decisions](docs/reference/coordination.md#transaction-contract). Rebuild state, command results, holds and work from retained records. Keep every competing writer on the same project guard. Independently test external effects and object storage.
- Leave models, proofs, simulations, required tests and authority for results with their current owners. Do not move TLC into shared CI or bypass Hydro's local-only restriction.
- Keep the developer feedback path separate from release decisions. A cache hit, successful command, agent opinion or workflow join cannot establish a business claim by itself.
- Begin with repository files and a local CLI. Public work distribution, a hosted registry, remote execution and automatic policy decisions are outside the initial delivery.

## Find the right check

Make every catalog entry explain its prerequisites, inputs, limits, controls and authoritative command. Add authoring examples, targeted filters and preflight diagnostics. Use the [measurement procedure](docs/how-to/measure.md) to discover whether setup, authoring, execution or interpreting results costs the most time.

**Exit.** Starting with a scheduler change and no session history, a contributor can select and run a relevant case for each method, identify an expected failure and name an uncovered behavior. Preserve each producer's refusal behavior.

## Collect typed evidence

Define a local claim, requirement and receipt format. Start by importing real outputs from the journal TLC configurations, the store theorem and scheduler replay proof, and the Hydro removal scenario. Distinguish the verdict about the subject from whether a control behaved as expected. Require provenance and clear failure states before accepting any result.

**Exit.** A single report can show a bounded model result, a theorem with assumptions and a finite execution result without collapsing them into a common proof. Missing, malformed, obsolete and contradictory evidence survive a reload with their reasons.

## Reuse and invalidate

Use the [guard recovery pilot](docs/explanation/architecture.md#prove-once-establish-applicability-per-consumer). Resolve a consumer's premises against exact evidence. Include the scheduler revision and a deliberately changed consumer that refreshes an old guard. Also model scheduler removal as a separate question shared by Hydro and Lean.

**Exit.** Explain why a changed guard invalidates one application of a theorem while the original theorem remains available. Demonstrate both unnecessary reruns avoided and mandatory reruns retained against a full independent run.

## Accelerate safely

Add change impact, isolated caches for build inputs and evidence, and resource-aware scheduling only after the conservative resolver is testable. Keep the user able to request a fresh full run. Optimize each producer separately and preserve timeouts and adverse results.

**Exit.** Repeated paired trials show which workloads benefit, along with misses, variation and cold costs. Any stale acceptance, missing required control or undisclosed scope reduction blocks promotion.

## Prove the project transaction

Use the project feed to order admissions, reservations, leases, evidence withdrawals and release decisions. Start with the existing [withdrawal and retry model](../../tlaworkspace/verification-journal/VerificationJournal.tla). Extend it to competing writers, stale claims and missing deliveries. Compare the model against retained traces from the actual adapter.

**Exit.** One accepted publish recovers the exact outcome and work after an interrupted response. A withdrawal on a different logical subject defeats stale approval. A competing project does not interfere. No live effect depends on an unverified checkpoint or on the broker's finite duplicate window.

## Share verified work

After local reuse works, export a readable decision to Atlas and Board. Trial a private worker on a bounded obligation with a second independent checker. Follow the [Event Model](docs/explanation/event-model.md). The Claim stream authorizes bounded work, Task alone grants contributor leases, Check records independent outcomes and a reviewer approves publication. Rehearse [failure scenarios](docs/reference/event-model/scenarios.md) locally before any private dispatch.

**Exit.** Restart the coordinator, deliver a duplicate, replace a stale worker and rebuild the view. Preserve a single accepted decision for the intended revision, show unresolved premises and reproduce the decisive artifact without the original worker.

## Deliver and operate a reviewed Decider

Use the [Change contract](docs/reference/event-model/change.md) to check the product design before coding. Assign implementation work through Board, isolate the session through Harness and Sandbox and recheck the exact integrated source. Exercise missing evidence, loss of an assignment and an intentionally flawed patch.

**Exit.** A reviewer can identify the rule behind the change and reproduce why a candidate was accepted or blocked. A stopped change, revoked premise or new conflicting observation prevents further reliance.

Build for an explicit target, approve the tested bytes independently and follow the [deployment protocol](docs/reference/event-model/delivery.md). Qualify each target and downstream provider separately. Demonstrate the [runtime and feedback path](docs/reference/event-model/production.md) under failure before asking an owner to enable it.

**Exit.** The [system acceptance review](docs/reference/event-model/validation.md) has reproducible results for the selected profile. A failed deployment can be contained, a report can be traced to its occurrence and an approved finding can generate a successor design without disclosing restricted material. No delivery path inherits readiness from another.

## Risks and stop conditions

Untracked inputs can make reuse unsound. Unknown impact requires a conservative rerun or an unresolved result. An implementation proof can target the wrong property. Require a pinned statement, positive reachability and a relevant mutation control. A simulator can silently execute no tests. Require actual scenario identities and completion counts. A system can verify its own incorrect report. Keep the original artifacts and an independent reproduction path.
