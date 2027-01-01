"""Exercise plan transport without running a native agent or a live guest."""

import json
import subprocess
import unittest
from unittest.mock import patch

import run


class PlanDriver(unittest.TestCase):
    def test_catalog_covers_all_paired_trials(self):
        config = run.catalog()
        self.assertEqual(len(list(run.suite())), 60)
        self.assertEqual(set(run.suite()), set(config["trials"]))
        for trial in config["trials"].values():
            self.assertIn(trial["agent"], config["agents"])

    @patch.object(run, "WASM")
    @patch("run.subprocess.run")
    def test_external_registration_is_prepared_once_and_bound_on_resume(
        self, process, wasm
    ):
        wasm.read_bytes.return_value = b"component"
        pin = run.digest(b"component")
        registration = run.load(run.ROOT / "hybrid.json") | {
            "agent": "new-combination",
            "revision": 5,
        }
        response = registration | {"passed": True, "case": "edit", "plan": "abcd"}

        def returned(value):
            return subprocess.CompletedProcess(
                [], 0, stdout=json.dumps(json.dumps(value).encode().hex())
            )

        process.side_effect = [
            returned({"plan": "abcd"}),
            returned(
                response | {"checkpoint": "stored", "receipt": "hash", "resume": False}
            ),
            returned(response | {"resume": True}),
        ]
        result = run.exercise("edit", registration, pin)
        self.assertEqual(len(result["turns"]), 2)
        self.assertTrue(all(t["passed"] for t in result["turns"]))
        waves = [
            item.args[0][-2].removeprefix('run("').removesuffix('")')
            for item in process.call_args_list
        ]
        self.assertEqual(len(waves), 3)
        self.assertTrue(waves[0].startswith("prepare-"))
        self.assertEqual(
            json.loads(bytes.fromhex(waves[0][8:])),
            {
                "registration": registration,
                "session": "AAAAAAAAAAAA",
                "cwd": "/work",
                "artifact": pin,
            },
        )
        first, second = [json.loads(bytes.fromhex(wave)) for wave in waves[1:]]
        self.assertEqual(
            first,
            {
                "registration": registration,
                "case": "edit",
                "plan": "abcd",
                "artifact": pin,
                "checkpoint": None,
                "receipt": None,
            },
        )
        self.assertEqual(second, first | {"checkpoint": "stored", "receipt": "hash"})

    @patch("run.guest")
    def test_plan_preparation_errors_never_start_a_turn(self, guest):
        for result in (
            {"host_error": "timeout"},
            {"error": "refused"},
            {"plan": "xyz"},
            {"plan": ""},
            {"plan": "abc"},
        ):
            guest.return_value = result
            with self.assertRaises(RuntimeError):
                run.invoke("mixed", "pin")
        self.assertEqual(guest.call_count, 5)

    @patch("run.guest")
    def test_inconsistent_echo_is_not_a_success(self, guest):
        reg = run.catalog()["agents"]["pi"]
        for wrong in (
            {"agent": "other"},
            {"revision": True},
            {"plan": "0000"},
            {"case": "early"},
            {"settings": {}},
            {"refused": "unexpected"},
        ):
            guest.side_effect = [
                {"plan": "aabb"},
                reg | {"passed": True, "case": "edit", "plan": "aabb"} | wrong,
            ]
            self.assertFalse(run.invoke("pi", "pin")["passed"])

    @patch("run.guest")
    def test_expected_refusal_does_not_accept_a_mismatched_registration(self, guest):
        reg = run.catalog()["agents"]["mixed"]
        refusal = reg | {"case": "bad-plan", "passed": True, "refused": "wrong schema"}
        guest.side_effect = [
            {"plan": "aa"},
            refusal,
            {"plan": "aa"},
            refusal | {"revision": 0},
        ]
        self.assertTrue(run.invoke("bad-plan", "pin")["passed"])
        self.assertFalse(run.invoke("bad-plan", "pin")["passed"])


if __name__ == "__main__":
    unittest.main()
