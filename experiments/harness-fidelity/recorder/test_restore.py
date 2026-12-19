"""Check the inputs to replay independently of any provider response."""

import json
import shutil
import tempfile
import unittest
from pathlib import Path

from runner import prepare_fixture, run_synthetic_case

FIXTURES = Path(__file__).resolve().parents[1] / "cases/fixtures"


def snapshot(tree):
    return {
        file.relative_to(tree): file.read_bytes()
        for file in tree.rglob("*")
        if file.is_file()
    }


class RestoreTests(unittest.TestCase):
    def test_each_case_starts_with_its_own_files_cwd_and_trust(self):
        with tempfile.TemporaryDirectory() as tmp:
            for record in sorted(FIXTURES.glob("*/run.json")):
                case = json.loads(record.read_text())
                with self.subTest(case=case["case_id"]):
                    root = Path(tmp).resolve() / case["case_id"]
                    fixture = prepare_fixture(root, script_path=record)
                    self.assertEqual(
                        snapshot(root / "tree"), snapshot(record.parent / "tree")
                    )
                    self.assertEqual(Path(fixture["home"]), root / "tree/home")
                    cwd = Path(case["cwd"]).relative_to("/synthetic")
                    self.assertEqual(Path(fixture["cwd"]), root / "tree" / cwd)
                    self.assertTrue(Path(fixture["cwd"]).is_dir())
                    self.assertEqual(fixture["trust"], case["trust"])

    def test_replay_uses_a_fresh_copy_after_a_mutation(self):
        script = FIXTURES / "pi.prompt.cwd/run.json"
        with tempfile.TemporaryDirectory() as tmp:
            first, second = Path(tmp) / "first", Path(tmp) / "second"
            run_synthetic_case(first, script)
            for name in ("home/.pi/agent/AGENTS.md", "workspace/pkg/CLAUDE.md"):
                (first / "tree" / name).write_text("changed")
            run_synthetic_case(second, script)
            self.assertEqual(
                snapshot(second / "tree"), snapshot(script.parent / "tree")
            )
            self.assertNotEqual(snapshot(first / "tree"), snapshot(second / "tree"))

    def test_invalid_inputs_fail_before_recording(self):
        for invalid in ("content", "link", "cwd", "root", "trust", "missing"):
            with self.subTest(invalid=invalid), tempfile.TemporaryDirectory() as tmp:
                source = shutil.copytree(FIXTURES / "pi.prompt.cwd", Path(tmp) / "case")
                script = source / "run.json"
                record = json.loads(script.read_text())
                if invalid == "content":
                    (source / "tree/workspace/AGENTS.md").write_text("changed")
                elif invalid == "link":
                    (source / "tree/home/link").symlink_to(source / "tree/workspace")
                elif invalid == "cwd":
                    record["cwd"] = "/synthetic/workspace/../home"
                elif invalid == "root":
                    record["initial_filesystem"]["root"] = ".."
                elif invalid == "trust":
                    record["trust"] = "unknown"
                else:
                    del record["initial_filesystem"]
                script.write_text(json.dumps(record))
                output = Path(tmp) / "output"
                with self.assertRaises(ValueError):
                    run_synthetic_case(output, script)
                self.assertFalse((output / "logs/trace.jsonl").exists())
