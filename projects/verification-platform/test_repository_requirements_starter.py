"""Opt-in Lean requirements share configured pins and preserve initializer batch safety."""

import json
from unittest.mock import patch

import repository_cli as cli
import repository_project as project
import repository_requirements as requirements
from test_repository_project import RepositoryCase


class RequirementsStarterTests(RepositoryCase):
    def init(self, *flags):
        with patch("sys.argv", ["trogon", str(self.root), "verify", "init", *flags]):
            return cli.dispatch(cli.parse())

    def inspect(self):
        with patch("sys.argv", ["trogon", str(self.root), "verify", "requirements", "--json"]):
            return cli.dispatch(cli.parse())

    def test_opt_in_manifest_matches_the_known_pins_and_keeps_implementation_unknown(self):
        initialized = self.init("--example", "lean", "--requirements")
        path = self.root / requirements.MANIFEST
        manifest = json.loads(path.read_bytes())
        config = json.loads(self.config.read_bytes())
        (spec,) = config["checks"]
        self.assertEqual(manifest.keys(), {"version", "requirements", "decisions"})
        self.assertEqual(manifest["version"], 3)
        self.assertEqual(manifest["decisions"], [])
        rules = {row["id"]: row for row in manifest["requirements"]}
        self.assertEqual(set(rules), {"deletion-forbids-resume", "paused-permits-resume"})
        expected = {
            "deletion-forbids-resume": "removalPreventsResume",
            "paused-permits-resume": "pausedAllowsResume",
        }
        for name, theorem in expected.items():
            row = rules[name]
            self.assertTrue(all(row[key] for key in ("given", "when", "then")))
            self.assertEqual(row["checks"], [spec["id"]])
            self.assertEqual(
                row["obligations"],
                [{"check": spec["id"], "theorem": theorem, "statement": spec["statements"][theorem]}],
            )
            self.assertEqual(row["implementation"], [])
            self.assertEqual(row["decisions"], [])
            self.assertEqual(row["assumptions"], [])
            self.assertEqual(row["unknowns"], ["Which production implementation should implement this model rule?"])
        self.assertEqual(
            rules["paused-permits-resume"]["obligations"][0]["statement"],
            "∀ (s : Schedule), s = Schedule.paused → canResume s = true",
        )
        self.assertIn(str(requirements.MANIFEST), initialized["files"])
        for command in ("verify requirements", "verify plan", "verify check"):
            self.assertIn(command, initialized["next"])
        self.commit()
        report = self.inspect()
        self.assertEqual(report["schema"], 3)
        self.assertFalse(report["mathematical_verification"])
        self.assertEqual(report["guarantee"], "unproved")
        for row in report["requirements"]:
            self.assertEqual(row["status"], "unproved")
            self.assertEqual(row["source_correspondence"], "unproved")
            self.assertIn("missing-implementation", row["gaps"])
            self.assertNotIn("missing-formal-obligations", row["gaps"])
            self.assertEqual(row["obligations"][0]["configuration_binding"], "matched")
            self.assertEqual(row["obligations"][0]["authority"], "declared-only")

    def test_default_initialization_has_no_requirements_side_effect(self):
        result = self.init("--example", "lean")
        self.assertFalse((self.root / requirements.MANIFEST).exists())
        self.assertEqual(
            set(result["files"]),
            {
                ".config/trogon/verify.json",
                "verification/Removal.lean",
                "verification/BrokenRemoval.lean",
            },
        )
        self.commit()
        self.assertEqual([spec["method"] for spec in self.load().checks], ["lean"])

    def test_positional_github_api_remains_compatible(self):
        result = project.initialize(self.root, "sample", "checks", "lean", True)
        self.assertTrue((self.root / ".github/workflows/trogon-verify.yml").is_file())
        self.assertFalse((self.root / requirements.MANIFEST).exists())
        self.assertNotIn(str(requirements.MANIFEST), result["files"])

    def test_missing_lean_and_wrong_profile_reject_before_any_files_are_created(self):
        for flags in (
            ("--requirements",),
            ("--example", "tlc", "--requirements"),
            ("--example", "hydro", "--requirements"),
            ("--profile", "scheduler", "--requirements"),
            ("--profile", "scheduler", "--example", "lean", "--requirements"),
            ("--example", "lean", "--example", "lean", "--requirements"),
            ("--example", "lean", "--example", "hydro", "--github", "--requirements"),
        ):
            with self.subTest(flags=flags), self.assertRaises(ValueError):
                self.init(*flags)
            self.assertEqual(list(self.root.iterdir()), [self.root / ".git"])

    def test_existing_manifest_and_links_preserve_every_destination_in_the_batch(self):
        manifest = self.root / requirements.MANIFEST
        manifest.parent.mkdir(parents=True)
        outside = self.home / "retained-requirements"
        outside.write_text("keep outside")
        for kind in ("regular", "symlink", "directory"):
            with self.subTest(kind=kind):
                if kind == "regular":
                    manifest.write_text("keep existing")
                elif kind == "symlink":
                    manifest.symlink_to(outside)
                else:
                    manifest.mkdir()
                with self.assertRaisesRegex(ValueError, "replace"):
                    self.init("--example", "lean", "--requirements", "--github")
                self.assertFalse(self.config.exists())
                self.assertFalse((self.root / "verification").exists())
                self.assertFalse((self.root / ".github").exists())
                self.assertEqual(outside.read_text(), "keep outside")
                if kind == "directory":
                    self.assertTrue(manifest.is_dir())
                    manifest.rmdir()
                else:
                    self.assertEqual(manifest.read_text(), "keep existing" if kind == "regular" else "keep outside")
                    if kind == "symlink":
                        self.assertTrue(manifest.is_symlink())
                    manifest.unlink()

    def test_conflicting_model_or_ancestor_does_not_leave_a_new_manifest_or_workflow(self):
        for kind in ("model", "ancestor"):
            folder = self.root / "verification"
            conflict = folder / "Removal.lean" if kind == "model" else folder
            if kind == "model":
                folder.mkdir()
            conflict.write_text("keep model")
            with self.subTest(kind=kind), self.assertRaisesRegex(ValueError, "replace"):
                self.init("--example", "lean", "--requirements", "--github")
            self.assertEqual(conflict.read_text(), "keep model")
            self.assertFalse(self.config.exists())
            self.assertFalse((self.root / requirements.MANIFEST).exists())
            self.assertFalse((self.root / ".github").exists())
            conflict.unlink()
            if kind == "model":
                folder.rmdir()

    def test_mixed_examples_keep_independent_checks_without_inventing_non_lean_requirements(self):
        self.init("--example", "tlc", "--example", "lean", "--example", "hydro", "--requirements")
        config = json.loads(self.config.read_bytes())
        self.assertEqual([spec["method"] for spec in config["checks"]], ["tlc", "lean", "hydro"])
        self.assertEqual([spec["id"] for spec in config["checks"]], ["journal", "removal", "scheduler-interleavings"])
        manifest = json.loads((self.root / requirements.MANIFEST).read_bytes())
        for row in manifest["requirements"]:
            self.assertEqual(row["checks"], ["removal"])
            self.assertEqual({binding["check"] for binding in row["obligations"]}, {"removal"})
        self.commit()
        self.assertEqual(len(self.load().checks), 3)
        self.assertTrue(all(row["checks"][0]["method"] == "lean" for row in self.inspect()["requirements"]))
