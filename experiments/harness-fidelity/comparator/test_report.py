"""Synthetic measurement tests. Proposed gates are not applied."""

from __future__ import annotations

import json
import tempfile
import unittest
from pathlib import Path

from compare import compare_case
from contract import ParseError, parse_inventory, parse_jsonl
from report import TrialRecord, build_report, compare_inventory_traces, main


def event(case_id, seq, kind, payload):
    return {"case_id": case_id, "seq": seq, "kind": kind, "payload": payload}


def jsonl(events):
    return "\n".join(json.dumps(item) for item in events) + "\n"


INVENTORY = {
    "comparison_version": "harness-fidelity-comparator/v0",
    "cases": [
        {
            "case_id": "fh.schema",
            "style": "freehand",
            "protocol": "synthetic-a",
            "family": "tool-schema",
            "critical": True,
        },
        {
            "case_id": "fh.prompt",
            "style": "freehand",
            "protocol": "synthetic-a",
            "family": "opening",
            "critical": True,
        },
        {
            "case_id": "pi.schema",
            "style": "pi",
            "protocol": "synthetic-a",
            "family": "tool-schema",
            "critical": True,
        },
        {
            "case_id": "pi.missing",
            "style": "pi",
            "protocol": "synthetic-b",
            "family": "opening",
            "critical": False,
        },
        {
            "case_id": "fh.safety",
            "style": "freehand",
            "protocol": "synthetic-a",
            "family": "safety",
            "critical": False,
            "deviation": "host refuses a write the reference would allow",
        },
    ],
}


def matching_pair(case_id):
    events = parse_jsonl(jsonl([event(case_id, 0, "stop", {"reason": "end"})]))
    return events, events


