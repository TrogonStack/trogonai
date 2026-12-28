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
agent workspace. The connector reads the file only for GitHub API requests. The token is
never a workflow input. Keep publication credentials out of the listener.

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

## Inspect and decide a private review

Keep the same private journal, repository settings and fork policy. Use the
run ID from the listener or the event result. Only completed GitHub deliveries
with a recorded event and a nonempty final output qualify. The CLI reads both
from the journal. Never accept a replacement body or target from a client.

Run this in a private terminal. The response contains the exact draft,
repository, PR number, head SHA, SHA-256 of the draft bytes and any saved
decision. Keep it out of build logs.

```sh
review() {
  trogon-github-workflows --repository example/demo --repository-id 42 \
    --allow-fork-approval --token-file "$token_file" \
    review --journal "$state/reviews.sqlite" --run-id "$run_id" "$@"
}
review
```

Check the target and read the entire draft, including links, mentions and
sensitive content. Set `sha` and `digest` to the inspected `head_sha` and
`draft_sha256`. Choose one decision. To reject permanently, run

```sh
review --decision reject --head-sha "$sha" --draft-sha256 "$digest"
```

To approve the exact draft and keep it private, run

```sh
review --decision approve --head-sha "$sha" --draft-sha256 "$digest"
```

Approval for processing a fork never authorizes publication. You can reject
an approved draft until publication is reserved. Neither decision contacts
GitHub.

### Publish an approved review

Only an authorized operator should run this command. Set `write_token_file`
to a separate private token file with pull request write permission for the
pinned repository.

```sh
token_file="$write_token_file" review --decision publish \
  --head-sha "$sha" --draft-sha256 "$digest"
```

The connector checks the open, non-draft PR, base and head repository IDs
and current head on GitHub. It submits a [COMMENT review](https://docs.github.com/en/rest/pulls/reviews#create-a-review-for-a-pull-request)
with that explicit commit ID and the unchanged draft. GitHub exposes separate
read and create operations. If the head moves between them, the review stays
attached to the inspected commit and may appear outdated.

Use the same journal for every retry. A failed preflight leaves approval
intact. Once the journal records `publishing`, the connector never repeats
the POST, even after a crash or an unreadable receipt. Check GitHub manually
for an unresolved attempt. A replay of a confirmed publication returns
`published` with the saved review ID. Never reset or copy the journal to
force another attempt.

## Verify a real delivery without publishing

1. Use an authorized, already verified `pull_request` delivery from the
   configured gateway. Obtain the original JSON and stable `Nats-Msg-Id`
   from the trusted archive or a read-only stream export. Check the event
   header, exact subject and gateway provenance. Resolve claim checks through
   the trusted bucket before using stdin. Do not consume a production worker's
   pending messages. Use a non-fork, non-draft `opened` or `ready_for_review` PR.
1. Confirm that the configured `trogonai-agent` and model are authorized to
   process this repository's title and diff. Use the read-only token, private
   profiles and an isolated, empty state directory. Disable shell tracing.
   Set `delivery_file` to the private body file, `delivery_id` to the gateway
   message ID and replace the example repository pins below.
1. Run the delivery twice with identical inputs. The first pass runs the
   bundled analysis and draft steps. The replay returns the saved result.
   Keep the output in private files.

```sh
umask 077
verify_dir=$(mktemp -d "$state/verification.XXXXXXXX")
verify_delivery() {
  trogon-github-workflows --repository example/demo --repository-id 42 \
    --token-file "$token_file" event "$recipes/review.workflow.yaml" \
    --agents "$state/agents.json" --journal "$verify_dir/reviews.sqlite" \
    --id "$delivery_id" < "$delivery_file"
}
verify_delivery > "$verify_dir/first.json" &&
  verify_delivery > "$verify_dir/replay.json" &&
  cmp "$verify_dir/first.json" "$verify_dir/replay.json" &&
  jq -e '(.run_id | length > 0) and (.output | length > 0)' \
    "$verify_dir/first.json" > /dev/null
```

Set `run_id` from the result. Inspect the private draft with `review` using
`--journal "$verify_dir/reviews.sqlite"` and the same repository pins, omitting
`--allow-fork-approval`. Compare the SHA to GitHub and the draft to the saved
output. Expect a null decision. Stop here. Record only the verification result
and any failed stage. Keep the delivery, credentials and draft private.

## Poll a pull request from a managed workflow

On a blocking thread, call
`client.poll_pull_request(&config, cursor.as_ref(), seen)` on your `GitHub` client.
Resolve any `prRef` in the workspace first and replace it with
`url`. The URL must match `https://github.com/owner/repo/pull/42` for the
configured repository, with a positive decimal PR number. The connector
checks the number, base repository name and numeric ID on GitHub.

```json
{
  "url": "https://github.com/example/demo/pull/12",
  "pollIntervalSec": 60,
  "commandTimeoutSec": 15,
  "includeOwnActivity": false,
  "ignoreAuthors": ["example-bot[bot]"]
}
```

Use a read-only token with access to pull requests, issue comments,
checks, commit statuses and Actions runs. By default, the connector reads
`/user` to exclude the authenticated login. For a token without a user
identity, set `includeOwnActivity` to true and list the bot login in
`ignoreAuthors`. Login matching is case-insensitive. All requests use
GET against `api.github.com`. A shorter `commandTimeoutSec` lowers the
30-second limit per request.

Pass `None` on the first poll. Existing activity counts as unseen.
The `seen` callback takes an opaque key (`&str`) and returns
`anyhow::Result<bool>` indicating whether this run and watch have already
recorded the key. Keep the same history across repeat iterations. Save
`PollResult::cursor`, insert all `new_keys` into that history and queue
any delivered output in one transaction, including on idle polls.
A failed read returns an error. Retry with the previous cursor and history.

The managed server stores keys in SQLite so the cursor stays fixed in size
as checks, conflicts and discussion accumulate. The first successful poll
with a legacy cursor moves its inline keys to `new_keys`. Each response is
limited to 8 MiB, with 32 MiB per poll and a maximum of 100 pages per collection.

The server schedules polls (default 60 seconds, minimum 30), enforces idle
timeouts and maps `PollResult` to the workflow outcome.

- `activity: None` means idle. Save the cursor and keep waiting.
- `activity: Some(payload)` with `terminal: false` means `new-activity`.
  The [github-pr payload](https://kiro.dev/docs/workflows/authoring/#watch)
  includes up to 10 unseen comments, reviews and inline comments on an open
  PR, oldest first. Ignored activity appears only as context. Edits, deletions
  and pending reviews never wake the watch. REST does not expose the review
  thread ID, so `threadId` is null.
- `terminal: true` means `terminal-state`. Deliver the final `MERGED` or
  `CLOSED` payload and stop polling.

Each activity payload fits within 1 MiB of serialized JSON. Failed checks
take priority, followed by discussion and then ignored context.
`backlog.remaining` counts items deferred by the byte or item limit. Their
IDs remain unseen in the history. When the PR closes or merges, the item
limit lifts. Keep polling with each returned cursor until `terminal: true`,
even if an earlier batch already reports `MERGED` or `CLOSED`.

A conflict wakes the watch once per head and base commit pair. Failed
checks and commit statuses bypass the discussion item limit. A failure wakes
once per head, name, details URL and completion time. For a link to a
GitHub Actions run in the pinned repository, the watch waits for the run
to finish unless the PR is terminal. Other links are data only.
