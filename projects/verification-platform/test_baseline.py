"""Baseline manifests preserve every workload phase and refusal reason."""

import sys
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import patch

import baseline


class BaselineTests(unittest.TestCase):
    def setUp(self):
        self.tempdir = TemporaryDirectory()
        self.root = Path(self.tempdir.name).resolve()
        self.addCleanup(self.tempdir.cleanup)

    def test_starter_has_four_workloads_and_all_phases(self):
        manifest = baseline.starter(Path(__file__).resolve().parents[2])
        baseline.validate(manifest)
        self.assertEqual([row["id"] for row in manifest["workloads"]], list(baseline.WORKLOADS))
        for row in manifest["workloads"]:
            self.assertEqual(set(row["phases"]), set(baseline.PHASES))
            self.assertEqual(row["phases"]["solver"]["command"][0], "mise")

    def test_validation_rejects_missing_phase(self):
        manifest = baseline.starter(Path(__file__).resolve().parents[2])
        del manifest["workloads"][0]["phases"]["reporting"]
        with self.assertRaisesRegex(ValueError, "provide all phases"):
            baseline.validate(manifest)

    def test_capture_records_unavailable_phases_without_claiming_success(self):
        manifest = baseline.starter(Path(__file__).resolve().parents[2])
        manifest["workloads"] = [manifest["workloads"][0]]
        manifest["workloads"][0]["phases"]["solver"] = {"command": [sys.executable, "-c", "print('ok')"]}
        with patch.object(baseline, "revision", return_value=manifest["revision"]):
            result = baseline.capture(manifest, self.root, 1)
        run = result["runs"][0]
        self.assertEqual(run["phases"]["solver"]["status"], "passed")
        self.assertEqual(run["phases"]["build"]["status"], "unavailable")
        self.assertEqual(run["phases"]["reporting"]["status"], "unavailable")
        self.assertGreater(run["phases"]["solver"]["elapsed_ns"], 0)

    def test_output_is_new_private_file(self):
        output = self.root / "manifest.json"
        baseline.write_new(output, {"schema": 1})
        self.assertEqual(output.stat().st_mode & 0o077, 0)
        with self.assertRaises(FileExistsError):
            baseline.write_new(output, {"schema": 1})


if __name__ == "__main__":
    unittest.main()
