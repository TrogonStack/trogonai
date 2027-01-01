import json
import os
import shutil
import unittest
from copy import deepcopy
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import patch

import repository_checks as checks
import repository_impact as history
import repository_inputs as sources
import repository_project as project
from test_repository_checks import EXAMPLE, HYDRO, LEAN, TLC
from test_repository_project import RepositoryCase


class RepositoryInputTest(unittest.TestCase):
    def setUp(self):
        self.work = Path(self.enterContext(TemporaryDirectory())).resolve()
        self.root = self.work / "source"
        self.root.mkdir()
        self.store = self.work / "evidence"

    def run_check(self, spec):
        row = checks.run(self.root, [spec], self.store)[0]
        packet = json.loads(checks.ev.get(self.store, row["digest"]))
        checks.validate_packet(spec, packet, row)
        return row, packet

    def lean(self):
        for field in ("file", "control"):
            shutil.copyfile(EXAMPLE / LEAN[field], self.root / LEAN[field])
        result = (
            LEAN["theorems"],
            [LEAN["control"]],
            {"toolchain": checks.ev.TOOLCHAIN, "refuted": LEAN["theorems"][0]},
        )
        with patch.object(checks, "_lean", return_value=result):
            return self.run_check(LEAN)

    def test_lean_check_and_tool_drift_without_launching_the_checker(self):
        _, packet = self.lean()
        with patch.object(checks, "_execute") as launch:
            another = shutil.copytree(self.root, self.work / "another")
            (another / "unrelated.md").touch()
            self.assertEqual(checks.compare(another, LEAN, packet), [])
            for key, value in (
                ("objective", "A different claim"),
                ("id", "different"),
                ("theorems", ["another"]),
                ("control", "Different.lean"),
            ):
                spec = dict(LEAN, **{key: value})
                self.assertEqual(
                    checks.compare(another, spec, packet), ["check definition changed"]
                )
            with patch.object(checks.ev, "TOOLCHAIN", "lean@new"):
                self.assertEqual(
                    checks.compare(another, LEAN, packet), ["tool changed: toolchain"]
                )
            for key in ("file", "control"):
                (another / LEAN[key]).write_text("-- changed\n")
            self.assertEqual(
                checks.compare(another, LEAN, packet),
                ["input changed: BrokenRemoval.lean", "input changed: Removal.lean"],
            )
            (another / LEAN["file"]).write_text("import Another\n")
            with self.assertRaisesRegex(ValueError, "standalone"):
                checks.compare(another, LEAN, packet)
            launch.assert_not_called()

    def test_lean_external_input_requires_fresh_check(self):
        _, packet = self.lean()
        path = self.root / LEAN["file"]
        path.write_text(path.read_text() + '\n#eval IO.FS.readFile "more.txt"\n')
        packet["inputs"][LEAN["file"]] = checks.ev.digest(path.read_bytes())
        self.assertEqual(
            checks.compare(self.root, LEAN, packet),
            ["Lean metaprogramming may depend on external inputs"],
        )

    def test_reject_missing_or_malformed_evidence_and_inconsistent_row(self):
        row, packet = self.lean()
        for key, value in (
            ("schema", True),
            ("tools", {}),
            ("tools", dict(packet["tools"], adapter="")),
            ("inputs", {LEAN["file"]: packet["inputs"][LEAN["file"]]}),
            ("inputs", dict(packet["inputs"], extra="0" * 64)),
            ("observation", dict(packet["observation"], refuted="other")),
            ("observation", {}),
            ("unrecognized", True),
        ):
            broken = dict(packet, **{key: value})
            with self.subTest(key=key), self.assertRaises(ValueError):
                checks.validate_packet(LEAN, broken)
            self.assertTrue(checks.compare(self.root, LEAN, broken))
        for key in row:
            with self.subTest(key=key), self.assertRaises(ValueError):
                checks.validate_packet(LEAN, packet, dict(row, **{key: "wrong"}))
        del packet["tools"]
        self.assertTrue(checks.compare(self.root, LEAN, packet))

    def tlc(self):
        for name, expected in (
            ("Guarded", "pass"),
            ("Refresh", "violation AtMostOnce"),
        ):
            (self.root / f"{name}.cfg").write_text(
                f"\\* expect: {expected}\n\\* spec: Main.tla\nINVARIANT AtMostOnce\n"
            )
        (self.root / "Main.tla").write_text("EXTENDS Logic, Naturals\n")
        (self.root / "Logic.tla").write_text("INSTANCE Library\n")
        (self.root / "Library.tla").write_text("Enabled == TRUE\n")
        (self.root / "unrelated.cfg").touch()
        return (
            "ok    Guarded.cfg: pass (41,264 distinct states found)\n"
            "ok    Refresh.cfg: violation AtMostOnce (2 distinct states found)\n"
        )

    def test_tlc_inventories_transitive_modules_and_new_standard_overrides(self):
        output = self.tlc()

        def execute(argv, timeout, MISE_PROJECT_ROOT):
            stage = Path(MISE_PROJECT_ROOT)
            self.assertNotEqual(stage.resolve(), self.root)
            self.assertEqual(
                {path.name for path in stage.iterdir()},
                {"Main.tla", "Logic.tla", "Library.tla", "Guarded.cfg", "Refresh.cfg"},
            )
            return output

        with patch.object(checks, "_execute", side_effect=execute):
            _, packet = self.run_check(TLC)
        (self.root / "unrelated.cfg").write_text("ignore")
        self.assertEqual(checks.compare(self.root, TLC, packet), [])
        (self.root / "Library.tla").write_text("Enabled == FALSE\n")
        (self.root / "Logic.tla").unlink()
        (self.root / "Naturals.tla").touch()
        self.assertEqual(
            checks.compare(self.root, TLC, packet),
            [
                "input added: Naturals.tla",
                "input changed: Library.tla",
                "input removed: Logic.tla",
            ],
        )
        for key, value in (
            ("states", True),
            ("states", 0),
            ("violation", "Other"),
            ("launcher", "0" * 64),
        ):
            broken = deepcopy(packet)
            broken["observation"][key] = value
            with self.subTest(key=key), self.assertRaises(ValueError):
                checks.validate_packet(TLC, broken)

    def test_tlc_new_or_changed_modules_during_check_cannot_be_published(self):
        output = self.tlc()

        def drift(*args, **kwargs):
            (self.root / "Override.tla").touch()
            return output

        with (
            patch.object(checks, "_execute", side_effect=drift),
            self.assertRaisesRegex(ValueError, "input changed during check"),
        ):
            checks.run(self.root, [TLC], self.store)
        self.assertFalse(self.store.exists())

    def test_tlc_adjacent_symlinks_rejected(self):
        self.tlc()
        (self.root / "Other.tla").symlink_to(self.root / "Library.tla")
        with patch.object(checks, "_execute") as launch, self.assertRaises(ValueError):
            checks.run(self.root, [TLC], self.store)
        launch.assert_not_called()

    @patch.dict(os.environ, {"GITHUB_ACTIONS": "", "CI": ""})
    def test_hydro_tracks_locked_package_local_dependencies_and_build_inputs(self):
        package = self.root / "package"
        package.mkdir()
        spec = dict(HYDRO, manifest="package/Cargo.toml")
        (package / "Cargo.toml").write_text(
            '[dependencies]\nhydro_lang = "1"\nimplementation = { path = "../impl" }\n'
        )
        (package / "Cargo.lock").write_text(
            'version = 4\n[[package]]\nname = "hydro_lang"\nversion = "1.0.0"\n'
        )
        (package / "tests").mkdir()
        (self.root / "impl").mkdir()
        for name in (
            "package/tests/decisions.rs",
            "package/build.rs",
            "impl/lib.rs",
            "schema.proto",
        ):
            (self.root / name).touch()
        observed = {"executions": {"removal": 3, "missing": 2}}
        result = (spec["tests"], spec["controls"], observed)
        with patch.object(checks, "_hydro", return_value=result):
            _, packet = self.run_check(spec)
        self.assertEqual(
            checks.compare(self.root, spec, packet),
            ["Hydro build scripts may depend on external inputs"],
        )
        for name in (
            "package/tests/decisions.rs",
            "package/build.rs",
            "impl/lib.rs",
            "schema.proto",
        ):
            file = self.root / name
            file.write_text("changed\n")
            self.assertIn("input changed: .", checks.compare(self.root, spec, packet))
            file.write_text("")
        lock = package / "Cargo.lock"
        lock.write_text(lock.read_text().replace("1.0.0", "1.0.1"))
        self.assertIn(
            "input changed: package/Cargo.lock", checks.compare(self.root, spec, packet)
        )
        lock.write_text("version = 4\n")
        with self.assertRaisesRegex(ValueError, "Cargo.lock"):
            sources.collect(self.root, spec)
        for count in (1, True, 3.5, None):
            broken = deepcopy(packet)
            broken["observation"]["executions"]["missing"] = count
            with self.subTest(count=count), self.assertRaises(ValueError):
                checks.validate_packet(spec, broken)
        del packet["observation"]["executions"]["missing"]
        with self.assertRaises(ValueError):
            checks.validate_packet(spec, packet)


