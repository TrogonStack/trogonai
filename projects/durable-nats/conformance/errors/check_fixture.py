#!/usr/bin/env python3
"""Validate the error decision fixture without an engine."""

from __future__ import annotations

import json
import sys
from pathlib import Path
from typing import Any

HERE = Path(__file__).resolve().parent
FIXTURE = HERE / "decisions.json"

REQUIRED_CONDITIONS = {
    "malformed_input",
    "quota_or_limit",
    "unavailable_engine",
    "missing_evidence",
    "lease_conflict",
    "corrupt_payload",
    "unknown_future_error",
    "local_wait_timeout",
}
SAFE_ACTIONS = {
    "correct_request",
    "retry_same_identity",
    "reconcile",
    "park",
    "stop",
}
EVIDENCE = {"observed", "source", "sdk_local"}


def fail(message: str) -> None:
    raise ValueError(message)


def require_bool(entry: dict[str, Any], field: str) -> bool:
    value = entry.get(field)
    if not isinstance(value, bool):
        fail(f"{entry.get('id')}: {field} must be a boolean")
    return value


def validate(fixture: dict[str, Any]) -> None:
    if fixture.get("format_version") != "1.0":
        fail("format_version must be '1.0'")

    entries = fixture.get("entries")
    if not isinstance(entries, list) or not entries:
        fail("entries must be a non-empty list")

    seen_ids: set[str] = set()
    seen_conditions: set[str] = set()
    for entry in entries:
        if not isinstance(entry, dict):
            fail("every entry must be an object")
        entry_id = entry.get("id")
        if not isinstance(entry_id, str) or not entry_id:
            fail("every entry needs a stable id")
        if entry_id in seen_ids:
            fail(f"duplicate entry id: {entry_id}")
        seen_ids.add(entry_id)

        condition = entry.get("condition")
        if condition not in REQUIRED_CONDITIONS:
            fail(f"{entry_id}: unknown condition {condition!r}")
        seen_conditions.add(condition)

        if not isinstance(entry.get("operation"), str) or not entry["operation"]:
            fail(f"{entry_id}: operation is required")
        if "nats" not in entry or "http" not in entry:
            fail(f"{entry_id}: nats and http keys are required")
        if entry["nats"] is not None and not isinstance(entry["nats"], dict):
            fail(f"{entry_id}: nats must be an object or null")
        if entry["http"] is not None and not isinstance(entry["http"], dict):
            fail(f"{entry_id}: http must be an object or null")

        mutation = require_bool(entry, "mutation_may_have_applied")
        authorized = require_bool(entry, "irreversible_effect_authorized")
        action = entry.get("safe_action")
        if action not in SAFE_ACTIONS:
            fail(f"{entry_id}: safe_action {action!r} is outside the closed set")
        if entry.get("evidence") not in EVIDENCE:
            fail(f"{entry_id}: evidence must be one of {sorted(EVIDENCE)}")

        unrecognized = entry.get("recognized") is False
        ambiguous = entry.get("ambiguous") is True
        if (unrecognized or ambiguous) and authorized:
            fail(f"{entry_id}: unrecognized or ambiguous replies must not authorize an irreversible effect")
        if unrecognized and action not in {"reconcile", "park"}:
            fail(f"{entry_id}: an unrecognized reply requires reconcile or park")
        if mutation and action == "retry_same_identity" and entry.get("evidence") == "observed":
            fail(f"{entry_id}: an observed mutation may have applied, so blind retry is not the safe action")

    missing = REQUIRED_CONDITIONS - seen_conditions
    if missing:
        fail(f"missing conditions: {sorted(missing)}")


def main() -> int:
    try:
        fixture = json.loads(FIXTURE.read_text())
        validate(fixture)
    except (OSError, json.JSONDecodeError, ValueError) as error:
        print(f"fixture invalid: {error}", file=sys.stderr)
        return 1
    print(f"fixture ok: {len(fixture['entries'])} entries, all conditions covered")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
