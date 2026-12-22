"""Pin Lean's rendered statements, including every required hypothesis."""

import os
import unittest
from unittest.mock import patch

import repository_checks as checks
from test_repository_project import RepositoryCase


class LeanStarterTests(RepositoryCase):
    def setUp(self):
        super().setUp()
        self.spec = self.example().checks[0]
        self.files = {
            key: (self.root / key).read_bytes() for key in (self.spec["file"], self.spec["control"])
        }

    def test_rejects_a_substituted_statement_with_a_valid_name_and_axiom_report(self):
        name, positive = self.spec["theorems"]
        output = {
            1: f"theorem {name} : {self.spec['statements'][name]} :=\nrfl",
            2: f"'{name}' does not depend on any axioms",
            3: f"theorem {positive} : True :=\nTrue.intro",
            4: f"'{positive}' does not depend on any axioms",
        }
        with (
            patch.object(checks, "_lean_messages", return_value=(1, output, [])),
            self.assertRaisesRegex(ValueError, "hypotheses changed for pausedAllowsResume"),
        ):
            checks._lean(self.spec, self.files)

    @unittest.skipUnless(
        os.environ.get("VERIFY_REPOSITORY_LEAN") == "1", "requires the pinned Lean toolchain"
    )
    def test_real_weakened_statement_placeholder_and_unrelated_failure(self):
        spec, files = self.spec, self.files
        inventory, _, observed = checks._lean(spec, files)
        self.assertEqual(inventory, ["removalPreventsResume", "pausedAllowsResume"])
        self.assertEqual(observed["refuted"], "removalPreventsResume")
        source = files[spec["file"]]
        weakened = source.split(b"theorem pausedAllowsResume")[0] + (
            b"theorem pausedAllowsResume : canResume .paused = true := by decide\n"
        )
        with self.assertRaisesRegex(ValueError, "hypotheses changed for pausedAllowsResume"):
            checks._lean(spec, {**files, spec["file"]: weakened})
        for key, changed in [
            ("file", source.replace(b"by decide", b"by sorry")),
            ("control", files[spec["control"]] + b"\n#check UnknownIdentifier\n"),
        ]:
            with self.subTest(key=key), self.assertRaises(ValueError):
                checks.run(self.root_for(key, changed), [spec], self.home / "output")

    def root_for(self, key, changed):
        for name, data in self.files.items():
            (self.root / name).write_bytes(changed if name == self.spec[key] else data)
        return self.root
