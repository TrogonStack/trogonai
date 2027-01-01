# Verify a GitHub repository

Run `trogon verify` in a trusted Git checkout. Commit the rules and their controls so another contributor can reproduce the checks. Use the dashboard URL from `submit` to follow the same JetStream journal through review and publication.

| What you want to do | Profile | What `release` gives you |
| --- | --- | --- |
| Check Lean theorems, TLA+ models or Hydro scenarios in your repository | `checks` | A receipt for the published guarantees at one Git commit |
| Take the supported Scheduler change through Atlas, Board, Harness, source proof, signed build and Wasmtime | `scheduler` | A receipt for the reviewed component on the active local route |

Neither profile creates a GitHub release, publishes an image or deploys to a cluster. GitHub hosts the inputs. The journal, review requests, signatures and build outputs stay on the operator's workstation.

## Set up the CLI once

Use macOS or Linux with Git, mise and OpenSSH. Review the TrogonAI checkout before trusting it.

```sh
git clone https://github.com/TrogonStack/trogonai.git
cd trogonai
mise trust
mise install python rust buf github:bytecodealliance/wasm-tools github:nats-io/nats-server github:leanprover/lean4@4.35.0-rc4
(cd rsworkspace && mise exec -- cargo build --locked -p trogon-verification --features scheduler-target)
export TROGON="$PWD/projects/verification-platform/bin/trogon"
"$TROGON" verify --help
```

Use this executable from the project you want to verify. The absolute path also works if your shell already has a command named `trogon`. Inside TrogonAI, `mise run --skip-tools trogon -- verify --help` uses the same CLI. To select another checkout without changing directories, put `--repo "$CHECKOUT"` immediately after `verify`.

The read-only commands `preflight`, `requirements`, `plan`, `atlas-origin`, [`atlas-native-origin`](inspect-native-atlas-origin.md) and `github --check` use installed tools. Their launcher disables automatic mise installation and puts mise in offline mode. Install the pinned Python tool before running these inspections. Native Atlas inspection also requires a trusted inspector executable. Build the verification service for submission and review.

Only run reviewed repositories. Proof files and Cargo builds can execute code. The CLI limits the environment passed to checks, but a local process can still access the workstation. Keep signing agents and protected material away from untrusted changes.

## Reproduce a failure before adopting a check

From the trusted TrogonAI checkout, print the instructions for the example you want to try.

```sh
"$TROGON" verify reproduce --example lean
"$TROGON" verify reproduce --example tlc
"$TROGON" verify reproduce --example hydro --json
```

The command prints setup, the owning guide, coverage limits and a shell recipe. It works before you initialize a project. Review the recipe and run it from the TrogonAI root. It creates a temporary Git repository, prints its path, commits the working example, then commits a one-line change and repeats the same check. The second check should fail. Inspect the change with `git diff HEAD^ HEAD` inside the printed directory. Keep Hydro and the TLC examples on your workstation.

## Check a first commit

In your GitHub project's checkout, create an example with a working Lean theorem and a deliberately broken control. Choose a lowercase project slug of up to 44 characters. Skip initialization if the repository already has the configuration.

```sh
"$TROGON" verify init --project orders --example --github
git add .config/trogon/verify.json verification/Removal.lean verification/BrokenRemoval.lean .github/workflows/trogon-verify.yml
git commit -s -m "test: check that a removed schedule stays removed"
"$TROGON" verify check
```

The example proves that a deleted schedule cannot resume and a paused one can. The broken version allows a deleted schedule to resume. Its proof must fail for that precise reason. Replace the example with your own claims before relying on the results for your application. Omit `--example` to start with an empty list of checks.

`check` runs the committed inputs without starting a service. It returns a nonzero exit code on a failed proof, missing control or dirty checkout. Use `check --json` to compare the commit, tree, configuration digest and check digests on a second machine. The CLI reads regular Git blobs from the current SHA-1 commit. Symlinks, submodule contents and ignored files cannot supply inputs.

### Bind the Lean theorem to its intended statement

The starter records the expected statements alongside the theorem names in `.config/trogon/verify.json`. Keep these statements under review when adapting the example.

