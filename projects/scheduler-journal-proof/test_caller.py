import copy
import os
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

from caller import Caller, UnsupportedCaller, _lean, functions
from source import load


MIR = """fn caller(_1: bool) -> u64 {
    let mut _0: u64;

    bb0: {
        switchInt(copy _1) -> [0: bb1, otherwise: bb2];
    }

    bb1: {
        _0 = const 7_u64;
        return;
    }

    bb2: {
        goto -> bb2;
    }
}
"""


class CallerTests(unittest.TestCase):
    def test_pinned_mir_retains_conditional_and_loop_edges(self):
        program, = functions(MIR)
        self.assertEqual(program.name, "caller")
        self.assertEqual(program.successors(0), (1, 2))
        self.assertEqual(program.successors(1), ())
        self.assertEqual(program.successors(2), (2,))


class CallerHarnessTests(unittest.TestCase):
    def environment(self):
        return {key: os.environ[key] for key in
                ("JOURNAL_CALLER_MIR", "JOURNAL_RECORD_LLBC", "JOURNAL_INSPECT_LLBC")}

    def test_missing_runner_variable_is_rejected(self):
        for missing in self.environment():
            environment = self.environment()
            del environment[missing]
            with self.subTest(missing=missing), patch.dict(os.environ, environment, clear=True):
                with self.assertRaisesRegex(ValueError, missing):
                    SemanticCallerTests.setUpClass()

    def test_supplied_missing_mir_is_used(self):
        with TemporaryDirectory() as directory:
            environment = self.environment() | {"JOURNAL_CALLER_MIR": str(Path(directory) / "missing.mir")}
            with patch.dict(os.environ, environment, clear=True), self.assertRaises(FileNotFoundError):
                SemanticCallerTests.setUpClass()

    def test_supplied_changed_mir_is_used(self):
        with TemporaryDirectory() as directory:
            changed = Path(directory) / "changed.mir"
            changed.write_text("fn changed() {\n    bb0: {\n        return;\n    }\n}\n")
            environment = self.environment() | {"JOURNAL_CALLER_MIR": str(changed)}
            with patch.dict(os.environ, environment, clear=True):
                with self.assertRaisesRegex(UnsupportedCaller, "no caller functions"):
                    SemanticCallerTests.setUpClass()


class SemanticCallerTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        required = ("JOURNAL_CALLER_MIR", "JOURNAL_RECORD_LLBC", "JOURNAL_INSPECT_LLBC")
        missing = [key for key in required if not os.environ.get(key)]
        if missing:
            raise ValueError("Missing required compiler artifact variables: " + ", ".join(missing))
        cls.caller = Caller(Path(os.environ["JOURNAL_CALLER_MIR"]).read_text(),
                            load(Path(os.environ["JOURNAL_RECORD_LLBC"])),
                            load(Path(os.environ["JOURNAL_INSPECT_LLBC"])))
        cls.baseline = _lean(cls.caller.project())

    def model(self):
        return copy.deepcopy(self.caller)

    def test_actual_caller_guards_and_call_arguments_are_rendered(self):
        for value in ("(entry).prepared", "(entry).confirmed", "storeCommandId", "scheduleId",
                      "sourcePreparedEq", "(.recover true", "(.recover false", "(.confirm entry recovered)"):
            self.assertIn(value, self.baseline)

    def test_identity_branch_mutation_changes_the_program(self):
        model = self.model()
        function = model.select("::recover::{closure#0}")
        block = next(index for index, body in function.blocks.items() if body.startswith("switchInt(move _4)"))
        body = function.blocks[block]
        function.blocks[block] = body.replace("0: bb6, otherwise: bb8", "0: bb8, otherwise: bb6")
        self.assertNotEqual(_lean(model.project()), self.baseline)

    def test_confirmed_route_branch_mutation_changes_the_program(self):
        model = self.model()
        function = model.select("::recover::{closure#0}")
        block = next(index for index, body in function.blocks.items() if body.startswith("switchInt(move _14)"))
        function.blocks[block] = function.blocks[block].replace("0: bb27, otherwise: bb13", "0: bb13, otherwise: bb27")
        self.assertNotEqual(_lean(model.project()), self.baseline)

    def test_receipt_guard_bypass_changes_the_program(self):
        model = self.model()
        function = model.select("::recover::{closure#0}")
        block = next(index for index, body in function.blocks.items() if body.startswith("switchInt(move _80)"))
        function.blocks[block] = "goto -> bb65;"
        self.assertNotEqual(_lean(model.project()), self.baseline)

    def test_changed_resume_destination_is_rejected(self):
        model = self.model()
        function = model.select("::recover::{closure#0}")
        block = next(index for index, body in function.blocks.items() if "_30 = move _106;" in body)
        function.blocks[block] = function.blocks[block].replace("goto -> bb16", "goto -> bb40")
        with self.assertRaises(UnsupportedCaller):
            model.project()

    def test_unknown_semantic_call_is_rejected(self):
        model = self.model()
        function = model.select("::recover::{closure#0}")
        block = next(index for index, body in function.blocks.items() if "PreparedWakeup::command_id" in body)
        function.blocks[block] = function.blocks[block].replace("PreparedWakeup::command_id", "PreparedWakeup::unknown_operation")
        with self.assertRaisesRegex(UnsupportedCaller, "unsupported semantic call"):
            model.project()

    def test_readonly_append_body_has_no_operations(self):
        result = self.model().readonly()
        self.assertEqual(result.kind, "failure")
        self.assertEqual(result.args[0], ())

    def test_readonly_error_callbacks_cannot_be_abstracted_away(self):
        model = self.model()
        function = model.select("::append_stream::{closure#0}")
        block = next(index for index, body in function.blocks.items() if "drop(_4)" in body)
        function.blocks[block] = function.blocks[block].replace("drop(_4)",
            "_6 = Result::<AppendStreamResponse, WakeupJournalError>::map_err::<WakeupJournalError, Callback>(copy _6, copy _3)")
        with self.assertRaisesRegex(UnsupportedCaller, "unsupported call in read-only append"):
            model.readonly()

    def test_missing_target_fails_closed(self):
        with self.assertRaisesRegex(UnsupportedCaller, "target"):
            functions(MIR.replace("otherwise: bb2", "otherwise: bb9"))

    def test_unknown_terminator_fails_closed(self):
        with self.assertRaisesRegex(UnsupportedCaller, "terminator"):
            functions(MIR.replace("return;", "unknown_control_flow;"))

    def test_array_type_inside_assert_keeps_the_full_terminator(self):
        text = MIR.replace("switchInt(copy _1) -> [0: bb1, otherwise: bb2];",
            'assert(copy _1, "aligned", <[u8; 1]>::ALIGN) -> [success: bb1, unwind unreachable];')
        program, = functions(text)
        self.assertEqual(program.successors(0), (1,))

    def test_non_function_display_text_cannot_hide_a_function(self):
        text = 'allocation display "\n' + MIR.replace('const 7_u64', 'const "value"')
        program, = functions(text)
        self.assertEqual(program.name, "caller")


if __name__ == "__main__":
    unittest.main()
