# Run the verification dashboard

Follow one Scheduler change through design checks, implementation, source review, local deployment and two scheduled reports. The dashboard reads the retained project journal. Opening a screen never approves work.

For a Git checkout, [submit a commit with the CLI](repository-cli.md#open-the-dashboard-for-a-commit). Open the URL printed by `trogon verify status`. Repository checks show the commit and published guarantees. The signed Scheduler profile also shows the component and runtime.

## Inspect open requirement work

In a checks project with a [committed requirements manifest](trace-requirements.md), **Requirement work** shows the number of requirements, open questions and proposed tasks at submission. Compare the manifest digest with `trogon verify plan --submission` in the same checkout. That command gives you the questions and proposed work behind the counts.

The dashboard shows counts only when the submitted report matches the journal registration and every current claim. They describe work to consider. Publishing a theorem or a model check leaves the link to the implementation unproved.

## Inspect a packaged Scheduler

Use the [chart instructions](../../../../devops/helm/charts/trogon-verification/README.md) to enable the read-only sidecar and forward its loopback port. **Runtime** shows the signed destination, generation, merged revision, artifact, qualification digest and expiry. **Ready** requires the active journal grant, the matching verifier file and a readiness marker still locked by the Scheduler. An isolated grant with no matching runtime stays pending. The dashboard cannot sign a decision, reload a route or dispatch work. Actual delivery needs a separate occurrence receipt.

## Start a signed release

Follow [Run a reviewed Scheduler release](workflow.md#require-separate-reviewers) to prepare a private project, launch the dashboard on port 9151 and load the signed Atlas rule. Choose **Start workflow**. In **Signed release**, the browser can show a pending decision, download its exact bytes and request reconciliation. It cannot sign or approve.

| Where work stops                                      | Who acts next                                                                                                                |
| ----------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------- |
| Admission, acceptance, publication or design approval | The named reviewer reads the rule and evidence and signs each decision separately.                                           |
| Design or source check                                | The verifier inspects the receipt and controls and signs the result.                                                         |
| Implementation                                        | Board assigns work. Harness edits the source with local tools. The launcher commits the candidate and checks its Lean proof. |
| Code review                                           | The reviewer inspects the committed change, source proof and mutation results.                                               |
| Build                                                 | The builder receives the [approved request](build-candidate.md), then returns the compiled component and signed statement.   |
| Release review                                        | The reviewer checks the artifact and probes required by the plan and decides whether this release may route locally.         |
| Complete                                              | The Scheduler can start the requested report runs. Inspect the generation, artifact and each result under **Runtime**.       |

For an isolated check with disposable signers, follow [Repeat the integration checks](workflow.md#repeat-the-integration-checks). Its read-only dashboard shows the recorded release and provider receipts after the workers stop.

Follow the [signature procedure](workflow.md#inspect-and-sign-each-decision) for a pending review. The launcher resumes after receiving the matching signature. After a restart choose **Resume workflow** to recheck the original inputs before allowing traffic. If a decision is pending, do not create another project to bypass it.

## Inspect the active decision

Use `mise run --skip-tools verification:dashboard` in a submitted TrogonAI checkout to see the current URL and the pending decision. The command reads the same session as `trogon verify status`. If the service is stopped, repeat `trogon verify submit` for the original commit to reconnect.

**Evidence** shows the receipt, scope, checks and negative controls pinned to each claim. The signed Scheduler workflow also shows the latest local producer receipts, including TLC, Lean and Hydro. Inspect a row for limits, direct inputs, controls, versions and a command to repeat. [Diagnose input changes](diagnostics.md) before requesting another review. A newer receipt in the evidence directory cannot change a pinned claim.

**Event journal** filters by logical stream or text. Search for a command ID, object digest, actor, correlation or event. A project position counts committed decisions in this project. JetStream sequences may skip ahead when projects share a journal. A refusal advances the project position and preserves the affected stream version.

## Understand the deployment boundary

A [signed deployment](report-live.md#run-through-a-reviewed-deployment) runs the installed Wasm Decider inside the local Scheduler. For Create, Pause, Resume and Remove the guest and native implementation decide against the same history. The Scheduler accepts matching decisions and checks the active route again before committing a guest append. The native host owns timer processing and delivery. Losing authorization blocks new intake. It cannot recall an operation already in flight.

The [report exercise](report-live.md) creates a paused schedule and resumes it through that route for each provider. Inspect the stored artifact digest, deployment and generation alongside the event, result and cleanup receipts. The workloads run on local wasmCloud and Kubernetes in kind. A saved receipt establishes what happened during that run. It cannot authorize a release or establish current provider health.

## Recover a signed run

Follow [the recovery procedure](workflow.md#recover-a-paused-run) with the original project, keys and storage. A missing pin or incompatible stream blocks reconnection. Keep the original state for investigation. If a provider run was interrupted, inspect the retained reports before dispatching more work. An absent receipt leaves the outcome unknown. A completed schedule cannot establish cleanup.

## Observe an existing project

Set the [NATS client settings and original incarnation](run-platform.md#register-a-project-over-nats). Run the built CLI from the repository root.

```sh
rsworkspace/target/debug/trogon-verification --project "$PROJECT" \
  --incarnation "$INCARNATION" dashboard --port 9150
```

Omitting `operate` makes the dashboard read-only. For a [reviewed workflow](workflow.md), replace the CLI's `workflow` subcommand with `dashboard --port 9150 operate` and keep the same trusted input arguments. Paths, reviewer identities and component selection stay on the server. Browser actions use a bounded same-origin request with the displayed project, journal incarnation, stage and position. A concurrent decision or a different journal on the same port requires a fresh review. The launcher checks the pinned journal before running local adapters. An expired route cannot start another provider comparison.

Use `--report-receipt FILE` before `operate` for a report journal in the same account and application. Use `--report-archive FILE` for separately saved results. Each option can be repeated. The dashboard never displays raw provider output, sandbox handles or broker credentials.

## Check the signed dashboard

Install the Console workspace dependencies with the repository lockfile. The [signed integration](workflow.md#repeat-the-integration-checks) checks the dashboard while a review is pending and after the component has been routed. To repeat the read-only assertions on a retained signed test, start its archive viewer and pass its port to the dashboard test.

```sh
mise exec -- node tsworkspace/apps/console/test/verification-dashboard.mjs 9152
```

The archived observations describe the stopped test. They cannot authorize commands or confirm a running deployment.