```json
{
  "theorems": ["removalPreventsResume", "pausedAllowsResume"],
  "statements": {
    "removalPreventsResume": "canResume Schedule.deleted = false",
    "pausedAllowsResume": "∀ (s : Schedule), s = Schedule.paused → canResume s = true"
  }
}
```

Use the proposition that the pinned Lean version prints after the theorem name, including all hypotheses. Supply one single-line statement per theorem. The checker compares the rendered propositions as text and requires each theorem to be axiom-free. The first theorem must also have a matching negative control. A placeholder, an unrelated compilation error or a different statement fails verification. A change to Lean's rendering may require a reviewed update.

Older configurations without `statements` still check names, axiom reports and the first theorem's negative control. Add the map to detect a weaker statement under the same name. This example describes a hand-written model. Use the [Scheduler source proof](../../../scheduler-proof/README.md) to check a property of the Rust implementation.

### Keep the requirement behind a check

When creating a fresh Lean checks project, add `--requirements` to generate
version 3 Given/When/Then rules bound to the starter's exact pinned Lean
statements:

```sh
"$TROGON" verify init --project orders --example lean --requirements
```

Review and commit `.config/trogon/requirements.json` with the generated check
configuration and model before running `check`. The rules leave production
implementation links empty and record that discovery as unknown. Other
selected examples remain independent checks; the option generates bindings
only for the known Lean rules. It requires a Lean example and the checks
profile. Follow the [statement binding guide](bind-formal-statements.md) to
inspect the requirements and remaining work.

[Add a committed requirements manifest](trace-requirements.md) to an existing
checks project and use `trogon verify requirements` to inspect its Given/When/Then rules, declared implementation references, assumptions and unanswered questions. This read-only view validates current retained evidence when present and never turns a passing model into an implementation guarantee.

### Inspect a retained result

Use the same checkout and commit as the full run. Read the last successful `check` and limit the view to a named check if needed.

```sh
"$TROGON" verify explain
"$TROGON" verify explain --only removal --json
```

The report identifies the committed tree and configuration, toolchain, input digests, evidence location and reproduction command. For Lean, look for the named theorem and its refuted control. For TLC, compare the guarded state count with the expected invariant failure in the mutation. For Hydro, check the execution count for every scenario and control.

A failed or focused run does not replace the last successful full report. The report describes that recorded commit, even if the working files have changed. Use the displayed commit and a clean checkout to reproduce it.

