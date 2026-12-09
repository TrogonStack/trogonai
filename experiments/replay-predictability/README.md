# Replay predictability

Before building a harness that skips the model when the next step is already
known (the idea in the HarnessMinusMinus report, arXiv 2610.32813), this
measures whether trogonai-agent sessions repeat enough for that to pay.

`measure.py` reads session logs (`events.jsonl`, by default under
`~/.trogonai-agent/sessions`), in both formats the harness writes: the
conversation log and the native event log. It splits each turn into model
calls: the batch of tool calls one reply asked for, a text-only reply, a reply
that asked the provider to run a tool, or the reply that ended the turn. The
state before a step is the last `--order` steps, each call in its order and
beside how it ended (status and exact exit code).

Logs write a turn when it ends, so a step's own time is not known. Each step
is scored as of the moment its turn started (`turn_summary.started_at_ms`, or
the end of the session's previous turn), and teaches other sessions only once
its turn was written. So a step learns only from other sessions' turns written
strictly before its own turn started: never from its own session, and never
from a turn that overlapped it. A session's first turn with no recorded start
time learns nothing.

```bash
python3 measure.py ~/.trogonai-agent/sessions
```

```bash
python3 measure.py --order 2 --min-support 3 --confidence 0.95 --json out.json ~/.trogonai-agent/sessions
```

## Reading the output

| Column | Meaning |
| --- | --- |
| steps | Model calls, the denominator of every share. |
| repeat | Steps whose state and next step had both been seen earlier, in another session. An upper bound. |
| coverage | Steps where the table was confident enough to replay (`--min-support`, `--confidence`). |
| precision | Of those replays, how many matched what the model did. |
| saved | Model calls a replay would have skipped, as a share of all steps. |
| wrong | Replays that would have sent the wrong step. |

The `name` and `shape` rows compare calls by tool name, and by tool name plus
argument keys. Only the `exact` row, which compares full arguments, could be
replayed, because a replay has to send the arguments too.

Rough reading: an `exact` saved share of about 30% or more on recurring
agents, with few wrong replays, is worth an ADR. Low single digits means
replay is not worth building for that workload.

## Limits

- It counts model calls, not tokens. A skipped call late in a long turn saves
  more than one early in a short turn.
- A replay that matched here could still be wrong in a live run if the
  workspace changed. The outcome in the state (exit code, status) is the only
  guard it models.
- Only tool-call steps are ever replayed, as [ADR#0104](../../docs/adr/0104-recorded-steps-replace-model-calls-only-as-measured-candidates.md) requires. A reply
  that ends the turn, replies in text, or asks the provider to run a tool is
  counted as a model call and never replayed. So is the first step after a
  person steers. Local calls in a reply that also asked the provider to run a
  tool still count toward the next step's state, with their outcomes.
- A turn that ended on a tool result (an MCP input request, for one) has no
  final reply, so no model call is counted for its end.
- Turns replaced by a compaction summary are not counted.

## Privacy

Session logs keep tool arguments verbatim, so they can hold secrets. The
script prints tool names and short argument digests only. `--show-args`
prints the arguments; do not share that output.

## Tests

```bash
python3 -m unittest test_measure
```
