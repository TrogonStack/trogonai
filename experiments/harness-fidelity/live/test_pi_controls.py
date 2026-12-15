"""Controlled Pi launches must create and use their own private session."""

import json
import tempfile
import unittest
from pathlib import Path
from urllib.parse import unquote

from pi_controls import controlled_command, session_evidence


class PiControlsTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.home = Path(tmp.name).resolve() / "home"
        self.home.mkdir()
        self.cwd = self.home.parent / "workspace"
        self.cwd.mkdir()
        self.sid = f"{1:05x}-{2:06x}"
        self.log = self.home / ".trogonai-agent/sessions" / self.sid / "events.jsonl"
        self.env = {"HOME": str(self.home)}
        self.command = [
            "/usr/local/bin/node",
            "--import",
            "file:///opt/pi/packages/coding-agent/src/experimental/source-resolver.ts",
            "/opt/pi/packages/coding-agent/src/cli.ts",
            "-p",
            "prompt",
        ]

    def launch(self, **kwargs):
        options = {
            "home": self.home,
            "cwd": self.cwd,
            "session_id": self.sid,
            "recovery_name": f"pi-bash-{3:016x}.log",
            "env": self.env,
        }
        return controlled_command(self.command, **{**options, **kwargs})

    def evidence(self):
        return session_evidence(self.home, self.cwd, self.sid)

    def append_user(self):
        with self.log.open("a") as log:
            log.write(
                json.dumps(
                    {
                        "type": "message",
                        "message": {"role": "user", "content": "synthetic"},
                    }
                )
                + "\n"
            )

    def test_real_cli_receives_header_only_and_private_output_directory(self):
        command = self.launch()
        self.assertEqual(command[-4:], ["--session", str(self.log), "-p", "prompt"])
        self.assertEqual(command[3:-4], self.command[1:-2])
        self.assertEqual(command[1], "--import")
        self.assertIn("/utils/output-files.ts", unquote(command[2]))
        self.assertEqual(self.env["TMPDIR"], str(self.log.parent / ".bash-output"))
        self.assertFalse(list(Path(self.env["TMPDIR"]).iterdir()))
        self.assertEqual(self.log.stat().st_mode & 0o777, 0o600)
        self.assertEqual(json.loads(self.log.read_text())["cwd"], str(self.cwd))
        self.assertIsNone(self.evidence())
        with self.log.open("a") as log:
            log.write('{"type":"message","message":{"role":"system"}}\n')
        self.assertIsNone(self.evidence())
        self.append_user()
        self.assertEqual(self.evidence(), {"path": str(self.log), "id": self.sid})
        self.assertIsNone(session_evidence(self.home, self.home, self.sid))

    def test_only_the_pinned_print_command_gets_launch_controls(self):
        for command in (
            [],
            ["node", "-p", "prompt"],
            [*self.command[:-2], "--session-id", "second", "-p", "prompt"],
        ):
            with self.subTest(command=command), self.assertRaises(ValueError):
                self.command = command
                self.launch()
        self.assertFalse(list(self.home.iterdir()))

    def test_identity_components_cannot_supply_paths_or_executable_code(self):
        for overrides in (
            {"session_id": "../traversal"},
            {"session_id": self.sid + "\n"},
            {"recovery_name": "../output.log"},
            {"recovery_name": "pi-bash-' + run().log"},
        ):
            with self.subTest(overrides=overrides), self.assertRaises(ValueError):
                self.launch(**overrides)
        self.assertFalse(list(self.home.iterdir()))

    def test_reuse_and_linked_headers_are_refused(self):
        self.launch()
        self.append_user()
        before = self.log.read_bytes()
        with self.assertRaises(FileExistsError):
            self.launch()
        self.assertEqual(self.log.read_bytes(), before)
        other = self.home / "outside"
        other.hardlink_to(self.log)
        self.assertIsNone(self.evidence())
        self.log.unlink()
        self.log.symlink_to(other)
        self.assertIsNone(self.evidence())
        self.log.unlink()
        other.rename(self.log)
        self.log.parent.rename(other)
        self.log.parent.symlink_to(other)
        self.assertIsNone(self.evidence())

    def test_malformed_header_or_message_cannot_supply_evidence(self):
        self.launch()
        header = self.log.read_text()
        for invalid in ("[]", "bad", '{"type":"message","message":null}', "x" * 100000):
            self.log.write_text(header + invalid + "\n")
            self.assertIsNone(self.evidence())
        self.log.write_text("{}\n")
        self.append_user()
        self.assertIsNone(self.evidence())
