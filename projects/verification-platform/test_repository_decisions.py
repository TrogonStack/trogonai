"""Domain decisions retain accountability and unknowns without granting proof authority."""

from contextlib import redirect_stdout
from io import StringIO
import json
from unittest.mock import patch

import repository_checks as checks
import repository_cli as cli
import repository_impact
import repository_project as project
import repository_requirements as requirements
from test_repository_project import RepositoryCase


class DomainDecisionTests(RepositoryCase):
    def setUp(self):
        super().setUp()
        project.initialize(self.root, "sample", "checks", "lean")
        source = self.root / "src/lib.rs"
        source.parent.mkdir()
        source.write_text("pub fn can_resume(deleted: bool) -> bool { !deleted }\n")
        self.manifest = self.root / requirements.MANIFEST
        self.rule = {
            "id": "removed-schedule-stays-removed",
            "given": "The schedule has been removed",
            "when": "A client requests resume",
            "then": "The schedule remains removed",
            "checks": ["removal"],
            "implementation": [{"path": "src/lib.rs", "symbol": "can_resume"}],
            "assumptions": [],
            "unknowns": [],
            "decisions": ["cleanup"],
        }
        self.decision = {
            "id": "cleanup",
            "question": "Who may remove an old journal entry?",
            "state": "open",
            "responsible": None,
        }

    def write(self, decisions=None, rules=None):
        self.manifest.write_text(
            json.dumps(
                {
                    "version": 2,
                    "requirements": [self.rule] if rules is None else rules,
                    "decisions": [self.decision] if decisions is None else decisions,
                }
            )
        )
        self.commit()
        return self.load()

    def command(self, *flags):
        with patch("sys.argv", ["trogon", str(self.root), "verify", "requirements", *flags]):
            return cli.dispatch(cli.parse())

    def collect(self, repo):
        spec = repo.checks[0]
        with patch.object(
            checks,
            "_lean",
            return_value=(
                spec["theorems"],
                [spec["control"]],
                {"toolchain": checks.ev.TOOLCHAIN, "refuted": spec["theorems"][0]},
            ),
        ):
            return repository_impact.check(repo, None)

    def test_open_question_affects_only_linked_rule_and_unreferenced_questions_remain_visible(self):
        unaffected = {**self.rule, "id": "independent-rule", "decisions": []}
        unreferenced = {
            "id": "retention",
            "question": "What retention period is required?",
            "state": "open",
            "responsible": "Domain owner",
        }
        repo = self.write([self.decision, unreferenced], [self.rule, unaffected])
        self.collect(repo)
        with patch.object(checks, "run", side_effect=AssertionError("ran a producer")):
            report = self.command()
        self.assertEqual(report["schema"], 2)
        self.assertEqual(report["decision_authority"], "declared-only")
        self.assertEqual([row["id"] for row in report["decision_records"]], ["cleanup", "retention"])
        linked, other = report["requirements"]
        self.assertEqual(linked["gaps"], ["open-decisions"])
        self.assertEqual(other["gaps"], [])
        self.assertEqual(other["decisions"], [])
        self.assertEqual(linked["decisions"][0]["responsible"], None)
        self.assertEqual(linked["decisions"][0]["authority"], "declared-only")
        self.assertEqual({row["checks"][0]["status"] for row in report["requirements"]}, {"retained"})
        self.assertEqual({row["status"] for row in report["requirements"]}, {"unproved"})
        self.assertFalse(report["mathematical_verification"])
        self.assertEqual(report["source_correspondence"], "unproved")
        text = StringIO()
        with redirect_stdout(text):
            cli.show(report, False)
        for value in (
            self.decision["question"],
            unreferenced["question"],
            "Responsible unassigned",
            "Responsible Domain owner",
            "We don’t know:",
            "Linked decision cleanup open",
            report["decision_scope"],
            "declared-only",
        ):
            self.assertIn(value, text.getvalue())
        encoded = StringIO()
        with redirect_stdout(encoded):
            cli.show(report, True)
        self.assertEqual(json.loads(encoded.getvalue()), report)
        filtered = self.command("--only", "independent-rule")
        self.assertEqual([row["id"] for row in filtered["requirements"]], ["independent-rule"])
        self.assertEqual(filtered["decision_records"], report["decision_records"])

    def test_answering_changes_the_commit_and_removes_the_gap_without_proving_a_rule(self):
        before = self.write()
        evidence = self.collect(before)
        self.assertEqual(self.command()["requirements"][0]["checks"][0]["status"], "retained")
        self.decision.update(
            state="answered",
            responsible="Operations owner",
            answer="Only an explicitly authorized administrator may remove it",
            rationale="Recovery must retain its original request until reviewed cleanup",
        )
        after = self.write()
        self.assertNotEqual(before.commit, after.commit)
        report = self.command()
        row = report["requirements"][0]
        self.assertEqual(row["gaps"], [])
        self.assertEqual(row["checks"][0]["status"], "not-run")
        self.assertNotIn("digest", row["checks"][0])
        self.assertEqual(row["status"], "unproved")
        self.assertFalse(row["mathematical_verification"])
        self.assertEqual(row["source_correspondence"], "unproved")
        self.assertEqual(row["implementation"][0]["correspondence"], "unproved")
        self.assertEqual(report["guarantee"], "unproved")
        self.assertFalse(report["mathematical_verification"])
        self.assertEqual(row["decisions"][0]["authority"], "declared-only")
        self.assertNotIn(evidence["checks"][0]["digest"], json.dumps(report))
        text = StringIO()
        with redirect_stdout(text):
            cli.show(report, False)
        for key in ("question", "responsible", "answer", "rationale"):
            self.assertIn(self.decision[key], text.getvalue())
        self.assertIn("not authenticated approval, waivers or proof", text.getvalue())

    def test_shared_decision_is_one_record_and_each_consumer_keeps_its_open_gap(self):
        second = {**self.rule, "id": "second-rule"}
        self.write(rules=[self.rule, second])
        report = self.command()
        self.assertEqual(len(report["decision_records"]), 1)
        self.assertEqual([row["gaps"] for row in report["requirements"]], [["open-decisions"]] * 2)
        self.assertEqual(report["requirements"][0]["decisions"], report["requirements"][1]["decisions"])

    def test_malformed_unreferenced_decision_cannot_be_hidden_by_requirement_selection(self):
        answered = {
            **self.decision,
            "id": "other",
            "state": "answered",
            "responsible": "Domain owner",
            "answer": "Retain the record",
            "rationale": "A retained request is required for recovery",
        }
        for record in (
            None,
            {},
            {**answered, "state": "waived"},
            {**answered, "id": "bad id"},
            {**answered, "question": ""},
            {**answered, "question": "line\nbreak"},
            {**answered, "responsible": None},
            {**answered, "responsible": ""},
            {**answered, "responsible": "a" * 257},
            {**answered, "answer": ""},
            {**answered, "rationale": ""},
            {key: value for key, value in answered.items() if key != "rationale"},
            {key: value for key, value in answered.items() if key != "responsible"},
            {**answered, "approved": True},
            {**self.decision, "id": "other", "answer": "No"},
            {key: value for key, value in self.decision.items() if key != "responsible"},
            {**self.decision, "id": "other", "responsible": False},
            {**self.decision, "id": "other", "rationale": "Unanswered"},
        ):
            with self.subTest(record=record):
                self.write(decisions=[self.decision, record])
                with self.assertRaises(ValueError):
                    self.command("--only", self.rule["id"])

    def test_duplicate_and_unknown_decision_references_and_required_fields_reject(self):
        for refs in (["missing"], ["cleanup", "cleanup"], "cleanup", [None]):
            with self.subTest(refs=refs):
                self.write(rules=[{**self.rule, "decisions": refs}])
                with self.assertRaises(ValueError):
                    self.command()
        self.write(decisions=[self.decision, self.decision])
        with self.assertRaisesRegex(ValueError, "repeated decision"):
            self.command()
        for key in ("decisions", "unknowns"):
            self.write(rules=[{name: value for name, value in self.rule.items() if name != key}])
            with self.assertRaisesRegex(ValueError, "Invalid requirement fields"):
                self.command()
        unselected = {**self.rule, "id": "other-rule", "decisions": ["missing"]}
        self.write(rules=[self.rule, unselected])
        with self.assertRaisesRegex(ValueError, "declared decision"):
            self.command("--only", self.rule["id"])

    def test_decision_json_keys_versions_and_limits_are_strict(self):
        self.write()
        raw = self.manifest.read_text().replace(
            '"state": "open"', '"state": "answered", "state": "open"'
        )
        self.manifest.write_text(raw)
        self.commit()
        with self.assertRaisesRegex(ValueError, "Duplicate"):
            self.command()
        for manifest in (
            {"version": 3, "requirements": [self.rule], "decisions": [self.decision]},
            {"version": 2, "requirements": [self.rule]},
            {"version": 1, "requirements": [self.rule], "decisions": [self.decision]},
            {"version": 2, "requirements": [self.rule], "decisions": [self.decision], "approved": True},
            {"version": 2, "requirements": [self.rule], "decisions": {}},
        ):
            with self.subTest(manifest=manifest):
                self.manifest.write_text(json.dumps(manifest))
                self.commit()
                with self.assertRaises(ValueError):
                    self.command()
        self.write(decisions=[{**self.decision, "id": f"d-{i}"} for i in range(65)])
        with self.assertRaisesRegex(ValueError, "at most 64"):
            self.command()
        records = [{**self.decision, "id": f"d-{i}"} for i in range(64)]
        self.write(decisions=records, rules=[{**self.rule, "decisions": [row["id"] for row in records]}])
        self.assertEqual(len(self.command()["requirements"][0]["decisions"]), 64)
        self.write(decisions=[{**self.decision, "question": "a" * 4097}])
        with self.assertRaisesRegex(ValueError, "decision question"):
            self.command()

    def test_v1_keeps_its_original_report_and_legacy_unknown_strings(self):
        legacy = {key: value for key, value in self.rule.items() if key != "decisions"}
        legacy["unknowns"] = ["Who may clean up this record?"]
        self.manifest.write_text(json.dumps({"version": 1, "requirements": [legacy]}))
        self.commit()
        report = self.command()
        self.assertEqual(report["schema"], 1)
        for key in ("decision_records", "decision_authority", "decision_scope"):
            self.assertNotIn(key, report)
        self.assertNotIn("decisions", report["requirements"][0])
        self.assertEqual(report["requirements"][0]["unknowns"], legacy["unknowns"])
        self.assertEqual(report["requirements"][0]["gaps"], [])
