"""Exercise a real stdio client handshake and the operator-selected session boundary."""

import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

from .interview import main
from .model import HERE, load_profile


def proposal():
    return {
        "namespace": "library",
        "stream": "book",
        "title": "Book loans",
        "description": "Lend a book.",
        "assumptions": ["One active loan per copy"],
        "states": ["Free", "Loaned"],
        "commands": ["Borrow"],
        "transitions": [["Free", "Borrow", "Borrowed", "Loaned"]],
        "questions": [["limit", "domain", ["Borrow"], "Who may borrow the book?"]],
    }


class MCP(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name)
        self.session = self.root / "session"

    def call(self, *commands):
        lines = [
            {"id": 1, "method": "initialize", "params": {"protocolVersion": "2025-11-25"}},
            {"method": "notifications/initialized"},
            {"id": 2, "method": "tools/list"},
        ]
        for index, (name, args) in enumerate(commands, 3):
            lines.append({"id": index, "method": "tools/call", "params": {"name": name, "arguments": args}})
        source = "".join(json.dumps(dict(v, jsonrpc="2.0")) + "\n" for v in lines)
        native = Path(os.environ.get("VERIFY_NATIVE_ATLAS_INSPECTOR", "absent")).resolve()
        run = subprocess.run(
            [sys.executable, "-B", "-m", "authoring.mcp", "--session", self.session, "--inspector", native],
            input=source,
            cwd=HERE.parent,
            capture_output=True,
            text=True,
            check=True,
            timeout=45,
        )
        self.assertEqual(run.stderr, "")
        output = [json.loads(line) for line in run.stdout.splitlines()]
        self.assertEqual([msg["id"] for msg in output], list(range(1, len(lines))))
        self.assertEqual(output[0]["result"]["protocolVersion"], "2025-11-25")
        self.assertEqual(
            {v["name"] for v in output[1]["result"]["tools"]},
            {"propose", "checkout_example", "questions", "inspect", "flag", "export"},
        )
        return [
            None if item["result"]["isError"] else json.loads(item["result"]["content"][0]["text"])
            for item in output[2:]
        ]

    def test_new_model_and_flag_persist_without_checkout_assumptions(self):
        draft, inspected = self.call(("propose", {"profile": proposal()}), ("inspect", {}))
        self.assertEqual(draft["issues"][0]["question"], "Who may borrow the book?")
        self.assertEqual(inspected["model"]["events"], ["Borrowed"])
        (result,) = self.call(
            ("flag", {"scenario": "free-borrow", "question": "Reserve first?", "role": "administrator"})
        )
        self.assertEqual(result["issues"][-1]["role"], "administrator")
        self.assertEqual(self.call(("questions", {})), [result])

    def test_no_approval_overwrite_or_path_arguments(self):
        self.assertEqual(
            self.call(
                ("propose", {"profile": "describe something"}),
                ("approve", {}),
                ("answer", {}),
                ("export", {"path": "../private"}),
            ),
            [None] * 4,
        )
        self.assertEqual(list(self.session.iterdir()), [])
        (self.session / "interview.db").symlink_to(self.root / "another")
        self.assertEqual(self.call(("propose", {"profile": load_profile()})), [None])
        self.assertFalse((self.root / "another").exists())

    def test_unsupported_description_requires_a_profile(self):
        with self.assertRaisesRegex(ValueError, "Unknown request"):
            main(["--journal", str(self.root / "interview.db"), "start", "How does library lending work?"])

    @unittest.skipUnless(os.getenv("VERIFY_NATIVE_ATLAS_INSPECTOR"), "requires pinned Atlas binary")
    def test_native_export_from_another_domain(self):
        _, exported = self.call(("propose", {"profile": proposal()}), ("export", {}))
        output = self.session / exported["directory"]
        self.assertTrue((output / "index.html").is_file())
        data = (output / "native.json").read_text()
        self.assertNotIn("checkout", data.lower())
        self.assertNotIn("payment", data.lower())
        self.assertIn("Borrowed", data)
        self.assertEqual(json.loads(data)["approval"], "none")
