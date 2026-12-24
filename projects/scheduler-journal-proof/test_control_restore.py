"""Mutation controls restore the exact compiler input bytes on every exit."""
from contextlib import ExitStack, redirect_stdout
import io
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

import extract
import verify


class ControlRestorationTests(unittest.TestCase):
    def run_control(self, newline, failure=None):
        with tempfile.TemporaryDirectory() as temporary, ExitStack() as patches:
            root = Path(temporary)
            workspace = root / "workspace"
            workspace.mkdir()
            evidence = root / "evidence"
            evidence.mkdir()
            source = workspace / "source.rs"
            original = b"\xef\xbb\xbf" + newline.join((b"// UTF-8: caf\xc3\xa9", b"if revision == 0 {}", b""))
            source.write_bytes(original)
            expected_digest = extract.digest(source)
            for name in ("record.llbc", "inspect.llbc", "scheduler.mir", "runtime.mir", "Properties.lean", "RecoveryProperties.lean"):
                (evidence / name).write_text("baseline fixture\n")
            controls = {"alwaysReject": (Path("source.rs"), "record", "if revision == 0 {}\n", "if true {}\n")}

            def mutate_source(path, control):
                if failure == "mutation":
                    path.write_bytes(b"partially written mutant")
                    raise OSError("mutation fixture write failed")
                return extract.mutate(path, control)

            def compile_mutant(_, actual_workspace, lane, output):
                self.assertEqual(actual_workspace, workspace)
                self.assertEqual(lane, "record")
                self.assertIn("if true {}", source.read_text())
                if failure == "compiler":
                    raise subprocess.CalledProcessError(101, ["compiler-fixture"])
                output.write_text("compiled mutant fixture\n")

            def reject_mutant(*_):
                if failure == "projection":
                    raise ValueError("projection fixture failure")
                if failure == "retained":
                    raise verify.RetainedProofFailure("retained fixture failure")
                if failure == "interrupted":
                    raise KeyboardInterrupt
                return {"stage": "projection", "reason": "fixture rejected"}

            patches.enter_context(patch.object(extract, "CONTROLS", controls))
            patches.enter_context(patch.object(verify, "CONTROLS", controls))
            patches.enter_context(patch("verify.mutate", side_effect=mutate_source))
            patches.enter_context(patch("verify.extract", side_effect=compile_mutant))
            patches.enter_context(patch("verify.load"))
            patches.enter_context(patch("verify.rejection", side_effect=reject_mutant))
            patches.enter_context(patch("verify.retain_proof_failure",
                                        side_effect=verify.RetainedProofFailure("retained fixture failure")))
            patches.enter_context(redirect_stdout(io.StringIO()))
            if failure == "mutation":
                with self.assertRaises((OSError, verify.RetainedProofFailure)):
                    verify.controls(Path("tools"), workspace, evidence)
            elif failure == "interrupted":
                with self.assertRaises(KeyboardInterrupt):
                    verify.controls(Path("tools"), workspace, evidence)
            elif failure is not None:
                with self.assertRaisesRegex(verify.RetainedProofFailure, "retained fixture failure"):
                    verify.controls(Path("tools"), workspace, evidence)
            else:
                outcome = verify.controls(Path("tools"), workspace, evidence)
                self.assertEqual(outcome["alwaysReject"]["stage"], "projection")
            self.assertEqual(source.read_bytes(), original)
            self.assertEqual(extract.digest(source), expected_digest)

    def test_completed_control_restores_original_line_endings(self):
        for newline in (b"\n", b"\r\n", b"\r"):
            with self.subTest(newline=newline):
                self.run_control(newline)

    def test_failed_or_interrupted_control_restores_original_bytes(self):
        for failure in ("mutation", "compiler", "projection", "retained", "interrupted"):
            with self.subTest(failure=failure):
                self.run_control(b"\r\n", failure)


if __name__ == "__main__":
    unittest.main()
