"""Check stock reference admission and accounting without private recordings."""

import base64
import copy
import json
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import stock

CASE = "fh.prompt.structure"


def recording():
    _, checks = stock.launch(CASE)
    home = "/tmp/recorded/tree/home"
    calls = [
        {"path": "/v1/responses", "body": {"input": [], "prompt_cache_key": "old"}},
        {"status": 200},
    ]
    return checks | {
        "case_id": CASE,
        "side": "reference",
        "image": stock.fixtures.REFERENCE_IMAGE,
        "platform": "Linux",
        "arch": "aarch64",
        "home": home,
        "freehand_home": home,
        "cwd": "/tmp/recorded/tree/workspace",
        "timeout": False,
        "returncode": 0,
        "audit": {"checked": 1, "blocked": 0},
        "events": [
            {"seq": i, "case_id": CASE, "kind": kind, "payload": calls[i]}
            for i, kind in enumerate(("request", "response"))
        ],
        "before": {},
        "after": {},
        "answer": "ok",
    }


class Stock(unittest.TestCase):
    def test_independent_inputs_preserve_fixture(self):
        first, _ = stock.launch(CASE)
        second, _ = stock.launch(CASE)
        for key in ("session_id", "home", "cwd", "private", "recovery_name"):
            self.assertNotEqual(first[key], second[key])
        for key in ("model", "prompts", "scripts", "trust", "repeat"):
            self.assertEqual(first[key], second[key])
        self.assertEqual(len(base64.urlsafe_b64decode(first["session_id"])), 9)
        self.assertFalse(first["controlled_shell"])

    def test_stock_admission_is_separate_from_paired_admission(self):
        fixture, checks = stock.launch(CASE)
        row = recording()
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            path = root / "ref-1" / f"{CASE}.json"
            path.parent.mkdir()
            path.write_text(json.dumps(row))
            self.assertEqual(stock.reference(root, 1, CASE, fixture, checks), row)
            with self.assertRaises(ValueError):
                stock.fixtures.reference(1, CASE, root)
            with self.assertRaises(ValueError):
                stock.fixtures.prepare(CASE, row)
            for invalid in (
                {"control_mode": stock.fixtures.MODE},
                {"pair": None},
                {"image": "wrong"},
                {"cwd": fixture["cwd"]},
                {"script_sha256": "wrong"},
                {"audit": {"checked": 0, "blocked": 0}},
                {"timeout": True},
                {"returncode": 1},
            ):
                path.write_text(json.dumps(row | invalid))
                with self.assertRaises(ValueError):
                    stock.reference(root, 1, CASE, fixture, checks)
            for body in ({}, {"input": ["[redacted]"]}):
                row["events"][0]["payload"]["body"] = body
                path.write_text(json.dumps(row))
                with self.assertRaises(ValueError):
                    stock.reference(root, 1, CASE, fixture, checks)

    @patch("stock.replay.invoke")
    @patch("stock.run.prepare", return_value="aabb")
    def test_expected_requests_do_not_enter_the_guest(self, prepare, invoke):
        row = recording()
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "ref-1").mkdir()
            (root / "ref-1" / f"{CASE}.json").write_text(json.dumps(row))
            invoke.return_value = {"host_error": "timeout"}
            score = stock.measure(1, CASE, "digest", root)["comparison"]
        self.assertFalse(score["completed"])
        self.assertFalse(score["passed"])
        self.assertEqual(score["request_diagnostics"]["left_only_requests"], 1)
        payload = json.dumps(invoke.call_args.args[0])
        self.assertNotIn("prompt_cache_key", payload)
        self.assertNotIn("/tmp/recorded", payload)
        self.assertNotIn("events", payload)

    def test_order_and_cache_keys_remain_exact(self):
        left = [
            {
                "path": "/v1/responses",
                "body": {
                    "prompt_cache_key": "abc",
                    "input": [{"type": "function_call_output", "output": "/old/path"}],
                    "tools": [{"name": "bash"}, {"name": "read"}],
                },
            }
        ]
        right = copy.deepcopy(left)
        right[0]["body"]["prompt_cache_key"] = "different"
        right[0]["body"]["input"][0]["output"] = "/new/path"
        right[0]["body"]["tools"].reverse()
        details = stock.diagnostics(left, right)
        self.assertFalse(details["same_declarations"])
        self.assertFalse(details["same_output_items"])
        self.assertEqual(details["request_diagnostics"]["exact_requests"], 0)
        self.assertEqual(
            details["requests_differing_by_field"],
            {"tools": 1, "input": 1, "prompt_cache_key": 1},
        )
        self.assertNotIn("/new/path", json.dumps(details))

    def test_missing_attempts_and_duplicate_launch_inputs(self):
        observed = {
            "completed": True,
            "same_plan": True,
            "passed": True,
            "expected_requests": 1,
            "actual_requests": 1,
            "matched_requests": 1,
            "launch_digests": {"reference_home": "digest"},
        }
        counts = stock.summarize({CASE: [observed, {}]})["styles"]["freehand"]
        self.assertEqual(counts["attempts"], 2)
        self.assertEqual(counts["execution_failures"], 1)
        self.assertEqual(counts["script_requests"], 2)
        self.assertEqual(counts["matched_requests"], 1)
        self.assertEqual(counts["passed"], 0)
        with self.assertRaises(ValueError):
            stock.summarize({CASE: [observed, observed]})
