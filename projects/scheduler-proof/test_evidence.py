"""Exercise the freshness gate on copies of a real, successful proof run."""
import json
import shutil
import tempfile
import unittest
from pathlib import Path

from extract import DECIDE, EVOLVE, ENCODER, WORKSPACE
from llbc import Crate
from project import STATE, STATES
from verify import OUTPUT, PROPERTIES, REPO, check, inputs, validate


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

    def test_unreviewed_state_variant(self):
        domain = Crate(OUTPUT / "domain.llbc")
        path = STATE + "::StateValue"
        domain.declaration(path)["Enum"].append({"name": "STATE_VALUE_ARCHIVED"})
        with self.assertRaisesRegex(ValueError, "Review changed variants"):
            domain.require_variants(path, {*STATES.values(), "STATE_VALUE_UNSPECIFIED"})

    def test_unsupported_statement(self):
        domain = Crate(OUTPUT / "domain.llbc")
        function = domain.method("trogon_scheduler_domain::commands::state::evolve")
        function["body"]["Structured"]["body"]["statements"][0]["kind"] = "Unknown"
        with self.assertRaisesRegex(ValueError, "Unsupported statement"):
            domain.evaluate(function, object(), object())

    def test_different_revision(self):
        with self.assertRaisesRegex(SystemExit, "Stale scheduler proof inputs"):
            validate({**self.identity, "revision": "another revision"}, self.directory)

    def test_changed_source_or_specification(self):
        for path in (WORKSPACE / EVOLVE, WORKSPACE / DECIDE, WORKSPACE / ENCODER, PROPERTIES):
            with self.subTest(path=path):
                files = self.identity["files_sha256"].copy()
                key = str(path.relative_to(REPO))
                self.assertIn(key, files)
                files[key] = "changed"
                with self.assertRaisesRegex(SystemExit, "Stale scheduler proof inputs"):
                    validate({**self.identity, "files_sha256": files}, self.directory)

    def test_changed_translation(self):
        (self.directory / "Replay.lean").write_text("")
        with self.assertRaisesRegex(SystemExit, "inconsistent"):
            validate(self.identity, self.directory)

    def test_missing_negative_control(self):
        saved = json.loads(self.receipt.read_text())
        del saved["rejected_variants"]["acceptDeleted"]
        self.receipt.write_text(json.dumps(saved))
        with self.assertRaisesRegex(SystemExit, "inconsistent"):
            validate(self.identity, self.directory)

    def test_unapproved_axiom(self):
        path = self.directory / "lean.jsonl"
        path.write_text(path.read_text().replace("does not depend on any axioms", "depends on axioms: [sorryAx]", 1))
        with self.assertRaisesRegex(SystemExit, "Unapproved axiom"):
            validate(self.identity, self.directory)

    def test_missing_log(self):
        (self.directory / "lean.jsonl").unlink()
        with self.assertRaisesRegex(SystemExit, "Missing or invalid"):
            validate(self.identity, self.directory)


if __name__ == "__main__":
    unittest.main()
