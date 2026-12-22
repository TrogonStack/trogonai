"""Proposed work preserves evidence gaps without assigning or executing work."""

import json
from contextlib import redirect_stdout
from copy import deepcopy
from io import StringIO
from unittest.mock import ANY, patch

import repository_checks as checks
import repository_cli as cli
import repository_gap_plan as plans
import repository_impact
import repository_project as project
import repository_requirements as requirements
from test_repository_project import RepositoryCase


class GapPlanTests(RepositoryCase):
    def prepare(self, configured=True):
        project.initialize(self.root, "sample", "checks", "lean" if configured else [])
        source = self.root / "src/lib.rs"
        source.parent.mkdir()
        source.write_text("pub fn can_resume(deleted: bool) -> bool { !deleted }\n")
        self.manifest = self.root / requirements.MANIFEST
        self.rule = {
            "id": "removed-stays-removed",
            "given": "The schedule has been removed",
            "when": "An old client requests resume",
            "then": "The schedule remains removed",
            "checks": ["removal"] if configured else [],
            "implementation": [{"path": "src/lib.rs", "symbol": "can_resume"}] if configured else [],
            "assumptions": ["The supplied history contains every committed event"],
            "unknowns": ["What should happen to an occurrence already dispatched?"],
        }
        self.write([self.rule])
        return project.Project.load(self.root, self.state, allow_empty_checks=True)

    def write(self, rows):
        self.manifest.write_text(json.dumps({"version": 1, "requirements": rows}))
        self.commit()

    def command(self, *flags):
        with patch("sys.argv", ["trogon", str(self.root), "verify", "plan", *flags]):
            return cli.dispatch(cli.parse())

    def collect(self, repo, *, submission=False):
        def lean(spec, _inputs):
            return (
                spec["theorems"], [spec["control"]],
                {"toolchain": checks.ev.TOOLCHAIN, "refuted": spec["theorems"][0]},
            )

        with patch.object(checks, "_lean", side_effect=lean):
            if submission:
                return repo.collect(project.private(project.private(repo.session) / "submission"))
            return repository_impact.check(repo, None)

    def graph(self):
        self.prepare()
        config = json.loads(self.config.read_bytes())
        template = config["checks"][0]
        ids = ["consumer", "shared", "alternative-a", "alternative-b", "implication", "leaf", "background"]
        config["checks"] = [{**template, "id": name} for name in ids]
        config["dependencies"] = {
            "consumer": {
                "required": ["shared"],
                "alternatives": ["alternative-a", "alternative-b"],
                "implication": "implication",
                "background": ["background"],
            },
            "shared": {"required": ["leaf"]},
        }
        self.config.write_text(json.dumps(config))
        self.rule["checks"] = ["consumer"]
        other = {**deepcopy(self.rule), "id": "late-client"}
        self.write([self.rule, other])
        return self.load()

    def test_discovery_plan_keeps_questions_and_work_without_creating_state(self):
        repo = self.prepare(configured=False)
        self.state.rmdir()
        with (
            patch.object(cli, "private", side_effect=AssertionError("created state")),
            patch.object(cli, "lock", side_effect=AssertionError("locked")),
            patch.object(cli.service, "start_service", side_effect=AssertionError("started service")),
            patch.object(checks, "run", side_effect=AssertionError("executed checks")),
        ):
            report = self.command("--json")
        self.assertFalse(self.state.exists())
        self.assertEqual(report["schema"], 1)
        self.assertEqual(report["stage"], "requirement-plan")
        self.assertIsNone(report["source"])
        self.assertEqual(report["commit"], repo.commit)
        self.assertEqual(report["tree"], repo.tree)
        self.assertEqual(report["config"], repo.config)
        self.assertEqual(report["manifest"]["sha256"], project.digest(self.manifest.read_bytes()))
        self.assertTrue(report["advisory"])
        self.assertEqual(report["guarantee"], "unproved")
        self.assertEqual(report["source_correspondence"], "unproved")
        self.assertFalse(report["mathematical_verification"])
        self.assertEqual(
            {item["kind"] for item in report["engineering_work"]},
            {"define-check", "link-implementation", "establish-assumption", "prove-correspondence"},
        )
        self.assertEqual({item["status"] for item in report["engineering_work"]}, {"proposed"})
        (question,) = report["human_questions"]
        self.assertEqual(question["question"], self.rule["unknowns"][0])
        self.assertIsNone(question["responsible"])
        self.assertEqual(question["requirements"], [self.rule["id"]])
        for item in report["engineering_work"]:
            self.assertEqual(item["requirements"], [self.rule["id"]])

    def test_shared_work_uses_dependency_closure_without_background_citations(self):
        self.graph()
        report = self.command()
        runs = {item["check"]: item for item in report["engineering_work"] if item["kind"] == "run-check"}
        self.assertEqual(
            set(runs),
            {"consumer", "shared", "alternative-a", "alternative-b", "implication", "leaf"},
        )
        for name, item in runs.items():
            self.assertEqual(item["argv"], ["trogon", "verify", "check", "--only", name])
            self.assertEqual(item["requirements"], ["late-client", self.rule["id"]])
            self.assertEqual(item["method"], "lean")
            self.assertIn("Correspondence to executable code is separate", item["scope"])
        questions = report["human_questions"]
        self.assertEqual(len(questions), 1)
        self.assertEqual(questions[0]["requirements"], ["late-client", self.rule["id"]])
        assumptions = [item for item in report["engineering_work"] if item["kind"] == "establish-assumption"]
        self.assertEqual(len(assumptions), 1)
        self.assertEqual(assumptions[0]["assumption"], self.rule["assumptions"][0])
        self.assertEqual(assumptions[0]["requirements"], ["late-client", self.rule["id"]])
        (implication,) = [item for item in report["engineering_work"] if item["kind"] == "supply-implication"]
        self.assertEqual(implication["consumer"], "shared")
        self.assertEqual(implication["required"], ["leaf"])
        self.assertEqual(implication["alternatives"], [])
        self.assertEqual(implication["requirements"], ["late-client", self.rule["id"]])
        self.assertEqual(
            {item["requirement"] for item in report["engineering_work"] if item["kind"] == "prove-correspondence"},
            {"late-client", self.rule["id"]},
        )

    def test_retained_full_check_suppresses_dependency_reruns_but_not_missing_implication(self):
        repo = self.graph()
        self.collect(repo)
        with patch.object(checks, "run", side_effect=AssertionError("executed checks")):
            report = self.command()
        self.assertEqual(report["source"], "check")
        self.assertNotIn("run-check", {item["kind"] for item in report["engineering_work"]})
        self.assertIn("supply-implication", {item["kind"] for item in report["engineering_work"]})
        self.assertIn("establish-assumption", {item["kind"] for item in report["engineering_work"]})
        correspondences = [item for item in report["engineering_work"] if item["kind"] == "prove-correspondence"]
        self.assertEqual(len(correspondences), 2)
        self.assertTrue(all(item["source_correspondence"] == "unproved" for item in correspondences))
        self.assertEqual(report["guarantee"], "unproved")
        self.assertFalse(report["mathematical_verification"])
        self.assertEqual(len(report["human_questions"]), 1)

    def test_offline_submission_covers_all_dependencies_in_one_read(self):
        repo = self.graph()
        self.collect(repo, submission=True)
        with (
            patch.object(project.Project, "evidence", autospec=True, side_effect=project.Project.evidence) as read,
            patch.object(cli.service, "active", side_effect=AssertionError("queried service")),
            patch.object(checks, "run", side_effect=AssertionError("executed checks")),
        ):
            report = self.command("--only", self.rule["id"], "--submission", "--json")
        read.assert_called_once_with(ANY, repo.session / "submission")
        self.assertEqual(report["source"], "submit")
        self.assertEqual(report["requirements"], [self.rule["id"]])
        kinds = {item["kind"] for item in report["engineering_work"]}
        self.assertNotIn("run-check", kinds)
        self.assertIn("supply-implication", kinds)
        self.assertIn("prove-correspondence", kinds)
        self.assertTrue(report["advisory"])
        self.assertEqual(report["guarantee"], "unproved")
        self.assertFalse(report["mathematical_verification"])
        text = StringIO()
        with redirect_stdout(text):
            cli.show(report, False)
        self.assertIn("Report from submit", text.getvalue())
        self.assertIn("run-check", {item["kind"] for item in self.command()["engineering_work"]})

    def test_dashboard_work_is_bound_to_the_full_submission_without_private_text(self):
        repo = self.prepare()
        self.collect(repo)
        with self.assertRaisesRegex(ValueError, "No retained submit"):
            plans.dashboard_summary(repo)
        report = self.collect(repo, submission=True)
        with (
            patch.object(project.Project, "evidence", autospec=True, side_effect=project.Project.evidence) as read,
            patch.object(checks, "run", side_effect=AssertionError("executed checks")),
        ):
            work = plans.dashboard_summary(repo)
        read.assert_called_once_with(repo, repo.session / "submission")
        self.assertEqual(work, {
            "project": repo.project,
            "report": project.digest(project.encode(report)),
            "manifest": project.digest(self.manifest.read_bytes()),
            "requirements": 1,
            "questions": 1,
            "proposals": 2,
        })
        (repo.session / "submission/evidence" / report["checks"][0]["digest"]).write_bytes(b"changed")
        with self.assertRaisesRegex(ValueError, "changed"):
            plans.dashboard_summary(repo)

    def test_dashboard_omits_work_without_a_committed_manifest(self):
        repo = self.example()
        with patch.object(project.Project, "evidence", side_effect=AssertionError("read evidence")):
            self.assertIsNone(plans.dashboard_summary(repo))

    def test_submission_rejects_incomplete_or_changed_unselected_evidence_despite_valid_check(self):
        repo = self.graph()
        self.collect(repo)
        folder = repo.session / "submission"
        report = self.collect(repo, submission=True)
        background = next(row for row in report["checks"] if row["id"] == "background")
        path = folder / "report.json"
        path.write_bytes(project.encode({**report, "checks": report["checks"][:-1]}))
        with self.assertRaisesRegex(ValueError, "another revision"):
            self.command("--submission", "--only", self.rule["id"])
        path.write_bytes(project.encode(report))
        (folder / "evidence" / background["digest"]).write_bytes(b"changed")
        with self.assertRaisesRegex(ValueError, "changed"):
            self.command("--submission", "--only", self.rule["id"])
        path.unlink()
        with self.assertRaisesRegex(ValueError, "No retained submit"):
            self.command("--submission")
        self.assertEqual(self.command()["source"], "check")

    def test_repeated_and_filtered_plans_keep_stable_work_ids(self):
        self.graph()
        full = self.command()
        self.assertEqual(self.command(), full)
        filtered = self.command("--only", self.rule["id"])
        self.assertEqual(filtered["requirements"], [self.rule["id"]])
        full_by_id = {item["id"]: item for item in full["engineering_work"]}
        for item in filtered["engineering_work"]:
            self.assertIn(item["id"], full_by_id)
            self.assertEqual(item["requirements"], [self.rule["id"]])
        self.assertEqual(filtered["human_questions"][0]["id"], full["human_questions"][0]["id"])
        self.assertEqual(filtered["human_questions"][0]["requirements"], [self.rule["id"]])

    def test_filter_does_not_hide_invalid_unselected_requirements_or_evidence(self):
        self.graph()
        bad = {**deepcopy(self.rule), "id": "other", "checks": ["missing"]}
        self.write([self.rule, bad])
        with self.assertRaisesRegex(ValueError, "configured check IDs"):
            self.command("--only", self.rule["id"])
        self.write([self.rule, {**deepcopy(self.rule), "id": "other"}])
        repo = self.load()
        collected = self.collect(repo)
        background = next(row for row in collected["checks"] if row["id"] == "background")
        path = self.state / "checks" / repo.commit / "evidence" / background["digest"]
        path.write_bytes(b"changed")
        with self.assertRaisesRegex(ValueError, "changed"):
            self.command("--only", self.rule["id"])

    def test_new_commit_does_not_reuse_previous_check_evidence(self):
        repo = self.prepare()
        self.collect(repo)
        self.assertNotIn("run-check", {item["kind"] for item in self.command()["engineering_work"]})
        self.rule["unknowns"].append("Who can authorize journal cleanup?")
        self.write([self.rule])
        report = self.command()
        self.assertNotEqual(report["commit"], repo.commit)
        runs = [item for item in report["engineering_work"] if item["kind"] == "run-check"]
        self.assertEqual([item["check"] for item in runs], ["removal"])

    def test_unrelated_configured_checks_are_not_proposed_for_discovery_only_rule(self):
        self.prepare()
        self.rule["checks"] = []
        self.rule["implementation"] = []
        self.write([self.rule])
        report = self.command()
        self.assertNotIn("run-check", {item["kind"] for item in report["engineering_work"]})
        self.assertIn("define-check", {item["kind"] for item in report["engineering_work"]})
        self.assertIn("link-implementation", {item["kind"] for item in report["engineering_work"]})

    def test_text_and_json_keep_the_same_questions_work_and_scope(self):
        self.prepare()
        report = self.command()
        output = StringIO()
        with redirect_stdout(output):
            cli.show(report, False)
        text = output.getvalue()
        for value in (
            report["scope"], report["commit"], report["tree"], report["config"],
            report["manifest"]["sha256"], "Human questions", "Engineering work", "We don’t know:",
            self.rule["unknowns"][0], self.rule["assumptions"][0],
        ):
            self.assertIn(value, text)
        for item in report["human_questions"] + report["engineering_work"]:
            self.assertIn(item["id"], text)
        self.assertIn("trogon verify check --only removal", text)
        self.assertIn("unproved", text)
        self.assertNotIn(str(self.root), text)
        output = StringIO()
        with redirect_stdout(output):
            cli.show(report, True)
        self.assertEqual(json.loads(output.getvalue()), report)

    def test_unknown_requirement_and_linked_current_report_are_rejected(self):
        repo = self.prepare()
        with self.assertRaisesRegex(ValueError, "existing requirement ID"):
            self.command("--only", "absent")
        folder = project.private(project.private(self.state / "checks") / repo.commit)
        (folder / "report.json").symlink_to("missing.json")
        with self.assertRaisesRegex(ValueError, "Missing or invalid report.json"):
            self.command()

    def test_decision_v2_report_consumer_keeps_open_and_unlinked_questions(self):
        self.graph()
        shared = {
            "id": "retention", "question": "What retention period is required?",
            "state": "open", "responsible": "storage-domain-expert",
        }
        unlinked = {
            "id": "restore", "question": "Who can restore the journal?",
            "state": "open", "responsible": None,
        }
        answered = {
            "id": "retry", "question": "Should retries preserve the original guard?",
            "state": "answered", "responsible": "storage-domain-expert",
            "answer": "Yes", "rationale": "A fresh guard changes the original request.",
        }
        manifest = json.loads(self.manifest.read_bytes())
        manifest.update(version=2, decisions=[shared, unlinked, answered])
        for row in manifest["requirements"]:
            row["decisions"] = [shared["id"], answered["id"]]
        self.manifest.write_text(json.dumps(manifest))
        self.commit()
        repo = self.load()
        full = plans.describe(repo, None)
        filtered = plans.describe(repo, self.rule["id"])
        decisions = {item["decision"]: item for item in full["human_questions"] if "decision" in item}
        self.assertEqual(set(decisions), {"retention", "restore"})
        self.assertEqual(decisions["retention"]["requirements"], ["late-client", self.rule["id"]])
        self.assertEqual(decisions["retention"]["responsible"], "storage-domain-expert")
        self.assertEqual(decisions["restore"]["requirements"], [])
        self.assertIsNone(decisions["restore"]["responsible"])
        linked = [item for item in filtered["human_questions"] if "decision" in item]
        self.assertEqual([item["decision"] for item in linked], ["retention"])
        self.assertEqual(linked[0]["requirements"], [self.rule["id"]])
        self.assertEqual(full["guarantee"], "unproved")
        self.assertFalse(full["mathematical_verification"])
        self.assertIn("establish-assumption", {item["kind"] for item in full["engineering_work"]})
        self.assertIn("prove-correspondence", {item["kind"] for item in full["engineering_work"]})
