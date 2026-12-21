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

Publish the JSON envelope from the example with `Nats-Msg-Id` equal to its
`id`. A delivery matches by exact source and scalar filters on dotted payload
paths. A list permits any listed value. Map payload paths under `on.inputs`.
Adapter-specific values go under `on.context`. The default envelope reader
does not supply external context. The combined mappings must cover exactly
the declared inputs.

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

The listener exits on malformed input or execution failure and leaves the
delivery unacknowledged. Correct the cause and restart. If a reserved call
has no recorded result, stop the worker and independently confirm its outcome
before supplying the exact result on stdin. Repeat the original request or
restart the listener after reconciliation.

```sh
trogon-workflows reconcile --journal "$state/runs.sqlite" "$run_id" /summarize < confirmed-result.txt
```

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
