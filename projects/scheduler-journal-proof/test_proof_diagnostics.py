"""Failed Lean results remain inspectable after snapshot cleanup."""
import json
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

from verify import audit, controls, prove, rejection, verification_directory


class ProofDiagnosticTests(unittest.TestCase):
    def test_unapproved_axiom_identifies_the_theorem_and_axiom(self):
        message = json.dumps({"severity": "information", "data": "'SchedulerJournal.law' depends on axioms: [SchedulerJournal.injected]"})
        with self.assertRaisesRegex(ValueError, r"SchedulerJournal\.law.*SchedulerJournal\.injected"):
            audit(message, ["law"])

    def test_axiom_log_survives_disposable_snapshot_cleanup(self):
        with tempfile.TemporaryDirectory() as scratch:
            root = Path(scratch)
            retained = root / "retained"
            witness = json.dumps({"severity": "information", "data": "'SchedulerJournal.law' depends on axioms: [SchedulerJournal.injected]"}) + "\n"
            with tempfile.TemporaryDirectory(dir=root) as disposable:
                directory = Path(disposable)
                (directory / "Properties.lean").write_text("theorem law : True := by trivial\n")
                (directory / "RecoveryProperties.lean").write_text("theorem recoveryLaw : True := by trivial\n")
                results = [subprocess.CompletedProcess([], 0, "", ""), subprocess.CompletedProcess([], 0, "", ""),
                           subprocess.CompletedProcess([], 0, witness, "")]
                with patch("verify.PROOF_DIAGNOSTICS", retained), patch("verify.REQUIRED_THEOREMS", {"law"}), patch("verify.REQUIRED_RECOVERY_THEOREMS", {"recoveryLaw"}), patch("verify.compile_sources"), patch("verify.lean", side_effect=results):
                    with self.assertRaisesRegex(ValueError, r"SchedulerJournal\.law.*SchedulerJournal\.injected.*retained"):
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

    def test_gate_failure_retains_selected_artifacts_and_excludes_workspace(self):
        with tempfile.TemporaryDirectory() as scratch:
            root = Path(scratch)
            with patch("verify.OUTPUT", root), patch("verify.PROOF_DIAGNOSTICS", root / "retained"):
                with self.assertRaisesRegex(ValueError, "retained"):
                    with verification_directory() as disposable:
                        (disposable / "Source.lean").write_text("generated source marker")
                        (disposable / "record.llbc").write_text("compiler artifact marker")
                        (disposable / "rsworkspace").mkdir()
                        (disposable / "rsworkspace/private.rs").write_text("workspace marker")
                        raise ValueError("gate marker")
            self.assertFalse(disposable.exists())
            artifacts = list((root / "retained").rglob("*.internal.trogonai.md"))
            contents = "\n".join(artifact.read_text() for artifact in artifacts)
            self.assertIn("generated source marker", contents)
            self.assertIn("compiler artifact marker", contents)
            self.assertNotIn("workspace marker", contents)

    def test_unexpected_control_lean_failure_writes_its_results_before_rejection(self):
        with tempfile.TemporaryDirectory() as scratch:
            directory = Path(scratch)
            (directory / "Properties.lean").write_text("theorem unrelated : True := by trivial\n")
            output = json.dumps({"severity": "error", "pos": {"line": 1}, "data": "control counterexample marker"}) + "\n"
            result = subprocess.CompletedProcess([], 1, output, "control stderr marker")
            with patch("verify.generate"), patch("verify.compile_sources"), patch("verify.lean", return_value=result):
                with self.assertRaisesRegex(ValueError, "intended law"):
                    rejection(directory, "droppedPayload")
            self.assertEqual((directory / "properties.jsonl").read_text(), output)
            self.assertEqual((directory / "properties.stderr").read_text(), "control stderr marker")

    def test_writable_confirmed_route_rejects_at_its_stronger_or_specialized_law(self):
        for law in ["sourceRecoverCallerSuccessPreservesOriginal", "sourceConfirmedCallerUsesReadOnlyRecovery"]:
            with self.subTest(law=law), tempfile.TemporaryDirectory() as scratch:
                directory = Path(scratch)
                (directory / "Properties.lean").write_text("theorem " + law + " : True := by trivial\n")
                output = json.dumps({"severity": "error", "pos": {"line": 1}, "data": "route proof failed"}) + "\n"
                checked = subprocess.CompletedProcess([], 1, output, "")
                with patch("verify.generate"), patch("verify.compile_sources"), patch("verify.lean", return_value=checked):
                    self.assertEqual(rejection(directory, "writableConfirmedRoute"),
                                     {"stage": "kernel", "failed_theorems": [law]})

    def test_writable_confirmed_route_rejects_unrelated_theorem_failures(self):
        for law in ["unrelated", "sourceRecoverCallerAcceptsValid", "sourceEventCodecRoundTrip"]:
            with self.subTest(law=law), tempfile.TemporaryDirectory() as scratch:
                directory = Path(scratch)
                (directory / "Properties.lean").write_text("theorem " + law + " : True := by trivial\n")
                output = json.dumps({"severity": "error", "pos": {"line": 1}, "data": "unrelated proof failed"}) + "\n"
                checked = subprocess.CompletedProcess([], 1, output, "")
                with patch("verify.generate"), patch("verify.compile_sources"), patch("verify.lean", return_value=checked):
                    with self.assertRaisesRegex(ValueError, "intended law: writableConfirmedRoute"):
                        rejection(directory, "writableConfirmedRoute")

    def test_source_control_failure_retains_diagnostics_and_restores_mutation(self):
        with tempfile.TemporaryDirectory() as scratch:
            root = Path(scratch)
            workspace = root / "rsworkspace"
            workspace.mkdir()
            source = workspace / "record.rs"
            source.write_text("before")
            for name in ["record.llbc", "inspect.llbc", "scheduler.mir", "runtime.mir", "Properties.lean", "RecoveryProperties.lean"]:
                (root / name).write_text("baseline marker")
            entries = {"callback": (Path("record.rs"), "record", "before", "after")}
            def fail(_tools, _workspace, _lane, output):
                output.with_suffix(".log").write_text("control compiler marker")
                raise ValueError("control failure marker")
            with patch("verify.CONTROLS", entries), patch("extract.CONTROLS", entries), patch("verify.PROOF_DIAGNOSTICS", root / "retained"), patch("verify.extract", side_effect=fail):
                with self.assertRaisesRegex(ValueError, "retained"):
                    controls(Path("tools"), workspace, root)
            self.assertEqual(source.read_text(), "before")
            contents = "\n".join(path.read_text() for path in (root / "retained").rglob("*.internal.trogonai.md"))
            self.assertIn("control compiler marker", contents)


if __name__ == "__main__":
    unittest.main()
