"""Exercise the freshness gate on copies of a real, successful proof run."""
import json
import shutil
import tempfile
import unittest
from pathlib import Path
from unittest.mock import Mock, call, patch

import verify
from extract import (
    ADMISSION, CRATES, DECIDE, EVALUATE, EVOLVE, ENCODER, WIRE, WORKSPACE,
    check_admission, mutation, prepare,
)
from llbc import Crate, IDENTIFIER, NONE, Value, some
from project import COMMANDS, STATE, STATES, admit_and_decide
from verify import OUTPUT, PROPERTIES, REPO, check, inputs, validate


class AdmissionTests(unittest.TestCase):
    def test_a_changed_admission_guard_fails_closed(self):
        with tempfile.TemporaryDirectory() as tmp:
            workspace = Path(tmp)
            for source in (ADMISSION, EVALUATE):
                (workspace / source).parent.mkdir(parents=True, exist_ok=True)
                shutil.copyfile(WORKSPACE / source, workspace / source)
            check_admission(workspace)
            for source, original, changed, item in (
                (ADMISSION, "pub(crate) fn try_new", "pub fn try_new", "fn try_new"),
                (ADMISSION, "match terminal_reason(state)", "match None::<S::Reason>", "fn try_new"),
                (ADMISSION, "S::terminal_reason(TerminalCheck { state })", "None", "fn terminal_reason"),
                (ADMISSION, "self.state", "unreachable!()", "impl<S> Deref for TerminalCheck"),
                (ADMISSION, "self.state", "unreachable!()", "impl<S> Deref for Active"),
                (EVALUATE, "DecisionError::Terminal { state, reason }",
                 "DecisionError::Terminal { state: Default::default(), reason }", "fn evaluate_decision"),
            ):
                with self.subTest(item=item):
                    path = workspace / source
                    text = path.read_text()
                    start = text.index(item) if item.startswith("impl") else 0
                    path.write_text(text[:start] + text[start:].replace(original, changed, 1))
                    with self.assertRaisesRegex(ValueError, f"Review changed {item}"):
                        check_admission(workspace)
                    path.write_text(text)

    def test_removed_short_circuits_but_an_active_state_reaches_decide(self):
        domain = Mock()
        wrapped, command = object(), object()
        check = Value("TerminalCheck", (wrapped,))
        domain.evaluate.return_value = some(Value("Removed"))
        result = admit_and_decide(domain, None, "terminal", "decide", wrapped, command)
        self.assertEqual(result, ".terminal (status, completed) .Removed")
        domain.evaluate.assert_called_once_with("terminal", check)
        domain.reset_mock()
        domain.evaluate.side_effect = [NONE, Value("Err", (Value("AlreadyActive", (IDENTIFIER,)),))]
        result = admit_and_decide(domain, None, "terminal", "decide", wrapped, command)
        self.assertEqual(result, ".reject .AlreadyActive id")
        self.assertEqual(domain.evaluate.call_args_list, [
            call("terminal", check), call("decide", Value("Active", (wrapped,)), command),
        ])

    def test_admission_bypass_and_acceptance_are_distinct_controls(self):
        self.assertEqual(verify.CONTROLS["admitDeleted"][0], (EVOLVE,))
        self.assertEqual(verify.CONTROLS["acceptDeleted"][0], (EVOLVE, DECIDE))
        bypass = mutation(WORKSPACE / EVOLVE, "admitDeleted")
        self.assertIn("Lifecycle::Deleted => None", bypass)
        self.assertEqual(bypass, mutation(WORKSPACE / EVOLVE, "acceptDeleted"))
        decision = mutation(WORKSPACE / DECIDE, "acceptDeleted")
        self.assertIn("state.is_completed() && state.lifecycle() == Lifecycle::PresentDisabled", decision)
        self.assertIn(".Deleted (some true) = .reject .AlreadyCompleted", verify.CONTROLS["admitDeleted"][2])
        self.assertIn(".Deleted (some true) = .append", verify.CONTROLS["acceptDeleted"][2])


