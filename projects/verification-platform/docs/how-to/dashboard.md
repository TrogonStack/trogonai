# Run the verification dashboard

Follow one Scheduler change through design checks, implementation, source review, local deployment and two scheduled reports. The dashboard reads the retained project journal. Opening a screen never approves work.

For a Git checkout, [submit a commit with the CLI](repository-cli.md#open-the-dashboard-for-a-commit). Open the URL printed by `trogon verify status`. Repository checks show the commit and published guarantees. The signed Scheduler profile also shows the component and runtime.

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

## Start a local rehearsal

Use a private, single-user development machine. Follow the [product prerequisites](connect-products.md#build-the-owners), [Scheduler proof setup](../../../scheduler-proof/SETUP.md) and, for both report runs, [provider prerequisites](report-live.md#prepare-a-disposable-environment). Install the repository toolchain and TypeScript workspace dependencies. Set `ATLAS_CHECKOUT` to your trusted local Atlas checkout.

From the TrogonAI root, build the product owners and collect the two required Scheduler receipts. Preparation regenerates the local Scheduler source proof. Keep the checkout stable through review.

```sh
mise run --skip-tools verification:prepare-dashboard "$ATLAS_CHECKOUT" --providers
mise run --skip-tools verification:dashboard --atlas "$ATLAS_CHECKOUT" --providers
```

Open [the dashboard](http://127.0.0.1:9148/). Omit `--providers` from both commands to stop at the local route. Choose `--session trial-b --port 9150` for another run with its own store. The [launcher](../../dashboard.py) starts a dedicated loopback NATS server on a random port and discards inherited NATS connection settings. Keep both ports private. Local processes can reach them. There is no user authentication on the rehearsal dashboard or its broker.

## Review a rehearsal

Select **Start workflow** and confirm. The project registers its inputs, opens the change and proposes the design claim. The overview animates recorded transitions. A moving dot indicates an observed connection in the selected history. It is independent of throughput and current worker activity.

| Stop | What to inspect | Result of approval |
| --- | --- | --- |
| Design admission | Open **Claims**. Read the objective, bounded journal model, control inventory and exclusions. | The project funds one inspection and offers the missing work. The contributor submits a pinned receipt and the verifier checks it. |
| Design review | Open **Checks** and inspect the supported result. Read the event and object references in **Event journal**. | The rehearsal accepts and publishes the scoped design claim. A committed implementation request starts the local Board and Harness assignment. |
| Implementation | Watch the launch terminal. The adapter exercises a removed schedule and a valid paused schedule in a disposable workspace. | The launcher imports the completed patch and resumes automatically. A missing or ambiguous result stops progress. |
| Source admission and review | Open the source claim. Inspect the Lean theorem inventory, mutations and candidate digest. | The source receives its own verification and review before the candidate and component are checked. |
| Release review | Inspect **Releases**, the recorded build, artifact checks and approval packet. | The local target installs the selected bytes, runs both Wasmtime probes, routes the generation and reads it back. |
| Complete | Inspect **Runtime** for the wasmCloud and Kubernetes occurrences, event comparisons, results and cleanup. | With `--providers` the launcher starts the disposable Scheduler and Sandbox exercise once. Each receipt appears as it is saved. |

Rehearsal approvals use local identities and cannot be imported into a signed release.

**Evidence** shows the receipt, scope, checks and negative controls pinned to each claim. Operator and rehearsal dashboards also show the latest local producer receipts, including TLC, Lean and Hydro. Inspect a row for limits, direct inputs, controls, versions and a command to repeat. [Diagnose input changes](diagnostics.md) before substituting a new receipt. The two claims retain the digests selected for this release. A newer receipt in the evidence directory cannot update those claims.

**Event journal** filters by logical stream or text. Search for a command ID, object digest, actor, correlation or event. A project position counts committed decisions in this project. JetStream sequences may skip ahead when projects share a journal. A refusal advances the project position and preserves the affected stream version.

## Understand the deployment boundary

A [signed deployment](report-live.md#run-through-a-reviewed-deployment) runs the installed Wasm Decider inside the local Scheduler. For Create, Pause, Resume and Remove the guest and native implementation decide against the same history. The Scheduler accepts matching decisions and checks the active route again before committing a guest append. The native host owns timer processing and delivery. Losing authorization blocks new intake. It cannot recall an operation already in flight.

The [report exercise](report-live.md) creates a paused schedule and resumes it through that route for each provider. Inspect the stored artifact digest, deployment and generation alongside the event, result and cleanup receipts. The workloads run on local wasmCloud and Kubernetes in kind. A saved receipt establishes what happened during that run. It cannot authorize a release or establish current provider health.

A rehearsal uses a scripted Harness provider and an operator-supplied component. It compares just the initial Create decision with the native Scheduler. The report labels distinguish that comparison from a routed command.

## Recover and inspect a rehearsal

Stop with Ctrl+C. Restart the same command and choose **Resume workflow** to reconcile the pinned history. A rehearsal session under `.trogonai/verification/dashboard/` retains the journal incarnation, evidence selection, local target, product observations and optional reports. Keep it private. The guard stream is file-backed and its probe messages expire independently. A missing pin or incompatible stream blocks reconnection. Keep the original state for investigation.

If a provider run was interrupted, inspect the retained files before creating another session. The presence of the reports directory prevents automatic rescheduling on restart, even when one receipt is absent. Missing or unreadable receipts stay unavailable. Never infer cleanup from a completed schedule.

**Rehearse incident** records a simulated unexpected resume, holds the source guarantee and contains the local route. Confirm that **Findings** lists the hold, the claim is no longer reusable and the target reports `contained`. Use a fresh session for a new release. This exercise does not revoke work that already passed to a provider.

## Observe an existing project

Set the [NATS client settings and original incarnation](run-platform.md#register-a-project-over-nats). Run the built CLI from the repository root.

```sh
rsworkspace/target/debug/trogon-verification --project "$PROJECT" \
  --incarnation "$INCARNATION" dashboard --port 9150
```

Omitting `operate` makes the dashboard read-only. For a [reviewed workflow](workflow.md), replace the CLI's `workflow` subcommand with `dashboard --port 9150 operate` and keep the same trusted input arguments. Paths, reviewer identities and component selection stay on the server. Browser actions use a bounded same-origin request with the displayed project, journal incarnation, stage and position. A concurrent decision or a different journal on the same port requires a fresh review. The launcher checks the pinned journal before running local adapters. An expired route cannot start another provider comparison.

Use `--report-receipt FILE` before `operate` for a report journal in the same account and application. Use `--report-archive FILE` for separately saved results. Each option can be repeated. The dashboard never displays raw provider output, sandbox handles or broker credentials.

## Repeat the controls test

With the built CLI, local evidence and installed Console dependencies, [collect a completed product run](connect-products.md) under `.trogonai/verification/products/rehearsal-scheduler` using the project `rehearsal-scheduler`. Then run the test below. It starts a fresh session on a free loopback port, exercises the embedded UI through a DOM client and leaves the existing release untouched.

```sh
mise exec -- node --test projects/verification-platform/integrations/test-dashboard.mjs
```

To test the whole sequence in a new private session, run the preparation command with `--providers`, export `ATLAS_CHECKOUT` and opt in below. This run uses simulated approvals, a fresh Atlas export, Board and Harness work, and both disposable providers. It checks the two event comparisons and cleanup receipts in **Runtime** before containing the test deployment. It does not use the retained product packet.

```sh
VERIFY_DASHBOARD_PROVIDERS=1 mise exec -- node --test projects/verification-platform/integrations/test-dashboard.mjs
```
