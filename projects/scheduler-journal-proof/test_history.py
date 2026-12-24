"""Checked arithmetic controls at the inspector LLBC boundary."""
import os
from pathlib import Path
import unittest

from history import Inspector, literal, operation
from source import load


def operand(local, width):
    return {"Copy": {"kind": {"Local": local},
                     "ty": {"Value": [0, {"Scalar": {"Integer": {"Unsigned": width}}}]}}}


def arithmetic_function(operator, left, right):
    return {"body": {"Structured": {
        "locals": {"arg_count": 2},
        "body": {"statements": [
            {"kind": {"Assign": [{"kind": {"Local": 0}},
                                  {"BinaryOp": [{operator: "Panic"}, left, right]}]}},
            {"kind": "Return"},
        ]},
    }}}


class InspectorArithmeticTests(unittest.TestCase):
    def setUp(self):
        path = os.environ.get("JOURNAL_INSPECT_LLBC", "projects/scheduler-journal-proof/.evidence/inspect.llbc")
        self.inspector = Inspector(load(Path(path)))

    def test_non_usize_checked_arithmetic_is_rejected(self):
        for operator in ("Add", "Sub"):
            for width in ("U8", "U16", "U32", "U64", "U128"):
                function = arithmetic_function(operator, operand(1, width), operand(2, width))
                with self.subTest(operator=operator, width=width):
                    with self.assertRaisesRegex(ValueError, "Unsupported non-usize inspector arithmetic"):
                        self.inspector.evaluate(function, [literal(255), literal(1)])

    def test_mixed_width_checked_arithmetic_is_rejected(self):
        for left, right in (("Usize", "U8"), ("U8", "Usize")):
            function = arithmetic_function("Add", operand(1, left), operand(2, right))
            with self.subTest(left=left, right=right):
                with self.assertRaisesRegex(ValueError, "Unsupported non-usize inspector arithmetic"):
                    self.inspector.evaluate(function, [literal(255), literal(1)])

    def test_checked_arithmetic_checks_constant_width(self):
        identity = max(self.inspector.crate.constants) + 1
        constant = {"Const": {"Deduplicated": identity}}
        function = arithmetic_function("Add", operand(1, "Usize"), constant)
        for width in ("U8", "Usize"):
            self.inspector.crate.constants[identity] = {"Integer": {"Unsigned": [width, "1"]}}
            with self.subTest(width=width):
                if width == "U8":
                    with self.assertRaisesRegex(ValueError, "Unsupported non-usize inspector arithmetic"):
                        self.inspector.evaluate(function, [literal(255), literal(1)])
                else:
                    self.assertEqual(self.inspector.evaluate(function, [literal(255), literal(1)]).op, "if")

    def test_usize_addition_checks_the_compiler_target_width(self):
        function = arithmetic_function("Add", operand(1, "Usize"), operand(2, "Usize"))
        result = self.inspector.evaluate(function, [literal(255), literal(1)])
        total = operation("add", literal(255), literal(1), ty="Nat")
        self.assertEqual(result.op, "if")
        self.assertEqual(result.args[0], operation("le", total, literal(self.inspector.usize_max), ty="Bool"))
        self.assertEqual(result.args[1], total)

    def test_usize_subtraction_checks_for_underflow(self):
        function = arithmetic_function("Sub", operand(1, "Usize"), operand(2, "Usize"))
        result = self.inspector.evaluate(function, [literal(0), literal(1)])
        self.assertEqual(result.op, "if")
        self.assertEqual(result.args[0], operation("le", literal(1), literal(0), ty="Bool"))


if __name__ == "__main__":
    unittest.main()
