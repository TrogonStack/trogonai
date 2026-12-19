"""Scalar rejection controls at the LLBC interpreter boundary."""
from types import SimpleNamespace
import unittest

from symbolic import Atom, Interpreter, Sequence, Value


def expression_function(expression, arguments):
    return {"body": {"Structured": {
        "locals": {"arg_count": arguments},
        "body": {"statements": [
            {"kind": {"Assign": [{"kind": {"Local": 0}}, expression]}},
            {"kind": "Return"},
        ]},
    }}}


def argument(local):
    return {"Copy": {"kind": {"Local": local}}}


class SymbolicScalarTests(unittest.TestCase):
    def setUp(self):
        self.interpreter = Interpreter(SimpleNamespace(ir={}, functions=[]))

    def test_not_preserves_concrete_boolean_semantics(self):
        function = expression_function({"UnaryOp": ["Not", argument(1)]}, 1)
        self.assertIs(self.interpreter.evaluate(function, True), False)
        self.assertIs(self.interpreter.evaluate(function, False), True)

    def test_not_rejects_integer_and_symbolic_operands(self):
        function = expression_function({"UnaryOp": ["Not", argument(1)]}, 1)
        for value in (0, 8, Atom("revision"), Value(0, "Some", (Atom("value"),)),
                      Sequence("events", Atom("event"))):
            with self.subTest(value=value):
                with self.assertRaisesRegex(ValueError, "Unsupported source unary operand"):
                    self.interpreter.evaluate(function, value)

    def test_boolean_comparison_rejects_nonboolean_operands(self):
        for operation in ("Eq", "Ne", "Le", "Lt", "Ge", "Gt"):
            function = expression_function({"BinaryOp": [operation, argument(1), argument(2)]}, 2)
            for left, right in ((False, 0), (0, False), (True, 1), (1, True),
                                (False, Atom("value")), (Atom("value"), False)):
                with self.subTest(operation=operation, left=left, right=right):
                    with self.assertRaisesRegex(ValueError, "Unsupported mixed boolean comparison"):
                        self.interpreter.evaluate(function, left, right)

    def test_boolean_and_integer_comparisons_remain_supported(self):
        function = expression_function({"BinaryOp": ["Eq", argument(1), argument(2)]}, 2)
        for left, right, expected in ((False, False, True), (True, False, False),
                                      (0, 0, True), (8, 0, False)):
            with self.subTest(left=left, right=right):
                self.assertIs(self.interpreter.evaluate(function, left, right), expected)


if __name__ == "__main__":
    unittest.main()
