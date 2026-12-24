# Design decisions and evidence still needed

[Delivery plan](_PLAN.md) · [Work items](_TODO.md) · 18 December 2026

The [Event Model](docs/explanation/event-model.md) sets the pilot defaults. The identifiers below remain stable for work item links. Open evidence gaps limit what the platform can claim. They do not block local design or discovery.

## PENDING-001

**What does removing a schedule promise about dispatched work?** The [scheduler theorem](../scheduler-proof/README.md) covers replay and resume. A worker could have already started an effect. The domain owner must define the point at which cancellation takes effect, how to treat in-flight operations and which actions require reconciliation. Until then, show “We don't know” on that claim. Resume TODO-027 with the approved Given/When/Then cases. TODO-019 remains independent.

## PENDING-002

**Keep acceleration advisory.** Discovery stays read-only. Keep the normal producer path and any fresh-run requirement. Require paired [measurements](docs/how-to/measure.md), equivalent coverage, no stale acceptance and a documented resource tradeoff before promoting an optimization. TODO-026 supplies the missing data.

## PENDING-003

**Decided for the pilot.** A reviewer independent of the author, contributors and check attestations admits the scope and evaluates its evidence. Eligible obligations open automatically within the approved allowance. Ambiguous work goes to a domain expert. Publication always needs a separate explicit approval by an independent reviewer. A demonstrated violation cannot be waived. An exception closes work as unproved and cannot satisfy another claim. Atlas and Board read authorized projections. See the [worked decision](docs/tutorial/verification-task.md).

## PENDING-004

**Decided for the pilot.** Task alone owns contributor leases and submissions. Durable NATS may supply timers and workflow progress. Board owns separate coding assignments and cannot grant a verification Task lease. Use trusted decision time, generation fencing and a guarded JetStream append for actions requiring current evidence. Enforce external deadlines at the target. Keep execution local until the [race and recovery cases](docs/reference/event-model/scenarios.md) pass with real identity, storage and isolation controls. The [Durable lease model](../durable-nats/lean/README.md) informs that work. It does not prove this new protocol.

## PENDING-005

**Keep reuse project-local by default.** Publication makes a scoped result discoverable within the approved audience. Cross-project reuse requires an explicit policy for producer trust, read access, retention, withdrawal and fresh checks on both sides. Until that is enforced, show candidates only. Keep raw evidence private, preserve existing gates and exclude [Hydro](../hydro-verification/README.md) from CI. TODO-030 must demonstrate one eligible producer and a rollback before any expansion.

## PENDING-006

**JetStream is the project authority.** Every logical history in a project shares the [same last-subject-sequence filter](docs/reference/coordination.md#transaction-contract). Each decision commits in one record. Project history supplies the command results, holds, pins and pending work. Object storage, projections and provider actions have separate recovery rules. Scheduler product history remains independent.

The [bounded model and isolated checks](docs/reference/event-model/validation.md#jetstream-transaction-checks) cover the core race. TODO-042 and TODO-043 must qualify the actual adapter under delayed acknowledgements, concurrent withdrawals, retention pressure, restart and replica failure. Measure contention before considering a different partition. Splitting a project across unrelated guards requires a new consistency argument.

## PENDING-007

**Deployment qualification is per target.** Require a signed plan, independent build checks and release approval, observed bytes, isolated probes, generation fencing, controlled traffic and a tested recovery path. The [host requirements](docs/reference/event-model/delivery.md#adapter-contracts) include work missing from the current hosts. TODO-049 through TODO-053 establish those capabilities. A manual install cannot be labelled an automatically verified rollout.

## PENDING-008

**Production feedback is restricted.** Keep observations private until a data reviewer approves a synthetic example and its audience. A credible conflict blocks affected reliance even before the review queue catches up. A narrow remediation authorization may allow a checked correction to a held target. It cannot waive a claim. TODO-054 through TODO-060 must exercise provider uncertainty, correction, redaction, replay, recovery and the [complete incident path](docs/reference/event-model/production.md#finding). Service-specific retention periods, restore objectives, traffic thresholds, escalation owners and allowed principals must be supplied by the target policy before enabling a live deployment.
