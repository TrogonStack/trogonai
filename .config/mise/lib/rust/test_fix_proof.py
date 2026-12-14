import io
import os
import tempfile
import runpy
import unittest
from pathlib import Path
from unittest.mock import patch


TASK = Path(__file__).resolve().parents[2] / "tasks/rust/fix-proof"
ROOT = TASK.parents[4]


class FixProofCargoTests(unittest.TestCase):
    def commands(self, *args):
        task = runpy.run_path(str(TASK))
        run = task["Run"]
        commands = []

        def record(argv, timeout=None):
            commands.append(argv)
            return run(0, "test example ... ok\n")

        with (
            tempfile.TemporaryDirectory() as directory,
            patch.dict(task["main"].__globals__, cargo=record),
            patch("signal.signal"),
            patch("sys.stdout", new_callable=io.StringIO),
        ):
            source = Path(directory) / "example.rs"
            source.write_text("let value = 1;\n")
            result = task["main"]([*args, "durable-nats", "example", f"{source}:1"])
            self.assertEqual(result, task["NOT_PROVEN"])
            self.assertEqual(source.read_text(), "let value = 1;\n")
        self.assertEqual(len(commands), 4)
        self.assertEqual(commands[:2], commands[2:])
        return commands[:2]

    def test_standalone_library_and_integration_test_use_the_same_manifest_on_both_runs(self):
        manifest = "projects/durable-nats/Cargo.toml"
        with patch.dict(os.environ, MISE_ORIGINAL_CWD=str(ROOT)):
            for selection in [["--lib"], ["--test", "schedule_state_machine_test"]]:
                for command in self.commands("--manifest-path", manifest, *selection):
                    self.assertIn(str(ROOT / manifest), command)
                    self.assertNotIn("--tests", command)
                    self.assertIn("--all-features", command)
                    for arg in selection:
                        self.assertIn(arg, command)

    def test_default_still_builds_and_runs_every_test_target(self):
        for command in self.commands():
            self.assertIn("--tests", command)
            self.assertNotIn("--manifest-path", command)

    def test_ignored_is_only_passed_to_the_test_harness(self):
        build, run = self.commands("--test", "debug_tick_delivery_test", "--ignored")
        self.assertNotIn("--ignored", build)
        self.assertIn("--ignored", run[run.index("--") + 1:])
        self.assertNotIn("--ignored", self.commands()[1])
