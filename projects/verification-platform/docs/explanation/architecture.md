# Architecture for reusable verification

[Documentation](../README.md) · [Delivery plan](../../_PLAN.md)

This page describes the evidence subsystem in the [system architecture](system-architecture.md). The [coordination contract](../reference/coordination.md) specifies the shared service and its guarded JetStream adapter.

A maintainer editing the scheduler wants to know which behavior could change, how to check it quickly and what remains unproved. The project starts with a read-only catalog. [Run the local implementation](../how-to/run-platform.md) for evidence collection, project decisions and a Scheduler release. Automatic resolution, shared execution and cross-project reuse below are design goals.

## Follow a change

Suppose a change affects only the scheduler's resume decision. A maintainer should see the existing Hydro removal scenario, the source-linked Lean proof and the relevant Rust integration checks. The report should explain whether the change touches the storage protocol. If the dependency information is incomplete, it should show that uncertainty and widen the selection. A path match alone cannot justify excluding work.

```mermaid
flowchart TD
  A["Question, revision and change set"] --> B["Catalog and input discovery"]
  B --> C["Resolve claims and prerequisites"]
  C --> D["Explain selected checks and reuse candidates"]
  D --> E["Local execution under producer rules"]
  E --> T["TLC protocol configurations"]
  E --> L["Lean theorem suites"]
  E --> H["Hydro local scenarios"]
  T --> I["Method-specific import and control checks"]
  L --> I
  H --> I
  I --> J["Immutable artifacts and receipts"]
  J --> K["Evaluate assumptions and evidence policy"]
  C --> K
  K --> R["Report conclusions, gaps and reasons"]
  K --> Q["Unresolved obligations"]
  Q -.-> A
```

The dotted arrow requires a new request or an admitted follow-up. It must have an owner, a budget and a stopping condition. An unexplained failure cannot enqueue itself forever.

See [how a backend change becomes verification work](backend-verification.md) for a contested append, the evidence the store suite produces and the caller binding a reviewer still needs.

## Components and ownership

| Boundary | Accepts | Produces | Responsibility |
| --- | --- | --- | --- |
| Catalog | Reviewed repository descriptors | Discoverable checks and their entrypoints | Validate references and explain the tool, cost and scope. Keep dispatch out of discovery. |
| Resolver | Claim revisions, inputs, evidence policy, dependency graph | Required premises, candidate reuse, missing work and reasons | Detect cycles and incompatible assumptions. Explain every exclusion. |
| Planner | Unresolved work, installed tools, execution policy and limits | A reproducible list of eligible checks | Respect local-only work, coalesce identical requests and reserve CPU, memory, build locks and containers. |
| Producer adapter | An allowed producer ID and validated parameters | Invocation record, raw output and outputs by digest | Invoke an existing entrypoint with explicit arguments. Preserve exit status, cancellation, working directory and tool identity. Never execute commands supplied by a receipt. |
| Importer | Raw artifacts and the expected producer contract | Method-specific observations and control verdicts | Reject missing checks, partial output, unknown formats and mismatched inputs. Preserve failed runs. |
| Evidence store | Immutable blobs, manifests and dependency edges | Receipts, provenance and reverse dependencies | Read back verified bytes, then reference them in a single guarded journal record. Rebuild indexes and dashboards from the feed. |
| Decision evaluator | Exact requirements and admissible evidence | An explained decision per claim revision | Check correspondence, assumptions, composition and conflicts. A checker failure leaves the claim unresolved. |
| CLI and later clients | Decision and work records | Text, stable JSON and links to reproduce | Show precise scope, reason for reevaluation and who can answer each question. |

