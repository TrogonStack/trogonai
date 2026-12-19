"""Synthetic transport checks. No agent or tool runs here."""

import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

from runner import run_synthetic_case

ROOT = Path(__file__).resolve().parents[1]
CASES = ROOT / "cases"
FIXTURES = CASES / "fixtures"


class HandoffTests(unittest.TestCase):
    def test_fixture_trace_replay_and_first_changed_request(self):
        inventory = json.loads((CASES / "inventory.json").read_text())
        selected = {
            row["id"]: row
            for row in inventory["cases"]
            if row["comparison_status"] == "in_scope"
        }
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            traces = []
            for side in ("reference", "candidate"):
                trace = root / (side + ".jsonl")
                traces.append(trace)
                with trace.open("wb") as out:
                    for case_id, tool in [
                        ("fh.bash.description.required", "bash"),
                        ("pi.edit.edits-array", "edit"),
                    ]:
                        destination = root / side / case_id
                        run = FIXTURES / case_id / "run.json"
                        events = run_synthetic_case(destination, run)
                        self.assertEqual([e["seq"] for e in events], [0, 1, 2, 3])
                        self.assertEqual(
                            events[1]["payload"]["body"]["output"][0]["name"], tool
                        )
                        self.assertEqual(
                            events[0]["payload"]["body"]["model"],
                            selected[case_id]["preconditions"]["model"]["id"],
                        )
                        out.write((destination / "logs/trace.jsonl").read_bytes())

            def report():
                return json.loads(
                    subprocess.check_output(
                        [
                            sys.executable,
                            "-B",
                            str(ROOT / "comparator/report.py"),
                            "--inventory",
                            str(CASES / "openai-responses.json"),
                            "--reference",
                            str(traces[0]),
                            "--candidate",
                            str(traces[1]),
                        ]
                    )
                )

            same = report()
            self.assertEqual({row["case_id"] for row in same["cases"]}, set(selected))
            self.assertEqual(same["strict_match_rate"]["numerator"], 2)
            self.assertEqual(same["coverage"]["denominator"], len(selected))
            changed = [json.loads(line) for line in traces[1].read_text().splitlines()]
            changed[2]["payload"]["body"]["input"][-1]["output"] = "changed"
            traces[1].write_text("".join(json.dumps(row) + "\n" for row in changed))
            result = report()
            self.assertEqual(result["strict_match_rate"]["numerator"], 1)
            self.assertEqual(result["coverage"]["numerator"], 2)
            row = next(
                r
                for r in result["critical_mismatches"]
                if r["case_id"] == changed[2]["case_id"]
            )
            self.assertEqual(row["first_difference"]["seq"], 2)
            self.assertEqual(
                row["first_difference"]["path"], "payload.body.input[2].output"
            )

    def test_unimplemented_scenario_cannot_record_a_fake_match(self):
        with (
            tempfile.TemporaryDirectory() as tmp,
            self.assertRaisesRegex(ValueError, "script"),
        ):
            run_synthetic_case(
                Path(tmp), FIXTURES / "pi.recovery.overflow-once/run.json"
            )
