# Start a workflow from GitHub

The [review recipe](recipes/review.workflow.yaml) imports a JSON analysis
step and drafts a private review. The connector checks the repository name,
numeric ID and base repository. It ignores forks unless you enable approval.
It skips deliveries with a null head repository, even when fork approval is enabled.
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
publish here. Each message needs `X-GitHub-Event` set to `pull_request` and a
stable `Nats-Msg-Id`. For `trogon-gateway`, set `--claim-bucket` to the gateway's
object store bucket and grant the listener read access. The listener reads
small webhooks inline and retrieves larger ones from that bucket. Omit the
option only when the publisher always sends the original JSON body inline.

```sh
trogon-github-workflows --repository example/demo --repository-id 42 \
  --token-file "$token_file" --allow-fork-approval \
  listen "$recipes/review.workflow.yaml" --agents "$state/agents.json" \
  --journal "$state/reviews.sqlite" --stream GITHUB --consumer reviews \
  --subject github-example.pull_request --claim-bucket trogon-claims
```

The recipe maps the title from the webhook and requests `diff` under
`on.context`. After filtering and any required approval, the connector fetches
the UTF-8 diff over HTTPS with a 1 MiB limit. The model receives both inputs.
The agent has a deny-all tool rule and no review is posted.

## Recover from a failed compare request

If the comparison exceeds 1 MiB, the listener terminates redelivery and
continues processing other events. Review that comparison outside this recipe.
The approval command also reports the size limit for a queued fork.

For retryable compare failures, the listener exits and leaves the delivery
unacknowledged. Restart it after correcting the problem. If approval triggered
the compare request, retry the approval command for the pending fork.

Check the token for HTTP 401. For HTTP 403, check repository access and
rate limits. Wait for the limit to reset before retrying a rate-limited
403 or 429. Back off before retrying a 5xx response. The connector reports
the status without logging the response body or request headers.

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
stream, consumer, subject and claim bucket options with `--id "$delivery_id"` and pipe the
original PR webhook body to stdin. This path relies on caller authentication.
Pre-refactor recipes used a provider-specific event block. Replace it with
the example's source, filters, inputs and context. Finish any pending runs
with their original binary and configuration before switching journals.
