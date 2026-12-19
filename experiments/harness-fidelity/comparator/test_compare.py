"""Synthetic comparator tests. No upstream process is executed."""

from __future__ import annotations

import json
import unittest

from compare import compare_case, compare_traces
from contract import ParseError, parse_jsonl
from diff import first_diff


def event(case_id, seq, kind, payload):
    return {"case_id": case_id, "seq": seq, "kind": kind, "payload": payload}


def jsonl(events):
    return "\n".join(json.dumps(item, ensure_ascii=False) for item in events) + "\n"


def parse(events):
    return parse_jsonl(jsonl(events))


FREEHAND_SCHEMA = {
    "tools": [
        {
            "name": "bash",
            "input_schema": {
                "type": "object",
                "properties": {
                    "command": {"type": "string"},
                    "description": {"type": "string"},
                },
                "required": ["command", "description"],
                "additionalProperties": False,
            },
        }
    ]
}

FREEHAND_OPTIONAL_DESCRIPTION = {
    "tools": [
        {
            "name": "bash",
            "input_schema": {
                "type": "object",
                "properties": {
                    "command": {"type": "string"},
                    "description": {"type": "string"},
                },
                "required": ["command"],
                "additionalProperties": False,
            },
        }
    ]
}

PI_EDITS_SCHEMA = {
    "tools": [
        {
            "name": "edit",
            "input_schema": {
                "type": "object",
                "properties": {
                    "path": {"type": "string"},
                    "edits": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "oldText": {"type": "string"},
                                "newText": {"type": "string"},
                            },
                            "required": ["oldText", "newText"],
                        },
                    },
                },
                "required": ["path", "edits"],
            },
        }
    ]
}

PI_SINGLE_EDIT_SCHEMA = {
    "tools": [
        {
            "name": "edit",
            "input_schema": {
                "type": "object",
                "properties": {
                    "path": {"type": "string"},
                    "old_text": {"type": "string"},
                    "new_text": {"type": "string"},
                },
                "required": ["path", "old_text", "new_text"],
            },
        }
    ]
}


class ContractTests(unittest.TestCase):
    def test_parse_keeps_payload_bytes_and_key_order(self):
        raw = (
            '{"case_id":"c1","seq":0,"kind":"request",'
            '"payload":{"messages":[{"role":"system","content":"alpha  beta"}]}}\n'
        )
        events = parse_jsonl(raw)
        self.assertEqual(events[0].payload["messages"][0]["content"], "alpha  beta")

    def test_ambiguous_or_nonfinite_payload_is_invalid(self):
        for payload in ('{"x":0,"x":1}', "NaN", "Infinity", "-Infinity", "1e500"):
            with self.subTest(payload=payload), self.assertRaises(ParseError):
                parse_jsonl(
                    '{"case_id":"x","seq":0,"kind":"state","payload":' + payload + "}"
                )

    def test_unicode_line_separator_is_prompt_content(self):
        prompt = "first\u2028last"
        events = parse([event("x", 0, "request", {"prompt": prompt})])
        self.assertEqual(events[0].payload["prompt"], prompt)

    def test_rejects_unknown_kind(self):
        with self.assertRaises(ParseError):
            parse_jsonl('{"case_id":"c1","seq":0,"kind":"prompt","payload":{}}\n')

    def test_rejects_nonzero_start_only_at_compare(self):
        events = parse([event("c1", 1, "request", {"ok": True})])
        result = compare_case("c1", events, events)
        self.assertEqual(result.verdict, "mismatch")
        self.assertEqual(result.first_difference.reason, "reordered_or_gapped_seq")