The [record contract](../reference/contracts.md) defines the interfaces between these components. The CLI can call them in one process for discovery and inspection. For authoritative writes, use one retained JetStream project feed and the [conditional publish protocol](../reference/coordination.md#write-algorithm).

## Prove once, establish applicability per consumer

The [store law](../../../decider-store-contract/StoreLaws.lean) `DeciderStore.immutableGuardAtMostOnce` concerns deliveries of a request with a fixed original position in the abstract history model. A successful append advances the position and it cannot return to that guard. The same request therefore cannot win again. The store also needs faithful, ordered retained history to support the surrounding recovery argument.

The [scheduler journal](../../../decider-store-contract/JOURNAL.md) is the first proposed consumer. Follow these separate claims through the graph.

| Question | Evidence to seek | Limit |
| --- | --- | --- |
| Does the original guarded request commit at most once in the model? | Store law, statement and axiom inventory | Does not establish that every retry preserves that request. |
| Does a restart preserve the canonical request? | [Journal laws](../../../decider-store-contract/JournalLaws.lean), source-linked [journal checks](../../../scheduler-journal-proof/README.md) and the retained journal contract | Keep backend receipt validity, canonical selection and retention assumptions visible. |
| Can the protocol fail when a caller refreshes the guard? | [Guarded](../../../../tlaworkspace/decider-journal/Guarded.cfg) and [RefreshGuard](../../../../tlaworkspace/decider-journal/RefreshGuard.cfg) TLC runs | The second configuration is expected to violate `AtMostOnce`. Its success as a control supplies a model counterexample. |
| Does the configured adapter honor the contract? | Conditional append, crash and trace conformance evidence from the [store suite](../../../decider-store-contract/README.md) | Observed executions have environment and failure bounds. A deployment still needs evidence for its storage assumptions. |

A proposal that replaces the old position with the latest one after an uncertain reply breaks the consumer's premise. Keep the theorem. Reopen the affected application and its dependent claims. A TLC mutation illustrates the danger. A separate source-level control must show that the application's evidence changes when its actual caller changes.

For a different consumer, reuse the theorem and any applicable adapter evidence. Require fresh evidence for that consumer's path, configuration and external effects. A promise about an internal append cannot establish that a provider charged a card once.

## Keep the methods distinct

- **TLA+ and TLC** explore a protocol under a declared configuration. Record the constants, fairness, checked properties and counterexample. A successful control may contain a real violation.
- **Lean** checks an exact proposition. Distinguish an abstract law, a hand translation and a theorem over definitions derived from compiler output. Bind source correspondence and its trusted assumptions explicitly.
- **Hydro** explores finite client orderings against production decisions. Its scheduler harness serializes decision and fold. A passing run does not exercise concurrent storage or arbitrary process failure.

The methods can inform one another. Convert a TLC trace into a proposed Given/When/Then case only after mapping each abstract step to an observable action. A trace with an interrupted append needs a storage harness. Hydro's current serialized scheduler scenarios cannot reproduce that interruption. Record an unmapped step as a gap. Keep the original trace.

## Speed up the development loop

| Source of delay | Proposed intervention | Safety condition |
| --- | --- | --- |
| Locating tools and examples | Check catalog, preflight and copyable cases from existing owners | Validate references on checkout changes. Keep the original command reachable. |
| Authoring | Generate a local starting point from a reviewed protocol, theorem or scenario template | Require a meaningful assertion, a reachable success and a deliberately broken example. A generated skeleton cannot satisfy a claim. |
| Setup and compilation | Reuse pinned TLC tooling, verified Lean dependencies and compatible Hydro build products | A build cache accelerates execution. It provides no verdict. Never share mutable proof directories between concurrent runs. |
| Repeating unchanged work | Index complete input manifests and dependency edges | Reuse only matching admissible evidence. Respect every producer's fresh-run rules. |
| Diagnosing failures | Attach the first failed predicate, trace or input sequence to the claim and a reproduction command | Preserve full logs and failed attempts. Distinguish an interrupted process from a counterexample. |
| Waiting for independent work | Schedule independent tasks within host limits | Keep the work and assertions fixed when [measuring](../how-to/measure.md) scheduling effects. |

## From local checks to distributed contributions

A planner can propose a claim and a decomposition. A split has its own obligation to establish that the child results imply the parent under named assumptions. A checked implication can precede the child proofs. Refuting a child blocks a route and may leave the parent open. Reject circular dependencies. Separate alternative arguments from jointly required premises.

For example, give one agent the scheduler's deletion invariant and another the reachable paused-to-enabled behavior. A third can reproduce the counterexample when the guard is removed. Each worker receives a pinned statement, approved sources, allowed entrypoint, limits and expected artifacts. Independent verification binds results to the same revisions. A new attempt gets a new identity. A duplicate delivery of the old attempt returns its receipt.

In the proposed shared deployment, verification Deciders own claim revisions, assignments and check decisions. A live processor creates durable execution requests with stable identities. Durable NATS could resume waiting work and TrogonAI sessions could run the permitted tasks. The [Event Model](event-model.md) gives Task exclusive control of contributor leases. It fences submissions by holder, generation and trusted expiry. Eligible obligations open automatically within the approved budget. An independent reviewer must authorize publication. The workflow owns progress, while the claim evaluator owns admissibility. Rebuild Board and Atlas views from recorded decisions without dispatching work during replay.

Atlas could capture the intended rule and unresolved policy. Board could show what is available, waiting, disputed or stale. Preserve failed approaches, explanatory notes and the evidence behind any readable report. Keep the verification system's own evidence independently reproducible. Remote workers, a public marketplace and production integration remain outside the local pilot.
