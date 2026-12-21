# Start a workflow from GitHub

The [review recipe](recipes/review.workflow.yaml) imports a JSON analysis
step and drafts a private review. The connector checks the repository name,
numeric ID and base repository. It ignores forks unless you enable approval.
It requests the diff from the GitHub compare API using the exact base and
head commits. No local checkout is required.

## Configure the listener

From `rsworkspace`, install both commands.

```sh
mise exec -- cargo install --locked --path crates/workflows/trogon-workflows
mise exec -- cargo install --locked --path crates/connector/trogon-github-workflows
recipes="$PWD/crates/connector/trogon-github-workflows/recipes"
state="$HOME/.local/state/trogon-workflows"
mkdir -p -m 700 "$state"
trogon-workflows validate "$recipes/review.workflow.yaml"
```

Configure `trogonai-agent` and put it on PATH. Copy
[agents.json](recipes/agents.json) to the private state directory and replace
the example model IDs. Use a private regular file containing a repository
token with read access to contents. Set `token_file` to its path. On Unix
the file must have no permissions for group or others. Keep it outside the
agent workspace. The connector reads the file only for a context request.
The token is never a workflow input.

Use a [dedicated JetStream consumer](../../workflows/trogon-workflows/README.md#listen-to-events)
of verified GitHub deliveries. Set the repository name, numeric ID and
consumer details for your installation. Only the verifying gateway should
publish here. Each message needs its original JSON webhook body,
`X-GitHub-Event` set to `pull_request`, and a stable `Nats-Msg-Id`.

```sh
trogon-github-workflows --repository example/demo --repository-id 42 \
  --token-file "$token_file" --allow-fork-approval \
  listen "$recipes/review.workflow.yaml" --agents "$state/agents.json" \
  --journal "$state/reviews.sqlite" --stream GITHUB --consumer reviews \
  --subject github-example.pull_request
```

The recipe maps the title from the webhook and requests `diff` under
`on.context`. After filtering and any required approval, the connector fetches
the UTF-8 diff over HTTPS with a 1 MiB limit. The model receives both inputs.
The agent has a deny-all tool rule and no review is posted.

## Approve a fork review

Verify the listed PR and commit independently. Use the same connector,
repository settings, recipe and profiles. The revision is the head SHA.

```sh
trogon-workflows approvals --journal "$state/reviews.sqlite"
trogon-github-workflows --repository example/demo --repository-id 42 \
  --token-file "$token_file" --allow-fork-approval \
  approve "$recipes/review.workflow.yaml" --agents "$state/agents.json" \
  --journal "$state/reviews.sqlite" --run-id "$run_id" --revision "$sha"
```

For one already verified delivery use `event` in place of `listen`, replace the
stream, consumer and subject options with `--id "$delivery_id"` and pipe the
original PR webhook body to stdin. This path relies on caller authentication.
Pre-refactor recipes used a provider-specific event block. Replace it with
the example's source, filters, inputs and context. Finish any pending runs
with their original binary and configuration before switching journals.