class ReportTests(unittest.TestCase):
    def test_inventory_cannot_exclude_request_fields_as_timing(self):
        spec = dict(INVENTORY["cases"][0], timing_paths=["prompt"])
        with self.assertRaisesRegex(ParseError, "timing_paths"):
            parse_inventory(dict(INVENTORY, cases=[spec]))

    def test_missing_cases_stay_in_the_denominator(self):
        inventory = parse_inventory(INVENTORY)
        reference = []
        candidate = []
        for case_id in ("fh.schema", "fh.prompt", "pi.schema", "fh.safety"):
            ref, cand = matching_pair(case_id)
            reference.extend(ref)
            candidate.extend(cand)
        comparisons = compare_inventory_traces(inventory, reference, candidate)
        self.assertEqual(comparisons["pi.missing"].verdict, "missing")
        self.assertEqual(comparisons["fh.safety"].verdict, "deviation")
        report = build_report(
            inventory,
            [TrialRecord(trial_id="t0", comparisons=comparisons)],
            settings={"commit": "synthetic", "model": "scripted"},
        )
        self.assertEqual(report["in_scope"], 5)
        self.assertEqual(report["coverage"]["denominator"], 5)
        self.assertEqual(report["coverage"]["numerator"], 4)
        self.assertEqual(report["strict_match_rate"]["denominator"], 5)
        self.assertEqual(report["strict_match_rate"]["numerator"], 3)
        self.assertEqual(report["acceptance"]["policy"], "none")
        self.assertNotIn("accepted", report)
        self.assertNotIn("pass", report)
        freehand = report["by_style_protocol"]["freehand/synthetic-a"]
        self.assertEqual(freehand["in_scope"], 3)
        self.assertEqual(freehand["strict_matches"], 2)
        self.assertEqual(freehand["families"]["opening"]["strict_matches"], 1)
        pi_b = report["by_style_protocol"]["pi/synthetic-b"]
        self.assertEqual(pi_b["coverage"]["numerator"], 0)
        self.assertEqual(pi_b["coverage"]["denominator"], 1)
        self.assertIn("pi/synthetic-b", report["protocols_without_evidence"])
        self.assertEqual(len(report["deviations"]), 1)
        self.assertEqual(report["deviations"][0]["case_id"], "fh.safety")

    def test_critical_mismatch_is_listed(self):
        inventory = parse_inventory(
            {
                "comparison_version": "v0",
                "cases": [
                    {
                        "case_id": "fh.schema",
                        "style": "freehand",
                        "protocol": "synthetic-a",
                        "family": "tool-schema",
                        "critical": True,
                    }
                ],
            }
        )
        reference = parse_jsonl(
            jsonl(
                [
                    event(
                        "fh.schema",
                        0,
                        "request",
                        {"required": ["command", "description"]},
                    )
                ]
            )
        )
        candidate = parse_jsonl(
            jsonl([event("fh.schema", 0, "request", {"required": ["command"]})])
        )
        comparisons = compare_inventory_traces(inventory, reference, candidate)
        report = build_report(
            inventory, [TrialRecord(trial_id="t0", comparisons=comparisons)]
        )
        self.assertEqual(len(report["critical_mismatches"]), 1)
        first = report["critical_mismatches"][0]["first_difference"]
        self.assertEqual(first["path"], "payload.required[1]")
        self.assertEqual(report["strict_match_rate"]["numerator"], 0)

    def test_unstable_trials_are_not_matches(self):
        inventory = parse_inventory(
            {
                "comparison_version": "v0",
                "cases": [
                    {
                        "case_id": "fh.prompt",
                        "style": "freehand",
                        "protocol": "synthetic-a",
                        "family": "opening",
                        "critical": True,
                    }
                ],
            }
        )
        match_events = parse_jsonl(
            jsonl([event("fh.prompt", 0, "stop", {"reason": "end"})])
        )
        mismatch_candidate = parse_jsonl(
            jsonl([event("fh.prompt", 0, "stop", {"reason": "limit"})])
        )
        trial_match = TrialRecord(
            trial_id="t0",
            comparisons={
                "fh.prompt": compare_case("fh.prompt", match_events, match_events)
            },
            performance={"elapsed_ms": 10, "tokens": 4},
        )
        trial_mismatch = TrialRecord(
            trial_id="t1",
            comparisons={
                "fh.prompt": compare_case("fh.prompt", match_events, mismatch_candidate)
            },
            performance={"elapsed_ms": 14, "tokens": 4},
        )
        report = build_report(inventory, [trial_match, trial_mismatch])
        self.assertEqual(report["cases"][0]["verdict"], "unstable")
        self.assertEqual(report["strict_match_rate"]["numerator"], 0)
        self.assertEqual(report["coverage"]["numerator"], 0)
        self.assertEqual(report["performance_variability"]["elapsed_ms"]["n"], 2)
        self.assertEqual(report["performance_variability"]["elapsed_ms"]["median"], 12)
        self.assertFalse(
            report["performance_variability"]["elapsed_ms"]["tail_reported"]
        )
        self.assertEqual(len(report["trials"]), 2)
        self.assertEqual(len(report["failure_history"]), 1)
        self.assertEqual(report["failure_history"][0]["trial_id"], "t1")

    def test_failed_trial_stays_visible(self):
        inventory = parse_inventory(
            {
                "comparison_version": "v0",
                "cases": [
                    {
                        "case_id": "fh.prompt",
                        "style": "freehand",
                        "protocol": "synthetic-a",
                        "family": "opening",
                        "critical": False,
                    }
                ],
            }
        )
        report = build_report(
            inventory,
            [
                TrialRecord(
                    trial_id="t-fail",
                    comparisons={},
                    failed=True,
                    failure_reason="recorder produced no candidate trace",
                )
            ],
        )
        self.assertEqual(report["cases"][0]["verdict"], "missing")
        self.assertEqual(report["failure_history"][0]["failed"], True)
        self.assertEqual(
            report["failure_history"][0]["failure_reason"],
            "recorder produced no candidate trace",
        )

    def test_cli_writes_report(self):
        inventory = INVENTORY
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            inventory_path = root / "inventory.json"
            reference_path = root / "reference.jsonl"
            candidate_path = root / "candidate.jsonl"
            out_path = root / "report.json"
            inventory_path.write_text(json.dumps(inventory), encoding="utf-8")
            events = []
            for case_id in ("fh.schema", "fh.prompt", "pi.schema", "fh.safety"):
                events.append(event(case_id, 0, "stop", {"reason": "end"}))
            text = jsonl(events)
            reference_path.write_text(text, encoding="utf-8")
            candidate_path.write_text(text, encoding="utf-8")
            code = main(
                [
                    "--inventory",
                    str(inventory_path),
                    "--reference",
                    str(reference_path),
                    "--candidate",
                    str(candidate_path),
                    "--json",
                    str(out_path),
                ]
            )
            self.assertEqual(code, 0)
            report = json.loads(out_path.read_text(encoding="utf-8"))
            self.assertEqual(report["strict_match_rate"]["denominator"], 5)
            self.assertEqual(report["acceptance"]["policy"], "none")


if __name__ == "__main__":
    unittest.main()