class WorktreeInputs(RepositoryCase):
    def test_tracked_dirty_transitive_module_and_untracked_inputs(self):
        for name, expected in (
            ("Guarded", "pass"),
            ("Refresh", "violation AtMostOnce"),
        ):
            (self.root / f"{name}.cfg").write_text(
                f"\\* expect: {expected}\n\\* spec: Main.tla\nINVARIANT AtMostOnce\n"
            )
        (self.root / "Main.tla").write_text("EXTENDS Logic\n")
        (self.root / "Logic.tla").write_text("INSTANCE Library\n")
        path = self.root / "Library.tla"
        path.write_text("Limit == 2\n")
        (self.root / ".gitignore").write_text("Hidden.tla\n")
        self.commit()
        before = sources.collect(self.root, TLC)
        path.write_text("Limit == 4\n")
        after = sources.collect(self.root, TLC)
        changed = {k for k in before.digests if before.digests[k] != after.digests[k]}
        self.assertEqual(changed, {"Library.tla"})
        for name in ("Hidden.tla", "Outside.tla"):
            with self.subTest(name=name):
                extra = self.root / name
                extra.touch()
                with self.assertRaisesRegex(ValueError, "untracked"):
                    sources.collect(self.root, TLC)
                extra.unlink()

    def test_worktree_build_digest_excludes_git_and_tracks_generated_inputs(self):
        (self.root / "Cargo.toml").write_text('[dependencies]\nhydro_lang = "1"\n')
        (self.root / "Cargo.lock").write_text('[[package]]\nname = "hydro_lang"\n')
        for name in ("build.rs", "generated.rs", "schema.proto"):
            (self.root / name).touch()
        self.commit()
        before = sources.collect(self.root, HYDRO).digests
        with TemporaryDirectory() as temp:
            copy = Path(temp).resolve() / "source"
            shutil.copytree(self.root, copy, ignore=shutil.ignore_patterns(".git"))
            self.assertEqual(before, sources.collect(copy, HYDRO).digests)
        for name in ("build.rs", "generated.rs", "schema.proto"):
            path = self.root / name
            path.write_text("changed")
            self.assertNotEqual(
                before["."], sources.collect(self.root, HYDRO).digests["."]
            )
            path.write_text("")

    @patch.dict(os.environ, {"GITHUB_ACTIONS": "", "CI": ""})
    def test_hydro_uses_only_tracked_files_for_inventory_and_execution(self):
        (self.root / "Cargo.toml").write_text('[dependencies]\nhydro_lang = "1"\n')
        (self.root / "Cargo.lock").write_text('[[package]]\nname = "hydro_lang"\n')
        (self.root / ".gitignore").write_text("*.rs\n__pycache__/\n")
        tracked = self.root / "build.rs"
        tracked.touch()
        self.git("add", "-f", "build.rs")
        self.commit()
        before = sources.collect(self.root, HYDRO).digests
        (self.root / "ignored.rs").touch()
        cache = self.root / "tools/__pycache__"
        cache.mkdir(parents=True)
        (cache / "helper.pyc").touch()
        self.assertEqual(sources.collect(self.root, HYDRO).digests, before)
        tracked.write_text("fn main() {}")
        self.assertNotEqual(sources.collect(self.root, HYDRO).digests, before)

        def execute(argv, timeout):
            stage = Path(argv[argv.index("--manifest-path") + 1]).parent
            self.assertEqual((stage / "build.rs").read_bytes(), tracked.read_bytes())
            for name in (".git", "ignored.rs", "tools/__pycache__"):
                self.assertFalse((stage / name).exists(), name)
            return (
                "test removal ... ok\ntest missing ... ok\n"
                "---- removal stdout ----\nscenario: 2 Hydro executions\n"
                "---- missing stdout ----\nscenario: 3 Hydro executions\n"
                "test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out;\n"
            )

        with patch.object(checks, "_execute", side_effect=execute) as launch:
            checks.run(self.root, [HYDRO], self.home / "evidence")
            launch.assert_called_once()
        (self.root / "unexpected.proto").touch()
        with self.assertRaisesRegex(ValueError, "untracked"):
            sources.collect(self.root, HYDRO)

    def test_tmpdir_trailing_slashes_preserve_local_context(self):
        with patch.dict(os.environ, TMPDIR=str(self.home)):
            before = sources.local_context(LEAN)
        with patch.dict(os.environ, TMPDIR=str(self.home) + "//"):
            self.assertEqual(sources.local_context(LEAN), before)
        with patch.dict(os.environ, TMPDIR=str(self.root)):
            self.assertNotEqual(sources.local_context(LEAN), before)

    @patch.object(checks, "_lean")
    @patch.object(checks, "_tlc")
    def test_context_change_only_selects_the_affected_method(self, tlc, lean):
        project.initialize(self.root, "sample", "checks", ["lean", "tlc"])
        self.commit()
        repo = self.load()
        spec, model = repo.checks
        lean.return_value = (
            spec["theorems"],
            [spec["control"]],
            {"toolchain": checks.ev.TOOLCHAIN, "refuted": spec["theorems"][0]},
        )
        tlc.return_value = (
            [model["file"]],
            [model["control"]],
            {
                "states": 2,
                "violation": model["violation"],
                "launcher": sources._tools("tlc")["launcher"],
            },
        )
        history.check(repo, None)
        hydro = sources.local_context(HYDRO)
        with patch.object(sources, "LEAN_FLAGS", ("--json",)):
            plan = history.impact(repo, repo.commit)
            self.assertEqual(plan["affected"], ["removal"])
            self.assertEqual(plan["unchanged"], ["journal"])
            self.assertEqual(hydro, sources.local_context(HYDRO))
        with patch.dict(os.environ, {"CARGO_HOME": str(self.home)}):
            self.assertNotEqual(hydro, sources.local_context(HYDRO))
            self.assertEqual(history.impact(repo, repo.commit)["affected"], [])

    @patch.object(checks, "_lean")
    def test_local_context_is_required_for_advisory_reuse_only(self, observe):
        repo = self.example()
        spec = repo.checks[0]
        observe.return_value = (
            spec["theorems"],
            [spec["control"]],
            {"toolchain": checks.ev.TOOLCHAIN, "refuted": spec["theorems"][0]},
        )
        report = history.check(repo, None)
        self.assertEqual(history.impact(repo, repo.commit)["unchanged"], ["removal"])
        folder = repo.state / "checks" / repo.commit
        sidecar = folder / "evidence" / ".local-context"
        original = sidecar.read_bytes()
        with patch.dict(os.environ, {"RUSTFLAGS": "filtered", "LEAN_PATH": "filtered"}):
            self.assertEqual(history.impact(repo, repo.commit)["affected"], [])
        for override in (
            patch.dict(os.environ, {"TMPDIR": str(self.home)}),
            patch.object(sources, "LEAN_FLAGS", ("--json",)),
        ):
            with override:
                plan = history.impact(repo, repo.commit)
                self.assertEqual(plan["affected"], ["removal"])
                self.assertIn("local execution context", plan["reasons"]["removal"][0])
        observe.assert_called_once()
        self.assertNotIn(str(self.home).encode(), original)
        sidecar.write_text("invalid")
        self.assertEqual(history.impact(repo, repo.commit)["affected"], ["removal"])
        sidecar.unlink()
        self.assertEqual(history.impact(repo, repo.commit)["affected"], ["removal"])
        self.assertEqual(
            repo.evidence(folder)[0], {k: v for k, v in report.items() if k != "stage"}
        )
        with patch.dict(os.environ, {"TMPDIR": str(self.home)}):
            self.assertEqual(history.check(repo, None), report)
        self.assertNotEqual(sidecar.read_bytes(), original)
        self.assertNotIn(str(self.home).encode(), sidecar.read_bytes())
