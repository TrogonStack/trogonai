"""A focused check is disposable. Only an intact, complete report is a baseline."""

import json
from unittest.mock import patch

import repository_checks as checks
import repository_impact as history
from repository_project import digest, encode
from repository_requirements import MANIFEST
from repository_starter import requirements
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
        self.assertNotIn("requirement_impact", result)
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

    def save_rules(self, manifest):
        (self.root / MANIFEST).write_bytes(encode(manifest))
        self.commit()
        return self.load()

    def test_requirement_addition_edit_and_removal_without_linked_checks(self):
        manifest = requirements(self.repo.checks[0])
        rule = manifest["requirements"].pop()
        rule.update(checks=[], obligations=[])
        manifest["requirements"] = [rule]
        first = self.save_rules(manifest)
        added = history.impact(first, self.start)["requirement_impact"]
        self.assertIsNone(added["base_manifest"])
        self.assertEqual(added["manifest"], digest(encode(manifest)))
        self.assertEqual(added["reasons"], {rule["id"]: ["new requirement"]})
        history.check(first, None)
        rule["then"] = "A confidential revision"
        rule["unknowns"] = []
        rule["assumptions"] = ["A confidential assumption"]
        second = self.save_rules(manifest)
        edited = history.impact(second, first.commit)["requirement_impact"]
        self.assertEqual(edited["base_manifest"], added["manifest"])
        self.assertEqual(edited["manifest"], digest(encode(manifest)))
        self.assertEqual(edited["reasons"], {rule["id"]: ["rule changed", "assumptions changed", "unknowns changed"]})
        self.assertNotIn("confidential", json.dumps(edited))
        (self.root / MANIFEST).unlink()
        self.commit()
        removed = history.impact(self.load(), first.commit)["requirement_impact"]
        self.assertIsNone(removed["manifest"])
        self.assertEqual(removed["removed"], [rule["id"]])
        self.assertEqual(removed["affected"], [])

    def test_linked_source_change_is_visible_without_selecting_an_unchanged_producer(self):
        manifest = requirements(self.repo.checks[0])
        source = self.root / "policy.rs"
        source.write_text("fn resume() {}")
        linked, other = manifest["requirements"]
        linked["implementation"] = [{"path": source.name, "symbol": "resume"}]
        before = self.save_rules(manifest)
        history.check(before, None)
        self.lean.reset_mock()
        source.write_text("fn resume() -> bool { false }")
        self.commit()
        current = self.load()
        focused = history.check(current, before.commit)
        self.assertEqual(focused["checks"], [])
        self.assertEqual(focused["unchanged"], ["removal"])
        self.lean.assert_not_called()
        trace = focused["requirement_impact"]
        self.assertEqual(trace["base_manifest"], trace["manifest"])
        self.assertEqual(trace["affected"], [linked["id"]])
        self.assertEqual(trace["unchanged"], [other["id"]])
        self.assertEqual(trace["reasons"], {linked["id"]: ["implementation changed"]})
        self.assertNotIn(source.name, json.dumps(trace))
        self.assertFalse(current.session.exists())

    def test_answer_and_binding_changes_are_scoped_to_linked_rules(self):
        manifest = requirements(self.repo.checks[0])
        first, second = manifest["requirements"]
        decision = {"id": "pause", "state": "open", "responsible": None, "question": "What is permitted?"}
        manifest["decisions"] = [decision]
        first["decisions"] = [decision["id"]]
        before = self.save_rules(manifest)
        history.check(before, None)
        decision.update(state="answered", answer="Sensitive answer", responsible="owner", rationale="Reviewed")
        first["obligations"] = second["obligations"]
        current = self.save_rules(manifest)
        result = history.impact(current, before.commit)["requirement_impact"]
        self.assertEqual(result["unchanged"], [second["id"]])
        self.assertEqual(result["reasons"], {first["id"]: ["decisions changed", "formal obligations changed"]})
        self.assertNotIn(decision["answer"], json.dumps(result))

    def test_propagated_prerequisite_change_reaches_only_linked_rules(self):
        config = json.loads(self.config.read_bytes())
        config["checks"].extend([dict(self.repo.checks[0], id=name) for name in ("premise", "implication")])
        config["dependencies"] = {"removal": {"required": ["premise"], "implication": "implication"}}
        self.config.write_bytes(encode(config))
        manifest = requirements(self.repo.checks[0])
        first, second = manifest["requirements"]
        second.update(checks=[], obligations=[])
        before = self.save_rules(manifest)
        history.check(before, None)
        config["checks"][1]["objective"] = "Revised premise"
        self.config.write_bytes(encode(config))
        self.commit()
        result = history.impact(self.load(), before.commit)["requirement_impact"]
        self.assertEqual(result["unchanged"], [second["id"]])
        self.assertEqual(result["reasons"], {first["id"]: ["check changed: removal"]})

    def test_invalid_manifest_at_either_revision_stops_the_comparison(self):
        broken = self.save_rules({"version": 1, "requirements": []})
        with self.assertRaisesRegex(ValueError, "Define 1 to 64"):
            history.impact(broken, self.start)
        history.check(broken, None)
        current = self.save_rules(requirements(self.repo.checks[0]))
        with self.assertRaisesRegex(ValueError, "Define 1 to 64"):
            history.impact(current, broken.commit)
