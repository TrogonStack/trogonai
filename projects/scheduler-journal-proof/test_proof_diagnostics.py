"""Failed Lean results remain inspectable after snapshot cleanup."""
import json
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

from verify import audit, prove


class ProofDiagnosticTests(unittest.TestCase):
    def test_unapproved_axiom_identifies_the_theorem_and_axiom(self):
        message = json.dumps({"severity": "information", "data": "'SchedulerJournal.law' depends on axioms: [Classical.choice]"})
        with self.assertRaisesRegex(ValueError, r"SchedulerJournal\.law.*Classical\.choice"):
            audit(message, ["law"])

    def test_axiom_log_survives_disposable_snapshot_cleanup(self):
        with tempfile.TemporaryDirectory() as scratch:
            root = Path(scratch)
            retained = root / "retained"
            witness = json.dumps({"severity": "information", "data": "'SchedulerJournal.law' depends on axioms: [Classical.choice]"}) + "\n"
            with tempfile.TemporaryDirectory(dir=root) as disposable:
                directory = Path(disposable)
                (directory / "Properties.lean").write_text("theorem law : True := by trivial\n")
                results = [subprocess.CompletedProcess([], 0, "", ""), subprocess.CompletedProcess([], 0, witness, "")]
                with patch("verify.PROOF_DIAGNOSTICS", retained), patch("verify.REQUIRED_THEOREMS", {"law"}), patch("verify.compile_sources"), patch("verify.lean", side_effect=results):
                    with self.assertRaisesRegex(ValueError, r"SchedulerJournal\.law.*Classical\.choice.*retained"):
                        prove(directory)
            artifacts = list(retained.rglob("*.internal.trogonai.md"))
            self.assertTrue(any(witness in artifact.read_text() for artifact in artifacts))

    def test_property_failure_retains_bounded_stdout_and_stderr(self):
        with tempfile.TemporaryDirectory() as scratch:
            root = Path(scratch)
            directory = root / "disposable"
            directory.mkdir()
            (directory / "Properties.lean").write_text("theorem law : True := by trivial\n")
            output = "x" * 300_000 + "\nproperty diagnostic marker\n"
            result = subprocess.CompletedProcess([], 1, output, "stderr diagnostic marker\n")
            with patch("verify.PROOF_DIAGNOSTICS", root / "retained"), patch("verify.compile_sources"), patch("verify.lean", return_value=result):
                with self.assertRaisesRegex(ValueError, "retained") as rejected:
                    prove(directory)
            self.assertNotIn("property diagnostic marker", str(rejected.exception))
            artifacts = list((root / "retained").rglob("*.internal.trogonai.md"))
            self.assertTrue(any("property diagnostic marker" in artifact.read_text() for artifact in artifacts))
            self.assertTrue(any("stderr diagnostic marker" in artifact.read_text() for artifact in artifacts))
            self.assertTrue(all(artifact.stat().st_size < 270_000 for artifact in artifacts))


if __name__ == "__main__":
    unittest.main()
