"""Compiler failure diagnostics survive disposable snapshot cleanup."""
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

from extract import extract, extract_mir


class ExtractionTests(unittest.TestCase):
    def test_failed_record_compilation_retains_bounded_diagnostic(self):
        with tempfile.TemporaryDirectory() as scratch:
            root = Path(scratch)
            retained = root / "retained"
            with tempfile.TemporaryDirectory(dir=root) as disposable:
                output = Path(disposable) / "record.llbc"
                def fail(command, **arguments):
                    arguments["stdout"].write("x" * 300_000 + "\ncompiler diagnostic marker\n")
                    raise subprocess.CalledProcessError(101, command)
                with patch("extract.DIAGNOSTICS", retained), patch("extract.compiler_env", return_value={}), patch("extract.subprocess.run", side_effect=fail):
                    with self.assertRaisesRegex(RuntimeError, "retained"):
                        extract(Path("tools"), root, "record", output)
            artifacts = list(retained.glob("*.internal.trogonai.md"))
            self.assertEqual(len(artifacts), 1)
            self.assertIn("compiler diagnostic marker", artifacts[0].read_text())
            self.assertLess(artifacts[0].stat().st_size, 270_000)

    def test_failed_mir_compilation_retains_stderr_without_dumping_command(self):
        with tempfile.TemporaryDirectory() as scratch:
            root = Path(scratch)
            def fail(command, **arguments):
                arguments["stderr"].write("MIR compiler diagnostic marker\n")
                raise subprocess.CalledProcessError(101, command)
            with patch("extract.DIAGNOSTICS", root / "retained"), patch("extract.compiler_env", return_value={}), patch("extract.subprocess.run", side_effect=fail):
                with self.assertRaisesRegex(RuntimeError, "retained") as rejected:
                    extract_mir(root, root / "scheduler.mir")
            self.assertNotIn("rustup", str(rejected.exception))
            artifact, = (root / "retained").glob("*.internal.trogonai.md")
            self.assertIn("MIR compiler diagnostic marker", artifact.read_text())


if __name__ == "__main__":
    unittest.main()
