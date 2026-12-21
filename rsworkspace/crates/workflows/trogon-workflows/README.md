# Run a workflow locally

Use `trogon-workflows` to run trusted JSON or YAML recipes on one host. The
[review recipe](recipes/review.workflow.yaml) imports a JSON analysis step,
then drafts a private review. It sends the selected PR text and diff to the
configured model. The runner has no GitHub publishing step.

## Try a recipe

From `rsworkspace`, validate the example without contacting a provider.

```sh
mise exec -- cargo run -p trogon-workflows -- validate crates/workflows/trogon-workflows/recipes/review.workflow.yaml
```

Install the runner and put a configured `trogonai-agent` on PATH. Run it in a
trusted directory, outside the checkout containing incoming PRs. Copy
[agents.json](recipes/agents.json) and replace the example model IDs with
models available to your account. Use a private directory for the journal.
The local user controls execution, approvals and access to plaintext results.

```sh
mise exec -- cargo install --locked --path crates/workflows/trogon-workflows
recipes="$PWD/crates/workflows/trogon-workflows/recipes"
state="$HOME/.local/state/trogon-workflows"
mkdir -p -m 700 "$state"
trogon-workflows run "$recipes/review.workflow.yaml" \
  --agents "$state/agents.json" --journal "$state/reviews.sqlite" \
  --id trial-1 --inputs '{"title":"Correct a typo","diff":"-teh\n+the"}'
```

Manual runs use the supplied inputs directly. Reusing an ID with changed
inputs, compiled recipe or agent configuration fails. Choose a fresh ID for
an intentional new run.

## Start a run from GitHub

Copy the recipe directory to a trusted location. Set the repository name and
preferably its numeric `repository_id` under `on.github.pull_request`. Use
the same private journal for every delivery to that workflow. Give each
workflow a stable, distinct name.

Configure the standard TrogonAI NATS client environment. Provision a dedicated
durable pull consumer with explicit acknowledgments and a single exact filter.
Only the verifying gateway should have permission to publish to that subject.
The listener expects the original JSON webhook body, `X-GitHub-Event` set to
`pull_request` and a stable `Nats-Msg-Id`. The runner trusts this boundary.
Use a single active worker per journal. Set the acknowledgment deadline to
cover the longest expected run.

```sh
trogon-workflows listen "$recipes/review.workflow.yaml" \
  --agents "$state/agents.json" --journal "$state/reviews.sqlite" \
  --stream GITHUB --consumer reviews --subject github-example.pull_request \
  --checkout "$checkout"
```

Set `checkout` to a trusted Git repository containing both commits and their
merge base. The reserved `git.diff` input reads the three-dot diff locally
after filtering and approval. It disables external diff and text conversion.
Keep the mirror current independently. Other input sources are exact dotted
paths to scalar values in the verified payload.

Forks are skipped by default. With `forks: approval`, the listener saves the
delivery before acknowledging it and reports the run ID and head SHA. Verify
the PR and commit independently. To authorize only that saved delivery, use
the same files and checkout.

```sh
trogon-workflows approvals --journal "$state/reviews.sqlite"
trogon-workflows approve "$recipes/review.workflow.yaml" \
  --agents "$state/agents.json" --journal "$state/reviews.sqlite" \
  --checkout "$checkout" --run-id "$run_id" --head "$sha"
trogon-workflows output --journal "$state/reviews.sqlite" "$run_id"
```

For a trusted, already authenticated delivery on stdin, use `event` with the
same recipe, agents, journal and checkout. Its JSON envelope has `source`
set to `github.pull_request`, a stable `id` and the GitHub body as `payload`.
This command does no signature verification. Never expose it directly as a
webhook endpoint.

## Recover an interrupted run

The listener exits on malformed input or execution failure and leaves the
delivery unacknowledged. Correct the cause before restarting. Completed steps
are replayed from SQLite. A call interrupted after reservation has an unknown
outcome. Stop the worker and independently confirm the original result before
supplying it on stdin.

```sh
trogon-workflows reconcile --journal "$state/reviews.sqlite" "$run_id" /draft < confirmed-result.txt
```

Repeat the original request or restart the listener. Keep the same recipe,
agent configuration and input data. Do not retry with a new identity unless
you intend to pay for another run.

## Supported recipe syntax

The reader accepts a subset of [Kiro recipes](https://kiro.dev/docs/workflows/authoring/).
`on` is a TrogonAI extension. Included files resolve relative to their parent
inside the root recipe directory. The expanded tree needs unique IDs. Only the
root can declare event initiation. Step `modelId` and `effortLevel` override
inherited defaults. Model IDs must match the trusted agent profile or its
allowlist. The CLI starts a fresh headless agent with a deny-all tool rule for
each step. Review the profile and runtime environment before using private data.

Use `step`, `sequence`, `parallel` with `all` or `allSettled`, and bounded
`repeat` with `abort` or `continue`. Both joins require successful branches.
`allSettled` lets siblings finish after failure. Refer to named outputs after
parallel joins. Artifact bindings pass path strings only. Watches, interactive
completion, pause, first-success joins, bundled includes and synchronized
recipes are unsupported. This local runner does not serve the platform's
proposed workflow RPCs or enforce multi-tenant Session admission.
