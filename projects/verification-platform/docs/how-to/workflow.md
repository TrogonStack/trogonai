# Run a reviewed Scheduler release

Follow one Scheduler change from a signed Atlas model to a local Scheduler running the reviewed WebAssembly Decider. The assignment adds a compile-time `Eq` check for the generated `ResumeSchedule` command. A Rust test checks equality by schedule identity. The proof checks that removing a schedule still prevents a delayed resume. A signed request covers one exact decision. Reading the dashboard never authorizes a release.

## Require separate reviewers

The project owner chooses who can approve a release. An operator starts the workflow and can resume it. The operator needs only the public information the project uses to recognize the following participants.

| Participant     | Responsibility                                                                                                            | What the operator receives                                                          |
| --- | --- | --- |
| Atlas publisher | Identifies the project rule and examples that may enter review                                                            | Signed `atlas.json`, public `issuer.pem` and independently approved `issuer.sha256` |
| Reviewer        | Decides whether to fund work, accept evidence, publish a guarantee, approve design and source, and authorize this release | Account name and `reviewer.pub`                                                     |
| Verifier        | Checks the submitted proof, its limits and the controls, then signs the result                                            | `verifier.pub`                                                                      |
| Builder         | Compiles the reviewed commit and signs a statement tying the component to it                                              | `builder.pub`                                                                       |

The last three files are distinct OpenSSH Ed25519 public keys. Keep signing agents with their owners. A key tells the software which signatures to accept. The project owner still has to establish who controls it. Generating keys on the operator's machine cannot establish independent review. Without those assignments use the [isolated integration test](#repeat-the-integration-checks) to exercise the software.

### Prepare the operator workspace

