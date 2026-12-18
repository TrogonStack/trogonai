"""The recovery mutation lane compiles its changed source and restores bytes."""
from contextlib import ExitStack, redirect_stdout
import io
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

import extract
import verify
from recovery_controls import CONTROLS, PROJECTION_REJECTIONS, RECOVERY_FILE, REQUIRED_LAW_FAILURES


class RecoveryControlTests(unittest.TestCase):
    def test_each_mutation_targets_one_current_rust_site(self):
        source = (extract.WORKSPACE / RECOVERY_FILE).read_text()
        self.assertEqual(set(CONTROLS), set(REQUIRED_LAW_FAILURES) | set(PROJECTION_REJECTIONS))
        self.assertFalse(set(REQUIRED_LAW_FAILURES) & set(PROJECTION_REJECTIONS))
        for name, (path, lane, before, after) in CONTROLS.items():
            with self.subTest(control=name):
                self.assertEqual(path, RECOVERY_FILE)
                self.assertEqual(lane, "runtime_mir")
                self.assertEqual(source.count(before), 1)
                self.assertNotEqual(before, after)
                self.assertTrue(REQUIRED_LAW_FAILURES.get(name) or PROJECTION_REJECTIONS.get(name))

    def run_runtime_control(self, compiler_failure=False):
        with tempfile.TemporaryDirectory() as temporary, ExitStack() as patches:
            root = Path(temporary)
            workspace = root / "workspace"
            workspace.mkdir()
            evidence = root / "evidence"
            evidence.mkdir()
            source = workspace / "recovery.rs"
            original = b"// original bytes\r\nif ids.is_empty() || ids.len() != original.events.len() {}\r\n"
            source.write_bytes(original)
            for name in ("record.llbc", "inspect.llbc", "scheduler.mir", "runtime.mir", "Properties.lean", "RecoveryProperties.lean"):
                (evidence / name).write_text("baseline fixture\n")
            selected = "recoveryDuplicateIds"
            _, lane, before, after = CONTROLS[selected]
            controls = {selected: (Path("recovery.rs"), lane, before, after)}

            def compile_mutant(actual_workspace, output):
                self.assertEqual(actual_workspace, workspace)
                self.assertEqual(output.name, "runtime.mir")
                self.assertIn("if ids.is_empty() {}", source.read_text())
                if compiler_failure:
                    raise subprocess.CalledProcessError(101, ["compiler-fixture"])
                output.write_text("compiled runtime mutant fixture\n")

            patches.enter_context(patch.object(extract, "CONTROLS", controls))
            patches.enter_context(patch.object(verify, "CONTROLS", controls))
            compile_recovery = patches.enter_context(patch("verify.extract_recovery_mir", side_effect=compile_mutant))
            compile_scheduler = patches.enter_context(patch("verify.extract_mir"))
            compile_charon = patches.enter_context(patch("verify.extract"))
            patches.enter_context(patch("verify.rejection", return_value={"stage": "kernel", "failed_theorems": sorted(REQUIRED_LAW_FAILURES[selected])}))
            patches.enter_context(patch("verify.retain_proof_failure", side_effect=verify.RetainedProofFailure("retained compiler failure")))
            patches.enter_context(redirect_stdout(io.StringIO()))
            if compiler_failure:
                with self.assertRaisesRegex(verify.RetainedProofFailure, "retained compiler failure"):
                    verify.controls(Path("tools"), workspace, evidence)
            else:
                outcomes = verify.controls(Path("tools"), workspace, evidence)
                self.assertEqual(outcomes[selected]["stage"], "kernel")
                self.assertEqual((evidence / selected / "mutant.llbc").read_text(), "compiled runtime mutant fixture\n")
            compile_recovery.assert_called_once()
            compile_scheduler.assert_not_called()
            compile_charon.assert_not_called()
            self.assertEqual(source.read_bytes(), original)

    def test_runtime_mir_lane_compiles_mutated_source_and_restores_bytes(self):
        self.run_runtime_control()

    def test_runtime_mir_lane_restores_bytes_after_compiler_failure(self):
        self.run_runtime_control(compiler_failure=True)


if __name__ == "__main__":
    unittest.main()
