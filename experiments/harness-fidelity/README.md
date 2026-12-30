# Harness fidelity experiments

The [WASM-only composition goal](GOAL.md) defines what the harness must
demonstrate across TrogonAI, Pi, FreeHand and a mixed agent.
[Add an agent without rebuilding](wasm/README.md#add-an-agent-without-rebuilding)
and [see which behaviors changed](wasm/plan-results.md).
[Register a durable agent](wasm/README.md#register-an-agent-in-jetstream)
and [verify revision pinning](wasm/registry-results.md).
[Replay the FreeHand and Pi scenarios](wasm/README.md#replay-the-recorded-freehand-and-pi-scenarios)
and [inspect the replay results](wasm/replay-results.md). The separate
[composition trial](wasm/results.md) tests a shared edit and restart.
The native CLI recordings below provide reference evidence. They do not
qualify as WASM executions.

Compare traces against a fixed inventory of cases. The synthetic client
exercises the recording and scoring path. It never executes the scripted
commands, modifies project files through a tool or starts an upstream agent.

For actual CLI traffic, use the [isolated comparison driver](live/README.md).
It records diagnostic probes separately from the strict case report.

## Local verification

Run from this directory with Python 3.10 or later in a Git checkout.

```sh
python3 -B cases/validate.py
python3 -B -m unittest discover -s cases/tests
python3 -B -m unittest discover -s recorder
python3 -B -m unittest discover -s comparator
python3 -B -m unittest discover -s live
```

[The handoff test](recorder/test_handoff.py) replays a FreeHand Bash call
and a Pi batch edit through the [loopback provider](recorder/README.md).
It scores the captured JSONL files, changes a tool result, then checks that
the comparator locates the first changed field. Identical synthetic runs
only demonstrate deterministic recording.

## Compare independently obtained evidence

[Source cases](cases/README.md) describe what to test. The generated
`cases/openai-responses.json` projects the cases marked `in_scope` onto
the [comparator contract](comparator/README.md). It preserves each case ID,
style and family. The critical flag follows the inventory's criticality.
Host constraints, other protocols and non-default invocations remain in
the source inventory for separate review. This selection is provisional.

```sh
python3 -B comparator/report.py --inventory cases/openai-responses.json \
  --reference reference.jsonl --candidate candidate.jsonl --json report.json
```

Keep the inventory fixed across trials. Cases with no trace stay in the
denominator. Read the first differing field and the per-case verdicts
before interpreting aggregate counts. Matching recorded requests cannot
establish equality of unrecorded filesystem effects or stopping behavior.
Record those observations separately as tool, state and stop events.
