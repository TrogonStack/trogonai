import json
import os
import shutil
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import patch

import repository_checks as checks

EXAMPLE = Path(__file__).parent / "examples/repository"
LEAN = {
    "id": "removal",
    "objective": "A deleted schedule cannot resume",
    "method": "lean",
    "file": "Removal.lean",
    "theorems": ["removalPreventsResume"],
    "control": "BrokenRemoval.lean",
}
TLC = {
    "id": "journal",
    "objective": "A stale observer cannot append",
    "method": "tlc",
    "file": "Guarded.cfg",
    "control": "Refresh.cfg",
    "violation": "AtMostOnce",
}
HYDRO = {
    "id": "interleavings",
    "objective": "Removal is terminal",
    "method": "hydro",
    "manifest": "Cargo.toml",
    "target": "decisions",
    "tests": ["removal"],
    "controls": ["missing"],
}


class RepositoryCheckTest(unittest.TestCase):
    def setUp(self):
        self.work = Path(self.enterContext(TemporaryDirectory()))
        self.root = self.work / "snapshot"
        self.root.mkdir()
        self.store = self.work / "evidence"

    def test_exact_manifest_shape(self):
        checks.validate([LEAN, TLC, HYDRO])
        for rows in (
            [],
            [LEAN, LEAN],
            [None],
            [{"method": []}],
            [dict(LEAN, extra="command")],
            [dict(LEAN, statements={})],
            [dict(LEAN, statements={"another": "True"})],
            [dict(LEAN, statements={"removalPreventsResume": ""})],
            [dict(LEAN, statements={"removalPreventsResume": "True\n#eval 1"})],
            [dict(HYDRO, statements={})],
            [dict(LEAN, id="bad id")],
            [dict(LEAN, objective="has\nnewline")],
            [dict(LEAN, theorems=[])],
            [dict(LEAN, theorems=["ok", "ok"])],
            [dict(LEAN, theorems=["ok\n#eval 1"])],
            [dict(LEAN, file="/outside.lean")],
            [dict(LEAN, file="a/../outside.lean")],
            [dict(LEAN, file=".git/source.lean")],
            [dict(LEAN, file="--stdin.lean")],
            [dict(TLC, control=TLC["file"])],
            [dict(TLC, violation="")],
            [dict(HYDRO, controls=["removal"])],
            [dict(HYDRO, tests=["--ignored"])],
            [dict(HYDRO, manifest="../Cargo.toml")],
            [dict(HYDRO, target="--bin")],
        ):
            with self.subTest(rows=rows), self.assertRaises(ValueError):
                checks.validate(rows)

    def test_symlink_through_directory_rejected_before_launch(self):
        (self.root / "nested").symlink_to(EXAMPLE.resolve(), target_is_directory=True)
        with patch.object(checks, "_execute") as invoke, self.assertRaises(ValueError):
            checks.run(self.root, [dict(LEAN, file="nested/Removal.lean")], self.store)
        invoke.assert_not_called()

    def test_environment_and_output_are_bounded(self):
        names = (
            "SSH_AUTH_SOCK",
            "NATS_CREDS",
            "GITHUB_TOKEN",
            "LEAN_PATH",
            "RUSTFLAGS",
        )
        with (
            patch.dict(os.environ, dict.fromkeys(names, "")),
            patch.object(checks.ev, "run_bounded", return_value=b"") as capture,
        ):
            checks._execute(("mise", "--version"))
        _, timeout, env, _ = capture.call_args.args
        self.assertGreater(timeout, 0)
        self.assertTrue(set(names).isdisjoint(env))

    def test_wrong_or_incomplete_lean_result_blocks(self):
        name = LEAN["theorems"][0]
        statement = f"theorem {name} : allowed true = false"
        error = "Tactic `decide` proved that the proposition\n  allowed true = false\nis false"
        success = (
            1,
            {1: statement + " :=\nproof", 2: f"'{name}' does not depend on any axioms"},
            [],
        )
        control = (1, {1: statement + " :=\nsorry"}, [error])
        for good, bad in [
            ((1, {1: statement}, []), control),
            (
                (1, {1: statement, 2: f"'{name}' depends on axioms: [sorryAx]"}, []),
                control,
            ),
            ((1, {1: "def constructor", 2: success[1][2]}, []), control),
            (success, success),
            (success, (1, control[1], ["unexpected keyword"])),
            (success, (1, control[1], [error, "unrelated failure"])),
            (success, (1, control[1], [error.replace("allowed", "other")])),
            (
                success,
                (1, {1: statement.replace("allowed", "other") + " :=\nsorry"}, [error]),
            ),
        ]:
            with (
                self.subTest(good=good, bad=bad),
                patch.object(checks, "_lean_messages", side_effect=[good, bad]),
                self.assertRaises(ValueError),
            ):
                checks.run(EXAMPLE, [LEAN], self.store)
        self.assertFalse(self.store.exists())

    def test_tlc_matches_the_intended_violation_in_the_same_model(self):
        (self.root / "Model.tla").write_text("Model\n")
        (self.root / TLC["file"]).write_text("\\* expect: pass\n\\* spec: Model.tla\n")
        control = self.root / TLC["control"]
        control.write_text("\\* expect: violation AtMostOnce\n\\* spec: Model.tla\n")
        output = "ok    Guarded.cfg: pass (4 distinct states found)\nok    Refresh.cfg: violation AtMostOnce (9 distinct states found)\n"
        with patch.object(checks, "_execute", return_value=output):
            row = checks.run(self.root, [TLC], self.store)[0]
        self.assertEqual(row["controls"], ["Refresh.cfg"])
        with patch.object(
            checks, "_execute", return_value=output.replace("9 distinct", "12 distinct")
        ):
            replay = checks.run(self.root, [TLC], self.store)[0]
        self.assertEqual(row, replay)
        for result in (
            output.splitlines()[0],
            output.replace("AtMostOnce", "Other"),
            output.replace("4 distinct", "0 distinct"),
            output.replace("9 distinct", "0 distinct"),
            output + output,
        ):
            with (
                patch.object(checks, "_execute", return_value=result),
                self.assertRaises(ValueError),
            ):
                checks.run(self.root, [TLC], self.store)
        for spec in ("Other.tla", "../Model.tla"):
            control.write_text(f"\\* expect: violation AtMostOnce\n\\* spec: {spec}\n")
            with (
                patch.object(checks, "_execute") as invoke,
                self.assertRaises(ValueError),
            ):
                checks.run(self.root, [TLC], self.store)
            invoke.assert_not_called()

    def test_tlc_implicit_selection_requires_one_valid_module(self):
        (self.root / TLC["file"]).write_text("\\* expect: pass\n")
        (self.root / TLC["control"]).write_text("\\* expect: violation AtMostOnce\n")
        for name in ("-config.tla", "Model.tla"):
            (self.root / name).touch()
            with (
                patch.object(checks, "_execute") as invoke,
                self.assertRaises(ValueError),
            ):
                checks.run(self.root, [TLC], self.store)
            invoke.assert_not_called()

    def test_hydro_refuses_ci(self):
        (self.root / "Cargo.toml").touch()
        with (
            patch.dict(os.environ, {"GITHUB_ACTIONS": "true"}),
            patch.object(checks, "_execute") as invoke,
            self.assertRaisesRegex(ValueError, "local only"),
        ):
            checks.run(self.root, [HYDRO], self.store)
        invoke.assert_not_called()

    @patch.dict(os.environ, {"GITHUB_ACTIONS": "", "CI": ""})
    def test_hydro_requires_named_tests_and_actual_exploration(self):
        (self.root / "Cargo.toml").write_text('[dependencies]\nhydro_lang = "1"\n')
        (self.root / "Cargo.lock").write_text(
            'version = 4\n[[package]]\nname = "hydro_lang"\nversion = "1.0.0"\n'
        )
        output = """test removal ... ok
test missing ... ok

successes:

---- removal stdout ----
scenario: 2 Hydro executions

---- missing stdout ----
scenario: 12 Hydro executions of production deciders

successes:
    missing
    removal

test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out;
"""
        with patch.object(checks, "_execute", return_value=output):
            row = checks.run(self.root, [HYDRO], self.store)[0]
        packet = json.loads(checks.ev.get(self.store, row["digest"]))
        self.assertEqual(
            packet["observation"]["executions"], {"removal": 2, "missing": 12}
        )
        for result in (
            output.replace("test missing ... ok", "test missing ... ignored"),
            output.replace("missing stdout", "other stdout"),
            output.replace("12 Hydro", "1 Hydro"),
            output.replace("2 passed", "0 passed"),
            output.replace("0 ignored", "1 ignored"),
        ):
            with (
                patch.object(checks, "_execute", return_value=result),
                self.assertRaises(ValueError),
            ):
                checks.run(self.root, [HYDRO], self.store)

    @unittest.skipUnless(
        os.environ.get("VERIFY_REPOSITORY_LEAN") == "1", "requires pinned Lean"
    )
    def test_pinned_lean_and_control_in_an_independent_snapshot(self):
        for key in ("file", "control"):
            shutil.copyfile(EXAMPLE / LEAN[key], self.root / LEAN[key])
        rows = checks.run(self.root, [LEAN, dict(LEAN, id="other")], self.store)
        self.assertNotEqual(rows[0]["digest"], rows[1]["digest"])
        raw = checks.ev.get(self.store, rows[0]["digest"])
        self.assertNotIn(str(self.work).encode(), raw)
        self.assertEqual(json.loads(raw)["observation"]["refuted"], LEAN["theorems"][0])
        (self.root / LEAN["control"]).write_text("not a valid proof\n")
        with self.assertRaisesRegex(ValueError, "control"):
            checks.run(self.root, [LEAN], self.store)