Use a trusted single-user workstation and a clean repository checkout. Follow the [product prerequisites](connect-products.md#build-the-owners) and [Scheduler proof setup](../../../scheduler-proof/SETUP.md). For report execution also prepare the [disposable providers](report-live.md#prepare-a-disposable-environment). Install the pinned Python, Lean, Node, pnpm and wasm-tools versions. Run `(cd tsworkspace && mise exec -- pnpm install --frozen-lockfile --ignore-scripts)` for the dashboard tests. Set `AENEAS_DIR` to the absolute path of the trusted Aeneas installation so the separate candidate checkout can find it.

Set `RELEASE` to a new private directory for this release. Put the files in the table directly inside it. Use the [approved export](connect-products.md#inspect-the-rule-before-work-starts) for the intended project. The issuer fingerprint is the lowercase SHA-256 of the DER-encoded public key, obtained separately from the bundle. Set `PROJECT` to that project's slug, `REVIEWER` to the independent reviewer's account name, `ATLAS_CHECKOUT` to the trusted Atlas checkout and `GGUF` to the local model file. Use absolute paths.

```sh
umask 077
chmod 700 "$RELEASE"
mise run --skip-tools verification:prepare-dashboard "$ATLAS_CHECKOUT" --signed --providers
mise run --skip-tools verification:release --release-dir "$RELEASE" \
  --project "$PROJECT" --reviewer "$REVIEWER" --model-file "$GGUF" \
  --atlas "$ATLAS_CHECKOUT" --providers
```

Omit `--providers` from both commands to stop at a verified local route. Preparation builds the tools and checks the Scheduler journal. The component is built later from the approved source. Leave the trusted checkout at the same commit until the release ends.

Open the [signed dashboard](http://127.0.0.1:9151/). Check the project and choose **Start workflow**. The [launcher](../../release.py) uses a dedicated file-backed JetStream server on a random loopback port. Keep the workstation private. Other local processes can reach the dashboard and broker. The launcher does not provide multi-user isolation, remote identity management or a production deployment.

### Inspect and sign each decision

1. Read **Workflow** and **Event journal**. The launcher saves each pending request as `reviews/wf-<action>-<head>.json`. Use **Review request** to download the same bytes. Several decisions may share a stage.
1. Send the original file and access to the corresponding evidence to the responsible person through the project's approved channel. The verifier handles the `verifier` role. The reviewer handles the other review roles.
1. The recipient checks the project, journal incarnation, head, policy, actor, role and full command. Inspect the object digests, input files, expected controls and assumptions. For design, repeat [evidence inspection](evidence.md) on the journal receipt. For source, compare the committed change with the Board submission and [verify the candidate proof](build-candidate.md#verify-the-committed-source). For release, compare the artifact, build statement and Wasmtime check results.
1. If the recipient approves, they sign the unchanged request in their own environment with their own SSH agent. Set `PUBLIC_KEY` to the public key file and `FILE` to the request. Run `ssh-add -T "$PUBLIC_KEY"` to confirm that the agent holds the matching signing key. Stop if this check fails. Do not reformat the JSON or append a newline.

```sh
ssh-keygen -Y sign -n trogon-verification-review-v1 -f "$PUBLIC_KEY" "$FILE"
```

Return only the detached signature. Place it atomically alongside the original request as `<request>.json.sig`. The launcher submits it and resumes after the journal accepts the decision. A missing signature leaves work pending. A changed request, wrong role or stale head cannot authorize the next step. On disagreement, withhold the signature and return the reason to the project owner.

### Follow implementation, build and delivery

After design approval, the launcher takes the implementation request from JetStream, opens and claims the Board task and runs Harness against the local model. It checks the submitted change against the narrow editing scope and runs the Rust controls. It commits that file in an isolated checkout and runs the Scheduler proof against that commit. Look in `products/`, `candidate/`, `candidate-evidence/` and `source.receipt` for the evidence. The trusted checkout's original proof stays separate.

After source review, **Build request** exposes the approved request. Wait for `request.json` and follow [Build the approved Scheduler candidate](build-candidate.md). The operator receives the resulting `build/` directory. The dashboard verifies the builder's signature, checks the exact bytes and waits for the release owner's decision. Approval allows local install, probes and routing. With `--providers`, the Scheduler runs the [report exercise](report-live.md#run-through-a-reviewed-deployment) against that route. Inspect the resulting **Runtime** receipts.

### Use an existing private broker

For a packaged Scheduler, follow [the shared journal and route approval procedure](package-scheduler.md#connect-a-reviewed-change-to-shared-storage) from the start of the release. A loopback project cannot be converted into a shared release by changing its broker URL.

For a manually operated project follow [Run the platform](run-platform.md#register-a-project-over-nats) and [Connect the products](connect-products.md). Use the original journal incarnation. Configure NATS permissions so only the corresponding writer can mutate the journal. Run the CLI from the trusted repository root.

```sh
VERIFY="$PWD/rsworkspace/target/debug/trogon-verification"
"$VERIFY" --project "$PROJECT" --incarnation "$INCARNATION" workflow \
  --root "$RELEASE/target" --release-dir "$RELEASE" --checkout "$RELEASE/candidate" \
  --products "$RELEASE/products" --design "$DESIGN" --reviewer "$REVIEWER" \
  > "$RELEASE/progress.json"
```

Use `DESIGN` from the current `scheduler-journal` evidence. Create a private target directory first. At a review gate use `jq -jer .review "$RELEASE/progress.json" > "$FILE"` to extract the exact document without a trailing newline. Each writer runs `serve-review GRANT ACTOR ROLE PUBLIC_KEY` with the project and incarnation. Use a distinct grant for each role. The actor is `workflow-verifier` for `verifier` and the named reviewer for `reviewer`, `design-reviewer`, `code-reviewer` and `release-owner`. After signing, submit with the same grant.

```sh
"$VERIFY" --project "$PROJECT" --incarnation "$INCARNATION" \
  submit-review "$GRANT" "$FILE" "$FILE.sig"
```

Repeat the workflow command after each decision. At `implementation`, run the [assignment](connect-products.md#open-work-and-check-the-candidate) with the emitted request reference. Prepare the [candidate checkout and proof](build-candidate.md) before resuming. At `build`, send the build request to the builder. A signed project rejects browser approvals, simulated incidents and a preselected component.

## Recover a paused run

Restart the same launcher and select **Resume workflow**. Preserve the project, private directory, evidence, original target, trust inputs, model and base commit. The journal retains accepted decisions and the exact signature pins. An unchanged retry can recover a lost response. The route remains unavailable after restart until reconciliation succeeds. Registration gives this run a one-day authority window. A proof task has a five-minute submission lease.

If a candidate checkout is incomplete, inspect the retained commit and proof before proceeding. If a provider operation has an uncertain outcome, inspect its receipt before retrying. A `reports/` directory prevents automatic rescheduling. A changed input, expired attempt or final refusal needs a new decision. Never erase history to clear a refusal.

## Repeat the integration checks

Use the signed preparation command and export `ATLAS_CHECKOUT` and `AENEAS_DIR`. The integration test starts a fresh Atlas writer, an offline model, local product services and disposable signing agents. It drives the operator API, checks the deployment and restart behavior and alters the test artifact to confirm that the route closes. All signatures belong to the test. They have no authority over a project release.

```sh
ARCHIVE="$PWD/.trogonai/verification/signed-observation-$(date +%s)"
VERIFY_SIGNED_ARCHIVE="$ARCHIVE" VERIFY_SIGNED_RELEASE=1 VERIFY_MODEL_FILE="$GGUF" VERIFY_DASHBOARD_PROVIDERS=1 \
  mise exec -- python3 -B projects/verification-platform/integrations/test_release.py
```

To inspect the recorded test, open a read-only dashboard on [port 9152](http://127.0.0.1:9152/). The test copies the stopped journal, installed target and provider receipts into the new private archive. It retains no signing agent. The route shown is the last local observation. This dashboard cannot start work, accept reviews or authorize Scheduler traffic.

```sh
mise exec -- python3 -B projects/verification-platform/observe_test.py "$ARCHIVE"
```

Omit `VERIFY_SIGNED_ARCHIVE` to discard the test journal on exit. Omit `VERIFY_DASHBOARD_PROVIDERS` to skip the provider runs. The [dashboard checks](dashboard.md#check-the-signed-dashboard) require Node and the installed Console dependencies.