class InputTests(unittest.TestCase):
    def setUp(self):
        scratch = tempfile.TemporaryDirectory(dir=verify.HERE)
        self.addCleanup(scratch.cleanup)
        self.root = Path(scratch.name)

    def test_driver_must_be_an_executable_file(self):
        tools = check()
        (self.root / "charon").symlink_to(tools / "charon")
        driver = self.root / "charon-driver"
        driver.mkdir()
        with self.assertRaisesRegex(SystemExit, "charon-driver"):
            check(self.root)
        driver.rmdir()
        driver.symlink_to(tools / "charon-driver")
        self.assertEqual(check(self.root), self.root)

    def test_build_script_presence_and_content_change_identity(self):
        workspace = self.root / "rsworkspace"
        prepare(workspace)
        shutil.copyfile(PROPERTIES, self.root / PROPERTIES.name)
        tools = check()
        for crate in CRATES:
            with self.subTest(crate=crate):
                script = workspace / crate / "build.rs"
                key = str(script.relative_to(self.root))
                self.assertTrue(script.resolve().is_relative_to(workspace))
                script.unlink(missing_ok=True)
                before = inputs(tools, self.root)
                self.assertNotIn(key, before["files_sha256"])
                script.write_text("fn main() {}")
                added = inputs(tools, self.root)["files_sha256"][key]
                script.write_text("fn main() { panic!() }")
                self.assertNotEqual(added, inputs(tools, self.root)["files_sha256"][key])
                script.unlink()
                self.assertEqual(before, inputs(tools, self.root))

    def test_build_script_outside_snapshot_is_rejected(self):
        workspace = self.root / "rsworkspace"
        prepare(workspace)
        (workspace / WIRE / "Cargo.toml").write_text('[package]\nbuild = "../other.rs"\n')
        with self.assertRaisesRegex(SystemExit, "Build script outside"):
            verify.extraction_hashes(workspace)

    def test_mismatched_encoder_copy_cannot_be_certified(self):
        def mismatched_copy(workspace):
            prepare(workspace)
            encoder = workspace / ENCODER
            encoder.write_text(mutation(encoder, "wrongField"))

        receipt = self.root / "result.json"
        with (
            patch("sys.argv", ["verify.py"]),
            patch.object(verify, "OUTPUT", self.root),
            patch.object(verify, "RECEIPT", receipt),
            patch.object(verify, "prepare", mismatched_copy),
            patch.object(verify, "extract", side_effect=AssertionError("unchecked copy reached extraction")),
            self.assertRaisesRegex(SystemExit, "snapshot"),
        ):
            verify.main()
        self.assertFalse(receipt.exists())

    def test_snapshot_drift_prevents_publication(self):
        def changed_during_proof(tools, root, durations):
            (root / PROPERTIES.name).write_text("")
            return {}, {}

        receipt = self.root / "result.json"
        with (
            patch("sys.argv", ["verify.py"]),
            patch.object(verify, "OUTPUT", self.root),
            patch.object(verify, "RECEIPT", receipt),
            patch.object(verify, "verify", changed_during_proof),
            self.assertRaisesRegex(SystemExit, "changed while checking"),
        ):
            verify.main()
        self.assertFalse(receipt.exists())


class EvidenceTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.identity = inputs(check())
        validate(cls.identity)

    def setUp(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.directory = shutil.copytree(OUTPUT, Path(scratch.name) / "evidence")
        self.receipt = self.directory / "result.json"

    def test_unreviewed_state_variant(self):
        domain = Crate(OUTPUT / "domain.llbc")
        path = STATE + "::StateValue"
        domain.declaration(path)["Enum"].append({"name": "STATE_VALUE_ARCHIVED"})
        with self.assertRaisesRegex(ValueError, "Review changed variants"):
            domain.require_variants(path, {*STATES.values(), "STATE_VALUE_UNSPECIFIED"})

    def test_unsupported_statement(self):
        domain = Crate(OUTPUT / "domain.llbc")
        function = domain.method(COMMANDS + "::state::evolve", COMMANDS + "::state::ScheduleState")
        function["body"]["Structured"]["body"]["statements"][0]["kind"] = "Unknown"
        with self.assertRaisesRegex(ValueError, "Unsupported statement"):
            domain.evaluate(function, object(), object())

    def test_different_revision(self):
        with self.assertRaisesRegex(SystemExit, "Stale scheduler proof inputs"):
            validate({**self.identity, "revision": "another revision"}, self.directory)

    def test_changed_source_or_specification(self):
        for path in (WORKSPACE / EVOLVE, WORKSPACE / DECIDE, WORKSPACE / ENCODER,
                     WORKSPACE / ADMISSION, WORKSPACE / EVALUATE, PROPERTIES):
            with self.subTest(path=path):
                files = self.identity["files_sha256"].copy()
                key = str(path.relative_to(REPO))
                self.assertIn(key, files)
                files[key] = "changed"
                with self.assertRaisesRegex(SystemExit, "Stale scheduler proof inputs"):
                    validate({**self.identity, "files_sha256": files}, self.directory)

    def test_changed_translation(self):
        (self.directory / "Replay.lean").write_text("")
        with self.assertRaisesRegex(SystemExit, "inconsistent"):
            validate(self.identity, self.directory)

    def test_missing_negative_control(self):
        saved = json.loads(self.receipt.read_text())
        del saved["rejected_variants"]["acceptDeleted"]
        self.receipt.write_text(json.dumps(saved))
        with self.assertRaisesRegex(SystemExit, "inconsistent"):
            validate(self.identity, self.directory)

    def test_unapproved_axiom(self):
        path = self.directory / "lean.jsonl"
        path.write_text(path.read_text().replace("does not depend on any axioms", "depends on axioms: [sorryAx]", 1))
        with self.assertRaisesRegex(SystemExit, "Unapproved axiom"):
            validate(self.identity, self.directory)

    def test_missing_log(self):
        (self.directory / "lean.jsonl").unlink()
        with self.assertRaisesRegex(SystemExit, "Missing or invalid"):
            validate(self.identity, self.directory)


if __name__ == "__main__":
    unittest.main()
