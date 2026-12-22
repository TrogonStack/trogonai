"""Requirement reports preserve the distinction between declarations and implementation proof."""

import json
import os
from contextlib import redirect_stdout
from copy import deepcopy
from io import StringIO
from unittest.mock import patch

import repository_checks as checks
import repository_cli as cli
import repository_impact
import repository_project as project
import repository_requirements as requirements
from test_repository_project import RepositoryCase


class RequirementsTests(RepositoryCase):
    def prepare(self, examples="lean"):
        project.initialize(self.root, "sample", "checks", examples)
        source = self.root / "src/lib.rs"
        source.parent.mkdir()
        source.write_text("pub fn can_resume(deleted: bool) -> bool { !deleted }\n")
        self.manifest = self.root / requirements.MANIFEST
        self.requirement = {
            "id": "removed-schedule-stays-removed",
            "given": "The schedule has been removed",
            "when": "A client requests resume",
            "then": "The schedule remains removed",
            "checks": ["removal"],
            "implementation": [{"path": "src/lib.rs", "symbol": "can_resume"}],
            "assumptions": ["A history read includes every retained event"],
            "unknowns": ["How should an administrator resolve a conflicting history?"],
        }
        self.write_manifest([self.requirement])
        return self.load()

    def write_manifest(self, rows):
        self.manifest.write_text(json.dumps({"version": 1, "requirements": rows}))
        self.commit()

    def command(self, *flags):
        with patch("sys.argv", ["trogon", str(self.root), "verify", "requirements", *flags]):
            return cli.dispatch(cli.parse())

    def lean_result(self, spec):
        return (
            spec["theorems"],
            [spec["control"]],
            {"toolchain": checks.ev.TOOLCHAIN, "refuted": spec["theorems"][0]},
        )

    def test_read_only_cli_preserves_requirements_without_claiming_unexecuted_checks(self):
        repo = self.prepare()
        self.state.rmdir()
        with (
            patch.object(cli, "private", side_effect=AssertionError("created state")),
            patch.object(cli, "lock", side_effect=AssertionError("locked")),
            patch.object(cli.service, "start_service", side_effect=AssertionError("started service")),
            patch.object(checks, "run", side_effect=AssertionError("ran a check")),
        ):
            report = self.command("--only", self.requirement["id"], "--json")
        self.assertFalse(self.state.exists())
        self.assertEqual(report["schema"], 1)
        self.assertIsNone(report["source"])
        self.assertEqual(report["commit"], repo.commit)
        self.assertEqual(report["tree"], repo.tree)
        self.assertEqual(report["config"], repo.config)
        self.assertEqual(
            report["manifest"],
            {"path": str(requirements.MANIFEST), "sha256": project.digest(self.manifest.read_bytes())},
        )
        (row,) = report["requirements"]
        for key in ("given", "when", "then", "assumptions", "unknowns"):
            self.assertEqual(row[key], self.requirement[key])
        self.assertEqual(row["checks"][0]["status"], "not-run")
        self.assertNotIn("digest", row["checks"][0])
        self.assertEqual(row["status"], "unproved")
        self.assertFalse(row["mathematical_verification"])
        self.assertEqual(row["source_correspondence"], "unproved")
        self.assertEqual(report["guarantee"], "unproved")
        self.assertFalse(report["mathematical_verification"])
        (source,) = row["implementation"]
        self.assertEqual(source["path"], "src/lib.rs")
        self.assertEqual(source["symbol"], "can_resume")
        self.assertEqual(source["sha256"], project.digest(self.git("show", "HEAD:src/lib.rs")))
        self.assertEqual(source["correspondence"], "unproved")

    def test_text_and_json_render_the_same_scope_inputs_and_unknowns(self):
        self.prepare()
        report = self.command()
        output = StringIO()
        with redirect_stdout(output):
            cli.show(report, False)
        text = output.getvalue()
        row = report["requirements"][0]
        for value in (
            report["commit"],
            report["tree"],
            report["config"],
            report["scope"],
            report["manifest"]["sha256"],
            row["id"],
            row["given"],
            row["when"],
            row["then"],
            row["checks"][0]["objective"],
            row["checks"][0]["scope"],
            row["implementation"][0]["path"],
            row["implementation"][0]["symbol"],
            row["implementation"][0]["sha256"],
            *row["assumptions"],
            *row["unknowns"],
        ):
            self.assertIn(value, text)
        for word in ("Given", "When", "Then", "not-run", "unproved", "We don’t know:"):
            self.assertIn(word, text)
        output = StringIO()
        with redirect_stdout(output):
            cli.show(report, True)
        self.assertEqual(json.loads(output.getvalue()), report)
        self.assertNotIn(str(self.root), text)

    def test_current_full_evidence_is_validated_without_executing_a_producer(self):
        repo = self.prepare()
        with patch.object(checks, "_lean", return_value=self.lean_result(repo.checks[0])):
            result = repository_impact.check(repo, None)
        with patch.object(checks, "_lean", side_effect=AssertionError("re-executed proof")):
            report = self.command()
        (check,) = report["requirements"][0]["checks"]
        self.assertEqual(check["status"], "retained")
        self.assertEqual(check["digest"], result["checks"][0]["digest"])
        self.assertEqual(check["inventory"], repo.checks[0]["theorems"])
        self.assertEqual(check["controls"], [repo.checks[0]["control"]])
        self.assertEqual(check["toolchain"], checks.ev.TOOLCHAIN)
        self.assertEqual(check["observation"]["refuted"], repo.checks[0]["theorems"][0])
        self.assertIn(repo.checks[0]["theorems"][0], check["result"])
        self.assertIn("same statement", check["control_result"])
        self.assertEqual(report["guarantee"], "unproved")
        self.assertEqual(report["requirements"][0]["status"], "unproved")
        self.assertFalse(report["mathematical_verification"])
        text = StringIO()
        with redirect_stdout(text):
            cli.show(report, False)
        self.assertIn(check["digest"], text.getvalue())
        self.assertIn("Correspondence to executable code is separate", text.getvalue())

    @patch.dict(os.environ, {"GITHUB_ACTIONS": "", "CI": ""})
    def test_combined_model_and_execution_evidence_never_becomes_implementation_proof(self):
        self.prepare(["lean", "tlc", "hydro"])
        config = json.loads(self.config.read_bytes())
        self.requirement["checks"] = [spec["id"] for spec in config["checks"]]
        self.write_manifest([self.requirement])
        repo = self.load()
        lean, tlc, hydro = repo.checks
        counts = hydro.get("expected_executions", dict.fromkeys(hydro["tests"] + hydro["controls"], 64))
        with (
            patch.object(checks, "_lean", return_value=self.lean_result(lean)),
            patch.object(
                checks,
                "_tlc",
                return_value=(
                    [tlc["file"]],
                    [tlc["control"]],
                    {
                        "states": 12,
                        "violation": tlc["violation"],
                        "launcher": checks.sources._tools("tlc")["launcher"],
                    },
                ),
            ),
            patch.object(
                checks,
                "_hydro",
                return_value=(hydro["tests"], hydro["controls"], {"executions": counts}),
            ),
        ):
            repository_impact.check(repo, None)
        report = self.command()
        row = report["requirements"][0]
        self.assertEqual([check["method"] for check in row["checks"]], ["lean", "tlc", "hydro"])
        self.assertEqual({check["status"] for check in row["checks"]}, {"retained"})
        self.assertEqual(row["status"], "unproved")
        self.assertFalse(row["mathematical_verification"])
        self.assertEqual(row["source_correspondence"], "unproved")
        self.assertIn("do not prove implementation correspondence", report["scope"])
        for check in row["checks"]:
            self.assertIn("Only", check["scope"])
            self.assertTrue(check["toolchain"])
        self.assertEqual(row["checks"][1]["observation"]["states"], 12)
        self.assertIn("12 distinct states", row["checks"][1]["result"])
        self.assertEqual(row["checks"][2]["observation"]["executions"], counts)
        self.assertIn("executions", row["checks"][2]["result"])

    def test_new_domain_can_record_unknowns_before_any_check_or_implementation_exists(self):
        with patch("sys.argv", ["trogon", str(self.root), "verify", "init"]):
            cli.dispatch(cli.parse())
        self.manifest = self.root / requirements.MANIFEST
        row = {
            "id": "retention-policy",
            "given": "A journal record is old",
            "when": "An administrator requests cleanup",
            "then": "Follow the agreed retention policy",
            "checks": [],
            "implementation": [],
            "assumptions": [],
            "unknowns": ["What retention period is required?"],
        }
        self.write_manifest([row])
        self.state.rmdir()
        report = self.command()
        self.assertFalse(self.state.exists())
        self.assertEqual(report["requirements"][0]["gaps"], ["missing-checks", "missing-implementation"])
        self.assertEqual(report["requirements"][0]["status"], "unproved")
        with patch.object(checks, "run", side_effect=AssertionError("ran a check")):
            for flags in (
                ["check"], ["submit"], ["release"], ["requirements", "--submission"], ["plan", "--submission"]
            ):
                with (
                    self.subTest(flags=flags),
                    patch("sys.argv", ["trogon", str(self.root), "verify", *flags]),
                    self.assertRaisesRegex(ValueError, "Define 1 to 32 checks"),
                ):
                    cli.dispatch(cli.parse())

    def test_unanswered_discovery_rule_does_not_halt_an_independent_requirement(self):
        self.prepare()
        discovery = {
            **deepcopy(self.requirement),
            "id": "retention-policy",
            "given": "A journal record is old",
            "when": "An administrator requests cleanup",
            "then": "Follow the agreed retention policy",
            "checks": [],
            "implementation": [],
            "assumptions": [],
            "unknowns": ["What retention period is required?"],
        }
        self.write_manifest([discovery, self.requirement])
        repo = self.load()
        with patch.object(checks, "_lean", return_value=self.lean_result(repo.checks[0])):
            repository_impact.check(repo, None)
        report = self.command()
        unknown, bound = report["requirements"]
        self.assertEqual(unknown["gaps"], ["missing-checks", "missing-implementation"])
        self.assertEqual(unknown["checks"], [])
        self.assertEqual(unknown["implementation"], [])
        self.assertEqual(unknown["unknowns"], ["What retention period is required?"])
        self.assertEqual(bound["checks"][0]["status"], "retained")
        self.assertEqual(bound["gaps"], [])
        self.assertEqual({row["status"] for row in report["requirements"]}, {"unproved"})
        self.assertFalse(any(row["mathematical_verification"] for row in report["requirements"]))
        text = StringIO()
        with redirect_stdout(text):
            cli.show(report, False)
        for item in ("missing-checks", "missing-implementation", "We don’t know:", bound["checks"][0]["digest"]):
            self.assertIn(item, text.getvalue())

    def test_tampered_current_evidence_errors_instead_of_appearing_not_run(self):
        repo = self.prepare()
        with patch.object(checks, "_lean", return_value=self.lean_result(repo.checks[0])):
            result = repository_impact.check(repo, None)
        folder = self.state / "checks" / repo.commit
        (folder / "evidence" / result["checks"][0]["digest"]).write_bytes(b"{}")
        with self.assertRaisesRegex(ValueError, "changed"):
            self.command()

    def test_new_commit_does_not_reuse_old_evidence_or_submission(self):
        repo = self.prepare()
        with patch.object(checks, "_lean", return_value=self.lean_result(repo.checks[0])):
            repository_impact.check(repo, None)
            repo.collect(project.private(project.private(repo.session) / "submission"))
        self.requirement["then"] = "A removed schedule refuses every resume request"
        self.write_manifest([self.requirement])
        current = self.load()
        self.assertNotEqual(current.commit, repo.commit)
        self.assertEqual(self.command()["requirements"][0]["checks"][0]["status"], "not-run")
        with self.assertRaisesRegex(ValueError, "No retained submit"):
            self.command("--submission")
        with patch.object(checks, "_lean", return_value=self.lean_result(current.checks[0])):
            submitted = current.collect(project.private(project.private(current.session) / "submission"))
        self.assertEqual(self.command()["requirements"][0]["checks"][0]["status"], "not-run")
        with (
            patch.object(cli.service, "active", side_effect=AssertionError("queried service")),
            patch.object(checks, "run", side_effect=AssertionError("executed checks")),
        ):
            report = self.command("--submission", "--only", self.requirement["id"], "--json")
        self.assertEqual(report["source"], "submit")
        (row,) = report["requirements"]
        (check,) = row["checks"]
        self.assertEqual(check["status"], "retained")
        self.assertEqual(check["digest"], submitted["checks"][0]["digest"])
        self.assertEqual(row["source_correspondence"], "unproved")
        self.assertFalse(report["mathematical_verification"])
        text = StringIO()
        with redirect_stdout(text):
            cli.show(report, False)
        self.assertIn("Report from submit", text.getvalue())

    def test_submission_rejects_linked_or_changed_files_despite_valid_check(self):
        repo = self.prepare()
        folder = project.private(project.private(repo.session) / "submission")
        with patch.object(checks, "_lean", return_value=self.lean_result(repo.checks[0])):
            repository_impact.check(repo, None)
            submitted = repo.collect(folder)
        for path in (folder, folder / "report.json", folder / "evidence"):
            with self.subTest(path=path.name):
                moved = path.rename(self.home / path.name)
                path.symlink_to(moved)
                with self.assertRaisesRegex(ValueError, "original worktree|invalid report"):
                    self.command("--submission")
                path.unlink()
                moved.rename(path)
        (folder / "evidence" / submitted["checks"][0]["digest"]).write_bytes(b"changed")
        with self.assertRaisesRegex(ValueError, "changed"):
            self.command("--submission")
        self.assertEqual(self.command()["source"], "check")

    def test_missing_or_invalid_manifest_does_not_change_legacy_configuration(self):
        repo = self.example()
        with self.assertRaisesRegex(ValueError, "Missing or invalid requirements.json"):
            self.command()
        current = self.load()
        self.assertEqual((current.commit, current.config, current.checks), (repo.commit, repo.config, repo.checks))
        self.manifest = self.root / requirements.MANIFEST
        self.manifest.write_text('{"version":1,"version":1,"requirements":[]}')
        self.commit()
        with self.assertRaisesRegex(ValueError, "Duplicate"):
            self.command()
        for manifest in (
            [],
            {"version": True, "requirements": []},
            {"version": 2, "requirements": []},
            {"version": 1, "requirements": [], "approved": True},
            {"version": 1, "requirements": []},
            {"version": 1, "requirements": None},
        ):
            with self.subTest(manifest=manifest):
                self.manifest.write_text(json.dumps(manifest))
                self.commit()
                with self.assertRaises(ValueError):
                    self.command()

    def test_unknown_requested_id_and_invalid_unselected_requirements_are_rejected(self):
        self.prepare()
        with self.assertRaisesRegex(ValueError, "existing requirement"):
            self.command("--only", "absent")
        for change in (
            {"id": "bad id"},
            {"checks": ["absent"]},
            {"checks": ["removal", "removal"]},
            {"then": ""},
            {"given": "line\nbreak"},
            {"assumptions": ["same", "same"]},
            {"unknowns": [""]},
            {"unknowns": "not a list"},
            {"implementation": [{"path": "missing.rs", "symbol": "absent"}]},
            {"implementation": [{"path": "../outside", "symbol": "absent"}]},
            {"implementation": [{"path": "/outside", "symbol": "absent"}]},
            {"implementation": [{"path": ".git/config", "symbol": "absent"}]},
            {"implementation": [{"path": "src//lib.rs", "symbol": "can_resume"}]},
            {"implementation": [{"path": "src/lib.rs", "symbol": ""}]},
            {"implementation": [{"path": "src/lib.rs", "symbol": "can_resume", "proved": True}]},
            {"implementation": self.requirement["implementation"] * 2},
            {"approved": True},
        ):
            with self.subTest(change=change):
                bad = {**deepcopy(self.requirement), "id": "other", **change}
                self.write_manifest([self.requirement, bad])
                with self.assertRaises(ValueError):
                    self.command("--only", self.requirement["id"])
        self.write_manifest([self.requirement, self.requirement])
        with self.assertRaisesRegex(ValueError, "repeated requirement"):
            self.command()

    def test_committed_source_and_manifest_links_are_refused(self):
        self.prepare()
        link = self.root / "src/linked.rs"
        link.symlink_to("lib.rs")
        self.requirement["implementation"][0]["path"] = "src/linked.rs"
        self.write_manifest([self.requirement])
        with self.assertRaisesRegex(ValueError, "without links"):
            self.command()
        self.manifest.unlink()
        outside = self.home / "requirements.json"
        outside.write_text(json.dumps({"version": 1, "requirements": [self.requirement]}))
        self.manifest.symlink_to(outside)
        self.commit()
        with self.assertRaisesRegex(ValueError, "expected a committed regular file without links"):
            self.command()

    def test_dirty_source_manifest_and_untracked_inputs_are_refused(self):
        self.prepare()
        source = self.root / "src/lib.rs"
        original = source.read_bytes()
        source.write_text("changed implementation")
        with self.assertRaisesRegex(ValueError, "Commit or set aside"):
            self.command()
        source.write_bytes(original)
        original = self.manifest.read_bytes()
        self.manifest.write_text("{}")
        with self.assertRaisesRegex(ValueError, "Expected requirements manifest version 1, 2 or 3"):
            self.command()
        self.manifest.write_bytes(original)
        untracked = self.root / "new"
        untracked.write_text("pending")
        with self.assertRaisesRegex(ValueError, "Commit or set aside"):
            self.command()

    def test_linked_or_nonfile_current_report_is_not_silently_ignored(self):
        repo = self.prepare()
        folder = project.private(project.private(self.state / "checks") / repo.commit)
        report = folder / "report.json"
        report.symlink_to("absent.json")
        with self.assertRaisesRegex(ValueError, "Missing or invalid report.json"):
            self.command()
        report.unlink()
        report.mkdir()
        with self.assertRaisesRegex(ValueError, "Missing or invalid report.json"):
            self.command()
        report.rmdir()
        folder.rmdir()
        (self.home / "report.json").write_text("{}")
        folder.symlink_to(self.home, target_is_directory=True)
        with self.assertRaisesRegex(ValueError, "original worktree"):
            self.command()

    def test_manifest_size_and_collection_bounds_are_enforced(self):
        self.prepare()
        self.manifest.write_bytes(b" " * ((128 << 10) + 1))
        self.commit()
        with self.assertRaisesRegex(ValueError, "input exceeds the supported size"):
            self.command()
        for change in (
            {"unknowns": [str(i) for i in range(65)]},
            {"given": "a" * 4097},
            {"implementation": [{"path": "src/lib.rs", "symbol": "a" * 257}]},
        ):
            self.write_manifest([{**self.requirement, **change}])
            with self.assertRaises(ValueError):
                self.command()
        self.write_manifest([{**self.requirement, "id": f"r-{i}"} for i in range(65)])
        with self.assertRaisesRegex(ValueError, "1 to 64"):
            self.command()
