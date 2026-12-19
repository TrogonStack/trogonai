"""A focused check is disposable. Only an intact, complete report is a baseline."""

import json
from unittest.mock import patch

import repository_checks as checks
import repository_impact as history
from test_repository_project import RepositoryCase


class ImpactTests(RepositoryCase):
    def setUp(self):
        super().setUp()
        self.repo = self.example()
        self.start = self.repo.commit
        self.lean = self.enterContext(patch.object(checks, "_lean", side_effect=self.observe))
        self.report = history.check(self.repo, None)
        self.lean.reset_mock()

    @staticmethod
    def observe(spec, files):
        return (
            spec["theorems"],
            [spec["control"]],
            {"toolchain": checks.ev.TOOLCHAIN, "refuted": spec["theorems"][0]},
        )

    def test_unchanged_skips_work_but_does_not_publish_a_result(self):
        (self.root / "README").touch()
        self.commit()
        current = self.load()
        result = history.check(current, self.start)
        self.assertTrue(result["advisory"])
        self.assertEqual(result["stage"], "focused")
        self.assertEqual(result["unchanged"], ["removal"])
        self.assertEqual(result["checks"], [])
        self.lean.assert_not_called()
        self.assertFalse(current.session.exists())
        with self.assertRaisesRegex(ValueError, "full check"):
            history.impact(current, current.commit)
        fresh = history.check(current, None)
        self.lean.assert_called_once()
        self.assertEqual(self.report["checks"], fresh["checks"])
        self.assertNotEqual(self.report["tree"], fresh["tree"])

    def test_new_changed_and_retired_checks(self):
        config = json.loads(self.config.read_bytes())
        first = config["checks"][0]
        config["checks"].append(dict(first, id="second"))
        self.config.write_text(json.dumps(config))
        self.commit()
        result = history.check(self.load(), self.start)
        self.assertEqual(result["reasons"], {"second": ["new check"]})
        self.assertEqual([r["id"] for r in result["checks"]], ["second"])
        self.lean.assert_called_once()
        self.lean.reset_mock()
        config["checks"].pop(0)
        self.config.write_text(json.dumps(config))
        self.commit()
        self.assertEqual(history.impact(self.load(), self.start)["removed"], ["removal"])
        self.lean.assert_not_called()

    def test_run_only_after_inspecting_the_changed_control(self):
        path = self.root / self.repo.checks[0]["control"]
        path.write_text("-- changed\n")
        with self.assertRaisesRegex(ValueError, "Commit"):
            history.impact(self.repo, self.start)
        self.commit()
        repo = self.load()
        plan = history.impact(repo, self.start)
        self.assertEqual(plan["reasons"], {"removal": ["input changed: verification/BrokenRemoval.lean"]})
        self.lean.assert_not_called()
        focused = history.check(repo, self.start)
        self.assertEqual(focused["checks"], history.check(repo, None)["checks"])
        self.assertEqual(self.lean.call_count, 2)

    def test_reject_mismatched_history_and_tampering(self):
        for revision in ("HEAD", self.start[:12], "--all", "../" + self.start):
            with self.assertRaisesRegex(ValueError, "full commit"):
                history.impact(self.repo, revision)
        (self.root / "extra").touch()
        self.commit()
        later = self.load().commit
        self.git("checkout", "--quiet", self.start)
        with self.assertRaisesRegex(ValueError, "history"):
            history.impact(self.repo, later)
        directory = self.state / "checks" / self.start
        saved = directory / "report.json"
        raw = saved.read_bytes()
        saved.write_bytes(raw + b" ")
        with self.assertRaisesRegex(ValueError, "Invalid baseline"):
            history.impact(self.repo, self.start)
        saved.write_bytes(raw)
        (directory / "evidence" / self.report["checks"][0]["digest"]).write_bytes(b"{}")
        with self.assertRaisesRegex(ValueError, "Invalid baseline"):
            history.impact(self.repo, self.start)
        self.lean.assert_not_called()

    def test_project_change_and_failed_run_cannot_supply_a_baseline(self):
        config = json.loads(self.config.read_bytes())
        self.config.write_text(json.dumps(dict(config, project="other")))
        self.commit()
        repo = self.load()
        with self.assertRaisesRegex(ValueError, "different project"):
            history.impact(repo, self.start)
        self.lean.side_effect = ValueError("missing hypothesis")
        with self.assertRaisesRegex(ValueError, "missing hypothesis"):
            history.check(repo, None)
        self.assertFalse((self.state / "checks" / repo.commit / "report.json").exists())
