# Run a workflow locally

`trogon-workflows` executes trusted JSON and YAML recipes on one host.
The runner accepts normalized events from any authenticated producer. A
connector can also decode native deliveries and supply additional context.
See the [GitHub connector](../../connector/trogon-github-workflows/README.md)
for a working example. For the Console, saved Sessions and automatic watch
polling, use the [managed server](../trogon-workflow-server/README.md).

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

## Give an agent a disposable workspace

Both the local runner and the managed server deny tools by default. To let
a step work with files, grant individual Wasm file tools in its trusted
agent profile. Recipes and event payloads cannot grant tools. For example,
this reviewer can read the supplied style guide and write a draft.

```json
{
  "reviewer": {
    "system": "Read guides/style.txt. Return the final draft in your answer.",
    "model": "example/default",
    "tools": ["read_file", "write_file"],
    "workspace_files": {"guides/style.txt": "Use short sentences."}
  }
}
```

Use a POSIX host and an agent built with the file components. For a source build, run
`mise run harness:file-tool-components harness:component-check-tool` at
the repository root before building `trogonai-agent`. The agent refuses
the run if a requested tool is missing.

Each invocation starts in a new private directory. The agent receives
only the listed tools, with access restricted to that directory.
The caller's working tree, extra directories, skills and MCP servers are
unavailable to these tools. The agent still uses its private profile for
model access. The agent process runs with host privileges, so use a
trusted profile and binary. For local runs, configure the profile at
`$TROGONAI_AGENT_HOME` or `$HOME/.trogonai-agent`. The runner clears
ambient environment variables before starting the file-enabled agent.

- Choose from `read_file`, `list_files`, `glob_files`, `grep_files`,
  `write_file`, `edit_file`, `create_folder`, `delete_file`, `rename_file`
  and `copy_file`. Duplicate names and other tools are rejected.
- Optionally seed text files with `workspace_files`. Paths and contents
  together can use up to 1 MiB. Use relative paths separated by `/`.
  Each component accepts ASCII letters, digits, underscores, hyphens
  and periods. Components cannot start with a period.
- Seed only data the model may receive. The runner removes the directory
  when the agent exits. Pass results to later steps through the step output.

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

Reject a queued delivery with its immutable revision and the root occurrence.

```sh
trogon-workflows reject --journal "$state/runs.sqlite" --run-id "$run_id" \
  --occurrence / --revision "$revision"
```

Rejection is terminal. The same event cannot reopen the gate. Rejection
does not stop a call that has already started.

## Wait for a reviewer or an event

Save this as `review.workflow.yaml`. Only an authenticated producer should
supply watch results. The runner stores handler configuration as data.
It never runs a watch command, opens a PR reference file or polls GitHub.

```yaml
name: review
inputs: {url: string}
steps:
  - type: watch
    id: activity
    handler: github-pr
    config: {url: "{{url}}", pollIntervalSec: 60}
    idleTimeoutSec: 3600
  - type: step
    id: draft
    agent: reviewer
    prompt: "Write a private summary of {{activity.output}}. End with READY when complete."
    completion: {containsText: READY}
  - type: approval
    id: release
    prompt: "Release this summary? {{draft.output}}"
```

Use the generated `run_id` from `run` or `event`. Copy the occurrence and
revision from the matching entry in `pending` after each transition.
Check that the authenticated producer is authorized for this exact run,
watch and resource before piping an event to `signal`. Anyone with journal
access can make decisions, so keep the journal and its directory private.

```sh
trogon-workflows inspect --journal "$state/runs.sqlite" --run-id "$run_id"
trogon-workflows signal --journal "$state/runs.sqlite" --run-id "$run_id" \
  --occurrence /activity --revision "$revision" <<'JSON'
{"source":"github-pr","id":"update-1","payload":{"outcome":"terminal-state","payload":{"state":"MERGED"}}}
JSON
trogon-workflows resume review.workflow.yaml --agents "$state/agents.json" \
  --journal "$state/runs.sqlite" --run-id "$run_id"
```

A watch accepts `new-activity` or `terminal-state` from a source matching
its handler. A string payload passes through verbatim and other values
become JSON. A repeat can use `stopWhen: activity.terminal`. The body
finishes before the repeat checks the terminal flag. The deadline starts
when the journal first records each occurrence. Replay after expiry produces
an `idle-timeout` terminal payload. Schedule a resume to observe timeouts.
Reusing a delivery ID for changed evidence or another occurrence fails.

