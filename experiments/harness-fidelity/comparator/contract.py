"""Parse fidelity traces and case inventory into values the comparator can use.

Each JSONL line is one ordered event. Request and response payloads stay
opaque: this package never rewrites prompt text, tool schemas, arguments,
defaults, or missing fields.
"""

from __future__ import annotations

import json
import math
from collections.abc import Mapping, Sequence
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Literal

KIND = ("request", "response", "tool", "state", "stop")
Kind = Literal["request", "response", "tool", "state", "stop"]

EVENT_KEYS = ("case_id", "seq", "kind", "payload")


class ParseError(ValueError):
    """A trace or inventory line does not satisfy the contract."""


@dataclass(frozen=True)
class TraceEvent:
    case_id: str
    seq: int
    kind: Kind
    payload: Any


@dataclass(frozen=True)
class CaseSpec:
    case_id: str
    style: str
    protocol: str
    family: str
    critical: bool
    deviation: str | None = None


@dataclass(frozen=True)
class Inventory:
    comparison_version: str
    cases: tuple[CaseSpec, ...]

    def by_id(self) -> dict[str, CaseSpec]:
        return {case.case_id: case for case in self.cases}


def parse_event(raw: Mapping[str, Any], *, line_no: int | None = None) -> TraceEvent:
    where = f"line {line_no}" if line_no is not None else "event"
    missing = [key for key in EVENT_KEYS if key not in raw]
    if missing:
        raise ParseError(f"{where}: missing {', '.join(missing)}")
    extra = [key for key in raw if key not in EVENT_KEYS]
    if extra:
        raise ParseError(f"{where}: unexpected keys {', '.join(sorted(extra))}")
    case_id = raw["case_id"]
    if not isinstance(case_id, str) or not case_id:
        raise ParseError(f"{where}: case_id must be a non-empty string")
    seq = raw["seq"]
    if not isinstance(seq, int) or isinstance(seq, bool) or seq < 0:
        raise ParseError(f"{where}: seq must be a zero-based integer")
    kind = raw["kind"]
    if kind not in KIND:
        raise ParseError(f"{where}: kind must be one of {', '.join(KIND)}")
    return TraceEvent(case_id=case_id, seq=seq, kind=kind, payload=raw["payload"])


def _unique_object(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
    result = dict(pairs)
    if len(result) != len(pairs):
        raise ParseError("duplicate JSON key")
    return result


def _finite_number(text: str) -> float:
    value = float(text)
    if not math.isfinite(value):
        raise ParseError("non-finite JSON number")
    return value


def _read_json(text: str, source: str) -> Any:
    try:
        return json.loads(
            text,
            object_pairs_hook=_unique_object,
            parse_float=_finite_number,
            parse_constant=_finite_number,
        )
    except ValueError as error:
        raise ParseError(f"{source}: invalid JSON ({error})") from error


def parse_jsonl(text: str) -> tuple[TraceEvent, ...]:
    events: list[TraceEvent] = []
    for index, line in enumerate(text.split("\n"), start=1):
        if not line.strip():
            continue
        raw = _read_json(line, f"line {index}")
        if not isinstance(raw, dict):
            raise ParseError(f"line {index}: event must be a JSON object")
        events.append(parse_event(raw, line_no=index))
    return tuple(events)


def load_jsonl(path: Path) -> tuple[TraceEvent, ...]:
    return parse_jsonl(path.read_text(encoding="utf-8"))


def group_by_case(events: Sequence[TraceEvent]) -> dict[str, tuple[TraceEvent, ...]]:
    grouped: dict[str, list[TraceEvent]] = {}
    for event in events:
        grouped.setdefault(event.case_id, []).append(event)
    return {case_id: tuple(items) for case_id, items in grouped.items()}


def parse_case_spec(raw: Mapping[str, Any], *, index: int) -> CaseSpec:
    where = f"cases[{index}]"
    required = ("case_id", "style", "protocol", "family", "critical")
    missing = [key for key in required if key not in raw]
    if missing:
        raise ParseError(f"{where}: missing {', '.join(missing)}")
    case_id = raw["case_id"]
    if not isinstance(case_id, str) or not case_id:
        raise ParseError(f"{where}: case_id must be a non-empty string")
    for field in ("style", "protocol", "family"):
        value = raw[field]
        if not isinstance(value, str) or not value:
            raise ParseError(f"{where}: {field} must be a non-empty string")
    critical = raw["critical"]
    if not isinstance(critical, bool):
        raise ParseError(f"{where}: critical must be a boolean")
    deviation = raw.get("deviation")
    if deviation is not None and (not isinstance(deviation, str) or not deviation):
        raise ParseError(f"{where}: deviation must be a non-empty string when present")
    if "timing_paths" in raw:
        raise ParseError(f"{where}: timing_paths cannot exclude trace fields")
    return CaseSpec(
        case_id=case_id,
        style=raw["style"],
        protocol=raw["protocol"],
        family=raw["family"],
        critical=critical,
        deviation=deviation,
    )


def parse_inventory(raw: Mapping[str, Any]) -> Inventory:
    version = raw.get("comparison_version")
    if not isinstance(version, str) or not version:
        raise ParseError("inventory: comparison_version must be a non-empty string")
    cases_raw = raw.get("cases")
    if not isinstance(cases_raw, list) or not cases_raw:
        raise ParseError("inventory: cases must be a non-empty list")
    cases = tuple(
        parse_case_spec(item, index=index) for index, item in enumerate(cases_raw)
    )
    ids = [case.case_id for case in cases]
    if len(ids) != len(set(ids)):
        raise ParseError("inventory: duplicate case_id")
    return Inventory(comparison_version=version, cases=cases)


def load_inventory(path: Path) -> Inventory:
    raw = _read_json(path.read_text(encoding="utf-8"), "inventory")
    if not isinstance(raw, dict):
        raise ParseError("inventory: root must be a JSON object")
    return parse_inventory(raw)


def event_to_dict(event: TraceEvent) -> dict[str, Any]:
    return {
        "case_id": event.case_id,
        "seq": event.seq,
        "kind": event.kind,
        "payload": event.payload,
    }
