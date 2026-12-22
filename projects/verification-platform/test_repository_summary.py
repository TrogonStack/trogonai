"""Exercise the generated Actions step against a separate consuming Git repository."""

import json
import os
import subprocess
import textwrap
import unittest

import repository_explain
import repository_gap_plan
import repository_project as project
from repository_starter import requirements
from test_repository_project import RepositoryCase


class Summary(RepositoryCase):
    def test_omits_project_text_and_control_paths(self):
        check = {
            "id": "removal",
            "method": "lean",
            "objective": "![private](https://example.invalid/image)",
            "inventory": ["secret_name", "other"],
            "controls": ["sensitive/path.lean"],
            "digest": "a" * 64,
        }
        report = {"commit": "b" * 40, "stage": "checked", "checks": [check]}
        output = repository_explain.markdown(report)
        self.assertIn("| `removal` | lean | 2 | 1 |", output)
        self.assertIn(check["digest"], output)
        self.assertIn(report["commit"], output)
        for text in (check["objective"], *check["controls"], *check["inventory"]):
            self.assertNotIn(text, output)
        for change in ({"stage": "focused"}, {"checks": []}):
            with self.assertRaises(ValueError):
                repository_explain.markdown({**report, **change})

    def test_work_summary_only_counts_proposals_from_a_full_check(self):
        private = "[sensitive](https://example.invalid)"
        report = {
            "stage": "requirement-plan",
            "source": "check",
            "manifest": {"sha256": "f" * 64},
            "requirements": [private],
            "human_questions": [{"question": private, "responsible": private}],
            "engineering_work": [{"kind": "link-implementation", "implementation": private}],
        }
        summary = repository_gap_plan.summary(report)
        self.assertEqual(
            summary,
            {"manifest": "f" * 64, "requirements": 1, "questions": 1, "proposals": 1},
        )
        for change in ({"source": None}, {"source": "submit"}, {"stage": "requirements"}):
            with self.assertRaises(ValueError):
                repository_gap_plan.summary({**report, **change})

    @unittest.skipUnless(
        os.environ.get("VERIFY_REPOSITORY_LEAN") == "1", "requires pinned Lean"
    )
    def test_actions_step_passes_and_fails_on_its_current_commit(self):
        project.initialize(self.root, "sample", "checks", "lean")
        self.commit()
        self.state.rmdir()
        command = [project.HERE / "bin/trogon", "verify", "--repo", self.root, "github"]

        def github(*flags):
            return subprocess.run(
                [*command, *flags], cwd=self.home, capture_output=True, text=True, timeout=30, check=False
            )

        self.assertNotEqual(github("--check").returncode, 0)
        self.assertFalse((self.root / ".github").exists())
        created = github("--json")
        self.assertEqual(created.returncode, 0, created.stderr)
        details = json.loads(created.stdout)
        self.assertEqual(details["files"], [".github/workflows/trogon-verify.yml"])
        self.assertEqual(details["commit"], self.load().commit)
        self.commit()
        checked = github("--check")
        self.assertEqual(checked.returncode, 0, checked.stderr)
        self.assertIn(details["revision"], checked.stdout)
        self.assertFalse(self.state.exists())
        self.assertFalse(self.git("status", "--porcelain"))
        workflow = (self.root / ".github/workflows/trogon-verify.yml").read_text()
        step = textwrap.dedent(workflow.rsplit("        run: |\n", 1)[1])
        self.assertIn("check --markdown", step)
        (self.home / "tools").symlink_to(project.TOOL, target_is_directory=True)
        (self.home / "project").symlink_to(self.root, target_is_directory=True)

        def run_step(name):
            summary = self.home / name
            result = subprocess.run(
                ["bash", "-eu", "-c", step],
                cwd=self.home,
                env=dict(
                    os.environ,
                    GITHUB_STEP_SUMMARY=str(summary),
                    CI="true",
                    GITHUB_ACTIONS="true",
                    MISE_AUTO_INSTALL="false",
                ),
                capture_output=True,
                text=True,
                check=False,
                timeout=90,
            )
            return result, summary.read_text()

        result, text = run_step("first")
        self.assertEqual(result.returncode, 0, result.stderr)
        report = json.loads(
            (self.state / "checks" / self.load().commit / "report.json").read_bytes()
        )
        self.assertIn(report["commit"], text)
        self.assertIn(report["checks"][0]["digest"], text)
        self.assertFalse(self.load().session.exists())
        self.assertNotIn("Requirement work", text)

        rules = requirements(self.load().checks[0])
        rules["requirements"][0]["given"] = "[private](https://example.invalid)"
        path = self.config.with_name("requirements.json")
        path.write_bytes(project.encode(rules))
        self.commit()
        result, text = run_step("requirements")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn(self.load().commit, text)
        self.assertIn(project.digest(path.read_bytes()), text)
        self.assertIn("| 2 | 1 | 4 |", text)
        self.assertIn("unproved", text)
        for private in ("example.invalid", "deletion-forbids-resume", "Which production", "Removal.lean"):
            self.assertNotIn(private, text)

        rules["requirements"][0]["obligations"][0]["statement"] = "True"
        path.write_bytes(project.encode(rules))
        self.commit()
        result, text = run_step("drift")
        self.assertEqual(result.returncode, 1)
        self.assertIn("Verification failed", text)
        self.assertNotIn("Requirement work", text)
        self.assertNotIn("passed", text)

        path.unlink()
        source = self.root / "verification/Removal.lean"
        source.write_text(
            source.read_text().replace(".deleted => false", ".deleted => true")
        )
        self.commit()
        result, text = run_step("second")
        self.assertEqual(result.returncode, 1)
        self.assertIn("Verification failed", text)
        self.assertNotIn(report["checks"][0]["digest"], text)
        self.assertNotIn("passed", text)
