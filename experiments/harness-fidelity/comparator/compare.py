"""Compare independent reference traces with candidate traces.

The recorder owns request and response event payloads. This comparator
aligns events by sequence, reports the earliest differing field, and
classifies missing, extra, duplicate and reordered calls. It never
normalizes semantic data.
"""

from __future__ import annotations

import json
from collections import Counter
from collections.abc import Sequence
from dataclasses import dataclass
from pathlib import Path
from typing import Any

from contract import (
    CaseSpec,
    TraceEvent,
    group_by_case,
    load_inventory,
    load_jsonl,
)
from diff import FieldDiff, first_diff


@dataclass(frozen=True)
class CallIssue:
    kind: str
    identity: str
    expected_count: int
    actual_count: int


@dataclass(frozen=True)
class FirstDifference:
    seq: int | None
    event_kind: str | None
    path: str
    reason: str
    expected: Any
    actual: Any


@dataclass
class CaseComparison:
    case_id: str
    verdict: str
    first_difference: FirstDifference | None = None
    missing_calls: tuple[CallIssue, ...] = ()
    extra_calls: tuple[CallIssue, ...] = ()
    duplicate_calls: tuple[CallIssue, ...] = ()
    reordered: bool = False
    state_equal: bool | None = None
    side_effects_equal: bool | None = None
    stop_equal: bool | None = None
    notes: tuple[str, ...] = ()

    def to_dict(self) -> dict[str, Any]:
        payload: dict[str, Any] = {
            "case_id": self.case_id,
            "verdict": self.verdict,
            "reordered": self.reordered,
            "state_equal": self.state_equal,
            "side_effects_equal": self.side_effects_equal,
            "stop_equal": self.stop_equal,
            "missing_calls": [_issue_dict(item) for item in self.missing_calls],
            "extra_calls": [_issue_dict(item) for item in self.extra_calls],
            "duplicate_calls": [_issue_dict(item) for item in self.duplicate_calls],
            "notes": list(self.notes),
        }
        if self.first_difference is not None:
            payload["first_difference"] = {
                "seq": self.first_difference.seq,
                "kind": self.first_difference.event_kind,
                "path": self.first_difference.path,
                "reason": self.first_difference.reason,
                "expected": self.first_difference.expected,
                "actual": self.first_difference.actual,
            }
        else:
            payload["first_difference"] = None
        return payload


def _issue_dict(issue: CallIssue) -> dict[str, Any]:
    return {
        "kind": issue.kind,
        "identity": issue.identity,
        "expected_count": issue.expected_count,
        "actual_count": issue.actual_count,
    }


def call_identity(event: TraceEvent) -> str:
    payload = event.payload
    if isinstance(payload, dict):
        call_id = payload.get("call_id")
        if isinstance(call_id, str) and call_id:
            return call_id
        name = payload.get("name") or payload.get("tool")
        arguments = payload.get("arguments", payload.get("input"))
        if name is not None:
            return json.dumps(
                {"name": name, "arguments": arguments},
                sort_keys=True,
                separators=(",", ":"),
                ensure_ascii=False,
            )
    return json.dumps(
        payload, sort_keys=True, separators=(",", ":"), ensure_ascii=False
    )


def _sequence_issues(events: Sequence[TraceEvent]) -> FirstDifference | None:
    seen: set[int] = set()
    for expected_seq, event in enumerate(events):
        if event.seq in seen:
            return FirstDifference(
                seq=event.seq,
                event_kind=event.kind,
                path="seq",
                reason="duplicate_seq",
                expected=expected_seq,
                actual=event.seq,
            )
        seen.add(event.seq)
        if event.seq != expected_seq:
            return FirstDifference(
                seq=event.seq,
                event_kind=event.kind,
                path="seq",
                reason="reordered_or_gapped_seq",
                expected=expected_seq,
                actual=event.seq,
            )
    return None


def _tool_issues(
    reference: Sequence[TraceEvent], candidate: Sequence[TraceEvent]
) -> tuple[tuple[CallIssue, ...], tuple[CallIssue, ...], tuple[CallIssue, ...]]:
    ref_ids = [call_identity(event) for event in reference if event.kind == "tool"]
    cand_ids = [call_identity(event) for event in candidate if event.kind == "tool"]
    ref_counts = Counter(ref_ids)
    cand_counts = Counter(cand_ids)
    missing: list[CallIssue] = []
    extra: list[CallIssue] = []
    duplicate: list[CallIssue] = []
    identities = list(dict.fromkeys([*ref_ids, *cand_ids]))
    for identity in identities:
        expected = ref_counts[identity]
        actual = cand_counts[identity]
        if actual < expected:
            missing.append(
                CallIssue(
                    kind="tool",
                    identity=identity,
                    expected_count=expected,
                    actual_count=actual,
                )
            )
        if actual > expected:
            extra.append(
                CallIssue(
                    kind="tool",
                    identity=identity,
                    expected_count=expected,
                    actual_count=actual,
                )
            )
        if actual > 1 and actual > expected:
            duplicate.append(
                CallIssue(
                    kind="tool",
                    identity=identity,
                    expected_count=expected,
                    actual_count=actual,
                )
            )
    return tuple(missing), tuple(extra), tuple(duplicate)


def _events_of(events: Sequence[TraceEvent], kind: str) -> tuple[Any, ...]:
    return tuple(event.payload for event in events if event.kind == kind)


def _side_effect_payloads(events: Sequence[TraceEvent]) -> tuple[Any, ...]:
    effects: list[Any] = []
    for event in events:
        if event.kind == "tool":
            payload = event.payload
            if isinstance(payload, dict) and "side_effects" in payload:
                effects.append(payload["side_effects"])
            else:
                effects.append(payload)
        elif event.kind == "state" and isinstance(event.payload, dict):
            if "filesystem" in event.payload:
                effects.append(event.payload["filesystem"])
            elif "side_effects" in event.payload:
                effects.append(event.payload["side_effects"])
    return tuple(effects)


