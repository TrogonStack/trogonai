"""Exercise the freshness gate on copies of a real, successful proof run."""
import json
import shutil
import tempfile
import unittest
from pathlib import Path

from verify import OUTPUT, PROPERTIES, REPO, SOURCE, check, inputs, validate


class EvidenceTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.identity = inputs(check())
        validate(cls.identity)

    def setUp(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.directory = shutil.copytree(OUTPUT, Path(scratch.name) / "evidence")
        self.receipt = self.directory / "result.json"

    def test_different_revision(self):
        with self.assertRaisesRegex(SystemExit, "Stale scheduler proof inputs"):
            validate({**self.identity, "revision": "another revision"}, self.directory)

    def test_changed_source_or_specification(self):
        for path in (SOURCE, SOURCE.with_name("resume_schedule.rs"), PROPERTIES):
            with self.subTest(path=path):
                files = self.identity["files_sha256"].copy()
                key = str(path.relative_to(REPO))
                self.assertIn(key, files)
                files[key] = "changed"
                with self.assertRaisesRegex(SystemExit, "Stale scheduler proof inputs"):
                    validate({**self.identity, "files_sha256": files}, self.directory)

    def test_changed_translation(self):
        (self.directory / "Lifecycle.lean").write_text("")
        with self.assertRaisesRegex(SystemExit, "inconsistent"):
            validate(self.identity, self.directory)

    def test_missing_negative_control(self):
        saved = json.loads(self.receipt.read_text())
        del saved["rejected_variants"]["deletedRejectsResume"]
        self.receipt.write_text(json.dumps(saved))
        with self.assertRaisesRegex(SystemExit, "inconsistent"):
            validate(self.identity, self.directory)

    def test_unapproved_axiom(self):
        path = self.directory / "lean.jsonl"
        path.write_text(path.read_text().replace("propext", "sorryAx", 1))
        with self.assertRaisesRegex(SystemExit, "Unapproved axiom"):
            validate(self.identity, self.directory)

    def test_missing_log(self):
        (self.directory / "lean.jsonl").unlink()
        with self.assertRaisesRegex(SystemExit, "Missing or invalid"):
            validate(self.identity, self.directory)


if __name__ == "__main__":
    unittest.main()
