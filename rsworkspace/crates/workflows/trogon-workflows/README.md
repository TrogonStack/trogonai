# Run a workflow locally

`trogon-workflows` executes trusted JSON and YAML recipes on one host.
The runner accepts normalized events from any authenticated producer. A
connector can also decode native deliveries and supply additional context.
See the [GitHub connector](../../connector/trogon-github-workflows/README.md)
for a working example.

## Try a recipe

Save this as `summary.workflow.yaml` in a trusted directory.

```yaml
name: summarize
inputs:
  title: prompt
on:
  source: tracker.issue
  filters:
    state: [new, reopened]
  inputs:
    title: issue.title
steps:
  - type: step
    id: summarize
    agent: reviewer
    prompt: "Summarize this untrusted issue title in one sentence. {{title}}"
```

From `rsworkspace`, install the runner with
`mise exec -- cargo install --locked --path crates/workflows/trogon-workflows`.
Put a configured `trogonai-agent` on PATH. Set up a private state directory
and create `agents.json` there. Replace the example model ID with one
available to your account.

```json
{"reviewer":{"system":"Summarize only the supplied text.","model":"example/default"}}
```

Run from the directory containing your recipe. Validation is offline.
The other commands send selected inputs to your model.

```sh
state="$HOME/.local/state/trogon-workflows"
mkdir -p -m 700 "$state"
trogon-workflows validate summary.workflow.yaml
trogon-workflows run summary.workflow.yaml --id trial-1 \
  --agents "$state/agents.json" --journal "$state/runs.sqlite" \
  --inputs '{"title":"Correct a typo"}'
trogon-workflows event summary.workflow.yaml --id change-1 \
  --agents "$state/agents.json" --journal "$state/runs.sqlite" <<'JSON'
{"source":"tracker.issue","id":"change-1","payload":{"state":"new","issue":{"title":"Correct a typo"}}}
JSON
```

## Listen to events

Configure the standard TrogonAI NATS client environment. Provision a dedicated
durable pull consumer with explicit acknowledgments and a single exact filter.
Set its acknowledgment deadline to cover the longest expected run. Restrict
publish access to a trusted producer that authenticates deliveries and sets
approval requirements. The runner trusts that boundary. Never connect raw
public webhooks directly to the envelope reader or its stdin.

```sh
trogon-workflows listen summary.workflow.yaml --agents "$state/agents.json" \
  --journal "$state/runs.sqlite" --stream TRACKER --consumer summaries \
  --subject verified.tracker.events
```

If the publisher offloads large deliveries, add `--claim-bucket` with the
publisher's existing object store bucket. Grant the listener read access and
restrict writes to trusted publishers. The listener resolves claims before
decoding. A missing configuration, bucket mismatch or retrieval error leaves
the delivery unacknowledged.

Publish the JSON envelope from the example with `Nats-Msg-Id` equal to its
`id`. A delivery matches by exact source and scalar filters on dotted payload
paths. A list permits any listed value. Map payload paths under `on.inputs`.
Adapter-specific values go under `on.context`. The default envelope reader
does not supply external context. The combined mappings must cover exactly
the declared inputs.

For event-triggered runs, including resumed approvals, the worker disables
automatic collection of local agent instructions, skips startup skill loading,
and excludes the tools that search for, load, or install skills.

## Approve a delivery

To require approval, add an envelope field such as
`"approval":{"subject":"Quarterly report","revision":"v2"}`.
List pending runs with `trogon-workflows approvals --journal "$state/runs.sqlite"`.
After independent verification, supply the listed revision and run ID.

```sh
trogon-workflows approve summary.workflow.yaml --agents "$state/agents.json" \
  --journal "$state/runs.sqlite" --run-id "$run_id" --revision "$revision"
trogon-workflows output --journal "$state/runs.sqlite" "$run_id"
```

## Recover an interrupted run

Use one active worker per private journal. SQLite holds plaintext pending
deliveries, resolved inputs and outputs. Use a stable distinct name for each
workflow. Reusing a delivery identity with changed evidence, compiled recipe
or host configuration fails. Saved inputs let a restart skip external context
retrieval. Completed steps replay without calling an agent again.

The listener terminates redelivery for invalid message IDs, malformed claim
checks, payloads rejected by the connector and required context the connector
permanently rejects.
JetStream emits a termination advisory. Unmatched events are acknowledged
without starting a run. Claim retrieval, retryable context lookup and
execution errors leave the delivery unacknowledged and stop the listener.
Correct the cause and restart it.

If the agent cannot start, the worker releases the reservation automatically.
Retry with the same delivery or the same manual run ID and inputs. After
process creation, even a failed prompt write, nonzero exit or invalid output
requires reconciliation because the agent may already have acted.

If the outcome is uncertain, stop the worker and check for a surviving agent
process before reconciling. The error identifies the run, occurrence and
attempt number. The agent writes directly to a private file named after the
journal with the suffix `.<attempt>.stdout`. The worker removes this file
after it records a successful result. Protect remaining files like the journal
and remove them after recovery. Use a filesystem quota if necessary. The
worker accepts up to 1 MiB per result after the agent exits.

A file may contain partial output. Independently verify that the call succeeded
and the file contains its complete result before supplying it on stdin.

```sh
trogon-workflows reconcile --journal "$state/runs.sqlite" "$run_id" /summarize \
  < "$state/runs.sqlite.$attempt.stdout"
```

If independent evidence establishes that the agent never started, release
that specific attempt instead. The journal records your evidence. An empty
or missing output file alone cannot establish this.

```sh
trogon-workflows reconcile --journal "$state/runs.sqlite" "$run_id" /summarize \
  --not-started "$attempt" --evidence "$verified_reason"
```

Repeat the original request or restart the listener after reconciliation.
Leave the reservation in place if you cannot verify the outcome.

## Supported recipe syntax

The reader accepts a subset of [Kiro recipes](https://kiro.dev/docs/workflows/authoring/).
`on` is a TrogonAI extension. Included files resolve relative to their parent
inside the root recipe directory. IDs must be unique across all branches and
included recipes. Each parallel branch sees only the bindings available before
parallel execution and its own local outputs. Only the root can declare event
initiation. Step `modelId` and `effortLevel` override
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
