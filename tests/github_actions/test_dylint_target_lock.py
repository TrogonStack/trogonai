"""Dylint runs that share a target directory take turns."""

import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[2]
LOCK = ROOT / ".config/mise/lib/dylint-target-lock.py"
TASKS = ROOT / ".config/mise/tasks"

# Holds the lock from a child that outlives the command, until stdin closes.
HOLD = "import subprocess, sys; subprocess.Popen([sys.executable, '-c', 'import sys; print(\"held\", flush=True); sys.stdin.read()'], close_fds=False)"


class DylintTargetLockTest(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory(prefix="dylint-target-lock-")
        self.addCleanup(temporary.cleanup)
        self.temp = Path(temporary.name)
        cargo = self.temp / "bin/cargo"
        cargo.parent.mkdir()
        cargo.write_text(
            f"#!{sys.executable}\nimport json, os, sys\n"
            "assert sys.argv[1] == 'metadata', sys.argv\n"
            "if os.environ.get('METADATA_FAILS'): sys.exit(101)\n"
            "print(json.dumps({'target_directory': os.environ['CARGO_TARGET_DIR']}))\n"
        )
        cargo.chmod(0o755)

    def start(self, target, script, **env):
        process = subprocess.Popen(
            [sys.executable, LOCK, sys.executable, "-c", script],
            env={
                **os.environ,
                "PATH": f"{self.temp / 'bin'}:{os.environ['PATH']}",
                "CARGO_TARGET_DIR": str(self.temp / target),
                **env,
            },
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )
        self.addCleanup(process.__exit__, None, None, None)
        self.addCleanup(process.kill)
        return process

    def test_a_second_run_waits_until_every_process_of_the_first_has_exited(self):
        first = self.start("shared", HOLD)
        self.assertEqual(first.stdout.readline(), "held\n")
        self.assertEqual(first.wait(), 0)
        second = self.start("shared", "print('ran')")
        self.assertIn("Waiting for another Dylint run", second.stderr.readline())
        self.assertIsNone(second.poll())
        first.stdin.close()
        self.assertEqual(second.stdout.read(), "ran\n")
        self.assertEqual(second.wait(), 0)

    def test_runs_in_different_target_directories_do_not_wait(self):
        first = self.start("one", HOLD)
        self.assertEqual(first.stdout.readline(), "held\n")
        stdout, stderr = self.start("two", "print('ran')").communicate()
        self.assertEqual((stdout, stderr), ("ran\n", ""))

    def test_the_command_exit_status_is_kept(self):
        self.assertEqual(self.start("shared", "raise SystemExit(7)").wait(), 7)

    def test_a_metadata_failure_stops_before_the_command(self):
        process = self.start("shared", "print('ran')", METADATA_FAILS="1")
        self.assertEqual(process.communicate()[0], "")
        self.assertEqual(process.returncode, 101)

    def test_every_task_runs_cargo_dylint_under_the_lock(self):
        runs = []
        for task in TASKS.rglob("*"):
            if not task.is_file():
                continue
            for line in task.read_text(errors="ignore").splitlines():
                if "cargo dylint --" in line and not line.lstrip().startswith("#"):
                    runs.append((task.name, "dylint-target-lock.py" in line))
        self.assertEqual(
            sorted(runs), [("rust-dylint", True), ("rust-lint", True), ("rust-pr-check", True)]
        )


if __name__ == "__main__":
    unittest.main()
