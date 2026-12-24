"""Pin Lean's rendered statements, including every required hypothesis."""

import json
import os
import subprocess
import unittest
from unittest.mock import patch

import repository_checks as checks
import repository_project as project
from repository_starter import requirements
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

    @unittest.skipUnless(
        os.environ.get("VERIFY_REPOSITORY_LEAN") == "1", "requires the pinned Lean toolchain"
    )
    def test_changed_implementation_needs_review_even_when_the_lean_model_is_unchanged(self):
        def run(*args):
            return subprocess.run(
                [project.HERE / "bin/trogon", "verify", *args],
                cwd=self.root, capture_output=True, text=True, check=True, timeout=90,
            ).stdout

        source = self.root / "schedule.rs"
        source.write_text("fn can_resume(deleted: bool) -> bool { !deleted }\n")
        rules = requirements(self.spec)
        rules["requirements"][0]["implementation"] = [{"path": source.name, "symbol": "can_resume"}]
        self.config.with_name("requirements.json").write_bytes(project.encode(rules))
        self.commit()
        base = self.load().commit
        run("check")
        source.write_text("fn can_resume(_deleted: bool) -> bool { true }\n")
        self.commit()
        impact = json.loads(run("impact", "--since", base, "--json"))
        self.assertEqual(impact["unchanged"], ["removal"])
        self.assertEqual(impact["requirement_impact"]["affected"], ["deletion-forbids-resume"])
        self.assertEqual(impact["requirement_impact"]["unchanged"], ["paused-permits-resume"])
        self.assertIn("Requirement needs review deletion-forbids-resume", run("impact", "--since", base))
        focused = json.loads(run("check", "--affected-since", base, "--json"))
        self.assertEqual(focused["checks"], [])
        self.assertEqual(focused["requirement_impact"], impact["requirement_impact"])
        self.assertFalse(self.load().session.exists())

    def root_for(self, key, changed):
        for name, data in self.files.items():
            (self.root / name).write_bytes(changed if name == self.spec[key] else data)
        return self.root
