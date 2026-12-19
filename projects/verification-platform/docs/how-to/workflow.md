# Run a reviewed Scheduler release

Use the [workflow command](../../../../rsworkspace/crates/verification/trogon-verification/src/workflow.rs) to follow a Scheduler change from a design claim to a runnable local Decider. Every invocation resumes the same project from JetStream and stops at the next decision. Use a new project and a separate private target directory for each release.

## Prepare the operator workspace

Run these commands from the repository root in a trusted checkout. Configure an isolated JetStream account as described in [Run the platform](run-platform.md#register-a-project-over-nats). Keep evidence, command files and NATS credentials private. The workflow stores producer logs in the account's Object Store. Use separate accounts for rehearsals and reviewed runs.

Build the Scheduler component and the CLI. Install the [owner proof prerequisites](../../../scheduler-proof/SETUP.md). Collect the [Scheduler journal and Scheduler proof receipts](evidence.md) after the final source and dependency changes.

```sh
mise run --skip-tools artifacts:wasm-components
(cd rsworkspace && mise exec -- cargo build --locked -p trogon-verification --features scheduler-target)
mise run verification:scheduler-proof
umask 077
mkdir -p .trogonai/verification
SESSION="$(mktemp -d .trogonai/verification/scheduler.XXXXXXXX)"
python3 projects/verification-platform/evidence.py run scheduler-journal --timeout 1800 > "$SESSION/design.json"
python3 projects/verification-platform/evidence.py run scheduler-proof > "$SESSION/source.json"
DESIGN="$(jq -er .receipt "$SESSION/design.json")"
SOURCE="$(jq -er .receipt "$SESSION/source.json")"
VERIFY="$PWD/rsworkspace/target/debug/trogon-verification"
COMPONENT="$PWD/rsworkspace/dist/decider/schedules.wasm"
```

Inspect the receipts before using them. The journal producer checks a bounded wakeup protocol with TLC, Lean and storage tests. The source producer checks the owner's retained Scheduler proof, including the theorem that removal prevents resume. These establish different properties. Review the source assumptions, control outcomes and direct input digests in the saved files. Inspection rejects changed inputs and corrupt or missing producer objects. Repeat the owner validation when the toolchain changes.

## Rehearse the review gates

In a disposable account, use a project beginning with `rehearsal-`. This mode uses local role names and explicitly simulated Atlas, Board and Harness references unless you supply a matching [product run](connect-products.md) with `--products`. The broker, staged evidence, component checks and local target are real. The operator can exercise each review without an independent grant in this mode.

```sh
PROJECT=rehearsal-scheduler
"$VERIFY" --project "$PROJECT" init > "$SESSION/journal.json"
INCARNATION="$(jq -er .incarnation "$SESSION/journal.json")"

scheduler_workflow() {
  "$VERIFY" --project "$PROJECT" --incarnation "$INCARNATION" workflow \
    --root "$SESSION" --component "$COMPONENT" --design "$DESIGN" --source "$SOURCE" \
    --reviewer independent "$@"
}

scheduler_workflow --rehearsal
"$VERIFY" --project "$PROJECT" --incarnation "$INCARNATION" inspect
```

Read the returned `stage`, `next` and `position`. Inspect the corresponding evidence and project history before each decision. Use only the approval matching the displayed stage.

| Stage | What to check | Rehearsal action |
| --- | --- | --- |
| `design-admission` | The journal claim names the intended model, controls and bounded budget. | `scheduler_workflow --rehearsal --approve design-admission` |
| `design-review` | The offered task concluded with the inspected model receipt. Approve publication and the design before implementation. | `scheduler_workflow --rehearsal --approve design-review` |
| `source-admission` | The Board attempt and submitted patch identify the intended source and ResumeSchedule digest. | `scheduler_workflow --rehearsal --approve source-admission` |
| `source-review` | The independent check covers the source inventory, assumptions and rejected mutations. Approve publication and the integrated source. | `scheduler_workflow --rehearsal --approve source-review` |
| `release-review` | Compare the candidate, uploaded component SHA-256, operator-supplied provenance and strict Wasmtime suite results. | `scheduler_workflow --rehearsal --approve release-review` |
| `complete` | Confirm the local target selected the approved bytes and recorded the install, probes and route. | `scheduler_workflow --rehearsal` |

Use `scheduler_workflow --rehearsal --incident` after completion to inject an explicitly simulated unexpected resume. Inspect the held source guarantee, finding and containment receipt. The local target now refuses new reads of the routed component. Existing readers must fence their own work. Repeating the command recovers the same incident.

## Require separate reviewers

Use a fresh private session and isolated account with the same evidence collection steps. Choose a project outside the rehearsal namespace and follow the [product adapter prerequisites](connect-products.md). Set `ATLAS_CHECKOUT` to the Atlas repository directory and define the same `scheduler_workflow` helper. The commands below provision a new account journal. Reuse the original incarnation if the journal already exists.

```sh
PROJECT=scheduler-local
"$VERIFY" --project "$PROJECT" init > "$SESSION/journal.json"
INCARNATION="$(jq -er .incarnation "$SESSION/journal.json")"
PRODUCTS="$SESSION/products"
python3 projects/verification-platform/integrations/products.py design \
  --state "$PRODUCTS" --atlas "$ATLAS_CHECKOUT" --project "$PROJECT"
python3 projects/verification-platform/integrations/products.py inspect --state "$PRODUCTS" --until design
scheduler_workflow --products "$PRODUCTS" > "$SESSION/review.json"
jq '{stage, next, role, reviewer, position}' "$SESSION/review.json"
```

The local adapter uses a signed Atlas scope, local Board and Harness and a scripted loopback provider. It exercises an existing Decider with a controlled patch. The workflow checks the product project, mode and submitted ResumeSchedule source digest. Board and Harness deliveries import prior observations. The acceptance time records the import into this workflow. The build record binds the operator-supplied Wasm digest to the candidate. Establish reproducible build provenance independently before trusting that mapping outside this local exercise.

Configure [broker permissions](run-platform.md#register-a-project-over-nats) for each review subject. The trusted writer uses the following bindings in separate terminals. Only the named grant holder may publish to its command subject. Never give the operator or browser the reviewers' client credentials.

| Grant | Actor | Role | Decision |
| --- | --- | --- | --- |
| `verification` | `workflow-verifier` | `verifier` | Inspect the submitted inventory independently and record support. |
| `proof` | `independent` | `reviewer` | Admit, accept and publish each claim in separate decisions. |
| `design` | `independent` | `design-reviewer` | Approve the published design. |
| `source` | `independent` | `code-reviewer` | Accept the integrated source. |
| `release` | `independent` | `release-owner` | Authorize the exact release packet. |

For each row, set `GRANT`, `ACTOR` and `ROLE` from that row in the writer terminal. The reviewer identity must be independent of the contributor, verifier, builder and artifact checker.

```sh
"$VERIFY" --project "$PROJECT" --incarnation "$INCARNATION" serve "$GRANT" "$ACTOR" "$ROLE"
```

At each pause, the operator exports the pending command to the appropriate reviewer through a private channel.

```sh
jq -e '.command' "$SESSION/review.json" > "$SESSION/command.json"
```

The grant holder inspects the project, claim, inventory, controls, exact command and pins. For a verification request, repeat `evidence.py inspect` against the submitted digest in the trusted checkout. Stop if the receipt fails validation or the proposed decision is unsupported. To approve, submit the unmodified file in the grant holder's terminal.

```sh
"$VERIFY" --project "$PROJECT" submit "$GRANT" "$SESSION/command.json"
```

After each accepted command, the operator repeats `scheduler_workflow --products "$PRODUCTS" > "$SESSION/review.json"` and reads the new stage, role and command. More than one command can share a review stage. When the operator sees `implementation`, the design has been approved and the implementation request recorded. Run the Board and Harness assignment against the same local scope, then resume.

```sh
python3 projects/verification-platform/integrations/products.py run --state "$PRODUCTS" --project "$PROJECT"
python3 projects/verification-platform/integrations/products.py inspect --state "$PRODUCTS"
scheduler_workflow --products "$PRODUCTS" > "$SESSION/review.json"
```

A previously completed matching product directory can also be imported directly. The workflow then omits the implementation pause. Continue the separate verification and review decisions for source and release. The workflow stops emitting review requests when the target reaches `complete`. It rejects `--approve` and `--incident` in this mode.

## Recover a paused run

Reuse the original incarnation, project, target directory, reviewer, product packet, component and receipts. The project pins the input identities and one day of authority at registration. A contributor has a five-minute lease for the submission. A lost reply can be recovered by resubmitting the exact command under the same grant. If a target operation has started and the target has no matching receipt, reconcile the prior attempt before any retry. A changed input, expired attempt or final refusal needs a new reviewed decision outside this bounded release. Never erase history to clear a refusal.

The [target worker](../../../../rsworkspace/crates/verification/trogon-verification/src/target_worker.rs) performs a local installation, positive and negative probes and route selection. Completion records verified local bytes. It provides no production issuer, hosted Scheduler, Kubernetes or wasmCloud rollout.

## Repeat the integration checks

The [workflow tests](../../../../rsworkspace/crates/verification/trogon-verification/tests/workflow.rs) start disposable JetStream servers. The opt-in cases use the default evidence directory, the built Scheduler component and a completed local product packet under `.trogonai/verification/products/scheduler-local`. They exercise separate grant subjects, replay on both sides of approval, changed component rejection, withdrawal and containment. Broker account ACLs require their own deployment check.

```sh
(cd rsworkspace && mise exec -- cargo test --locked -p trogon-verification \
  --features scheduler-target --test workflow -- --include-ignored --test-threads=1)
```
