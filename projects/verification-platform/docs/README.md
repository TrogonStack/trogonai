# Verification platform documentation

[Project and CLI](../README.md) · [Plan](../_PLAN.md) · [Work items](../_TODO.md) · [Open decisions](../_PENDING.md)

[Verify a GitHub repository](how-to/repository-cli.md) from its checkout. Set up checks, submit a commit, follow reviews and export a receipt.

[Trace Given/When/Then requirements](how-to/trace-requirements.md) to committed source and retained evidence, or [review what the tooling must deliver](explanation/verification-delivery.md).

[Record unanswered domain questions and reviewed answers](how-to/record-domain-decisions.md) with stable IDs linked to the affected requirements. These authoring records carry no approval authority.

[Bind a requirement to a formal statement](how-to/bind-formal-statements.md) with an exact pinned Lean proposition and its hypotheses.

[Plan the remaining verification work](how-to/plan-verification-work.md) with separate domain questions, engineering gaps and reusable check references. The preview executes and assigns nothing.

[Inspect an authenticated Atlas scenario origin](how-to/inspect-atlas-origin.md) while retaining the separate approval and implementation-correspondence boundaries.

[Inspect raw native Atlas manifests](how-to/inspect-native-atlas.md) with the pinned owner parser while retaining file order, repeated inputs and typed entity data. This offline inspection is unattested.

[Inspect a trusted native Atlas origin](how-to/inspect-native-atlas-origin.md) to retain an exact native Decision and scenario beside a declared requirement, with an independently pinned issuer and checked entity-to-SnapshotEntry correspondence. Opt in to bounded native model analysis with `--analyze`; the report preserves findings and exact examined scenario subjects. Use `--check-storage-keys` to check exported keys with the owner's canonical codec while keeping full stored-snapshot identity separate. Paired `--snapshot` and `--snapshot-manifests` inputs can bind a supplied full catalog-entity view to the signed CURRENT root while leaving operational rows, etags, transport, durability and implementation correctness outside that match.

## Follow a change from Atlas to production

[Run a signed Scheduler release](how-to/workflow.md) and [follow it on the dashboard](how-to/dashboard.md#start-a-signed-release). [Run the command service](how-to/run-platform.md) to inspect the underlying decisions.

- [Connect Atlas, Board and Harness](how-to/connect-products.md) and [build the approved component](how-to/build-candidate.md).
- [Check the merged Scheduler source](how-to/merged-source.md) and [package the approved runtime with Docker and Helm](how-to/package-scheduler.md).
- [Inspect evidence and input changes](how-to/diagnostics.md) and [check scheduled report execution](how-to/report-live.md).

- [Understand the architecture](explanation/system-architecture.md) and the verification gates before code, after integration and on the built artifact.
- [Walk through a late Resume](tutorial/scheduler-release.md) from the product rule to an observed deployment, a production problem and a corrective release.
- [Find a stream or screen](reference/event-model/system.md) by the question it answers. Read the timeline across human actions, processors, commands, events and views.

| To inspect | Open |
| --- | --- |
| Atlas export, design review, Board, Harness, Sandbox and accepted source | [Change](reference/event-model/change.md) |
| Admission, bounded work, verification and publication | [Project, Claim, Task and Check](reference/event-model/streams.md) |
| Provenance, Wasmtime, native Scheduler on Kubernetes, probes and rollback | [Release and Deployment](reference/event-model/delivery.md) |
| Live scheduler commands, report work on wasmCloud or Kubernetes, incident response and feedback | [Production and Finding](reference/event-model/production.md) |
| JetStream subjects, guards, recovery and private workers | [Coordination](reference/coordination.md#transaction-contract) |
| Atomic decision records, withdrawal race, delivery attempts and object retirement | [Project journal](reference/event-model/journal.md) |
| Run the TLA+ guard model and interpret the control traces | [Transaction checks](reference/event-model/validation.md#jetstream-transaction-checks) |
| Field origins, rejection tests, negative controls and operational limits | [System acceptance review](reference/event-model/validation.md) |

[Inspect exact verification targets](reference/check-targets.md) to compare a requirement with the configured proposition, model control or scenario inventory.

## Use the existing checks

- [Collect and recheck local evidence](how-to/evidence.md) including the retained JetStream trace and the omitted-suffix control.

- [Find and run a focused check](how-to/first-check.md) with a known TLC counterexample, a Lean law and finite Hydro scenarios.
- [Choose the right producer](reference/producers.md) and distinguish an abstract model from implementation evidence.
- [Replay the control fixtures](how-to/control-fixtures.md) to distinguish a failed check from a deliberately broken example.
- [Measure feedback time](how-to/measure.md) while preserving the same obligations and controls.

## Follow the verification workflow

- [Walk through a task](tutorial/verification-task.md) from an admitted question through the exact contributor package, independent check and publication.
- [Follow a backend change](explanation/backend-verification.md) from a stale resume attempt through JetStream trace checking, new work and selective reuse.
- [Read the verification Event Model](explanation/event-model.md) by role and follow the timeline across streams.
- [Inspect command and event contracts](reference/event-model/streams.md) for decision state, input, recorded fields and rejection rules.
- [Trace screens, work queues and recovery](reference/event-model/views.md) to find out what raises work, what stops it and how a restart behaves.
- [Exercise handoffs and failure scenarios](reference/event-model/scenarios.md) and review the design limits.

## Understand the proposal

- [Evidence architecture](explanation/architecture.md) follows a change through selection, execution, independent checking and selective invalidation.
- [Record contracts](reference/contracts.md) describe claims, assumptions, controls and receipts. Validate [local verification records](reference/verification-records.md) before importing evidence.
- [Worked examples](explanation/examples.md) show why a checked split can leave the parent open, and where recovery ends for a payment or a cancelled order.

The catalog reports commands and scope. The evidence runner collects selected producer outputs. The Rust service commits decisions, checks staged objects and supports a local Scheduler target. Cross-project resolution, hosted integrations and distributed execution remain proposed work.
