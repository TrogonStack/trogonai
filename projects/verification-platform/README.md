# Verification platform

Find a TLA+, Lean or Hydro check for a change in TrogonAI. See what it covers, how to run it, which failures are expected and what a passing result leaves open.

For the complete design, start with [From an Atlas rule to a running Decider](docs/explanation/system-architecture.md). Follow a [Scheduler change through production](docs/tutorial/scheduler-release.md) or look up a decision in the [system Event Model](docs/reference/event-model/system.md). These integrations are proposed.

The shared design uses an [event-sourced JetStream journal](docs/reference/event-model/journal.md) to commit each project decision. The [TLA+ model and broker checks](docs/reference/event-model/validation.md#jetstream-transaction-checks) exercise the proposed transaction boundary. The command service remains to be built.

## Use the catalog

The read-only catalog lists existing repository checks. Use Python 3.10 or later from the repository root. Listing and inspecting checks do not start a compiler, simulator or container.

```sh
python3 projects/verification-platform/catalog.py list
python3 projects/verification-platform/catalog.py list --tool lean
python3 projects/verification-platform/catalog.py show tla-check
python3 projects/verification-platform/catalog.py show hydro --json
```

For a scheduler change, try the [local walkthrough](docs/how-to/first-check.md). For example, the journal's `RefreshGuard` configuration should violate `AtMostOnce`. Finding that violation confirms that the control works. It says nothing by itself about the Rust implementation.

| Need | Read |
| --- | --- |
| Understand how a question becomes a task and who verifies it | [Walk through a submission](docs/tutorial/verification-task.md) and [explore the Event Model](docs/explanation/event-model.md) |
| See how a backend change affects scheduler guarantees | [Follow a Decider NATS change](docs/explanation/backend-verification.md) |
| Find an existing check and understand its scope | [Producer reference](docs/reference/producers.md) |
| See how reusable results could shorten the feedback loop | [Architecture](docs/explanation/architecture.md) and [record contracts](docs/reference/contracts.md) |
| Pick up a deliverable with prerequisites and acceptance criteria | [Work items](_TODO.md) |
| Understand the scope and decisions still needed | [Delivery plan](_PLAN.md) and [open decisions](_PENDING.md) |
| Review the measurement procedure and examples | [Documentation](docs/README.md) |

The next milestone would explain which checks apply to a change, import their evidence and reuse a conditional result only when a consumer establishes its premises. The catalog does not execute checks, resolve dependencies, cache verdicts or replace any existing gate. Hydro remains local-only.

## Maintain the catalog

Edit [catalog.json](catalog.json) and the reviewed scope and launcher definitions in [catalog.py](catalog.py) together. Supply the owning guide, actual inputs, controls and exclusions. These source links aid discovery. They are incomplete as build fingerprints.

```sh
mise run --skip-tools check:verification-platform
```

This validates catalog references and runs [the discovery tests](test_catalog.py) without invoking the listed producers. Run the producer itself to obtain evidence.
