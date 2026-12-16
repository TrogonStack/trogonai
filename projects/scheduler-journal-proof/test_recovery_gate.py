"""Compiled controls require mathematical failure, not a lint-only diagnostic."""
import json
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

from verify import rejection


class RecoveryGateTests(unittest.TestCase):
    def run_control(self, diagnostics):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            (root / "Properties.lean").write_text("theorem original : True := by trivial\n")
            (root / "RecoveryProperties.lean").write_text(
                "theorem sourceRecoveryRejectsAmbiguousRequest : True := by trivial\n")
            original = subprocess.CompletedProcess([], 0, "", "")
            failed = subprocess.CompletedProcess([], 1,
                "".join(json.dumps({"severity": "error", "pos": {"line": 1, "column": 0}, "data": text}) + "\n"
                        for text in diagnostics), "")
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


if __name__ == "__main__":
    unittest.main()