class SeededDifferenceTests(unittest.TestCase):
    def test_absent_evidence_is_not_equality(self):
        for ref, cand in [((), ()), ((), None), (None, ())]:
            with self.subTest(ref=ref, cand=cand):
                self.assertEqual(compare_case("c1", ref, cand).verdict, "missing")
        events = parse([event("c1", 0, "request", {})])
        result = compare_case("c1", events, events)
        self.assertIsNone(result.state_equal)
        self.assertIsNone(result.stop_equal)
        self.assertIsNone(result.side_effects_equal)

    def test_evidence_flags_use_exact_json_types(self):
        def trace(value):
            return parse(
                [
                    event("c1", 0, "state", {"filesystem": {"x": value}}),
                    event("c1", 1, "stop", {"status": value}),
                ]
            )

        result = compare_case("c1", trace(True), trace(1))
        self.assertEqual(result.verdict, "mismatch")
        self.assertFalse(result.state_equal)
        self.assertFalse(result.side_effects_equal)
        self.assertFalse(result.stop_equal)

    def test_identical_traces_match(self):
        events = parse(
            [
                event("c1", 0, "request", {"prompt": "same"}),
                event("c1", 1, "response", {"text": "ok"}),
                event("c1", 2, "stop", {"reason": "end"}),
            ]
        )
        result = compare_case("c1", events, events)
        self.assertEqual(result.verdict, "match")
        self.assertIsNone(result.first_difference)

    def test_required_freehand_description(self):
        reference = parse([event("fh.bash", 0, "request", FREEHAND_SCHEMA)])
        candidate = parse(
            [event("fh.bash", 0, "request", FREEHAND_OPTIONAL_DESCRIPTION)]
        )
        result = compare_case("fh.bash", reference, candidate)
        self.assertEqual(result.verdict, "mismatch")
        self.assertEqual(
            result.first_difference.path,
            "payload.tools[0].input_schema.required[1]",
        )
        self.assertEqual(result.first_difference.reason, "missing_value")
        self.assertEqual(result.first_difference.expected, "description")

    def test_pi_edits_array(self):
        reference = parse([event("pi.edit", 0, "request", PI_EDITS_SCHEMA)])
        candidate = parse([event("pi.edit", 0, "request", PI_SINGLE_EDIT_SCHEMA)])
        result = compare_case("pi.edit", reference, candidate)
        self.assertEqual(result.verdict, "mismatch")
        self.assertEqual(
            result.first_difference.path,
            "payload.tools[0].input_schema.properties.edits",
        )
        self.assertEqual(result.first_difference.reason, "missing_key")

    def test_missing_cwd(self):
        reference = parse(
            [
                event(
                    "pi.cwd",
                    0,
                    "request",
                    {
                        "system": "tools\nrules\nWorking directory: /synthetic/cwd",
                        "cwd": "/synthetic/cwd",
                    },
                )
            ]
        )
        candidate = parse(
            [
                event(
                    "pi.cwd",
                    0,
                    "request",
                    {"system": "tools\nrules\n", "cwd": None},
                )
            ]
        )
        result = compare_case("pi.cwd", reference, candidate)
        self.assertEqual(result.verdict, "mismatch")
        self.assertEqual(result.first_difference.path, "payload.system")
        self.assertIn("/synthetic/cwd", result.first_difference.expected)

    def test_changed_prompt_is_not_normalized(self):
        reference = parse(
            [event("prompt", 0, "request", {"system": "Keep exact wording."})]
        )
        candidate = parse(
            [event("prompt", 0, "request", {"system": "Keep exact wording"})]
        )
        result = compare_case("prompt", reference, candidate)
        self.assertEqual(result.verdict, "mismatch")
        self.assertEqual(result.first_difference.path, "payload.system")
        self.assertEqual(result.first_difference.reason, "value_mismatch")

    def test_whitespace_in_prompt_stays_visible(self):
        reference = parse([event("prompt", 0, "request", {"system": "a b"})])
        candidate = parse([event("prompt", 0, "request", {"system": "a  b"})])
        result = compare_case("prompt", reference, candidate)
        self.assertEqual(result.verdict, "mismatch")

    def test_reordered_events(self):
        reference = parse(
            [
                event("order", 0, "request", {"n": 1}),
                event("order", 1, "response", {"n": 2}),
                event("order", 2, "stop", {"reason": "end"}),
            ]
        )
        candidate = parse(
            [
                event("order", 0, "response", {"n": 2}),
                event("order", 1, "request", {"n": 1}),
                event("order", 2, "stop", {"reason": "end"}),
            ]
        )
        result = compare_case("order", reference, candidate)
        self.assertEqual(result.verdict, "mismatch")
        self.assertEqual(result.first_difference.seq, 0)
        self.assertEqual(result.first_difference.path, "kind")
        self.assertTrue(result.reordered)

    def test_missing_event(self):
        reference = parse(
            [
                event("miss", 0, "request", {"n": 1}),
                event("miss", 1, "tool", {"call_id": "t1", "name": "bash"}),
                event("miss", 2, "stop", {"reason": "end"}),
            ]
        )
        candidate = parse(
            [
                event("miss", 0, "request", {"n": 1}),
                event("miss", 1, "stop", {"reason": "end"}),
            ]
        )
        result = compare_case("miss", reference, candidate)
        self.assertEqual(result.verdict, "mismatch")
        self.assertEqual(result.first_difference.seq, 1)
        self.assertEqual(result.first_difference.reason, "kind_mismatch")
        self.assertEqual(result.missing_calls[0].identity, "t1")

    def test_dropped_trailing_tool_result_is_missing_event(self):
        reference = parse(
            [
                event("miss", 0, "request", {"n": 1}),
                event("miss", 1, "tool", {"call_id": "t1", "name": "read"}),
            ]
        )
        candidate = parse([event("miss", 0, "request", {"n": 1})])
        result = compare_case("miss", reference, candidate)
        self.assertEqual(result.first_difference.reason, "missing_event")
        self.assertEqual(result.missing_calls[0].identity, "t1")

    def test_late_sequence_gap_cannot_hide_first_changed_request(self):
        reference = parse(
            [
                event("x", 0, "request", {"cwd": "original"}),
                event("x", 1, "stop", {}),
            ]
        )
        candidate = parse(
            [
                event("x", 0, "request", {"cwd": "changed"}),
                event("x", 3, "stop", {}),
            ]
        )
        result = compare_case("x", reference, candidate)
        self.assertEqual(result.first_difference.seq, 0)
        self.assertEqual(result.first_difference.path, "payload.cwd")
        self.assertTrue(result.reordered)

    def test_duplicate_events(self):
        reference = parse(
            [
                event("dup", 0, "request", {"n": 1}),
                event("dup", 1, "tool", {"call_id": "t1", "name": "bash"}),
                event("dup", 2, "stop", {"reason": "end"}),
            ]
        )
        candidate = parse(
            [
                event("dup", 0, "request", {"n": 1}),
                event("dup", 1, "tool", {"call_id": "t1", "name": "bash"}),
                event("dup", 1, "tool", {"call_id": "t1", "name": "bash"}),
                event("dup", 2, "stop", {"reason": "end"}),
            ]
        )
        result = compare_case("dup", reference, candidate)
        self.assertEqual(result.verdict, "mismatch")
        self.assertEqual(result.first_difference.reason, "duplicate_seq")
        self.assertEqual(result.duplicate_calls[0].identity, "t1")

    def test_extra_execution(self):
        reference = parse(
            [
                event("extra", 0, "request", {"n": 1}),
                event("extra", 1, "tool", {"call_id": "t1", "name": "bash"}),
                event("extra", 2, "stop", {"reason": "end"}),
            ]
        )
        candidate = parse(
            [
                event("extra", 0, "request", {"n": 1}),
                event("extra", 1, "tool", {"call_id": "t1", "name": "bash"}),
                event("extra", 2, "tool", {"call_id": "t2", "name": "bash"}),
                event("extra", 3, "stop", {"reason": "end"}),
            ]
        )
        result = compare_case("extra", reference, candidate)
        self.assertEqual(result.verdict, "mismatch")
        self.assertEqual(result.first_difference.reason, "kind_mismatch")
        self.assertEqual(result.extra_calls[0].identity, "t2")

    def test_state_and_side_effects(self):
        reference = parse(
            [
                event("state", 0, "request", {"n": 1}),
                event(
                    "state",
                    1,
                    "tool",
                    {
                        "call_id": "t1",
                        "name": "write",
                        "side_effects": {"app.conf": "port=4000\n"},
                    },
                ),
                event(
                    "state",
                    2,
                    "state",
                    {"filesystem": {"app.conf": "port=4000\n"}, "journal": ["write"]},
                ),
                event("state", 3, "stop", {"reason": "end"}),
            ]
        )
        candidate = parse(
            [
                event("state", 0, "request", {"n": 1}),
                event(
                    "state",
                    1,
                    "tool",
                    {
                        "call_id": "t1",
                        "name": "write",
                        "side_effects": {"app.conf": "port=3000\n"},
                    },
                ),
                event(
                    "state",
                    2,
                    "state",
                    {"filesystem": {"app.conf": "port=3000\n"}, "journal": ["write"]},
                ),
                event("state", 3, "stop", {"reason": "end"}),
            ]
        )
        result = compare_case("state", reference, candidate)
        self.assertEqual(result.verdict, "mismatch")
        self.assertEqual(
            result.first_difference.path, 'payload.side_effects["app.conf"]'
        )
        self.assertFalse(result.state_equal)
        self.assertFalse(result.side_effects_equal)

    def test_null_is_not_missing(self):
        diff = first_diff({"cwd": None}, {}, "payload")
        self.assertEqual(diff.reason, "missing_key")
        diff = first_diff({"cwd": "/synthetic/cwd"}, {"cwd": None}, "payload")
        self.assertEqual(diff.reason, "type_mismatch")

    def test_compare_traces_groups_by_case(self):
        reference = parse(
            [
                event("a", 0, "stop", {"reason": "end"}),
                event("b", 0, "stop", {"reason": "end"}),
            ]
        )
        candidate = parse([event("a", 0, "stop", {"reason": "end"})])
        results = compare_traces(reference, candidate)
        self.assertEqual(results["a"].verdict, "match")
        self.assertEqual(results["b"].verdict, "missing")


if __name__ == "__main__":
    unittest.main()
