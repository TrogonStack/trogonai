"""Exercise the private generator with synthetic literals only."""

import hashlib
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import local_wording as wording


class WordingTests(unittest.TestCase):
    def test_python_reads_only_strings_and_the_named_account(self):
        source = """
raise AssertionError("do not import this module")
spec = {"description": (f"Hello {user}. " "Next.")}
"""
        self.assertEqual(
            wording.python_description(source, 3, "demo"), "Hello demo. Next."
        )
        for expression in ["user.upper()", "user!r", "user:3", "other"]:
            src = '{"description": f"{' + expression + '}"}'
            with self.subTest(expression=expression), self.assertRaises(ValueError):
                wording.python_description(src, 1, "demo")

    def test_typescript_accepts_only_the_three_pinned_substitutions(self):
        source = (
            'field: Type.String({ description: "one" }),\n'
            'description:\n  "two",\n'
            "description: `${config.shellName} ${DEFAULT_MAX_LINES} ${DEFAULT_MAX_BYTES / 1024}`,"
        )
        self.assertEqual(wording.ts_description(source, 1), "one")
        self.assertEqual(wording.ts_description(source, 2), "two")
        self.assertEqual(wording.ts_description(source, 4), "bash 2000 50")
        for invalid in ["description: `${run()}`,", "description: run(),", "field: 12"]:
            with self.subTest(invalid=invalid), self.assertRaises(ValueError):
                wording.ts_description(invalid, 1)

    def test_rust_strings_do_not_break_out_or_normalize_unicode(self):
        self.assertEqual(
            wording.rust_string('a"\\\n\r\t\x00é'),
            r'"a\"\\\n\r\t\u{0}é"',
        )

    def test_integrity_error_precedes_output(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            target = root / wording.AGENT
            target.parent.mkdir(parents=True)
            target.write_text("modified")
            with self.assertRaisesRegex(ValueError, "digest"):
                wording.generate(root, root, "demo", root / "private")
            self.assertFalse((root / "private").exists())

    def test_refuses_to_follow_an_output_link(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            private = root / "private"
            private.mkdir()
            link = root / "linked"
            link.symlink_to(private)
            with self.assertRaisesRegex(ValueError, "empty"):
                wording.generate(root, root, "demo", link)
            self.assertFalse(any(private.iterdir()))

    def test_all_tools_extract_private_literals_and_refuse_overwrite(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            output = root / "private"
            output.mkdir()
            hashes = {}
            for name in wording.DIGESTS:
                target = root / name
                target.parent.mkdir(parents=True, exist_ok=True)
                if name == wording.AGENT:
                    text = "".join(
                        f'v = {{"description": f"item{line} {{user}}"}}\n'
                        for line in range(1, 314)
                    )
                else:
                    text = "".join(
                        f'description: "item{line}",\n' for line in range(1, 300)
                    )
                target.write_bytes(text.encode())
                hashes[name] = hashlib.sha256(text.encode()).hexdigest()
            with patch.object(wording, "DIGESTS", hashes):
                wording.generate(root, root, "demo", output)
                self.assertEqual(
                    {f.name for f in output.iterdir()}, {"freehand.rs", "pi.rs"}
                )
                for file in output.iterdir():
                    self.assertEqual(file.stat().st_mode & 0o077, 0)
                fh = (output / "freehand.rs").read_text()
                pi = (output / "pi.rs").read_text()
                self.assertIn('description: Some("item303 demo")', fh)
                self.assertIn('("/properties/description", "item279 demo")', fh)
                self.assertIn('("/properties/timeout_s", "item312 demo")', fh)
                self.assertNotIn("/properties/command", fh)
                self.assertEqual(pi.count("pub(super) fn "), 4)
                self.assertEqual(pi.count('("/properties/'), 11)
                self.assertIn(
                    '("/properties/edits/items/properties/oldText", "item21")', pi
                )
                self.assertIn(
                    '("/properties/edits/items/properties/newText", "item24")', pi
                )
                self.assertIn('("/properties/timeout", "item42")', pi)
                self.assertIn('description: Some("item295")', pi)
                self.assertNotIn('item57"', pi)
                with self.assertRaisesRegex(ValueError, "empty"):
                    wording.generate(root, root, "other", output)
                self.assertEqual((output / "freehand.rs").read_text(), fh)
                (root / wording.TOOLS / "truncate.ts").write_text("modified")
                with self.assertRaisesRegex(ValueError, "digest"):
                    wording.generate(root, root, "demo", root / "next")
                self.assertFalse((root / "next").exists())
