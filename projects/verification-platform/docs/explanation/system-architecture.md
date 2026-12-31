# From an Atlas rule to a running Decider

[Walk through a change](../tutorial/scheduler-release.md) · [Event Model](../reference/event-model/system.md) · [Storage and execution](../reference/coordination.md) · [Implementation work](../../_TODO.md#deliver-a-reviewed-change)

A customer removes a weekly report on one device. Another device reconnects with an old request to resume it. **Can that request bring the schedule back?** The same question has different answers at design time, in the Rust implementation, in a deployed build and for an operation already in flight. The system keeps the evidence for each answer attached to the exact thing that was checked.

[Run the dashboard](../how-to/dashboard.md) to exercise the command service, JetStream journal, evidence checks, local Scheduler deployment and scheduled reports. The wider architecture describes the intended product. Hosted integrations, externally authenticated observations and shared operations still require qualification. The [Scheduler journey](../../../../docs/architecture/scheduler-journey.md) illustrates the user experience. The [acceptance review](../reference/event-model/validation.md) names the demonstrations still required.

## What runs locally

The [signed release workflow](../how-to/workflow.md) implements one narrow path. Atlas supplies the signed Resume rule. A reviewer approves the design before the platform commits an implementation request. Board issues the task and Harness uses a local model to add a compile-time `Eq` check for the generated command. A Rust test checks equality by schedule identity. The candidate has its own Git commit, Rust checks and Lean evidence. The verifier signs a result. The reviewer separately decides whether to publish each guarantee. The builder signs the link between the approved commit, build plan and Wasm digest. Only a release decision for that artifact allows installation and routing.

The local Scheduler hosts the selected Wasm Decider and checks its output against native decisions using the same history. Each command append retains the existing JetStream guard. A separate release journal authorizes the route. There is no atomic operation across these journals. A hold prevents new work once observed and cannot retract an already dispatched effect. The [report runs](../how-to/report-live.md) exercise wasmCloud and Kubernetes as workload providers. The Scheduler itself remains a local process.

This path assumes a private workstation, an independently chosen set of trusted public keys and a trusted compiler host. A signed local commit-to-artifact statement does not establish a merged source revision, a remote worker's isolation or a production cluster's state.

## Follow the work

```mermaid
flowchart TB
  A["Atlas · rule and examples"] --> C["Change · pin design"]
  C --> E["Walk example histories"]
  C --> T["TLA+ · explore competing writes"]
  E --> D{"Design review"}
  T --> D
  D -->|revise| A
  D -->|approved| B["Board · implementation issue"]
  B --> H["Harness + Sandbox · reproduce and patch"]
  H --> S["Code review · pin merged source"]
  S --> L["Lean · replay law and binding"]
  S --> Y["Hydro · local command orders"]
  S --> J["JetStream · contested append"]
  S --> G["Owner tests and controls"]
  L --> I{"Implementation review"}
  Y --> I
  J --> I
  G --> I
  I -->|counterexample| B
  I -->|accepted candidate| R["Build once · verify actual artifact"]
  R --> P{"Release owner approves target"}
  P -->|component| W["Decider host · Wasmtime"]
  P -->|native| K["Scheduler · Kubernetes or process"]
  W --> V["Read back identity and probe behavior"]
  K --> V
  V -->|safe to serve| N["Live commands · schedule history"]
  N -->|eligible occurrence| O["Report service · deduplicate"]
  O --> X["Sandbox · wasmCloud or Kubernetes"]
  N -->|suspected violation| F["Production finding"]
  X -->|discrepancy| F
  V -->|failed probe| F
  F -->|hold affected decisions| I
  F -->|sanitized regression| A
```

The happy path follows a successful release. The finding arrows show exceptions. The arrows through a review represent **required evidence for this example**. Every branch has an identity, input revision and admissible result. A green sibling cannot cover a missing branch. A design reviewer can decline the design. A code reviewer can return a patch. The product owner can stop the change. A failed probe can halt locally without sending customer data to Atlas. The native and component paths are deployment choices for one decision surface. They must never introduce competing writers. A component host alone supplies no recurrence service.

## Who owns each decision?

| Boundary | Owns | Contract at the boundary |
| --- | --- | --- |
| Product team in [Atlas](https://github.com/TrogonStack/atlas) | The meaning of a command, example, invariant and exception | Publish a reviewed export with ordered examples. Accept a sanitized regression as a new proposal. An edit cannot rewrite the design under review. |
| [Change](../reference/event-model/change.md) | Which design, code review and source go together | Record gate decisions and immutable references. A rejected patch leaves the last known production deployment alone. |
| [Board](../../../../docs/product/board.md), [Harness](../../../../docs/product/harness.md) and [Sandbox](../../../../docs/product/sandbox.md) | Implementation assignment, agent session and isolated resources respectively | Carry a scoped work request, reproduce the failure, return tests and a patch. A reviewer must bind the actual integrated revision, including merge changes. |
| [Verification](event-model.md) | Project policy, scoped claims, contributor rights and independent checks | A missing premise becomes eligible work. The reviewer decides the claim. A second deliberate action can publish a reusable guarantee. |
| Source and build owners | Protected source, toolchain, build record and retained bytes | Deliver the immutable source closure, dependency inventory, provenance and digest of the exact executable. Rebuilds create new evidence requirements. |
| [Release and Deployment](../reference/event-model/delivery.md) | Eligibility of an artifact for one target and the ordered changes at that target | A release owner approves. A controller applies a specific generation, observes the running identity, probes, admits traffic and reconciles drift. |
| [Scheduler](../../../../docs/product/scheduler.md) and report service | Commands, recurrence and recorded occurrences in Scheduler. Consumption and external report effects in the report service | Compare a wakeup to recorded intent. Correlate delivery to a stable occurrence. Track work already dispatched separately. |
| [Finding](../reference/event-model/production.md#finding) | Which observation warrants action, who can see it, which decisions are held and how to close the incident | A credible contradiction limits current use. Investigate, authorize a specific remedy if necessary and send reviewed reproductions to Atlas and Board. |

Keep the **verification task**, **Board coding assignment**, **Sandbox lease**, **Durable NATS activity** and **scheduled business occurrence** distinct. Completing one can supply input to another. Only its owning system can grant, expire or settle it. For example, a Board task to fix the Rust Decider and a verification task to independently reproduce the defect can run side by side. The author of the patch cannot attest to their own result through another session.

## Verify before code and after code

**Before implementation**, bind examples to named commands, expected events, refusals and unchanged histories. Record both a removal case and a successful resume from a reachable paused state. Walk the design, explore the concurrent protocol and review exclusions. A counterexample in the intended design sends the rule back for a new design revision. A witness for a deliberately broken control belongs to the control. Once the corrected design passes, that failing sequence can seed a Board regression against the old implementation.

**After integration**, replay those same examples against the actual source. Bind the compiler-derived theorem to the input closure and its assumptions. Exercise concrete decisions and a real contested append separately. A useful patch can fail here if the host refreshes a guard or misses a suffix. Send the failing sequence and revision to the implementation owner. Reopen the design only when its meaning or assumptions changed.

| Question in the Scheduler example | What would discharge it | What remains outside the answer |
| --- | --- | --- |
| Is the rule coherent? | Reviewed Atlas cases, including rejection with no new event and the reachable success | Completeness of the product requirements |
| Does the proposed protocol handle a delayed writer? | Bounded TLC exploration of two writers, conditional append, conflict and reread. A deliberately stale variant must produce the named witness | Unbounded executions. The exact two-device extension still needs to be written. |
| Does removal survive replay? | [Lean projection](../../../scheduler-proof/README.md), exact statement, hypotheses, axiom report, extraction identity, positive case and source binding | Broker behavior, panics outside the stated domain, external effects |
| Do the production decisions agree for the chosen histories? | [Hydro](../../../hydro-verification/README.md) enumerates the specified finite client orderings locally. Compare typed results and events to an independent oracle | Concurrent storage, network loss and schedules outside those bounds |
| Does the host protect the decision? | [Adapter trace](backend-verification.md) with stale append, real retained history, snapshot plus suffix, conflict, reread and fresh refusal. Detect the omitted-suffix control | Unexercised failure modes and other backend configurations |
| Is this the executable we reviewed? | Verify provenance, replay cases against the actual module or binary, enforce owner gates and compare the deployed digest, config, host and route to the approval | Equivalence of every compiled behavior to a source theorem |
| Did this production request comply? | Correlate authenticated request, actual running identity, result and bounded authoritative history. Investigate missing observations. | A universal conclusion from a trace or a promise to undo a report already sent |

The [producer reference](../reference/producers.md) defines the existing tools. The [evidence model](architecture.md) explains when their results apply. Each gate pins a finite manifest of mandatory requirements, allowed alternatives, controls and explicit exclusions **before** the fan-out. Changing that manifest requires a new review. A separate acceptance of each required claim feeds the gate. Publishing a guarantee enables reuse under policy. Shipping a build requires its own approval even when every guarantee is current.

## What actually runs?

| Process or store | Local path | Shared deployment proposal |
| --- | --- | --- |
| Authoring and inspection | Catalog, [evidence diagnostics](../how-to/diagnostics.md), product adapters, a CLI and the dashboard | Atlas and Board adapters and authenticated operator clients use the same commands and queries |
| Command service | Run the same Rust decisions in a local process. Use fixtures for pure replay and an isolated JetStream instance for competing writers | Command workers fold the retained project history. One guarded JetStream publish commits the decision, its receipt and authorized work together |
| Event and evidence storage | JetStream journal and Object Store, local producer files and digest verification | JetStream journal per account with one guarded feed per project. Private JetStream Object Store for verified evidence. Rebuildable indexes and checkpoints |
| Work and time | Run only owner-approved local producers. A local operator may import observations | Live processors reconcile outstanding requests. [Durable NATS](../../../durable-nats/README.md) can resume waits and timers. Isolated, authenticated pools run authorized work. Hydro stays local. |
| Build and deployment | Build the Scheduler component, install and probe it with Wasmtime and check the local route. Check the first scheduled command against the native host | A restricted builder stages outputs. Target-specific controllers hold the ability to change a host. Probe runners get disposable test scope. |
| Production | Native Scheduler and [disposable wasmCloud and kind workloads](../how-to/report-live.md), with separate report journals and cleanup receipts | Existing NATS command hosts, JetStream product streams, approved Sandbox providers and product-owned result storage remain independently operable |

## How a project commits a decision

Group code by logical stream, with a pure decision and minimal fold per command, typed codecs and separate processors as in the [service layout](../../../../docs/adr/0045-event-sourced-service-module-layout.md). The [Decider runtime](../../../../rsworkspace/crates/decider/trogon-decider-runtime/src/lib.rs) applies a command to one logical history. The platform's JetStream adapter protects that write against **every intervening project decision**, including a new hold in another history.

```mermaid
flowchart TB
  C["Authorized command and caller guard"] --> F["Read the project through head H"]
  F --> R{"Command already recorded?"}
  R -->|yes| O["Recover original result or reject changed intent"]
  R -->|no| D["Fold target and verify dependencies at H"]
  D --> W{"Conditional publish with project head H"}
  W -->|conflict or lost reply| F
  W -->|accepted| J["One retained JetStream record"]
  J --> U["Command result"]
  J -->|accepted fact| V["Logical histories and projections"]
  J -->|authorized work| P["Pending work"]
  P --> A["Recheck permission and record external attempt"]
  A --> E["Provider call and independent readback"]
  E -->|observation command| C
```

The journal orders short decisions. Proof runs, build jobs and evidence uploads proceed independently. A successful record contains one fact, its command result and any work it authorizes. A final refusal contains only a result. If another writer changes the project before the append, the service reloads the winning history, checks for the original receipt and re-evaluates the request. A lost reply never authorizes a second rollout. See the [withdrawal race](../reference/event-model/journal.md#withdrawal-against-approval) and [broker contract](../reference/coordination.md#transaction-contract).

Assign each deployment target to one project. A target denotes a unique environment, service, routing surface and writer domain. Resolve aliases to one canonical identity before onboarding. Disable automated deployment if multiple projects could mutate the same target. Keep independent projects parallel. Within a busy project, measure conflicts and bound retries.

Scheduler owns a separate JetStream product history. Product commands never require a round trip through verification. The platform cannot make a deployment, a customer effect or an object upload atomic with an approval. A journal outage stops new approvals and controlled changes. A running release follows its last authorized routing and the target's emergency stop policy. Recovery checks the actual target before resuming changes.

## What happens when inputs change?

| First changed input | Preserve | Reopen or stop |
| --- | --- | --- |
| Atlas meaning or required case | Original design, receipts and active build identity for audit | New Change and design review. Block promotion of superseded work. Assess active impact explicitly. |
| Implementation, lockfile or compiler | Design decisions whose premises still hold | Recompute source closure, bindings, tests, candidate, build and release. A branch name is insufficient. |
| JetStream reader only | Applicable abstract store law and unchanged replay theorem | Adapter trace, caller binding and dependent implementation decision. See the [backend example](backend-verification.md). |
| Build recipe, host, policy or target config | Unchanged source evidence if still admissible | Repeat affected build checks, deployment approval and probes. A valid artifact on one target grants no rights on another. |
| Trust withdrawal or credible contradictory trace | Historical decisions, failing artifact and diagnostic trace | Deny affected current use immediately at the authority. Reconcile active deployments, open review and isolate or correct the target under explicit authority. |
| Product rule for in-flight effects | Existing refusal and replay claims within scope | Separate claim for the point of cancellation and the external service contract. Continue to show it as unknown until the product owner defines it. |

Unknown dependencies widen the affected set. A delayed index may cause extra work. It cannot narrow a mandatory check. When an external action may already have happened, the operator first establishes what ran. The system cannot revoke an email or report by replaying a corrected event history.

## How to read the design

- [Walk a change through release and a production incident](../tutorial/scheduler-release.md) to see the people and records in order.
- [Use the system Event Model](../reference/event-model/system.md) to locate the command, source stream, decision, view and next action for any handoff.
- [Inspect the coordination protocol](../reference/coordination.md) for durability, identity, protected writes, distributed workers and recovery.
- [Run the design review](../reference/event-model/validation.md) before treating a proposed integration as operational.
