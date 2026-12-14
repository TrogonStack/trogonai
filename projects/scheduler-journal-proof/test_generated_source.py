"""Residualized source may omit inputs while proof lint remains strict."""
from pathlib import Path
import tempfile
import unittest

from render import HEADER
from verify import lean


class GeneratedSourceTests(unittest.TestCase):
    def test_eliminated_parameter_uses_do_not_reject_residualized_source(self):
        with tempfile.TemporaryDirectory() as scratch:
            directory = Path(scratch)
            (directory / "Source.lean").write_text(HEADER + "\ndef rejected (revision : Nat) : Except Error Entry := .error .invalid\nend JournalSource\n")
            checked = lean(directory, "Source.lean")
            self.assertEqual(checked.returncode, 0, checked.stdout + checked.stderr)

    def test_generated_source_still_rejects_sorry(self):
        with tempfile.TemporaryDirectory() as scratch:
            directory = Path(scratch)
            (directory / "Source.lean").write_text(HEADER + "\ntheorem impossible : False := by sorry\nend JournalSource\n")
            checked = lean(directory, "Source.lean")
            self.assertNotEqual(checked.returncode, 0)
            self.assertIn("sorry", checked.stdout + checked.stderr)

    def test_generated_source_options_do_not_disable_properties_lint(self):
        with tempfile.TemporaryDirectory() as scratch:
            directory = Path(scratch)
            (directory / "Source.lean").write_text(HEADER + "\nend JournalSource\n")
            source = lean(directory, "-o", "Source.olean", "Source.lean")
            self.assertEqual(source.returncode, 0, source.stdout + source.stderr)
            (directory / "Properties.lean").write_text("import Source\ndef unused (value : Nat) : Nat := 0\n")
            checked = lean(directory, "Properties.lean")
            self.assertNotEqual(checked.returncode, 0)
            self.assertIn("linter.unusedVariables", checked.stdout + checked.stderr)


if __name__ == "__main__":
    unittest.main()
