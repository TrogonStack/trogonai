"""The shell's session values must have independent backing on disk."""

import json
import os
import tempfile
import unittest
from contextlib import nullcontext
from pathlib import Path
from unittest.mock import patch

from observe import run, shell_session


class SessionEvidenceTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.home = Path(temp.name) / "home"
        self.cwd = Path("/synthetic/workspace")

    def write(self, path, header):
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(json.dumps(header) + "\nnot another header\n")
        return path

    def native(self, name="fixture_1234", **changes):
        path = self.home / ".trogonai-agent/sessions" / name / "events.jsonl"
        first = {
            "event": {"component_publication": {}},
            "canonical_checkpoint": {"kind": "descriptor"},
        }
        self.write(path, first)
        metadata = {"id": name, "workspace_root": str(self.cwd), **changes}
        (path.parent / "session.json").write_text(json.dumps(metadata))
        return path

    def test_native_requires_the_opening_event_and_uses_the_style_path(self):
        path = self.native()
        self.assertEqual(self.read("fh"), {"path": str(path.parent)})
        self.assertEqual(self.read("pi"), {"path": str(path), "id": path.parent.name})
        for text in (
            "invalid",
            "null",
            "[]",
            '{"kind":"tool"}',
            '{"event":{"component_publication":{}},"canonical_checkpoint":[]}',
        ):
            with self.subTest(text=text):
                path.write_text(text + "\n" + path.read_text())
                self.assertIsNone(self.read("fh"))

    def test_native_requires_the_metadata_beside_the_log(self):
        path = self.native()
        metadata = path.parent / "session.json"
        metadata.unlink()
        self.assertIsNone(self.read("pi"))
        metadata.symlink_to(path)
        self.assertIsNone(self.read("pi"))
        metadata.unlink()
        self.native()
        path.unlink()
        self.assertIsNone(self.read("pi"))

    def read(self, style, reference=False):
        return shell_session(self.home, self.cwd, style, reference=reference)

    def test_freehand_uses_multiline_metadata_in_the_session_directory(self):
        name = f"{0:08d}-{0:06d}-{0:06x}"
        directory = self.home / "sessions" / name
        directory.mkdir(parents=True)
        path = directory / "session.json"
        header = {"id": name, "cwd": str(self.cwd)}
        path.write_text(json.dumps(header, indent=1))
        self.assertEqual(self.read("fh", True), {"path": str(directory)})
        for changes in ({"id": "other"}, {"cwd": "/other"}):
            path.write_text(json.dumps({**header, **changes}))
            self.assertIsNone(self.read("fh", True))

    def test_pi_requires_log_name_timestamp_identifier_and_workspace(self):
        sid = "-".join(["0" * 8, "0000", "7000", "8000", "0" * 12])
        header = {
            "type": "session",
            "cwd": str(self.cwd),
            "id": sid,
            "timestamp": "2001-01-01T00:00:00.000Z",
        }
        directory = self.home / ".pi/agent/sessions/--synthetic-workspace--"
        path = self.write(directory / f"2001-01-01T00-00-00-000Z_{sid}.jsonl", header)
        self.assertEqual(self.read("pi", True), {"path": str(path), "id": sid})
        for changes in (
            {"id": "other"},
            {"cwd": "/other"},
            {"timestamp": "later"},
            {"type": "message"},
        ):
            self.write(path, {**header, **changes})
            self.assertIsNone(self.read("pi", True))

    def test_missing_ambiguous_mismatched_and_oversized_headers_fail_closed(self):
        self.assertIsNone(self.read("pi"))
        self.native(id="other")
        self.assertIsNone(self.read("pi"))
        self.native(workspace_root="/other")
        self.assertIsNone(self.read("pi"))
        self.native(extra="x" * 100000)
        self.assertIsNone(self.read("pi"))
        self.native()
        self.native(name="fixture_5678")
        self.assertIsNone(self.read("pi"))

    def test_links_never_supply_evidence(self):
        path = self.native()
        extra = self.home.parent / "extra"
        os.link(path, extra)
        self.assertIsNone(self.read("pi"))
        extra.unlink()
        for original in (path, path.parent, path.parent.parent, self.home):
            with self.subTest(component=original.name):
                original.rename(extra)
                original.symlink_to(extra)
                self.assertIsNone(self.read("pi"))
                original.unlink()
                extra.rename(original)

    def test_observation_never_uses_stdout_as_session_evidence(self):
        for case in ("fh.bash.login-shell", "pi.bash.session-env"):
            with (
                self.subTest(case=case),
                tempfile.TemporaryDirectory() as tmp,
                patch(
                    "observe.tempfile.TemporaryDirectory", return_value=nullcontext(tmp)
                ),
                patch("candidate.confined", return_value=["fixture"]),
                patch(
                    "observe.execute",
                    return_value=(0, b"PI_SESSION_ID=fixture_1234", b"", False),
                ),
            ):
                row = run(case, "fixture")
                self.assertIsNone(row["shell_session"])
                self.assertEqual(row["exchange_elapsed_ns"], [])
