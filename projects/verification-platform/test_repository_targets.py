"""Declared check targets retain hypotheses and expose missing proposition bindings."""

from contextlib import redirect_stdout
from io import StringIO
import json
import os
from unittest.mock import patch

import repository_checks as checks
import repository_cli as cli
import repository_impact
import repository_project as project
import repository_requirements as requirements
from test_repository_project import RepositoryCase


class TargetTests(RepositoryCase):
    def prepare(self, examples="lean", version=1):
        project.initialize(self.root, "sample", "checks", examples)
        source = self.root / "src/lib.rs"
        source.parent.mkdir()
        source.write_text("pub fn can_resume(deleted: bool) -> bool { !deleted }\n")
        self.manifest = self.root / requirements.MANIFEST
        config = json.loads(self.config.read_bytes())
        self.rule = {
            "id": "removed-stays-removed",
            "given": "The schedule has been removed",
            "when": "A client requests resume",
            "then": "The schedule remains removed",
            "checks": [spec["id"] for spec in config["checks"]],
            "implementation": [{"path": "src/lib.rs", "symbol": "can_resume"}],
            "assumptions": [],
            "unknowns": [],
        }
        self.write([self.rule], version)
        return self.load()

    def write(self, rows, version=1):
        manifest = {"version": version, "requirements": rows}
        if version == 2:
            manifest["requirements"] = [{**row, "decisions": []} for row in rows]
            manifest["decisions"] = []
        self.manifest.write_text(json.dumps(manifest))
        self.commit()

    def command(self, action, *flags):
        with patch("sys.argv", ["trogon", str(self.root), "verify", action, *flags]):
            return cli.dispatch(cli.parse())

    def collect(self, repo):
        def lean(spec, _inputs):
            return (
                spec["theorems"], [spec["control"]],
                {"toolchain": checks.ev.TOOLCHAIN, "refuted": spec["theorems"][0]},
            )

        def tlc(spec, _inputs):
            return (
                [spec["file"]], [spec["control"]],
                {
                    "states": 12,
                    "violation": spec["violation"],
                    "launcher": checks.sources._tools("tlc")["launcher"],
                },
            )

        def hydro(_root, spec):
            return spec["tests"], spec["controls"], {"executions": spec["expected_executions"]}

        with (
            patch.object(checks, "_lean", side_effect=lean),
            patch.object(checks, "_tlc", side_effect=tlc),
            patch.object(checks, "_hydro", side_effect=hydro),
        ):
            return repository_impact.check(repo, None)

    def text(self, report):
        text = StringIO()
        with redirect_stdout(text):
            cli.show(report, False)
        return text.getvalue()

    def legacy_dependency(self):
        self.prepare()
        config = json.loads(self.config.read_bytes())
        template = config["checks"][0]
        self.pinned = template["statements"]
        legacy = {key: value for key, value in template.items() if key != "statements"}
        config["checks"] = [
            {**template, "id": "consumer"},
            {**legacy, "id": "shared"},
            {**legacy, "id": "background"},
        ]
        config["dependencies"] = {"consumer": {"required": ["shared"], "background": ["background"]}}
        self.config.write_text(json.dumps(config))
        self.rule["checks"] = ["consumer"]
        self.other = {**self.rule, "id": "other-rule", "checks": ["shared"]}
        self.write([self.rule, self.other])
        return self.load()

    def test_unexecuted_target_preserves_complete_pinned_hypotheses_without_running_tools(self):
        repo = self.prepare()
        self.state.rmdir()
        with patch.object(checks, "run", side_effect=AssertionError("ran a producer")):
            report = self.command("requirements", "--json")
        self.assertFalse(self.state.exists())
        row = report["requirements"][0]
        check = row["checks"][0]
        target = check["target"]
        self.assertEqual(check["status"], "not-run")
        self.assertEqual(target["authority"], "declared-only")
        self.assertEqual(target["method"], "lean")
        self.assertEqual(target["statement_binding"], "pinned")
        self.assertEqual(target["theorems"], ["removalPreventsResume", "pausedAllowsResume"])
        hypothesis = "∀ (s : Schedule), s = Schedule.paused → canResume s = true"
        self.assertEqual(target["statements"]["pausedAllowsResume"], hypothesis)
        self.assertEqual(target["statements"]["removalPreventsResume"], "canResume Schedule.deleted = false")
        self.assertEqual(report["commit"], repo.commit)
        self.assertEqual(row["status"], "unproved")
        self.assertFalse(row["mathematical_verification"])
        self.assertEqual(row["source_correspondence"], "unproved")
        text = self.text(report)
        for value in (hypothesis, "Expected statement binding pinned", "not-run", "declared-only"):
            self.assertIn(value, text)
        self.assertIn("do not establish equivalence", text)
        encoded = StringIO()
        with redirect_stdout(encoded):
            cli.show(report, True)
        self.assertEqual(json.loads(encoded.getvalue()), report)

    def test_retained_explain_and_requirement_share_targets_and_print_statements_once(self):
        repo = self.prepare(version=2)
        self.collect(repo)
        with patch.object(checks, "run", side_effect=AssertionError("re-executed a producer")):
            requirement = self.command("requirements")
            explanation = self.command("explain", "--only", "removal")
        check = requirement["requirements"][0]["checks"][0]
        (observation,) = explanation["observations"]
        self.assertEqual(requirement["schema"], 2)
        self.assertEqual(check["status"], "retained")
        self.assertEqual(check["target"], observation["target"])
        self.assertEqual(check["digest"], observation["digest"])
        self.assertEqual(observation["statements"], observation["target"]["statements"])
        self.assertEqual(observation["target"]["statement_binding"], "pinned")
        text = self.text(explanation)
        for statement in observation["target"]["statements"].values():
            self.assertEqual(text.count(statement), 1)
        self.assertFalse(requirement["mathematical_verification"])
        self.assertEqual(requirement["guarantee"], "unproved")

    def test_legacy_shared_and_dependency_targets_propose_one_pin_without_background(self):
        self.legacy_dependency()
        report = self.command("requirements")
        legacy = report["requirements"][1]["checks"][0]
        self.assertEqual(legacy["target"]["statement_binding"], "unpinned")
        self.assertEqual(legacy["target"]["statements"], {})
        self.assertIn("Expected statement binding unpinned", self.text(report))
        plan = self.command("plan")
        pins = [item for item in plan["engineering_work"] if item["kind"] == "pin-statement"]
        self.assertEqual(len(pins), 1)
        self.assertEqual(pins[0]["check"], "shared")
        self.assertEqual(pins[0]["requirements"], ["other-rule", self.rule["id"]])
        self.assertEqual(pins[0]["target"]["statement_binding"], "unpinned")
        self.assertEqual(pins[0]["target"]["theorems"], ["removalPreventsResume", "pausedAllowsResume"])
        self.assertIn("including hypotheses", pins[0]["scope"])
        filtered = self.command("plan", "--only", self.rule["id"])
        (filtered_pin,) = [item for item in filtered["engineering_work"] if item["kind"] == "pin-statement"]
        self.assertEqual(filtered_pin["id"], pins[0]["id"])
        self.assertEqual(filtered_pin["requirements"], [self.rule["id"]])
        self.assertIn("pin-statement", self.text(plan))

    def test_retained_legacy_result_still_requires_pinning(self):
        repo = self.legacy_dependency()
        self.collect(repo)
        plan = self.command("plan")
        kinds = {item["kind"] for item in plan["engineering_work"]}
        self.assertNotIn("run-check", kinds)
        self.assertIn("pin-statement", kinds)
        self.assertIn("prove-correspondence", kinds)
        self.assertIn("supply-implication", kinds)
        legacy = self.command("requirements")["requirements"][1]["checks"][0]
        self.assertEqual(legacy["status"], "retained")
        self.assertEqual(legacy["target"]["statement_binding"], "unpinned")
        self.assertEqual(plan["guarantee"], "unproved")
        self.assertFalse(plan["mathematical_verification"])

    def test_pinning_removes_only_its_work_and_never_correspondence_or_implication(self):
        self.legacy_dependency()
        config = json.loads(self.config.read_bytes())
        config["checks"][1]["statements"] = self.pinned
        self.config.write_text(json.dumps(config))
        self.commit()
        plan = self.command("plan")
        kinds = {item["kind"] for item in plan["engineering_work"]}
        self.assertNotIn("pin-statement", kinds)
        self.assertIn("prove-correspondence", kinds)
        self.assertIn("supply-implication", kinds)
        self.assertIn("run-check", kinds)
        self.assertEqual(plan["guarantee"], "unproved")
        self.assertEqual(plan["source_correspondence"], "unproved")
        self.assertFalse(plan["mathematical_verification"])
        legacy = self.command("requirements")["requirements"][1]["checks"][0]
        self.assertEqual(legacy["target"]["statement_binding"], "pinned")
        self.assertEqual(legacy["status"], "not-run")

    def test_tlc_configuration_and_control_outcome_are_not_a_complete_property_inventory(self):
        repo = self.prepare("tlc")
        report = self.command("requirements")
        check = report["requirements"][0]["checks"][0]
        target = check["target"]
        self.assertEqual(
            target,
            {
                "method": "tlc",
                "authority": "declared-only",
                "configuration": "verification/tlc/Guarded.cfg",
                "control_configuration": "verification/tlc/RefreshGuard.cfg",
                "expected_control_violation": "AtMostOnce",
            },
        )
        text = self.text(report)
        self.assertIn("Expected control violation AtMostOnce", text)
        self.assertIn("Only the explored model and configured bounds", text)
        self.assertNotIn("Proved invariant", text)
        self.collect(repo)
        explained = self.command("explain")
        observed = explained["observations"][0]
        self.assertEqual(observed["target"], target)
        self.assertEqual(observed["observation"]["states"], 12)
        self.assertIn("12 distinct states", self.text(explained))

    @patch.dict(os.environ, {"GITHUB_ACTIONS": "", "CI": ""})
    def test_hydro_preserves_declared_test_and_execution_count_scope(self):
        repo = self.prepare("hydro")
        report = self.command("requirements")
        check = report["requirements"][0]["checks"][0]
        target = check["target"]
        self.assertEqual(target["method"], "hydro")
        self.assertEqual(target["authority"], "declared-only")
        self.assertEqual(target["manifest"], "verification/hydro/Cargo.toml")
        self.assertEqual(target["target"], "removal")
        self.assertEqual(target["tests"], ["removal_stays_terminal"])
        self.assertEqual(target["controls"], ["resurrection_is_detected"])
        self.assertEqual(target["expected_executions"], {"removal_stays_terminal": 6, "resurrection_is_detected": 6})
        text = self.text(report)
        self.assertIn("Expected executions removal_stays_terminal 6", text)
        self.assertIn("Only the recorded test executions", text)
        self.collect(repo)
        explained = self.command("explain")
        observed = explained["observations"][0]
        self.assertEqual(observed["target"], target)
        self.assertEqual(observed["observation"]["executions"], target["expected_executions"])
        self.assertFalse(self.command("requirements")["mathematical_verification"])
