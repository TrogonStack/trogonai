# Replay predictability

Before building a harness that skips the model when the next step is already
known (the idea in the HarnessMinusMinus report, arXiv 2610.32813), this
measures whether trogonai-agent sessions repeat enough for that to pay.

`measure.py` reads session logs (`events.jsonl`, by default under
`~/.trogonai-agent/sessions`) and splits each turn into the steps the model
chose: the batch of tool calls one reply asked for, a text-only reply, or the
end of the turn. The state before a step is the last `--order` steps with how
their calls ended (status and exit code). Sessions are replayed in time
order, and a lookup table learns only from sessions that started earlier, so a
session never predicts itself.

```bash
python3 measure.py ~/.trogonai-agent/sessions
```

```bash
python3 measure.py --order 2 --min-support 3 --confidence 0.95 --json out.json ~/.trogonai-agent/sessions
```

## Reading the output

| Column | Meaning |
| --- | --- |
| repeat | Steps whose state and next step had both been seen in an earlier session. An upper bound. |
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
- Tool calls the provider ran itself are ignored. Steering resets the state.
- Only tool-call steps are ever replayed. Ending a turn or replying in text
  is always counted as a model call, as ADR#0104 requires.

## Privacy

Session logs keep tool arguments verbatim, so they can hold secrets. The
script prints tool names and short argument digests only. `--show-args`
prints the arguments; do not share that output.

## Tests

```bash
python3 -m unittest test_measure
```