After a [submission](#open-the-dashboard-for-a-commit), run `"$TROGON" verify explain --submission` to read the separate evidence sent for review. This works with the service stopped. The CLI verifies the stored digests before displaying either report. It never falls back from a missing submission to a local check. Use `release` for current publication status.

If you committed a requirements manifest, inspect the same submission with
`"$TROGON" verify requirements --submission` and `"$TROGON" verify plan --submission`.
The default views use the separate full `check` report. A submitted check
can satisfy a proposed run while its implementation correspondence stays open.

### Start with a bounded TLA+ model

For a new checks project, choose the TLA+ example during initialization. Start Docker first.

```sh
"$TROGON" verify init --project orders --example tlc
git add .config/trogon/verify.json verification/tlc
git commit -s -m "test: guard retries against duplicate appends"
"$TROGON" verify check
```

The [retry model](../../examples/repository/tlc/RetryGuard.tla) starts with an empty journal, one delayed command and up to two retries. Weak fairness prevents an enabled step from stalling forever. The guarded version uses the original journal position. The control refreshes that position and must violate `AtMostOnce`. A different violation or a failed TLC process fails the check. Review the bound, fairness and invariants before applying the example to your own protocol.

### Explore Scheduler interleavings locally

Choose the Hydro starter for a new project on a trusted workstation. Follow the [Hydro setup](../../../hydro-verification/README.md) in the tool checkout. The generated Cargo project pins the Scheduler domain and Hydro sources. The first build needs access to those public Git revisions and the Rust package registry.

```sh
"$TROGON" verify init --project orders --example hydro
git add .config/trogon/verify.json verification/hydro
git commit -s -m "test: keep removal terminal across competing Scheduler commands"
"$TROGON" verify preflight --only scheduler-interleavings
"$TROGON" verify check
```

One client pauses and resumes a schedule. Another removes and recreates it. The [scenario](../../examples/repository/hydro/removal.rs) checks each of the six possible orderings that preserve each client's command order. The control deliberately restores an enabled state after a rejected resume and must detect the defect in five orderings.

The starter pins both counts in `expected_executions`. Set this field for your own scenarios to reject a partial run, even when every reported assertion passed.

```json
{
  "expected_executions": {
    "removal_stays_terminal": 6,
    "resurrection_is_detected": 6
  }
}
```

Include each test and control exactly once. Each value is the total number of executions, including orderings that keep the property intact. The control above checks six orderings and detects a violation in five. Older configurations without this field require at least two executions per scenario.

Hydro explores a finite set of executions. The [JetStream race](evidence.md#race-a-resume-against-removal) separately checks what happens between deciding and appending. Keep Hydro local. The CLI rejects `--github` for this starter and refuses to run Hydro in CI.

### Review Lean, TLA+ and Hydro together

Start in a fresh trusted repository after preparing Lean, Docker and the [local Hydro toolchain](../../../hydro-verification/README.md). Select each example once. Initialization stops before writing anything if a destination already exists.

```sh
"$TROGON" verify init --project orders --example lean --example tlc --example hydro
git add .config/trogon/verify.json verification/Removal.lean verification/BrokenRemoval.lean verification/tlc verification/hydro
git commit -s -m "test: check removal and retries on the same revision"
"$TROGON" verify check
"$TROGON" verify explain
```

Expect the Lean control to refute `removalPreventsResume`, the TLC control to violate `AtMostOnce` and Hydro to report six executions each for the scenario and control. These are independent claims. To generate an Actions workflow for a new project, select Lean and TLC with `--github` and omit Hydro.

Follow [the submission instructions](#open-the-dashboard-for-a-commit) with the reviewer and verifier enrolled from the start. The dashboard shows all claims for the same commit. Inspect each request in turn. Publication of one claim leaves the rest pending. The CLI exports a receipt only after every claim has its own published guarantee.

To test this path with disposable identities, run the following from the trusted TrogonAI checkout after building the native service and installing the locked TypeScript dependencies. This test creates a temporary Git repository and accesses the local Docker engine. It grants no authority in your project.

```sh
VERIFY_REPOSITORY_MIXED=1 mise exec -- python3 -B projects/verification-platform/integrations/test_repository.py -v MixedRepositoryTest
```

### Check prerequisites

```sh
"$TROGON" verify preflight
"$TROGON" verify preflight --only removal --json
```

Use a check ID from the committed configuration. Preflight reports the required version, installed version and corrective action for each tool. A blocked check returns a nonzero exit status. Preflight reads the local tool cache and Docker engine without installing tools, downloading images, running proofs or creating a journal.

For TLC, start a local Docker engine. A cold cache can report a missing jar or Java image. Running the trusted check once can populate these caches. Hydro requires the pinned Rust tools and a local checkout outside CI. For a [signed Scheduler release](#run-the-signed-scheduler-path), omit `--only` to inspect the operator prerequisites.

### Find affected checks before a full run

Save a baseline in the same working tree before editing the project.

```sh
"$TROGON" verify check
BASE="$(git rev-parse HEAD)"
```

Commit your change. Compare the committed inputs and run only the affected checks for local feedback.

```sh
"$TROGON" verify impact --since "$BASE"
"$TROGON" verify check --affected-since "$BASE" --json
```

Use the full SHA of an ancestor with a successful full check or submission in this worktree. The comparison reads the baseline configuration from Git and verifies the private report and each evidence digest. It lists new, changed, unchanged and removed checks. A missing or damaged baseline requires a new full check at that revision. Reports from older tools without input and tool identities also need a fresh run.

The comparison includes check definitions, source and control files, adjacent TLA+ modules and tool pins. Hydro build scripts and Lean metaprogramming can read other inputs. The CLI flags those checks for a fresh run when it detects them. An unchanged result only describes the recorded inputs.

The private `evidence/.local-context` file associates each packet with a digest
of the method flags, host platform, Python version and relevant environment
passed to the producer. Machine paths stay out of portable proof packets.
A missing, damaged or changed context selects fresh work for affected checks.
Run a full check in the current environment to establish a new baseline.
A focused run cannot replace the full report or grant approval.

If either commit contains a [requirements manifest](trace-requirements.md),
read `requirement_impact` alongside the check lists. It identifies requirements
needing review, unchanged inputs and removed rules. For example, a change to
a linked Rust file can leave the Lean model untouched. The check stays in
`unchanged` while the rule appears in `requirement_impact.affected`. Review
the implementation against the rule even when the focused run is empty.

An empty focused result means no checks ran. Focused runs cannot become a baseline or publish a guarantee. Run `check` without flags to force every producer. The first `submit` always runs all checks again and starts an independent review for that commit.

### Trace shared dependencies

In a checks project, add an optional `dependencies` object beside `checks` in the committed configuration. Use your existing check IDs. For example, a replay check could rely on complete history, an independently checked argument and either supported reader.

```json
{
  "dependencies": {
    "replay": {
      "required": ["complete-history"],
      "alternatives": ["full-reader", "snapshot-reader"],
      "implication": "recovery-law",
      "background": ["protocol-example"]
    }
  }
}
```

```sh
"$TROGON" verify graph --only replay
"$TROGON" verify check --only replay
"$TROGON" verify impact --since "$BASE" --json
```

`graph` lists the execution order and reverse dependencies without running any producers. `check --only` runs the selected check and each distinct prerequisite once, including every declared alternative for inspection. Background citations never supply a premise. Unknown IDs, repeated references and cycles fail before execution. A cycle diagnostic shows its path.

A change to a required check or the implication reaches its consumers. If one alternative still matches the baseline, changes to other alternatives alone do not invalidate that route. Changes to a consumer leave its providers alone. Declare the implication's own dependencies if changes to those inputs should cause that check to rerun.

Without a separate implication check, the graph lists the missing argument and impact keeps the consumer open. A link between checks cannot prove that their conclusions compose. Each submitted check still needs its own successful controls, independent review and publication. The receipt covers only those individual claims.

### Run checks on GitHub

`--github` adds [a workflow](../../examples/repository/verify.yml) to your project. Omit the flag and the workflow path in `git add` for local use only. Review the generated file before pushing it. It pins TrogonAI to the CLI checkout's commit, which must be available from GitHub. Update that pin when you adopt a new tool revision. Change the `main` branch filter if needed.

For a checks project that already has a committed configuration, start from
a clean checkout and add the workflow without regenerating the models.

```sh
"$TROGON" verify github
git add .github/workflows/trogon-verify.yml
git diff --cached -- .github/workflows/trogon-verify.yml
git commit -s -m "ci: verify committed proofs on GitHub"
"$TROGON" verify github --check
```

Review the staged workflow before committing. Compare the printed tool
revision with the reviewed TrogonAI commit available on GitHub. The command
creates a local file only. It never pushes, signs a decision or contacts
GitHub. The read-only `--check` compares the committed workflow byte for byte
with the template at this tool revision. It reports a different pin or local
customization without replacing it. Projects with Hydro checks stay local.

The job runs `check --markdown` on pushes to `main` and manual runs. It uses read-only repository access, separate tool and project checkouts, and no signing credentials. Inspect the result under **Actions → Verify committed proofs**. Only run it on trusted revisions. It does not submit claims or grant approvals. Keep Hydro in a local-only project because the adapter rejects CI.

The job summary shows the checked commit, check IDs, methods, result and control counts, and evidence digests. It omits project descriptions, source files and producer logs. Compare the digests with `trogon verify check --json` at the same commit. A failed check leaves the job red and reports the failure without reusing an older result. To preview the summary locally, run `trogon verify check --markdown` without a check filter.

When the commit includes a [requirements manifest](trace-requirements.md),
the same summary shows its digest and counts of requirements, open questions
and proposed engineering tasks. Two rules can share one question. The
summary omits requirement IDs, questions, answers and implementation links.
Run `trogon verify plan` locally for those details. An invalid manifest stops
the summary. Open work stays advisory and does not fail a successful check.

## Open the dashboard for a commit

When the submitted commit includes a requirements manifest, the [dashboard](dashboard.md#inspect-open-requirement-work) shows its digest and the counts from `trogon verify plan --submission`. You can compare them with the GitHub job summary for the same commit. The dashboard keeps question text, decisions and proposed work descriptions out of this panel.

Submission checks that the installed native service supports the dashboard and the selected workflow. A Cargo build without `scheduler-target` can replace the executable. If the CLI reports missing support, repeat the [native build](#set-up-the-cli-once) in the tool checkout. This check happens before the first submission collects evidence or saves a review policy.

Choose the review policy **before the first submission**. For a proposal that cannot be approved, use the following commands.

```sh
"$TROGON" verify submit
"$TROGON" verify status
```

For a publishable run, use the following first submission instead. Set `TRUST` to a private directory outside the checkout containing `reviewer.pub` and `verifier.pub` for two independently enrolled Ed25519 identities. Set `REVIEWER` to the reviewer's account name. Use public files only.

```sh
"$TROGON" verify submit --trust "$TRUST" --reviewer "$REVIEWER"
"$TROGON" verify status --json
```

Open the printed URL, normally [the local dashboard](http://127.0.0.1:9152/). **Overview** shows the commit, each check's method and how many claims are reusable. Select a claim to inspect the obligation and control. For a published claim, compare **Guarantee reference** with the identifier from `verify confirm`. **Evidence** shows the pinned inputs. **Event journal** shows the decisions and their sequence. The dashboard refreshes automatically. Leave the operator checkout on this commit while the workflow runs.

The CLI runs the checks on first submission. It stores the evidence, public inputs and file-backed JetStream data in the worktree's private Git directory. To find the session, run the following command from the checkout root.

```sh
SESSION="$(git rev-parse --absolute-git-dir)/trogon-verification/$(git rev-parse HEAD)"
```

For the checks profile, inspect `$SESSION/submission/report.json` and the corresponding files in `$SESSION/submission/evidence/`. Share only the material needed for a review. Keep the operator's session private.

### Reproduce a support request in a second clone

At the `support` stage, the operator saves the exact request outside the checkout with `"$TROGON" verify review > "$REQUEST"`. Send the file to the verifier. Confirm the full request digest and commit shown by `verify status` through a trusted channel.

As the verifier, use the same tool revision and a separate clean clone of the reviewed project. Inspect the code before executing it. Keep your signing agent off the proof host. Set `COMMIT` and `DIGEST` to the confirmed values and `REQUEST` to the file you received.

```sh
git switch --detach "$COMMIT"
"$TROGON" verify recheck "$REQUEST" --digest "$DIGEST"
```

Each request covers the entire report. The command reruns every configured check and compares the report digest, claim, method, inventory, controls and evidence pin to the request. It leaves the operator's journal and the verifier's existing local reports alone. A different commit, changed control or tool mismatch stops the review. If a project includes Hydro, recheck it locally.

The `reproduced` result establishes agreement on the evidence. Confirm the operator, policy, journal incarnation and current head separately. If you approve the decision, sign the exact request on your signing host using the procedure below.

## Approve one decision

1. Read `status` for the claim, stage, role and full request digest. The reviewer admits the claim. The verifier checks the proof, controls and limits and decides whether to support it. The reviewer then decides on acceptance and publication separately. Each additional claim gets its own decisions.
1. Save the exact request outside the repository. Inspect the command, actor, project, journal incarnation, head, policy and evidence. Compare its SHA-256 with the digest from `status`. Leave the JSON bytes unchanged, including the absence of a final newline.
1. If the named role approves, have that person sign the file through their SSH agent. Return only the detached signature to the operator.

```sh
"$TROGON" verify review > "$REQUEST"
shasum -a 256 "$REQUEST"
ssh-keygen -Y sign -n trogon-verification-review-v1 -f "$PUBLIC_KEY" "$REQUEST"
```

Set `DIGEST` to the inspected request's full SHA-256. Submit the returned signature from the operator's checkout.

```sh
"$TROGON" verify approve "$DIGEST" --signature "$REQUEST.sig"
"$TROGON" verify status
```

If the approving person operates the CLI directly with their own enrolled agent, they can use `approve "$DIGEST"` after inspection. A stale digest or a signature for a different role cannot advance the workflow. If a reviewer disagrees, leave the decision pending and resolve it with the project owner.

Once every claim has a reusable publication, export a receipt to a new file outside the checkout.

```sh
"$TROGON" verify release --output "$RECEIPT"
"$TROGON" verify confirm "$RECEIPT"
"$TROGON" verify stop
```

The CLI rechecks the journal, signed decisions and retained evidence. The receipt records the commit, tree, report, journal head and publication references. It describes the decision at that head.

If this revision has a committed requirements manifest, follow the
published checks back to their rules with the same receipt.

```sh
"$TROGON" verify confirm "$RECEIPT" --requirements --json
```

The optional `trace` includes the manifest digest, each requirement ID and
its open gaps. Match each linked check's `digest` to the submitted evidence
and `publication` to **Guarantee reference** in the dashboard. A rule without
a linked check has an empty list. A single check can appear under several
rules. Publication applies to the check. Each rule's implementation
correspondence stays unproved. The command leaves the exported file unchanged.

Before relying on an older checks receipt, return to the original clean checkout and commit. Run `submit` if the dashboard is stopped, then `confirm "$RECEIPT"`. The command compares the original file byte for byte with a fresh reading of the release. A changed publication, stale journal head or reformatted file fails confirmation. A receipt alone cannot establish current approval from another clone. For the Scheduler profile, use `release` to check the active route.

## Run the signed Scheduler path

Use a dedicated trusted TrogonAI clone and its own CLI. Build the native service in that clone. It resolves the verification scripts from the checkout where it was compiled. This profile supports the [specific ResumeSchedule assignment](workflow.md). Prepare [the Atlas export, offline model and proof tools](workflow.md#require-separate-reviewers). Set `PROJECT` to the approved Atlas project slug. Put the signed `atlas.json`, public `issuer.pem`, independently confirmed `issuer.sha256`, `reviewer.pub`, `verifier.pub` and `builder.pub` in `TRUST` outside the clone. The three SSH identities must be distinct.

```sh
export TROGON="$PWD/projects/verification-platform/bin/trogon"
export ATLAS_CHECKOUT AENEAS_DIR VERIFY_MODEL_FILE
"$TROGON" verify init --project "$PROJECT" --profile scheduler
git add .config/trogon/verify.json
git commit -s -m "test: bind Scheduler reviews to the Atlas project"
mise run --skip-tools verification:prepare-dashboard "$ATLAS_CHECKOUT" --signed
"$TROGON" verify preflight
"$TROGON" verify submit --trust "$TRUST" --reviewer "$REVIEWER"
"$TROGON" verify status
```

Use absolute paths for the Atlas checkout, Aeneas installation and local GGUF model file. For the optional [local provider checks](report-live.md), prepare with `--signed --providers` and set `VERIFY_DASHBOARD_PROVIDERS=1` before preflight. Use disposable local providers only. Preflight checks the default Docker context and inspects the cached registry, kind and Alpine images on the local Unix socket. It never pulls an image or starts a container.

Run `verify preflight` without `--only` for Scheduler. The signed workflow uses `trogon-atlas` to verify the supplied export. The separate [local export procedure](connect-products.md#inspect-the-rule-before-work-starts) also starts `trogon-atlas-server`. The preparation command builds both binaries.

Preflight checks the local model header, proof executables, Board, Harness and any selected provider tools. Harness loads the complete file tool directory before restricting this assignment to reading and editing. If a component is missing, run `mise run --skip-tools harness:file-tool-components` and repeat preflight. Preflight never starts the model or a provider. Use [release diagnostics](diagnostics.md) to inspect proof receipts and tool versions.

A first submission requires the latest `scheduler-journal` receipt to match the current inputs. If preflight reports missing or stale evidence, repeat the preparation command. Submission rechecks the prerequisites before saving the review policy. When resuming a release, restore the original journal, its pinned receipt and the matching inputs. A newer receipt cannot replace the one selected for that release.

Follow [the same signature procedure](#approve-one-decision) for each decision. The verifier signs the evidence checks. The reviewer handles the remaining review roles, including design, code and release. After design approval, Board assigns work and Harness proposes a change. The operator commits the candidate separately and checks it against the Scheduler proof and controls. Use `status` to follow processing. Review the actual change and source evidence before approving the build.

At `build`, the enrolled builder inspects `$SESSION/request.json` and runs `"$TROGON" verify build` with the builder's SSH agent. The operator verifies the signed component and asks for the release decision. **Approving that decision enables local installation, probes and routing.** Once the dashboard reports completion, run `"$TROGON" verify release` to confirm the live route and save the receipt. The receipt names the built candidate and its base commit.

To recheck the [merged source](merged-source.md), use `release --merged "$MERGED_CHECKOUT"` with a separate clean checkout matching the signed build tree. [Packaging and shared storage](package-scheduler.md) have separate requirements. A local receipt grants no production authority.

## Resume or switch commits

- Run `status` for the active commit or repeat `submit` to reconcile it. Retries reuse the saved policy and journal. A different reviewer, different trust files or a change from proposal to signed review requires a new commit.
- Run `stop` before switching commits. It stops the managed service for this checkout and keeps the journal. To return, check out the original commit and run `submit` again with the original prerequisites.
- If port 9152 is occupied, stop the previous dashboard in its checkout or use `submit --port 9153`. The CLI never takes over an unrelated listener.
- If Harness started and no candidate was recorded, preserve that session. Check the Board assignment and Harness outcome before starting a new project. Replaying an unknown launch can duplicate work.
- If the proof finished but the operator stopped before recording its receipt, run `submit` again on the original commit. At `source-proof`, the operator reads the completed submission without launching Harness again. Recovery requires the original implementation request to remain the latest journal entry. The operator rechecks the retained checkout, proof and toolchain before saving the receipt. If the journal advanced, inspect `status` before taking further action. If collection never finished, [inspect and verify the committed source](build-candidate.md#verify-the-committed-source) before resuming.
- Keep the private Git directory and its journal together. A fresh clone reproduces inputs but has no prior approvals. A missing journal, changed evidence, expired review window or withdrawal requires investigation. Do not clear the history to bypass it.

## Define your own checks

Use version `1`, profile `checks` and 1 to 32 entries in `.config/trogon/verify.json`. Each entry has a distinct lowercase `id`, a one-line `objective`, a `method` and the fields below. Paths are relative to the repository root. The CLI accepts no shell command in this configuration.

| Method | Required fields | Expected result |
| --- | --- | --- |
| `lean` | `file`, `theorems`, `control` | A self-contained Lean file with the named axiom-free theorems. The control must refute the first theorem's identical statement using `by decide`. |
| `tlc` | `file`, `control`, `violation` | Two `.cfg` files for the same TLA+ module. Start them with `\* expect: pass` and `\* expect: violation AtMostOnce` respectively, substituting the named invariant. Select the model with `\* spec: Model.tla` on line two if needed. Requires Docker. |
| `hydro` | `manifest`, `target`, `tests`, `controls` | A Cargo package with a direct `hydro_lang` dependency and adjacent `Cargo.lock`. Each named test and control must pass and report multiple Hydro executions. Use `expected_executions` to require exact counts. Runs locally only. |

For TLC, a check object can look like this.

```json
{
  "id": "journal",
  "objective": "A retry cannot append a second decision",
  "method": "tlc",
  "file": "spec/Guarded.cfg",
  "control": "spec/RefreshGuard.cfg",
  "violation": "AtMostOnce"
}
```

Keep the model's scope visible in the objective. Model checking covers the configured bounds. A Lean model theorem describes the stated model. Hydro reports the executions explored by the tests.
