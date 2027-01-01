"""A benchmark cannot substitute a different workload or weaken its controls."""

import json
import os
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import patch

import baseline


class BaselineTests(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(TemporaryDirectory())).resolve()
        self.enterContext(
            patch.object(baseline, "clean_revision", return_value="1" * 40)
        )
        self.manifest = baseline.starter()

    def test_reviewed_workloads_and_pinned_scheduler(self):
        baseline.validate(self.manifest)
        journal, store, scheduler, hydro = self.manifest["workloads"]
        self.assertEqual(journal["command"][-2:], list(baseline.catalog.TLA_PAIR))
        self.assertIn("immutableGuardAtMostOnce", store["expected"]["inventory"])
        self.assertEqual(
            scheduler["command"],
            ["mise", "run", "verification:scheduler-proof", "--timings"],
        )
        self.assertIn("rejectAll", scheduler["expected"]["controls"])
        self.assertEqual(hydro["expected"]["counts"]["removal"], 70)

    def test_duplicate_fields_wrong_inventory_and_command_substitution_rejected(self):
        path = self.root / "manifest"
        path.write_text('{"expected":{"scope":"a","scope":"b"}}')
        with self.assertRaisesRegex(ValueError, "duplicate JSON"):
            baseline.load(path)
        for key, value in (
            ("expected", {"scope": "other"}),
            ("command", ["echo", "ok"]),
        ):
            document = json.loads(json.dumps(self.manifest))
            document["workloads"][0][key] = value
            with self.assertRaisesRegex(ValueError, "workloads"):
                baseline.capture(document, 1, "mixed")

    def test_mixed_launcher_time_is_never_reported_as_solver_time(self):
        output = (
            b"ok    tlaworkspace/decider-journal/Guarded.cfg: pass (100 distinct states found)\n"
            b"ok    tlaworkspace/decider-journal/RefreshGuard.cfg: violation AtMostOnce (32 distinct states found)\n"
        )
        with patch.object(baseline.evidence, "run_bounded", return_value=output) as run:
            row = baseline.attempt("journal-tlc", 1)
            self.assertEqual(row["status"], "passed")
            self.assertEqual(
                set(row["elapsed_ns"]), {"combined", "discovery", "reporting"}
            )
            self.assertEqual(run.call_args.args[1], baseline.TIMEOUT)
            run.return_value = output.replace(b"AtMostOnce", b"Other")
            self.assertEqual(
                baseline.attempt("journal-tlc", 2)["failed_phase"], "reporting"
            )

    def test_setup_failure_stops_the_workload_and_is_retained(self):
        with (
            patch.dict(os.environ, {"CI": "", "GITHUB_ACTIONS": ""}),
            patch.object(
                baseline.evidence,
                "run_bounded",
                side_effect=ValueError("producer timed out"),
            ) as run,
        ):
            row = baseline.attempt("hydro", 1)
            self.assertEqual(row["failed_phase"], "build")
            self.assertEqual(row["reason"], "producer timed out")
            run.assert_called_once()

    def test_ci_cannot_even_build_hydro(self):
        with (
            patch.dict(os.environ, {"CI": "1"}),
            patch.object(baseline.evidence, "run_bounded") as run,
        ):
            self.assertEqual(baseline.attempt("hydro", 1)["status"], "unexecuted")
            run.assert_not_called()

    def test_impossible_scheduler_phase_times_are_rejected(self):
        with self.assertRaisesRegex(ValueError, "invalid scheduler"):
            baseline.observe(
                "scheduler-proof", 'phase_ns {"build":10,"solver":20}', {"combined": 15}
            )

    def test_output_is_new_private_file(self):
        output = self.root / "manifest.json"
        baseline.write_new(output, {"schema": 1})
        self.assertEqual(output.stat().st_mode & 0o077, 0)
        with self.assertRaises(FileExistsError):
            baseline.write_new(output, {"schema": 1})