If the agent has yet to produce `READY`, supply guidance and resume.
Each turn receives the original prompt, the previous response and your
latest input. Each turn has its own durable dispatch reservation.

```sh
printf '%s' 'Clarify the risks.' | trogon-workflows input \
  --journal "$state/runs.sqlite" --run-id "$run_id" \
  --occurrence "$occurrence" --revision "$revision"
trogon-workflows resume review.workflow.yaml --agents "$state/agents.json" \
  --journal "$state/runs.sqlite" --run-id "$run_id"
```

After independent review, approve the displayed prompt. Approval preserves
the preceding output and continues execution. To reject it, run `reject`
with the same run ID, occurrence and revision.

```sh
trogon-workflows approve review.workflow.yaml --agents "$state/agents.json" \
  --journal "$state/runs.sqlite" --run-id "$run_id" \
  --occurrence /release --revision "$revision"
```

Use `pause --journal "$state/runs.sqlite" --run-id "$run_id"` to prevent new
dispatches between steps. In-flight calls can finish. `resume` clears the
operator pause and replays the run with the original inputs. Outstanding
interactions still require their own decisions. Changed recipe or host
configuration fails replay.

## Recover an interrupted run

Use one active worker per private journal. SQLite holds plaintext pending
deliveries, resolved inputs and outputs. Use a stable distinct name for each
workflow. Reusing a delivery identity with changed evidence, compiled recipe
or host configuration fails. Saved inputs let a restart skip external context
retrieval. Completed steps replay without calling an agent again.

The listener acknowledges unmatched events without starting a run. It
terminates redelivery for invalid message IDs, rejected payloads and malformed
claim checks. An invalid bucket name is malformed even if you omitted
`--claim-bucket`. JetStream emits an advisory when redelivery terminates.

If a mapped field is missing, an input or context value is non-scalar, or the
connector permanently rejects required context, the listener records the run
as rejected before terminating redelivery. If the journal cannot save that
decision, the delivery stays pending.

A valid claim with a missing or mismatched bucket configuration, a failed
object read, a retryable context lookup error or an execution error leaves the
delivery unacknowledged and stops the listener. Correct the cause and restart it.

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
`on` and `type: approval` are TrogonAI extensions. Relative include paths
resolve beside their parent, then under the root recipe directory, then in
each explicit `--recipe-dir` in order. Pass trusted workspace, user and
synchronized directories in that order. Absolute paths must fall inside a
trusted root. Use `--bundle-dir` for `path: bundled://review`. It selects
`review.workflow.json`, then `.workflow.yaml`, then `.workflow.yml` there.
No recipes are fetched. Invalid matching files fail validation.

IDs must be unique across all branches and included recipes. Each parallel branch sees only the bindings available before
parallel execution and its own local outputs. Only the root can declare event
initiation. Step `modelId` and `effortLevel` override
inherited defaults. Model IDs must match the trusted agent profile or its
allowlist. The CLI starts a fresh headless agent for each step. Review the
[tool grants](#give-an-agent-a-disposable-workspace) and runtime environment
before using private data.

Use `step`, `sequence`, `parallel`, `watch`, `include`, and bounded `repeat`.
`all` and `allSettled` require successful branches. `allSettled` lets
siblings finish after failure. A waiting branch allows siblings to proceed.
For `joinPolicy: any`, the journal records the first successful branch
before continuing. In-flight work drains and uncertain outcomes require
reconciliation. Replay skips losing branches. Refer to the winner through
`{{previous.output}}` or `{{parallel-id.output}}`. Losing outputs and
artifacts are unavailable. Artifact bindings pass path strings only.

Use `onMaxIterations: abort`, `continue` or `pause`. Approving a paused
repeat marks it complete without adding iterations. Step `completion`
supports `containsText` outside parallel branches, with up to 256 turns.
File checks, native Kiro session signals, account sync and watch polling
are outside this local runner.

## Rust integration

Load sources with `recipe::RecipePaths::load`. Call `Journal::handle` with
the original `Start`, or `Journal::rerun` with the durable ID after the
inputs have been saved. Both check the recipe and host revision.
`Journal::inspect` returns `RunState` and typed pending interactions.
Call `decide`, `signal`, `pause` or `resume` to persist a transition before
rerunning. For delivery approval, use `pending` and `Start::Delivery` with
the verified revision. `completed_event` returns original evidence for
completed deliveries only. The embedding service owns authorization,
tenant isolation and Session admission.
