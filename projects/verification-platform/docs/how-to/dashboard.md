# Run the verification dashboard

Follow one Scheduler change through design checks, implementation, source review, local deployment and two scheduled reports. The dashboard reads the retained project journal. Opening a screen never approves work.

## Start a local rehearsal

Use a private, single-user development machine. Follow the [product prerequisites](connect-products.md#build-the-owners), [Scheduler proof setup](../../../scheduler-proof/SETUP.md) and, for both report runs, [provider prerequisites](report-live.md#prepare-a-disposable-environment). Install the repository toolchain and TypeScript workspace dependencies. Set `ATLAS_CHECKOUT` to your trusted local Atlas checkout.

From the TrogonAI root, build the product owners and collect the two required Scheduler receipts. Preparation regenerates the local Scheduler source proof. Keep the checkout stable through review.

```sh
mise run --skip-tools verification:prepare-dashboard "$ATLAS_CHECKOUT" --providers
mise run --skip-tools verification:dashboard --atlas "$ATLAS_CHECKOUT" --providers
```

Open [the dashboard](http://127.0.0.1:9148/). Omit `--providers` from both commands to stop at the local route. Choose `--session trial-b --port 9150` for another run with its own store. The [launcher](../../dashboard.py) starts a dedicated loopback NATS server on a random port and discards inherited NATS connection settings. Keep both ports private. Local processes can reach them. There is no user authentication on the rehearsal dashboard or its broker.

## Review the change

Select **Start workflow** and confirm. The project registers its inputs, opens the change and proposes the design claim. The overview animates recorded transitions. A moving dot indicates an observed connection in the selected history. It is independent of throughput and current worker activity.

| Stop | What to inspect | Result of approval |
| --- | --- | --- |
| Design admission | Open **Claims**. Read the objective, bounded journal model, control inventory and exclusions. | The project funds one inspection and offers the missing work. The contributor submits a pinned receipt and the verifier checks it. |
| Design review | Open **Checks** and inspect the supported result. Read the event and object references in **Event journal**. | The rehearsal accepts and publishes the scoped design claim. A committed implementation request starts the local Board and Harness assignment. |
| Implementation | Watch the launch terminal. The adapter exercises a removed schedule and a valid paused schedule in a disposable workspace. | The launcher imports the completed patch and resumes automatically. A missing or ambiguous result stops progress. |
| Source admission and review | Open the source claim. Inspect the Lean theorem inventory, mutations and candidate digest. | The source receives its own verification and review before the candidate and component are checked. |
| Release review | Inspect **Releases**, the recorded build, artifact checks and approval packet. | The local target installs the selected bytes, runs both Wasmtime probes, routes the generation and reads it back. |
| Complete | Inspect **Runtime** for the wasmCloud and Kubernetes occurrences, event comparisons, results and cleanup. | With `--providers` the launcher starts the disposable Scheduler and Sandbox exercise once. Each receipt appears as it is saved. |

These approvals exercise the review path with local identities. [Use independent grants](workflow.md#require-separate-reviewers) to exercise the separated review model. In that mode the browser can download the command and resume after the grant holder submits it. It cannot submit the approval itself.

**Evidence** lists the latest local receipts for the seven registered producers, including TLC, Lean and Hydro. Inspect a row for limits, direct inputs, controls, versions and a command to repeat. [Diagnose input changes](diagnostics.md) before substituting a new receipt. The two claims retain the digests selected for this release. A newer receipt in the evidence directory cannot update those claims.

**Event journal** filters by logical stream or text. Search for a command ID, object digest, actor, correlation or event. A project position counts committed decisions in this project. JetStream sequences may skip ahead when projects share a journal. A refusal advances the project position and preserves the affected stream version.

## Understand the deployment boundary

The reviewed component runs in a local Wasmtime host. For each report, the [Scheduler adapter](../../integrations/schedule-report.mjs) asks that component to decide the first `CreateSchedule` on an empty history. It checks stream identity and event type. It then submits the identical command bytes to the native Scheduler and requires a matching `ScheduleCreated` event digest before continuing. The native Scheduler owns the timer and durable delivery. The Wasm comparison covers that single initial decision.

The [provider exercise](report-live.md) runs report workloads separately on wasmCloud and in a local kind cluster with ordinary containers. **Matched** means the saved comparison refers to the displayed artifact, generation and deployment. The saved files are local observations. They cannot authorize a release or establish current provider health. The local Atlas issuer, scripted Harness provider, operator-supplied build and sandbox policies are for rehearsal only.

## Recover and inspect

Stop with Ctrl+C. Restart the same command and choose **Resume workflow** to reconcile the pinned history. A session under `.trogonai/verification/dashboard/` retains the journal incarnation, evidence selection, local target, product observations and optional reports. Keep it private. The guard stream is file-backed and its probe messages expire independently. A missing pin or incompatible stream blocks reconnection. Keep the original state for investigation.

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
