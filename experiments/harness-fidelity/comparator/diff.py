"""Find the earliest structural difference between two JSON values.

Comparison is exact. Object keys keep insertion order. Numbers keep their
JSON type: 1 and 1.0 are different. Null is different from a missing key.
"""

from __future__ import annotations

from dataclasses import dataclass
from typing import Any


@dataclass(frozen=True)
class FieldDiff:
    path: str
    reason: str
    expected: Any
    actual: Any


def json_type_name(value: Any) -> str:
    if value is None:
        return "null"
    if isinstance(value, bool):
        return "boolean"
    if isinstance(value, int):
        return "integer"
    if isinstance(value, float):
        return "number"
    if isinstance(value, str):
        return "string"
    if isinstance(value, list):
        return "array"
    if isinstance(value, dict):
        return "object"
    return type(value).__name__


def join_path(base: str, key: str | int) -> str:
    if isinstance(key, int):
        return f"{base}[{key}]"
    if not base:
        return key
    if key.isidentifier():
        return f"{base}.{key}"
    escaped = key.replace("\\", "\\\\").replace('"', '\\"')
    return f'{base}["{escaped}"]'


def first_diff(expected: Any, actual: Any, path: str = "") -> FieldDiff | None:
    expected_type = json_type_name(expected)
    actual_type = json_type_name(actual)
    if expected_type != actual_type:
        return FieldDiff(
            path=path or "$",
            reason="type_mismatch",
            expected=expected,
            actual=actual,
        )
    if isinstance(expected, dict):
        for key, expected_value in expected.items():
            child = join_path(path, key)
            if key not in actual:
                return FieldDiff(
                    path=child,
                    reason="missing_key",
                    expected=expected_value,
                    actual=None,
                )
            nested = first_diff(expected_value, actual[key], child)
            if nested is not None:
                return nested
        for key, actual_value in actual.items():
            if key not in expected:
                return FieldDiff(
                    path=join_path(path, key),
                    reason="extra_key",
                    expected=None,
                    actual=actual_value,
                )
        return None
    if isinstance(expected, list):
        shared = min(len(expected), len(actual))
        for index in range(shared):
            nested = first_diff(expected[index], actual[index], join_path(path, index))
            if nested is not None:
                return nested
        if len(expected) > len(actual):
            index = len(actual)
            return FieldDiff(
                path=join_path(path, index),
                reason="missing_value",
                expected=expected[index],
                actual=None,
            )
        if len(actual) > len(expected):
            index = len(expected)
            return FieldDiff(
                path=join_path(path, index),
                reason="extra_value",
                expected=None,
                actual=actual[index],
            )
        return None
    if expected != actual:
        return FieldDiff(
            path=path or "$",
            reason="value_mismatch",
            expected=expected,
            actual=actual,
        )
    return None
