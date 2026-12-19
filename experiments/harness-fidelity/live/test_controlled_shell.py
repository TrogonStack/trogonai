"""Exercise Pi's controlled shell without requiring an upstream installation."""

import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import candidate
from pi_shell import reference_shell


class ControlledShellTests(unittest.TestCase):
    def setUp(self):
        scratch = tempfile.TemporaryDirectory(
            dir="/private/tmp" if sys.platform == "darwin" else None
        )
        self.addCleanup(scratch.cleanup)
        self.root = Path(scratch.name).resolve()
        self.home = self.root / "home"
        self.private = self.root / "tmp"
        self.work = self.root / "workspace"
        for path in (self.private, self.home, self.work):
            path.mkdir()
        self.env = {"PATH": "/usr/bin:/bin", "HOME": str(self.home)}
        self.shell = self.private / "bin/bash"

    def command(self, case, *, controlled):
        record = {
            "case_id": case,
            "model": {"context_window": 200000, "supports_images": False},
        }
        with patch.object(candidate.sys, "platform", "darwin"):
            return candidate.native(
                "/usr/bin/env",
                self.home,
                self.private,
                self.work,
                "http://127.0.0.1:9999/v1",
                "test",
                record,
                self.env,
                "task",
                controlled=controlled,
            )

    def test_reference_sets_shell_path_for_the_real_bash_executable(self):
        (self.home / ".pi/agent").mkdir(parents=True)
        reference_shell(self.home, self.private, self.env)
        settings = json.loads((self.home / ".pi/agent/settings.json").read_text())
        self.assertEqual(settings, {"shellPath": str(self.shell)})
        self.assertEqual(self.shell.readlink(), Path("/bin/bash"))
        self.assertEqual(self.env["PATH"], f"{self.private}/bin:/usr/bin:/bin")
        with self.assertRaises(FileExistsError):
            reference_shell(self.home, self.private, self.env)

    def test_stock_and_freehand_do_not_depend_on_an_extra_shell(self):
        with patch.object(candidate, "bash_files", side_effect=AssertionError):
            for case, enabled in (
                ("pi.bash.nonlogin", False),
                ("fh.bash.login-shell", True),
            ):
                command = self.command(case, controlled=enabled)
                self.assertNotIn("BASH0", command[-3])
                self.assertFalse(self.shell.exists())
                self.assertEqual(self.env["PATH"], "/usr/bin:/bin")

    def test_candidate_grants_only_literal_dependencies(self):
        files = (Path("/synthetic/bash"), Path("/synthetic/lib"))
        with patch.object(candidate, "bash_files", return_value=files):
            command = self.command("pi.bash.nonlogin", controlled=True)
        self.assertEqual(self.shell.readlink(), files[0])
        self.assertEqual(self.env["PATH"], f"{self.private}/bin:/usr/bin:/bin")
        policy = command[-3]
        for i, path in enumerate(files):
            self.assertIn(f"BASH{i}={path}", command)
            self.assertIn(f'(literal (param "BASH{i}"))', policy)
            self.assertNotIn(f'(subpath (param "BASH{i}"))', policy)
        self.assertNotIn("/opt/homebrew", policy)

    @unittest.skipUnless(
        sys.platform == "darwin" and Path("/opt/homebrew/bin/bash").is_file(),
        "macOS Homebrew Bash required",
    )
    def test_real_sandbox_runs_bash_five_at_the_fixture_path(self):
        command = self.command("pi.bash.nonlogin", controlled=True)
        result = subprocess.run(
            [
                *command[:-1],
                "bash",
                "-c",
                'exec "$BASH" -c "$1"',
                "bash",
                'printf "%s %s" "$0" "${BASH_VERSINFO[0]}"',
            ],
            env=self.env,
            cwd=self.work,
            check=True,
            capture_output=True,
        )
        self.assertEqual(result.stdout, f"{self.shell} 5".encode())
