# Verification platform

Find a TLA+, Lean or Hydro check for a change in TrogonAI. See what it covers, how to run it, which failures are expected and what a passing result leaves open.

[Verify a GitHub repository](docs/how-to/repository-cli.md) with `trogon verify`. Commit your checks, run them locally or on GitHub Actions, then follow signed reviews and publication on the dashboard. The Scheduler profile continues through a signed component build and a local route.

[Trace an agreed requirement to its checks](docs/how-to/trace-requirements.md) and inspect the [delivery boundaries](docs/explanation/verification-delivery.md). Model results, source references and implementation proof remain distinct.

For the complete design, start with [From an Atlas rule to a running Decider](docs/explanation/system-architecture.md). Follow a [Scheduler change through production](docs/tutorial/scheduler-release.md) or look up a decision in the [system Event Model](docs/reference/event-model/system.md). The hosted deployment remains a proposal.

[Run a Scheduler release locally](docs/how-to/run-platform.md) with the Rust command service, an [event-sourced JetStream journal](docs/reference/event-model/journal.md) and a compiled Decider component. The [TLA+ model and broker checks](docs/reference/event-model/validation.md#jetstream-transaction-checks) exercise the transaction boundary. [Open the dashboard](docs/how-to/dashboard.md) to review design and source claims, follow [Atlas, Board and Harness](docs/how-to/connect-products.md), inspect a local Wasmtime deployment and compare the Scheduler's events with [wasmCloud and Kubernetes report runs](docs/how-to/report-live.md).

[Start a signed release](docs/how-to/workflow.md) to run a local Harness assignment, check the committed source, [build the reviewed component](docs/how-to/build-candidate.md) and use it for Scheduler commands. The reviewer decides whether it can ship. The verifier checks the evidence and the builder signs the artifact. The native Scheduler owns timer execution.

[Package the Scheduler with Docker and Helm](docs/how-to/package-scheduler.md) to recover a signed release from a shared JetStream account. The optional dashboard shows the destination, approved component and readiness of that pod.

[Inspect evidence and input drift](docs/how-to/diagnostics.md) or [follow the active decision](docs/how-to/dashboard.md#inspect-the-active-decision) from the repository CLI.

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

Automatic check selection and reuse across projects remain open. The catalog does not execute checks, resolve dependencies, cache verdicts or replace any existing gate. Hydro remains local-only.

## Collect local evidence

The [evidence runner](evidence.py) executes one reviewed producer per invocation. Run these commands from the repository root. Set `RECEIPT` to the digest returned by the producer you want to inspect.

```sh
python3 projects/verification-platform/evidence.py preflight
python3 projects/verification-platform/evidence.py run journal-tlc
python3 projects/verification-platform/evidence.py run journal-lean
python3 projects/verification-platform/evidence.py run hydro
python3 projects/verification-platform/evidence.py inspect "$RECEIPT"
```

Preflight lists fixed commands, the direct inputs it can fingerprint and missing launchers. It does not start Docker or certify tool versions. Execution requires the producer to exit successfully and emit the expected inventory and controls. The [Lean laws](Journal.lean) model a newest-first list with one record per command and length as the comparison value. TLC explores the bounded protocol. Hydro exercises actual Scheduler decisions locally and remains disabled in CI.

Each successful run writes private, content-addressed output and an advisory receipt under `.trogonai/verification/evidence`. Keep producer logs private. Inspection verifies the receipt, output, artifacts and retained direct inputs, rechecks the inventory and lists changes in the checkout. A clean list cannot establish transitive input equality, independent review or current permission to reuse the result. Repeat checks after a toolchain, external dependency or runtime change.

## Maintain the catalog

Edit [catalog.json](catalog.json) and the reviewed scope and launcher definitions in [catalog.py](catalog.py) together. Supply the owning guide, actual inputs, controls and exclusions. These source links aid discovery. They are incomplete as build fingerprints.

```sh
mise run --skip-tools check:verification-platform
```

This validates catalog references and runs [the discovery tests](test_catalog.py) and [evidence tests](test_evidence.py) without invoking the listed producers. Run the producer itself to obtain evidence.
