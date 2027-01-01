"""Exercise the observer with synthetic records and a stub runtime."""

import json
import subprocess
import unittest
import zlib
from unittest.mock import patch

import replay


def fixture(name="example", *, resume=False):
    request = {"path": "/v1/responses", "body": {"input": ["hello"]}}
    expected = {"payload": request}
    row = {
        "case_id": name,
        "events": [expected, {}],
        "before": {"file": "A"},
        "after": {"file": "B"},
        "answer": "ok",
        "timeout": False,
        "returncode": 0,
    }
    first = {
        "case": name,
        "requests": [request],
        "consumed": 1,
        "before": row["before"],
        "after": row["after"],
        "answer": "ok",
        "failure": None,
        "rpc_error": None,
        "events": [{"event": {"type": "turn_finished", "outcome": "completed"}}],
        "captures": [],
    }
    if not resume:
        return row, [first]
    row["continuation"] = {
        "status": "exited",
        "timeout": False,
        "returncode": 0,
        "first_request_count": 1,
        "answer": "second",
    }
    row["events"] *= 2
    return row, [
        first,
        {**first, "before": first["after"], "answer": "second", "consumed": 2},
    ]


class Observer(unittest.TestCase):
    def test_request_and_effects_are_independent(self):
        row, turns = fixture()
        self.assertTrue(replay.compare(row, turns)["passed"])
        turns[0]["after"] = {}
        score = replay.compare(row, turns)
        self.assertTrue(score["same_requests"])
        self.assertFalse(score["same_effects"])
        turns[0]["after"] = row["after"]
        turns[0]["requests"] = [
            {"path": "/v1/responses", "body": {"input": ["changed"]}}
        ]
        score = replay.compare(row, turns)
        self.assertTrue(score["same_effects"])
        self.assertFalse(score["same_requests"])
        self.assertEqual(score["first_difference"], "requests[0].body.input[0]")
        self.assertNotIn("changed", str(score))

    def test_completion_boundaries_and_recovery_are_required(self):
        row, turns = fixture(resume=True)
        self.assertTrue(replay.compare(row, turns)["passed"])
        for replacement in [
            {"consumed": 1},
            {"failure": "stopped"},
            {"rpc_error": "unavailable"},
            {"events": []},
            {"events": [{"event": {"type": "turn_finished", "outcome": "failed"}}]},
            {"before": {}},
            {"answer": "no"},
            {"captures": [{"error": "unsupported"}]},
        ]:
            score = replay.compare(row, [turns[0], turns[1] | replacement])
            self.assertFalse(score["passed"])
        row["session_recovery"] = {"one": "hash"}
        self.assertFalse(replay.compare(row, turns)["same_recovery"])
        self.assertFalse(replay.compare(row, [{"error": "timeout"}])["completed"])

    def test_budget_representation_matches_the_original_recorder(self):
        requests = [{"body": {"z": 1, "input": ["ok", "y", "é"], "a": True}}]
        digest = replay.run.digest(
            json.dumps(requests[0]["body"], sort_keys=True).encode()
        )
        replay._audit(replay.BUDGET_CASE, requests)
        self.assertEqual(
            requests,
            [{"body": {"a": True, "z": 1}, "input_count": 3, "body_sha256": digest}],
        )
        replay._audit(replay.BUDGET_CASE, requests)

    @patch.object(replay.run, "WASM")
    @patch("replay.run.subprocess.run")
    def test_invocation_and_request_withholding(self, process, wasm):
        wasm.read_bytes.return_value = b"fixture"
        payload = {
            "fixture": {"case": "example"},
            "artifact": replay.run.digest(b"fixture"),
            "checkpoint": None,
            "receipt": None,
        }
        row, turns = fixture()
        for item in [
            turns[0],
            turns[0] | {"requests": [{"body": {"input": ["example"]}}]},
        ]:
            process.return_value = subprocess.CompletedProcess(
                [], 0, stdout=json.dumps(json.dumps(item).encode().hex())
            )
            turn = replay.invoke(payload)
            if item == turns[0]:
                self.assertTrue(replay.compare(row, [turn])["passed"])
            else:
                self.assertIn("error", turn)
                self.assertNotIn("requests", turn)
        wave = process.call_args.args[0][-2]
        packed = wave.removeprefix('run("replay-').removesuffix('")')
        self.assertEqual(json.loads(zlib.decompress(bytes.fromhex(packed))), payload)

    @patch("replay.invoke")
    @patch("replay.run.prepare")
    @patch("replay.fixtures.prepare")
    @patch("replay.fixtures.reference")
    def test_continuation_requires_the_admitted_plan(
        self, reference, prepare_fixture, prepare_plan, invoke
    ):
        case = "pi.session.print-continue"
        row, turns = fixture(case, resume=True)
        reference.return_value = row | {
            "pair": "test",
            "pin": "one",
            "record_sha256": "two",
            "script_sha256": "three",
            "fixture": "four",
        }
        prepare_fixture.return_value = {
            "case": case,
            "prompts": ["one", "two"],
            "session_id": "id",
            "cwd": "/work/nested",
            "model": {},
            "trust": "trusted",
        }
        reg = replay.run.catalog()["agents"]["pi"]
        prepare_plan.return_value = "aabb"
        evidence = reg | {"plan": "aabb"}
        first = turns[0] | evidence | {"checkpoint": "opaque", "receipt": "hash"}
        second = turns[1] | evidence
        invoke.side_effect = [first, second]
        result = replay.measure(1, case, "pin")
        self.assertTrue(result["comparison"]["passed"])
        prepare_plan.assert_called_once_with(reg, "id", "/work/nested", "pin")
        self.assertEqual(
            invoke.call_args_list[1].args[0],
            invoke.call_args_list[0].args[0]
            | {"checkpoint": "opaque", "receipt": "hash"},
        )
        self.assertEqual(invoke.call_args_list[0].args[0]["plan"], "aabb")
        for wrong in (
            {"agent": "other"},
            {"revision": 2},
            {"plan": "ccdd"},
            {"settings": {}},
        ):
            invoke.side_effect = [first, second | wrong]
            score = replay.measure(1, case, "pin")["comparison"]
            self.assertTrue(score["same_requests"])
            self.assertFalse(score["same_plan"])
            self.assertFalse(score["passed"])

    def test_selection(self):
        self.assertEqual(len(replay.arguments(["--skip-budget"]).cases), 50)
        self.assertEqual(replay.arguments([]).trials, [1, 2, 3, 4])


if __name__ == "__main__":
    unittest.main()
