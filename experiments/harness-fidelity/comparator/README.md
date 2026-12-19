# Harness fidelity comparator

This experiment compares two independently produced traces for the same
frozen cases. It reports the earliest differing event and field, then
counts coverage and strict matches. It does not run FreeHand, Pi, or
TrogonAI, and it does not decide that a style is faithful.

The recorder owns request and response payloads. This comparator treats
those payloads as JSON and never rewrites prompt text, tool schemas,
arguments, defaults, or missing fields.

## Trace contract

Each line is one JSON object:

```json
{"case_id":"fh.schema","seq":0,"kind":"request","payload":{}}
```

| Field | Rule |
| --- | --- |
| `case_id` | Stable case identity from the frozen inventory |
| `seq` | Zero-based order within that case |
| `kind` | `request`, `response`, `tool`, `state`, or `stop` |
| `payload` | JSON value. Request and response payloads are recorder-owned |

A well-formed case lists `seq` as `0..n-1` in file order. A repeated
`seq` is a duplicate event. A gap or a swap is a sequence mismatch.
Comparison then walks events in that order and reports the first
difference: envelope `kind`, then a JSON path inside `payload`.

Duplicate keys and non-finite numbers invalidate the input. Object keys
are traversed in reference order. Array order matters, object order does
not. `1` and
`1.0` stay distinct. `null` is not the same as a missing key. Prompt
whitespace and wording stay visible.

Tool events are also counted by `payload.call_id` when that field is a
non-empty string, otherwise by name and arguments. Missing, extra and
duplicate calls are listed even when the first difference is earlier in
the trace. State payloads and tool `side_effects` are compared as
ordinary JSON. A missing observation on both sides yields `null` for its
equality flag. Empty traces have no evidence and cannot match.

Record elapsed time separately in `TrialRecord.performance`. The inventory
rejects `timing_paths` because excluding arbitrary payload fields could hide
a prompt or schema difference.

## Inventory and report

The inventory freezes the in-scope cases before scoring:

```json
{
  "comparison_version": "harness-fidelity-comparator/v0",
  "cases": [
    {
      "case_id": "fh.schema",
      "style": "freehand",
      "protocol": "synthetic-a",
      "family": "tool-schema",
      "critical": true
    }
  ]
}
```

Each case gets one verdict: `match`, `mismatch`, `missing`, `unstable`,
or `deviation`. A declared `deviation` never becomes a strict match.
Repeated trials that disagree are `unstable`. Coverage is the number of
cases with a stable paired result (`match`, `mismatch`, or `deviation`)
divided by every in-scope case. Strict match rate uses the same
denominator. Missing evidence stays in both denominators.

The report also lists counts by style/protocol and family, critical
mismatches, explicit deviations, trial settings, failure history, and
performance medians. Tail latency is left unreported. Proposed release
gates are not applied: `acceptance.policy` is `none`.

## Run

```bash
python3 -m unittest discover -s . -p 'test_*.py'
python3 report.py --inventory inventory.json --reference reference.jsonl --candidate candidate.jsonl --json report.json
```

Tests use synthetic traces only.

## Limits

- No volatile-id or temporary-root mapping is applied. A later reviewed
  contract may add one. Until then, those values must already agree.
- Request and response payload shapes are not interpreted beyond JSON.
- This package does not capture traces, execute agents, or refresh
  expectations from a candidate.
- A high match rate here is not a parity claim.
