"""Compiled controls require mathematical failure, not a lint-only diagnostic."""
import json
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

from verify import rejection


class RecoveryGateTests(unittest.TestCase):
    def run_control(self, diagnostics, source=None, lines=None):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            (root / "Properties.lean").write_text("theorem original : True := by trivial\n")
            (root / "RecoveryProperties.lean").write_text(source if source is not None else
                "theorem sourceRecoveryRejectsAmbiguousRequest : True := by trivial\n")
            original = subprocess.CompletedProcess([], 0, "", "")
            failed = subprocess.CompletedProcess([], 1,
                "".join(json.dumps({"severity": "error", "pos": {"line": line, "column": 0}, "data": text}) + "\n"
                        for line, text in zip(lines if lines is not None else [1] * len(diagnostics), diagnostics, strict=True)), "")
            with patch("verify.generate"), patch("verify.compile_sources"), \
                 patch("verify.lean", side_effect=[original, failed]):
                return rejection(root, "recoveryDuplicateIds")

    def test_lint_only_failure_does_not_establish_a_source_control(self):
        with self.assertRaisesRegex(ValueError, "did not fail its intended law"):
            self.run_control(["This simp argument is unused:\n  duplicate"])

    def test_genuine_target_failure_still_counts_alongside_lint(self):
        outcome = self.run_control(["This simp argument is unused:\n  duplicate", "unsolved goals\ncase duplicate"])
        self.assertEqual(outcome["stage"], "kernel")
        self.assertEqual(outcome["failed_theorems"], ["sourceRecoveryRejectsAmbiguousRequest"])

    def test_private_helper_failure_does_not_establish_the_preceding_public_law(self):
        source = ("theorem sourceRecoveryRejectsAmbiguousRequest : True := by trivial\n\n"
                  "private theorem pendingRead : False := by\n  decide\n")
        with self.assertRaisesRegex(ValueError, "did not fail its intended law"):
            self.run_control(["unsolved goals"], source, [4])

    def test_private_helper_with_the_intended_name_cannot_establish_the_public_law(self):
        source = ("theorem sourceRecoveryRejectsAmbiguousRequest : True := by trivial\n\n"
                  "private theorem sourceRecoveryRejectsAmbiguousRequest : False := by\n  decide\n")
        with self.assertRaisesRegex(ValueError, "did not fail its intended law"):
            self.run_control(["unsolved goals"], source, [4])

    def test_intended_law_failure_remains_distinct_from_private_helper_failure(self):
        source = ("theorem sourceRecoveryRejectsAmbiguousRequest : False := by decide\n\n"
                  "private theorem pendingRead : False := by\n  decide\n")
        outcome = self.run_control(["unsolved goals", "unsolved goals"], source, [1, 4])
        self.assertEqual(outcome["stage"], "kernel")
        self.assertEqual(outcome["failed_theorems"], ["pendingRead", "sourceRecoveryRejectsAmbiguousRequest"])

    def test_non_theorem_declarations_cannot_borrow_the_preceding_public_law(self):
        for declaration in ["def callerAck : False := by", "private def inspectSuffixResult : False := by",
                            "abbrev callerRecovery : False := by", "namespace Other"]:
            with self.subTest(declaration=declaration):
                source = ("theorem sourceRecoveryRejectsAmbiguousRequest : True := by trivial\n\n"
                          + declaration + "\n  decide\n")
                with self.assertRaisesRegex(ValueError, "Unrelated source-control Lean failure"):
                    self.run_control(["unsolved goals"], source, [4])

    def test_actual_lean_private_helper_diagnostic_cannot_establish_the_public_law(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            (root / "Properties.lean").write_text("import Std\ntheorem original : True := by trivial\n")
            (root / "RecoveryProperties.lean").write_text(
                "import Std\ntheorem sourceRecoveryRejectsAmbiguousRequest : True := by trivial\n"
                "private theorem pendingRead : False := by\n  decide\n")
            with patch("verify.generate"), patch("verify.compile_sources"):
                with self.assertRaisesRegex(ValueError, "did not fail its intended law"):
                    rejection(root, "recoveryDuplicateIds")
            messages = [json.loads(line) for line in (root / "recovery-properties.jsonl").read_text().splitlines()]
            self.assertTrue(any(message.get("severity") == "error" and message["pos"]["line"] == 4
                                for message in messages))


if __name__ == "__main__":
    unittest.main()
