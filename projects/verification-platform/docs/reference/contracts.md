# Proposed verification records and decisions

[Documentation](../README.md) · [Architecture](../explanation/architecture.md)

The [version 1 record parser](verification-records.md) checks local claims, bindings, inputs, attempts, observations and receipts. Decomposition and decision records below remain design requirements. The existing [catalog](../../catalog.json) describes where checks live. It carries no authority to certify results.

## Records

| Record | Required information | Identity and change rule |
| --- | --- | --- |
| Claim | Stable name, exact predicate, quantified domain, assumptions, exclusions, owner, revision and required evidence | Pin the statement independently of the implementation. A weaker statement creates a different revision. |
| Decomposition | Parent revision, child revisions, required or alternative edges, shared assumptions and implication evidence | A change to a child statement or argument requires review of the implication. Reject circular justification. |
| Binding | Consumer revision, provider theorem, substitutions, premise-to-evidence mapping and correspondence to the actual code path | Establish that all named assumptions hold for this consumer. Record any uncovered path. |
| Input manifest | Producer revision, relevant source closure, generated inputs, build features, toolchain, checker, models, configuration, limits, environment and policy digests | Capture bytes including dirty changes. Unknown inputs disable reuse. A commit hash alone misses local edits. |
| Attempt | Request identity, attempt identity, issuer, tool, input digest, budget, start, terminal status and artifact references | Redelivery of identical input retains the attempt. A retry after failure gets a new attempt linked to the old one. |
| Observation | Named item, method, actual outcome, scope, witness or diagnostic and artifact digest | Retain each result in a mixed suite separately. Missing items remain visible. |
| Receipt | Manifest digest, observed inventory, expected controls, observed controls, verifier identity and provenance | Verify referenced bytes before promotion. An interrupted write must leave no usable receipt. |
| Decision | Claim revision, cited bindings and receipts, policy revision, reasons, unresolved requirements, reviewer or waiver reference | Immutable for that input set. Reevaluation appends a new decision. A waiver stays visible as unproved. |

### Example of consumer applicability

The following JSON is a proposed diagnostic shape. Symbolic references are for explanation only. Use the version 1 format for machine validation.

```json
{
  "claim": "scheduler.wakeup.original-request-at-most-once",
  "revision": "example-a",
  "requires": [
    {
      "theorem": "DeciderStore.immutableGuardAtMostOnce",
      "scope": "lean-model",
      "premises": [
        {"name": "same-original-guard", "status": "unresolved"},
        {"name": "atomic-compare-and-append", "status": "unresolved"},
        {"name": "positions-never-reused", "status": "unresolved"}
      ]
    }
  ],
  "decision": "unresolved",
  "reason": "The store theorem alone cannot establish the caller and backend premises."
}
```

A producer's proof can remain valid when a binding fails. Store any counterexample against the precise claim or premise it contradicts. An invalid binding alone does not refute every possible implementation of the parent.

## Interpret results on independent axes

| Axis | Examples |
| --- | --- |
| Execution | Completed, unavailable, timed out, interrupted, malformed, skipped by policy |
| Observed behavior | Theorem checked, invariant violated, scenario passed, replay diverged, no observation |
| Control | Expected outcome matched, unexpected result, missing witness, missing test |
| Scope | Protocol model, abstract theorem, hand translation, source projection, finite execution, integration observation |
| Applicability | Current for these inputs, stale, incomplete dependencies, conflicting evidence |
| Claim | Established within scope, refuted, unresolved, disputed, explicitly waived |

“Inherited” records how a conclusion was obtained. It requires valid evidence and satisfied bindings just as a direct result does. For example, TLC can complete, violate `AtMostOnce` on the expected mutant and pass the control. No positive verdict for the production system follows. A compiler crash cannot serve as the same counterexample.

## Resolve and invalidate

1. Parse a versioned record with strict required fields and unique keys. Resolve references within the authorized project. Reject unknown major formats, cycles, incompatible subjects and inconsistent duplicate identities.
1. Compute stable content digests over canonical typed inputs. Keep semantic order for events, proof arguments and client sequences. Sort only collections declared unordered. Store environment facts that influence execution. Keep host paths, credentials and unrelated data out of portable evidence.
1. Visit dependencies before their consumers. A required edge must close. An alternative needs one complete admissible argument. Background citations cannot discharge a premise. Any contradictory current evidence requires review.
1. Verify checker policy, exact subject, artifact bytes, inventory, controls, bounds, freshness and provenance before admitting a receipt. A hash detects changed content. It cannot identify a trusted verifier by itself.
1. Compare each consumer's requirements to the available evidence. Reject a weaker method, reduced coverage or changed assumption unless an explicit policy revision permits it. Keep uncovered obligations available for further work.
1. When a digest changes, traverse reverse dependencies and explain the first changed input on each affected path. Recompute bindings before re-running unchanged producers. Incomplete dependency discovery widens selection. Expose a forced fresh run.
1. Record immutable results in the [JetStream journal](event-model/journal.md). Index committed records at their verified project positions. Check current authority against the complete prefix at the next write. A late worker can add historical evidence but cannot replace a newer decision.

## Failure and replay semantics

Write artifacts to temporary storage, verify them and publish by content digest. After readback, a single guarded journal record binds the receipt, object pins and any follow-up work. [Retirement](event-model/journal.md#object-retirement) competes on the same project head. Separate caches of build products from receipts. A cache eviction may cost time but must not confer success. Preserve the producer's own evidence paths and local freshness checks.

The [verification stream contracts](event-model/streams.md) assign verification decisions to Project, Claim, Task and Check. The [projection contracts](event-model/views.md) explain recovery, fencing and ownership. Keep initiator and causality in the event context. Retain artifact references and business reasons in the payload. Project views by stream version with gap detection. Rebuilding those views issues no external commands. Reconcile ambiguous dispatch before retrying. A workflow timeout leaves the external outcome unknown. See [coordination](coordination.md) for system identities, request digests, time and storage, and [delivery](event-model/delivery.md#identities-and-authority) for artifact, target and activation records.
