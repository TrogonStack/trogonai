"""Exercise the optional build without compiling or accessing upstream text."""

import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import build_worded as builder


class BuildTests(unittest.TestCase):
    def test_wrapper_selects_descriptions_only(self):
        for style, names in builder.FACTORIES.items():
            with self.subTest(style=style):
                path = (
                    builder.WORKSPACE
                    / f"crates/harness/trogonai-harness-{style}/src/main.rs"
                )
                main = path.read_text()
                module = Path(f"/private/{style}.rs")
                source = builder.example(main, style, module)
                self.assertEqual(
                    source.split("fn main()")[1], main.split("fn main()")[1]
                )
                self.assertIn("launch_with_tools(deps,", source)
                self.assertIn("tools_with_wording(shape,", source)
                for name in names:
                    self.assertIn(f"wording::{name}()", source)
                with self.assertRaises(ValueError):
                    builder.example("unknown entry point", style, module)

    def test_failed_build_removes_only_its_own_links(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            output = root / "private"
            output.mkdir()
            crates = root / "crates/harness"
            for style in builder.FACTORIES:
                src = crates / f"trogonai-harness-{style}/src"
                src.mkdir(parents=True)
                (src / "main.rs").write_text(
                    f"use trogonai_harness_{style}::{{STYLE_NAME, launch, open, reopen}};"
                )
            existing = crates / "trogonai-harness-pi/examples"
            existing.mkdir()
            other = existing / "mine.rs"
            other.write_text("mine")
            with (
                patch.object(builder, "WORKSPACE", root),
                patch.object(builder, "generate"),
                patch.object(
                    builder.subprocess,
                    "run",
                    side_effect=subprocess.CalledProcessError(1, "cargo"),
                ),
                self.assertRaises(subprocess.CalledProcessError),
            ):
                builder.build(root, root, "demo", output)
            self.assertFalse((crates / "trogonai-harness-freehand/examples").exists())
            self.assertEqual(list(existing.iterdir()), [other])
            self.assertEqual(other.read_text(), "mine")