def _observations_equal(
    reference: tuple[Any, ...], candidate: tuple[Any, ...]
) -> bool | None:
    if not reference and not candidate:
        return None
    return first_diff(list(reference), list(candidate)) is None


def compare_case(
    case_id: str,
    reference: Sequence[TraceEvent] | None,
    candidate: Sequence[TraceEvent] | None,
    spec: CaseSpec | None = None,
) -> CaseComparison:
    if not reference and not candidate:
        return CaseComparison(
            case_id=case_id,
            verdict="missing",
            notes=("no reference or candidate trace",),
        )
    if not reference:
        return CaseComparison(
            case_id=case_id,
            verdict="missing",
            notes=("missing reference trace",),
        )
    if not candidate:
        return CaseComparison(
            case_id=case_id,
            verdict="missing",
            notes=("missing candidate trace",),
        )

    notes: list[str] = []
    sequence_errors = {}
    for source, events in (("reference", reference), ("candidate", candidate)):
        issue = _sequence_issues(events)
        if issue is not None:
            sequence_errors.setdefault(issue.expected, issue)
            notes.append(f"{source} sequence is not a zero-based ordered run")
    reordered = bool(sequence_errors)
    first: FirstDifference | None = None
    shared = min(len(reference), len(candidate))
    for index in range(shared):
        if index in sequence_errors:
            first = sequence_errors[index]
            break
        expected = reference[index]
        actual = candidate[index]
        if expected.kind != actual.kind:
            first = FirstDifference(
                seq=expected.seq,
                event_kind=expected.kind,
                path="kind",
                reason="kind_mismatch",
                expected=expected.kind,
                actual=actual.kind,
            )
            break
        diff = first_diff(
            expected.payload,
            actual.payload,
            "payload",
        )
        if diff is not None:
            first = _from_field(expected, diff)
            break
    if first is None:
        first = sequence_errors.get(shared)
    if first is None and len(candidate) < len(reference):
        missing_event = reference[len(candidate)]
        first = FirstDifference(
            seq=missing_event.seq,
            event_kind=missing_event.kind,
            path="$",
            reason="missing_event",
            expected={
                "seq": missing_event.seq,
                "kind": missing_event.kind,
                "payload": missing_event.payload,
            },
            actual=None,
        )
    if first is None and len(candidate) > len(reference):
        extra_event = candidate[len(reference)]
        first = FirstDifference(
            seq=extra_event.seq,
            event_kind=extra_event.kind,
            path="$",
            reason="extra_event",
            expected=None,
            actual={
                "seq": extra_event.seq,
                "kind": extra_event.kind,
                "payload": extra_event.payload,
            },
        )

    ref_signature = tuple(
        (event.kind, json.dumps(event.payload, sort_keys=True)) for event in reference
    )
    cand_signature = tuple(
        (event.kind, json.dumps(event.payload, sort_keys=True)) for event in candidate
    )
    if (
        first is not None
        and sorted(ref_signature) == sorted(cand_signature)
        and ref_signature != cand_signature
    ):
        reordered = True
        notes.append("same events appear in a different order")

    missing, extra, duplicate = _tool_issues(reference, candidate)
    state_equal = _observations_equal(
        _events_of(reference, "state"), _events_of(candidate, "state")
    )
    side_effects_equal = _observations_equal(
        _side_effect_payloads(reference), _side_effect_payloads(candidate)
    )
    stop_equal = _observations_equal(
        _events_of(reference, "stop"), _events_of(candidate, "stop")
    )

    verdict = "match" if first is None else "mismatch"
    if spec is not None and spec.deviation and verdict == "match":
        verdict = "deviation"
        notes.append("declared deviation remains visible and is not a strict match")
        first = FirstDifference(
            seq=None,
            event_kind=None,
            path="$",
            reason="explicit_deviation",
            expected=spec.deviation,
            actual="traces matched, deviation still counts as a difference",
        )

    return CaseComparison(
        case_id=case_id,
        verdict=verdict,
        first_difference=first,
        missing_calls=missing,
        extra_calls=extra,
        duplicate_calls=duplicate,
        reordered=reordered,
        state_equal=state_equal,
        side_effects_equal=side_effects_equal,
        stop_equal=stop_equal,
        notes=tuple(notes),
    )


def _from_field(event: TraceEvent, diff: FieldDiff) -> FirstDifference:
    return FirstDifference(
        seq=event.seq,
        event_kind=event.kind,
        path=diff.path,
        reason=diff.reason,
        expected=diff.expected,
        actual=diff.actual,
    )


def compare_traces(
    reference_events: Sequence[TraceEvent],
    candidate_events: Sequence[TraceEvent],
    specs: dict[str, CaseSpec] | None = None,
) -> dict[str, CaseComparison]:
    reference = group_by_case(reference_events)
    candidate = group_by_case(candidate_events)
    case_ids = list(dict.fromkeys([*reference, *candidate, *(specs or {})]))
    results: dict[str, CaseComparison] = {}
    for case_id in case_ids:
        spec = None if specs is None else specs.get(case_id)
        results[case_id] = compare_case(
            case_id,
            reference.get(case_id),
            candidate.get(case_id),
            spec,
        )
    return results


def compare_files(
    reference_path: Path,
    candidate_path: Path,
    inventory_path: Path | None = None,
) -> dict[str, CaseComparison]:
    specs = None
    if inventory_path is not None:
        specs = load_inventory(inventory_path).by_id()
    return compare_traces(load_jsonl(reference_path), load_jsonl(candidate_path), specs)
